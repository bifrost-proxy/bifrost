# Runtime Environment & Service-Manager Supervision Across `upgrade` and `restart`

## Problem

When Bifrost runs in server or encrypted-listener modes, operators commonly supply listener bindings and credentials via environment variables (`BIFROST_HTTPS_*`, `BIFROST_SS_*`, `BIFROST_TROJAN_*`, `BIFROST_HYSTERIA2_*`, `BIFROST_TUIC_*`, `BIFROST_WIREGUARD_*`, `BIFROST_POLICY_*`, `BIFROST_ADMIN_HTTPS_*`, `BIFROST_PROXY_*`) — either directly when launching a CLI daemon or through a `systemd` unit (`Environment=` / `EnvironmentFile=`) running `bifrost start` in foreground (`Type=simple`).

Previously, `bifrost upgrade` / `bifrost update` and `bifrost restart` had three compounding defects:

1. **Systemd supervision hijack**: `cli_owns_runtime_restart` treated every non-Desktop runtime as CLI-owned. Running `bifrost update` from a different binary path (for example `~/.local/bin/bifrost`) while `bifrost.service` ran `/opt/bifrost/releases/<ver>/bifrost` stopped the systemd-managed process and spawned an unmanaged detached daemon outside systemd without any `EnvironmentFile`s. Because `Restart=always` remained active, systemd then entered a restart loop.
2. **Dropped runtime environment variables**: Neither `bifrost upgrade` nor `bifrost restart` preserved the running proxy's `BIFROST_*` listener/runtime environment variables when invoked from a clean shell. On Linux, `/proc/<pid>/environ` is also unreadable (`EACCES`) for non-dumpable services (`AmbientCapabilities=CAP_NET_BIND_SERVICE` / `NoNewPrivileges=yes`).
3. **Dropped startup arguments in `upgrade`**: `upgrade::restart::build_restart_args` skipped `--host 127.0.0.1` (silently widening loopback-only proxies to the CLI default `0.0.0.0`), omitted `listener_mode` (`--vpn` / `--https`), and neither `upgrade` nor `restart` preserved explicit `--access-mode`, `--whitelist`, `--super-performance-mode`, or `--no-tray`.

## Design

### 1. Supervision & Launch Metadata in `RuntimeInfo`

`RuntimeInfo` gains a flattened, backward-compatible `RuntimeLaunchMetadata` block:

- `service_manager`: `Option<RuntimeServiceManager>` (`kind: systemd`, `unit: Option<String>`, `user_scope: bool`), detected at startup from `/proc/self/cgroup` and `INVOCATION_ID`, with a runtime fallback to `/proc/<pid>/cgroup` on Linux so already-running pre-fix systemd services are recognized too. Interactive SSH login sessions (`session-*.scope`) and `user@<uid>.service` are excluded.
- `env_configured_listeners`: non-secret list of active listener trigger variable names (`BIFROST_HTTPS_LISTEN`, `BIFROST_HYSTERIA2_LISTEN`, `BIFROST_TUIC_LISTEN`, etc.). Secret values are never written to `runtime.json`.
- `access_mode`, `whitelist`, `super_performance_mode`, `no_tray`: explicit CLI startup flags preserved across restarts alongside `host`, `port`, `socks5_port`, and `listener_mode`.

### 2. Encrypted Runtime Launch Environment Snapshot (`runtime-env.json`)

At proxy startup (`run_foreground`, port rebind, `run_daemon`), `start.rs` collects only allowlisted `BIFROST_*` runtime variables (excluding transient internal flags such as `BIFROST_DETACHED_DAEMON_CHILD`, `BIFROST_DESKTOP_CORE`, `BIFROST_SYSTEM_PROXY_INTENT_REVISION_INTERNAL`, and `BIFROST_TEST_*`), encrypts the JSON map with `bifrost_storage::LocalSecretKey` (AES-256-GCM via `local_config_secret.key`), and atomically writes `runtime-env.json` with mode `0600` (keyed by `pid` and `started_at_ms`). Normal shutdown (`remove_pid`) deletes the matching snapshot.

Before stopping a CLI-managed proxy for `upgrade` or `restart`:

1. Load and decrypt `runtime-env.json` for matching `(pid, started_at_ms)` (falling back to `/proc/<pid>/environ` on Linux for legacy processes).
2. **Fail closed**: if `runtime.launch.env_configured_listeners` contains any key missing from both the recovered snapshot and the caller's environment, refuse to stop or restart the running proxy and return an actionable error listing the missing keys.
3. Inject recovered variables into the replacement process without overwriting variables explicitly exported by the caller. On Windows deferred upgrades, variables pass through process environment inheritance rather than being written to PowerShell scratch files.

### 3. Systemd-Aware `upgrade` and `restart`

- **`bifrost upgrade`**:
  - If the live runtime is systemd-supervised and `runtime.binary_path` differs from the upgraded executable, leave the service running undisturbed and print the exact `systemctl` command to apply after updating the unit binary.
  - If `runtime.binary_path` matches the upgraded executable, delegate restart to `systemctl --user restart <unit>` (user scope), `systemctl restart <unit>` (root), or `sudo -n systemctl restart <unit>` (non-root). If non-interactive restart lacks permission, warn with the exact manual command without killing the service or spawning an unmanaged daemon.
- **`bifrost restart`**:
  - If the live runtime is systemd-supervised, delegate to `systemctl` / `sudo -n systemctl` instead of forking an unmanaged orphan daemon; return an actionable error if privilege is required.
- **`prepare_running_proxy_marker`**:
  - Never reclassify a systemd-supervised runtime as `RuntimeStartMode::Daemon`.

### 4. Preserved Startup Arguments

Both `upgrade::restart::build_restart_args` and `commands::restart` emit `--host <host>` unconditionally when recorded (preserving `127.0.0.1`), plus `--vpn`/`--https`, `--access-mode`, `--whitelist`, `--super-performance-mode`, and `--no-tray`.
