> **English** | [中文](../docs/cli.md)

# CLI Command Reference

This reference explains the top-level `bifrost` commands, major subcommands, environment variables, and rule template variables. For task-oriented usage, read [CLI quick start](./cli-quick-start.md).

## Help and Documentation

```bash
bifrost --help
bifrost <command> --help
bifrost <command> <subcommand> --help
```

The top-level help intentionally stays short. Exact flag parsing is defined by each command's `--help`; this document explains intent, side effects, and combinations. Commands that modify external state, such as system proxy settings, shell rc files, remote shell execution, cache cleanup, and traffic cleanup, are called out in their relevant sections.

## Command Index

| Command | Purpose |
| --- | --- |
| `account` | Manage proxy accounts, rotate passwords and export HTTPS and Trojan public CAs. See [Proxy protocols, accounts and certificates](./rules/proxy-setup.md). |
| `start` | Start the HTTP/HTTPS/SOCKS5 proxy with TLS, system proxy, rules, and access control options. |
| `stop`, `restart`, `status` | Manage the service lifecycle. |
| `rule` | Add, update, enable, disable, reorder, and inspect local rules. |
| `group` | Manage remote or shared groups and group rules. |
| `port` | Bind temporary proxy ports to explicit rule sets. |
| `device` | Manage devices, export profiles and grant directional access. See [Device management](#device-management). |
| `vpn` | Connect and manage this computer’s [native private VPN](#native-private-vpn-client). |
| `policy` | Manage Policy Center revisions, device routing bindings, validation, and rollback. See [Policy Center](./rules/policy-center.md). |
| `ca` | Generate, install, export, and inspect the Bifrost CA. |
| `whitelist` | Manage local access control, pending approvals, and temporary allow rules. |
| `system-proxy` | Enable, disable, or inspect the OS system proxy. |
| `cli-proxy` | Install or remove proxy and CA environment variables in shell profiles. |
| `value` | Manage `{VALUE_NAME}` rule variables. |
| `script` | Manage request, response, decode, and parser scripts. |
| `upgrade`, `update`, `version-check` | Check for new versions and upgrade the binary; `update` is an alias for `upgrade`. |
| `app` | Install, upgrade, or uninstall the Bifrost desktop app (`install`, `upgrade`, `uninstall`). See [Desktop Installation and Build](./desktop.md). |
| `config` | Inspect and modify runtime config, connections, cache, and performance status. |
| `admin` | Manage Admin remote access, passwords, sessions, and audit logs. |
| `client` | Connect directly to a remote Admin API by target IP, port, or domain. See the [Client remote administration guide](./client-admin.md). |
| `capture` | Wait for the next matching traffic record, useful for browser/app debugging and agent evidence collection. |
| `traffic`, `search` | List, get, search, export, replay, diagnose, and clear traffic records. |
| `install-skill` | Install the Bifrost Agent Skill into AI coding tools. |
| `im` | Manage IM Gateway providers, targets, routes, schedules, messages, and agent chat channels. |
| `remote` | Connect to and operate authorized remote Bifrost instances. |
| `setting` | Manage local Shell Access policies/profiles, SSH keys, and local Remote Invoke grants. |
| `keep-awake` | Manage local macOS sleep prevention. |
| `login`, `sync` | Authenticate with and trigger remote rule/config sync. |
| `import`, `export` | Import or export `.bifrost` rule, value, and script bundles. |
| `metrics`, `completions` | View real-time/historical metrics and generate shell completion scripts. |
| `agent` | Manage local agent sessions and runner workflows (`bifrost agent --help`). |

## Managed systemd upgrades

After [one-time setup](https://github.com/bifrost-proxy/bifrost/tree/main/scripts/systemd), run `/opt/bifrost/current/bifrost upgrade` as the service user or click the version in the WebUI status bar and choose **Update now**. This installs the latest official stable version, briefly restarts Bifrost and attempts rollback if startup checks fail.

## Device management

Run these commands on a running gateway. Put `--port PORT` before `device` to select a different admin port. In Policy Center, open Devices & Accounts, choose New account and include a private WireGuard identity. Check the server address before scanning or downloading the combined profile. Grant access under Private Network.

This example assumes active proxy listeners and private networking. Replace the hostname with a reachable address. Use `--via-proxy` when the proxy can reach the gateway's loopback WireGuard UDP listener. Omit it for direct WireGuard.

```bash
bifrost device add phone --protocol hysteria2 --private --via-proxy --host vpn.example.com --export phone.bpf
bifrost device add studio --protocol tuic --private --via-proxy --listen-tcp 7455,8080
bifrost device export studio --host vpn.example.com -o studio.bpf
bifrost device allow phone studio --tcp 7455,8080
bifrost device list
bifrost device show studio
bifrost device acl list
bifrost device revoke phone studio --tcp 8080
```

- Select devices by UUID or unique name. The default protocol is Hysteria 2. Pair with `--private` to allocate a free IP or request one with `--ip` at pairing time. Use `device update NAME --private` to pair an existing unbound proxy account.
- `device update studio --name desk --listen-tcp 7455 --listen-udp none` replaces receiver ports. Use `--direct` to restore direct WireGuard. Export and import again after changing these settings. Empty lists disable sing-box userspace forwarding. The native client has separate controls below.
- Run `bifrost device allow laptop studio --full` on the gateway to enable mutual access for two trusted devices in either order. Use `bifrost device revoke laptop studio --full` to remove just that grant. Existing port rules remain. Do not combine `--full` with port arguments. Remove any overlapping full group grant first.
- `allow` and `revoke` update directional gateway rules live. Omitting ports on revoke removes all explicit grants in that direction. Adjust overlapping mutual groups first. Changing receiver settings leaves gateway grants in place.
- Use `disable`, `enable`, `rotate` or `delete` with a device name or UUID. Rotation invalidates old profiles. Deleting a paired device removes both identities and their grants. Keep exported credentials private. Existing files are never overwritten. If export fails after creation, retry the export using the returned UUID.

### Private service discovery

On a standalone gateway with private policy enabled, open Devices → Service discovery to view online status, services and authorized sources. The commands below reuse the devices above.

```bash
bifrost device advertise studio http:tcp:8080 sill:tcp:7455
bifrost device services
bifrost device advertise studio --clear
```

The first command replaces up to eight automatic entries. The gateway publishes them to authorized peers while the WireGuard session is online. Registration neither opens ports nor checks application health. Configure receiver ports first in userspace mode. The second command lists active records for administrators. The last command clears automatic registration. For browsing, keep the registration and grant the matching protocol and destination port first.

On a connected Mac, run `bifrost device bonjour http` and browse with `dns-sd -lo -B _http._tcp local.` in another terminal. Each process mirrors one service type, using TCP by default or `--transport udp`. Records stay local to that Mac. Private DNS and the service must use the same utun interface. Press Ctrl+C to stop. Applications must support that Bonjour type.

Exports default to userspace. For standalone sing-box with permission to create an OS interface, use `bifrost device add laptop --private --via-proxy --system-interface --host vpn.example.com --export laptop.bpf`. Configure the host firewall and application authentication first. System mode excludes loopback forwarding ports. Switch back with `bifrost device update laptop --userspace` and specify receiver ports as needed. Export and import again after each switch. Keep the default for SFM and iOS.

## Native private VPN client

Connect from macOS, Windows or Linux without running sing-box. By default the private tunnel covers only `10.77.0.0/24`. The default route, system proxy and system DNS stay unchanged. The gateway still runs `start --vpn`.

A dedicated WireGuard adapter can use an off-subnet RFC 1918 address such as `10.88.0.3/32`. Use a final octet from 2 through 254 and avoid existing interfaces and their connected networks. The default first peer uses `allowed_ips` of `["10.77.0.0/24"]`. Configure the return route and authorize the source address on the peer. Importing this client profile does not change gateway assignments or permissions. Do not combine an off-subnet source with an explicit TUN inbound.

- Private mode accepts up to 15 additional direct peers with distinct public keys and at most 128 extra RFC 1918 IPv4 prefixes in total. Keep them separate from the managed subnet and local address. Longest prefix wins. Extra networks accept only replies to locally initiated flows.
- A first peer with `allowed_ips` of `["0.0.0.0/0"]` requires explicit `bifrost vpn connect laptop --mode global`. WireGuard carries IPv4 subject to more specific routes. IPv6 remains unchanged. Expanded WireGuard profiles cannot use detours or managed sync.
- TUN `stack: "system"` uses kernel TCP and native UDP forwarding on IPv4-only subnets with a spare address. Windows uses system PowerShell to scope a temporary firewall rule to this program, adapter, address pair and TCP port. It removes the rule at exit. One auto-routed adapter can enable `strict_route`. For a missing IPv6 family the client installs two IPv6 half-defaults and discards captured IPv6 packets. Windows also blocks connections on port 53 outside the adapter.
- Trojan, HY2 and TUIC accept `tls.ech.enabled` with inline PEM `config` or a startup HTTPS record lookup through system DNS. Missing ECH material or rejection fails the connection. Certificate validation stays enabled. The importer rejects `insecure: true` and `utls` options.

1. Enable private networking on the gateway and make sure its WireGuard UDP listener is directly reachable. On the gateway run `bifrost device add laptop --private --system-interface --host vpn.example.com --export laptop.bpf` with a reachable hostname. Issue separate identities and transfer profiles securely. Proxy detours (`--via-proxy`) and full-tunnel profiles are rejected.
2. Use the same account, privileges and data directory for every client command. macOS needs permission to create utun. Linux needs TUN and CAP_NET_ADMIN. On Windows run as administrator and place the signed `wintun.dll` for your architecture from [Wintun](https://www.wintun.net/) beside the protected `bifrost.exe`.
3. Check is read-only. Import saves a private copy under the data directory's `vpn` subdirectory. Use a new name for updates. Protect profiles, keys and management links. Stop other clients using the same identity before probing or connecting. Probe performs a real handshake and private DNS queries without opening an adapter and can move an existing peer session.

```bash
bifrost vpn check laptop.bpf
bifrost vpn import laptop.bpf --name laptop
bifrost vpn probe laptop --resolve studio
bifrost vpn connect laptop --mode private
```

For an imported profile named `local` with explicit proxy listeners, run `bifrost vpn connect local --mode profile`. Set a loopback address and port for each HTTP, SOCKS5 or mixed listener (up to 16). Use inbound tags for routing and optional `users` for HTTP Basic or SOCKS5 username and password authentication. Without credentials other local processes can use the ports. With no TUN inbound the client leaves system adapters and routes unchanged. Keep managed WireGuard in a separate profile.

The native client accepts `"bifrost_hysteria2_fast_open": true` on loopback `socks` and `mixed` inbounds. It defaults to off and applies only to SOCKS5 CONNECT over a single Hysteria2 hop. After gateway authentication the listener can acknowledge local acceptance and send the first application bytes with the target address, usually saving one round trip. A refusal or timeout at the destination then closes the connection. Leave this off if the application needs a confirmed remote connection. Omit this Bifrost extension from profiles used by sing-box.

Route rules accept `process_name` with local executable basenames, for example `"process_name": ["curl"]`. Include .exe on Windows. The client checks the TCP connection, local UDP socket or SOCKS5 UDP control connection. If it cannot determine a unique owner, it refuses the flow. Check process inspection permissions. Test with a live connection since preview has no source process. A process name cannot authenticate a client.

For profile and public sessions, enable the optional loopback Clash controller with `"experimental":{"clash_api":{"external_controller":"127.0.0.1:9090","secret":"replace-with-a-random-token"}}`. Set `Authorization: Bearer <token>` and use the exact listening address as Host. Omitting the secret allows local processes to read connection metadata. Selection and probes require a secret. Use GET on `/version`, `/connections`, `/traffic` (NDJSON), `/proxies` and `/proxies/{group}`. PUT `{"name":"member-tag"}` to `/proxies/{group}` to select a member. Probe with GET `/proxies/{node}/delay?url=...&timeout=5000`. Percent-encode names and URLs. Browser dashboards, WebSockets and configuration replacement are unsupported.

For HY2, TUIC and Trojan, set TLS `certificate_public_key_sha256` to one Base64 SHA-256 SPKI digest or an array of up to 32 digests. Pins apply to the leaf certificate after chain and name validation. Trojan supports `{"type":"ws","path":"/relay"}` under `transport` and an optional `headers.Host` override. Only binary WebSocket data is accepted.

Additional native client outbound options include the following.

- Hysteria 2 accepts `"obfs":{"type":"salamander","password":"replace-with-server-obfs-secret"}`. For hopping use `"server_ports":["443:450"],"hop_interval":"30s"` and omit `server_port`. Forward all UDP aliases to the same server. The default interval is 30 seconds and the minimum is 5 seconds. Hopping requires a direct UDP uplink and cannot follow a fixed-destination detour.
- TUIC supports `"zero_rtt_handshake":true`. The first handshake is conventional. On resumption only a heartbeat can use early data. Authentication and application data wait for handshake confirmation and pin checks.
- Trojan supports `"multiplex":{"enabled":true}` with a compatible server. TCP and UDP streams share the default H2Mux transport without padding.
- Shadowsocks supports `"plugin":"obfs-local","plugin_opts":"obfs=http;obfs-host=example.org"`. The host override is optional. Built-in HTTP framing applies to TCP only. UDP uses ordinary Shadowsocks. No external plugin executable is launched.

Custom remote binary rule sets use the authenticated gateway and require HTTPS on port 443 with a trusted certificate and no redirects. The reader supports unions of domain, suffix, keyword, regex and destination IP ranges in SRS v1/v2. Malformed or unsupported updates preserve the active rules.

Connect runs in the foreground and retries after connection loss. Use another terminal for these controls. Verify the assigned address with `ifconfig`, `ipconfig` or `ip addr`. Ctrl+C or disconnect releases the adapter.

```bash
bifrost vpn status
bifrost vpn peers
bifrost vpn services
bifrost vpn dashboard
bifrost vpn reconnect
bifrost vpn disconnect
```

- Open the private link printed by `dashboard` in a local browser to inspect, reconnect or stop this session. The link carries temporary authorization. Reopen the full link after reloading.
- Peers lists devices observed from private DNS, service records and recent incoming traffic. Default types are HTTP, HTTPS, Sill and SSH. Specify up to eight with `--service sill:tcp,http:tcp`. The gateway returns at most four authorized records per type. Resolve a device label with `--resolve studio`. Queries stay inside the tunnel. Use returned private addresses and ports in other applications.
- **Full access**. On a single gateway, open Private Network and select Full access for a device pair, or enable mutual access and select Full access for a trusted group. Apply the policy or use `--full` above. Every member can initiate connections to every current and future TCP and UDP port on the other devices and ping them. Use this only with trusted peers.
- On updated native clients run `bifrost vpn connect laptop` and `bifrost vpn connect studio` respectively. After directory refresh, check `full_access` in `bifrost vpn status` or the panel. Adding a service needs no client restart or gateway edit. The host firewall, application authentication and bind address still apply. Advertise services separately to list them in `services`.
- **Selected ports**. Unapproved traffic is denied by default. Directional grants still require local receiving ports. For example run `bifrost device allow laptop studio --tcp 7455,8080` on the gateway and `bifrost vpn connect studio --listen-tcp 7455,8080` on the receiver. Use `--udp` and `--listen-udp` for UDP. Explicit port lists also restrict full-access peers and disable incoming ping. `--outbound-only` rejects all new inbound requests.
- Older gateways cannot supply full grants. Legacy clients and sing-box keep their own receiver settings. Only IPv4 Echo requests and matched replies are supported for ping. No broadcast or multicast forwarding. Loopback-only services are not directly reachable.
- For automatic startup, supervise the tested foreground command using launchd, Windows Task Scheduler or systemd. Protect the executable and use the same service account and data directory. Avoid duplicate instances. No startup entries are installed automatically.

### Refresh rules and switch outbounds

Choose **Refresh rules** on the active session in Toolbox → VPN client, or use another terminal. Read the current indices with `status` first. These numbers are examples.

```bash
bifrost vpn rules status
bifrost vpn rules refresh
bifrost vpn rules rule 0 false
bifrost vpn rules rule 0 true
bifrost vpn rules node 1 false
bifrost vpn rules node 1 true
bifrost vpn rules select 2 1
bifrost vpn rules test
```

`refresh` queues a request. Check `pending`, `loading`, `failed` and `applied` with `status`. Initial connection loads once. Automatic reloads wait 900 seconds. Reconnecting, changing a rule or outbound, and switching a selector also request a reload. Disabling a required feed path can prevent refresh. The previous complete snapshot stays active. Import and page views do not download subscriptions.

Changes apply to this session only. Disabling a rule can change subsequent routing. Disabling a node interrupts its connections. Reject rules and private inbound grants cannot be disabled here. Private-only sessions have no Internet rules panel. `select` takes the selector and member outbound indices. `test` probes URL test groups immediately. For a client chain through A to B, set `"detour": "A"` on B and route to B.

## Global Options and Environment Variables

```txt
bifrost [OPTIONS] [COMMAND]
```

| Option | Description | Default |
| --- | --- | --- |
| `-p, --port <PORT>` | HTTP proxy listener port | `9900` |
| `-H, --host <HOST>` | Bind address | `0.0.0.0` |
| `--socks5-port <PORT>` | Separate SOCKS5 listener port (omit to share main port) | None |
| `-l, --log-level <LEVEL>` | Log level (`trace`/`debug`/`info`/`warn`/`error`) | `info` |
| `--log-output <TARGETS>` | `file`, `console`, or `console,file` | `file` |
| `--log-dir <DIR>` | Log directory (`<data_dir>/logs` by default) | None |
| `--log-retention-days <DAYS>` | Days to retain rotated logs | `7` |
| `-h, --help` / `-V, --version` | Show help or version | — |

| Environment Variable | Scope | Description |
| --- | --- | --- |
| `BIFROST_DATA_DIR` | CLI & daemon | Overrides data directory (default `~/.bifrost`). Prefer temporary ports over extra data directories for everyday debugging. |
| `RUST_LOG` | Logging | Overrides `-l/--log-level` with module-level filters (e.g. `RUST_LOG=bifrost_proxy=debug,info`). |
| `NO_COLOR` / `FORCE_COLOR` | CLI output | Disable or force ANSI colors. |
| `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` / `NO_PROXY` | Outbound CLI HTTP calls | Used by upgrade checks, sync, and relay HTTP requests. |

## Service Lifecycle & Core Subcommands

### Service Management (`start` / `stop` / `restart` / `status`)

```bash
bifrost start -d                                     # background daemon (enables system proxy by default)
bifrost start --no-system-proxy --no-intercept       # isolated / CI startup
bifrost start --vpn --vpn-bind 127.0.0.1             # enable all encrypted VPN/proxy listeners
bifrost status                                       # service health, ports, and active rules summary
bifrost status --tui                                 # interactive status view
bifrost restart
bifrost stop
```

### Temporary Port Rule Binding (`port`)

```bash
bifrost port bind --port 18888 --rule local-dev
bifrost port bind --port 18889 --rule-text "debug.test statusCode://218 resBody://(debug)"
bifrost port bind --port 18890 --rule-file ./rules.txt
bifrost port list
bifrost port show 18888
bifrost port active 18888
bifrost port update 18888 --rule other-rule
bifrost port destroy 18888
```

### Rules & Groups (`rule` / `group`)

```bash
bifrost rule list
bifrost rule active
bifrost rule show <name>
bifrost rule add <name> -c "example.com host://127.0.0.1:3000"
bifrost rule update <name> --file ./rules.txt
bifrost rule enable <name>
bifrost rule disable <name>
bifrost rule rename <old> <new>
bifrost rule delete <name>
bifrost rule share <name> https://example.com/app
bifrost rule verify '<share-url>' --json

bifrost group list
bifrost group show <group-id>
bifrost group rule list <group-id>
bifrost group rule add <group-id> <name> --content "..."
```

### CA, Whitelist, Values, Scripts, System Proxy & Config

```bash
bifrost ca info && bifrost ca generate && bifrost ca install && bifrost ca export -o ./bifrost-ca.crt
bifrost whitelist status && bifrost whitelist add 192.168.1.10 && bifrost whitelist pending && bifrost whitelist approve <ip>
bifrost value list && bifrost value add API_TOKEN "<value>" && bifrost value show API_TOKEN
bifrost script list && bifrost script show request my-script && bifrost script run request my-script
bifrost system-proxy status && bifrost system-proxy enable && bifrost system-proxy disable
bifrost config show --json && bifrost config show --section vpn && bifrost config set vpn.tunnel.udp-relay-socket-buffer-bytes 4MB && bifrost config set vpn.quic.hysteria2.max-idle-timeout-secs 120
bifrost config performance && bifrost config connections && bifrost config clear-cache
```

### Admin, Sync, Setting, Remote Invoke, Import/Export & Utilities

```bash
bifrost admin passwd && bifrost admin remote enable [--https-only] && bifrost admin remote status && bifrost admin audit
bifrost login --token "$BIFROST_SYNC_TOKEN" && bifrost sync status && bifrost sync run
bifrost setting ssh-key create --label dev-mac --output ./device.key
bifrost setting shell list
bifrost remote conn up <pair-code>
bifrost remote --client-id devbox file read README.md --cwd /path/to/repo
bifrost remote run --script-file ./check.py --interpreter python3 --cwd /path/to/repo
bifrost remote exec -- bifrost status

# Unified MCP server (defaults to lean 8-tool 'repl' mode: list_devices, automation_repl, automation_docs, computer_status, browser_status, remote_file, remote_exec, remote_job)
bifrost mcp
bifrost mcp --device devbox
bifrost install-mcp

# Local-first or remote (--device) CUA/BUA with interactive_only, snapshot_id stale guards, and image-space browser clicks
bifrost computer --device devbox state --interactive-only
bifrost browser --device devbox state --interactive-only
bifrost browser click --x 320 --y 240 --coordinate-space image --screenshot-id bs_1
bifrost keep-awake status
bifrost export rules local-dev -o ./rules.bifrost && bifrost import ./rules.bifrost
bifrost metrics summary && bifrost completions zsh && bifrost install-skill -y
```
## Client process identification

The default `full` mode tries to record the process behind each connection. To reduce connection overhead, run `bifrost start --process-attribution policy-only`. The flag also accepts `full` and applies for this run only. The existing `BIFROST_PROCESS_ATTRIBUTION` environment variable accepts `policy-only` or `full`. Restart after changing the flag or variable.

Use the running instance to change the saved default. For a custom listener, insert `--port <port>` before `config`.

```bash
bifrost config get traffic.process-attribution
bifrost config set traffic.process-attribution policy-only
bifrost config show --section traffic --json
bifrost config set traffic.process-attribution full
bifrost config reset traffic.process-attribution --yes
```

`get` reads the saved default. Both `set` and `reset` persist across restarts. Reset restores `full`. In the WebUI, **Settings → Performance → Record client process by default** edits the same value. **Effective mode** below it shows what applies now and why. In the CLI, check these fields under `traffic` in the `show` output.

| Field | Meaning |
| --- | --- |
| `process_attribution` | Default saved by either the CLI or WebUI |
| `process_attribution_effective` | Mode for new requests, either `full` or `policy-only` |
| `process_attribution_source` | In descending priority, `rule`, `startup` flag, `environment`, then `settings` |

In **Rules**, save `enable://processInfo` or `disable://processInfo` on its own line in an enabled file to [override the mode globally](./rules/routing.md). Rules and saved settings reload live. Editing a default under an override saves it for later. Removing the override restores the latest value at the next applicable level. Unsupported platforms report `unsupported` and use `policy-only`.

`policy-only` skips optional queries and background retries. App names, PIDs, paths and the script variable `clientApp` may be empty. Use `full` if scripts need this information. CONNECT and SOCKS5 still perform lookups required by TLS application policies, including the default browser list. macOS verifies recent owners against live connections. Traffic capture through `--super-performance-mode` remains independent.

## Super Performance Mode and live traffic

Run `bifrost start --super-performance-mode` or enable **Settings → Performance → Super Performance Mode**. The setting persists. Turn it off in the same panel to restore full capture for new requests.

**Network** keeps recent requests, headers, timing, byte counts, rule matches and errors in memory. It skips capture-only decoding, body and frame caching, and traffic database writes for those records. Forwarding and rewrite rules still run. Existing disk history remains. Clearing traffic, expiry, the record limit, an estimated 32 MiB metadata budget or restart can remove these rows. Headers may contain sensitive values.

New opaque VPN relays appear in **Network** while the mode is enabled. Each TCP stream has a row. UDP packets accumulate per forwarding destination within an association. Select **TCP** or **UDP**, then add filters for client IP, account, device, host, uploaded bytes and downloaded bytes. Byte filters compare exact byte counts using ≥, = or ≤. For example, select **UDP**, filter devices containing phone and set downloaded bytes ≥ 1024. All conditions must match.

Rows show the ingress IP at this hop, account and device at creation, available domain or destination IP, connection state and cumulative bytes in each direction. For WireGuard, hover over the peer IP to see the inner source. Devices without a binding appear as unbound. Reused UDP endpoints retain the first observed destination name. Opaque flows have no visible page path or HTTP status. Mode changes apply to new flows. Clearing the list does not recreate rows for older flows.

Open **Settings → Observability → Traffic analysis** in either mode. Choose Account, Device, Destination or Client IP to see request and relay flow counts, uploaded and downloaded bytes, and three-second average speeds. Totals survive a restart in the same data directory. Rates start fresh. Clearing all traffic resets totals. Individual deletions leave totals unchanged. For automation, read `GET /_bifrost/api/metrics/usage`. Rate fields use bytes per second.

Traffic analysis starts with devices. Sort by usage or speed. The chart shows samples collected here over the last 60 seconds. A failed refresh marks the previous snapshot as stale. Access denial hides the data. Select a name or **View connections** to add a temporary focus to existing Network filters. **Back to traffic analysis** restores the group, search and sort order. The focus expires on reload and does not transfer with a shared URL. Expired records and aggregate-only activity have no corresponding rows.

**Protocols & apps** compares proxy requests, active connections and bytes by protocol, application or proxy host. **Runtime health** shows proxy counters and peaks, retained records, rule counts, CPU and memory trends. Runtime health and Traffic analysis share cumulative totals and rates. In `GET /_bifrost/api/metrics`, `total_requests` counts requests and `total_flows` counts relay flows separately. `bytes_sent` and `bytes_received` measure client uploads and downloads. Machine-wide network traffic is outside this scope. Protocol diagnostics, QPS and peaks cover the current run.

Both modes save aggregate counts and group names in `usage-v1.json` in the data directory. Protect this file because it includes accounts, device names, destination hosts and source IPs. In Super Performance Mode traffic capture saves only these statistics. Individual connection records, headers, bodies and frames stay out of the file. The writer checks for changes every five seconds and flushes on normal shutdown. A forced stop can lose increments since the last successful write. The first upgrade starts at zero without importing historical traffic. Use separate directories for each instance. If the file is corrupt or locked, the service logs an error, preserves the file and counts in memory only.

The device name comes from the account issued by Policy Center, falling back to the published account binding. A shared IP alone cannot distinguish devices. Relay flows include SOCKS5 tunnels, opaque CONNECT tunnels and VPN forwarding. Each TCP stream or UDP destination counts once. When only an IP is known, it appears as the destination. The counters describe payload at this proxy, so avoid adding them across hops. Each dimension groups excess labels under Other after 4,096 entries.

## Important Conventions

Before running `bifrost start`, set `BIFROST_HTTPS_LISTEN`, `BIFROST_SS_LISTEN` or `BIFROST_TROJAN_LISTEN` to enable a dedicated HTTPS proxy, Shadowsocks or Trojan listener. Configure the corresponding credentials as described in [Routing rules](./rules/routing.md).

- Top-level `--port` and `start --port` mean the proxy listener port. In `traffic list`, `--port` means the Admin API port; use `--listener-port` or `--proxy-port` for traffic entry port filtering.
- `setting` is local-only. Use `remote exec` to change remote settings.
- Prefer temporary ports for isolated debugging instead of creating many temporary data directories.
- Prefer inline rule values or embedded rule-file blocks for small content; use global Values only for large or broadly shared content.

## Common Workflows

```bash
bifrost start -d
bifrost status
bifrost rule add local-dev -c "example.com host://127.0.0.1:3000"
bifrost traffic list --limit 20
bifrost capture wait --host api.example.com --method POST --path /v1/login --timeout 30s
bifrost traffic get <id> --request-body --response-body
bifrost traffic get --ids 1,2,3 --request-body --response-body --format ndjson
bifrost traffic auth-status <id>
bifrost traffic export <id> --as curl
bifrost traffic replay <id> --patch '/json/debug=true'
bifrost search "keyword" --req-header
bifrost search --host api.example.com --res-json '$.error.code=invalid_request' --latest 15m --include response-body --format json
bifrost port bind --port 18888 --rule-text "debug.test statusCode://218 resBody://debug"
bifrost port destroy 18888
bifrost im provider add feishu-main --type feishu --runner traex
bifrost im provider add weixin-main --type weixin --runner codex
```

Use the command-specific `--help` output as the source of truth for every flag. This release does not redact Authorization, Cookie, JWT token, or other sensitive values from traffic detail, export, or `search --include` output; a complete redaction design will be handled separately. Treat those outputs as sensitive and manually remove secrets before publishing reusable skills or sharing evidence with lower-trust channels.

## Traffic List, Search, and Get

`bifrost search` and `bifrost traffic search` are equivalent. Both list and search return requests by `timestamp DESC, sequence DESC`: newest request time first, with sequence breaking ties, not insertion order. Explicit `traffic list --direction forward` uses ascending time and sequence.

### Limits, Pagination, and Output

- `--limit` defaults to `50`. For search, an explicit `--max-results` overrides `--limit`; the smaller value does not win. `--max-scan` independently limits candidate scans and defaults to `10000`.
- List pagination uses `next_cursor` / `prev_cursor` from JSON output with `--cursor <SEQ>` and `--direction backward|forward`. Keep the same filters. The cursor is a record sequence resolved to its timestamp boundary; restart at the first page if the cursor record has been deleted.
- Search `has_more` means unscanned candidates remain, not that more matches are guaranteed. `searched_range` describes only the scanned range. Search has no CLI `--cursor`; use interactive pagination, increase the budget, or narrow the time window.
- Without a keyword, only terminal table output enters the TUI automatically. Use `--format json` for filter-only automation, or `--interactive` for the TUI.
- Search supports `table|compact|json|json-pretty|ndjson`; list supports all of these except ndjson. `--no-color` disables colored output, including empty results.
- `traffic get <id>` defaults to json-pretty. `traffic get --ids id1,id2,...` accepts up to 200 IDs and defaults to ndjson; explicit json/json-pretty produces a JSON array. The single ID and `--ids` are mutually exclusive. Request bodies with `--request-body` / `--response-body`; batch `--max-body` defaults to 65536 bytes per side.

```bash
bifrost traffic list --path '/v1/user_name' --limit 10 --format json
bifrost traffic list --cursor <next_cursor> --direction backward --path '/v1/user_name' --limit 10 --format json
bifrost search --path '/v1/user_name' --latest 30m --limit 5 --format json
bifrost search error --limit 20 --max-results 3 --max-scan 500 --format json
bifrost traffic get --ids 12,13 --request-body --response-body --format json-pretty
```

### Filters and JSONPath

| Option | Semantics |
| --- | --- |
| `--host TEXT`, `--path TEXT` | Literal substring filters; `_`, `%`, and backslash are not wildcards. List also has `--url TEXT`; search `--url` instead selects the keyword search scope and takes no value. |
| `--method METHOD`, `--status FILTER` | HTTP method and status. List uses exact status codes and supports `--status-min` / `--status-max`; search accepts `2xx`, `3xx`, `4xx`, `5xx`, or `error`. |
| `--protocol PROTO` | List: `http`, `https`, `ws`, `wss`, `h3`; search: `HTTP`, `HTTPS`, `WS`, `WSS`. |
| `--domain TEXT`, `--content-type TYPE` | Search domain substring and content type filters; list also supports content type. |
| `--client-ip`, `--client-app` | List-only client IP/application filters. Application data must have been captured. |
| `--listener-port PORT`, `--proxy-port PORT` | Filter the proxy entry port, not the Admin API connection port. |
| `--has-rule-hit`, `--is-websocket`, `--is-sse`, `--is-tunnel` | List-only `true|false` filters. `false` excludes the corresponding traffic. |
| `--req-json PATH=VALUE`, `--res-json PATH=VALUE` | Repeatable JSON body equality filters; conditions are ANDed. |
| `--req-header-eq NAME=VALUE`, `--res-header-eq NAME=VALUE` | Repeatable case-insensitive name/value equality filters; `*` is literal, not an existence test. |
| `--since TIME`, `--until TIME`, `--latest DURATION` | Search time window, applied before consuming the scan budget. |

JSONPath supports root `$`, `.member`, `[N]`, and `[*]`; the `$.` prefix is optional for object paths. A wildcard matches when any selected node matches. Recursive descent, slices, and filter expressions are unsupported. Values use case-insensitive textual equality, not strict JSON type equality; `null` differs from an empty string and values may contain `=`. Quote the entire expression in the shell.

Time bounds accept RFC3339, integer epoch milliseconds, or relative durations with `ms/s/m/h/d/w` and optional fractions. Use `0s` for now; `now` is invalid and integer `0` means the epoch. `--latest` accepts a duration (unitless values mean seconds), not a result count. Malformed JSONPath, missing `=`, empty header names, invalid times, and unknown include tokens fail before a request is sent.

```bash
bifrost search --req-json '$.user.id=42' --res-json '$.error=null' --format json
bifrost search --res-json '$[0].id=42' --format json
bifrost search --res-json '$=null' --format json
bifrost search --req-json '$.items[*].name=alice' --format json
bifrost search --res-header-eq 'x-cache=HIT' --since 30m --until 5m --format json
```

### Keyword Scope and Attached Content

`--url`, `--headers`, `--body`, `--req-header`, `--res-header`, `--req-body`, and `--res-body` select keyword scopes and take no values. They are distinct from equality filters.

Use `--include request-body,response-body,request-headers,response-headers` to attach captured content. Aliases are `req-body|res-body|req-headers|res-headers`, with `bodies` and `headers` as shortcuts. `--max-body` defaults to 65536 bytes per body. These outputs are not redacted.

```bash
bifrost search --host api.example.com --res-json '$.error.code=invalid_request' --latest 15m --include response-body --format json
```

### Remote Query Boundary

`remote traffic list/search` shares newest-first ordering and core filter semantics. Remote search shares `--limit`, explicit `--max-results`, and `--max-scan`, and supports filter-only queries. Relay wrappers do not expose search `--include` / `--max-body`, batch `traffic get --ids`, export, replay, or capture. Use the corresponding local command through an already authorized Admin Client connection, or execute it on the target through separately authorized `remote exec`. Do not silently switch connection modes, read local data, or broaden permissions when a wrapper is unsupported; replay sends a real request.

```bash
bifrost remote traffic search --path '/v1/user_name' --latest 30m --limit 5 --format json
bifrost remote traffic search error --limit 20 --max-results 3 --max-scan 500 --format json
```

## Linux certificate trust

- `bifrost ca info` compares the current interception CA's DER with the system TLS bundle. An anchor file, a symlink or the same display name is not proof of trust. This status ignores process overrides and does not cover independent browser, Java or container stores.
- Strict Linux HTTPS/HTTP3 forwarding adds native roots to the existing WebPKI public roots, excluding the interception CA from the current data directory. It is **not** an OS-only policy: removing an OS public root does not remove its WebPKI counterpart. `SSL_CERT_FILE` or `SSL_CERT_DIR` replaces default native discovery. Restart after changes because pooled connections and clients can retain old TLS configurations.
- `bifrost ca install` modifies system trust. Debian, Ubuntu, Alpine and SUSE use `update-ca-certificates` with their own anchor directories. RHEL/Fedora and Arch use `update-ca-trust extract`. Install the system CA tools first; use system configuration for NixOS, OSTree and unknown layouts. A failed refresh may leave the copied anchor in place; review it before refreshing again.

## CLI Proxy and CA Environment

Use `cli-proxy` when terminal programs should use Bifrost without changing the OS proxy. It installs proxy variables plus CA variables for Node.js, Python, Go/cURL, Git, Cargo, Deno, AWS SDKs, gRPC, Composer, and related tools:

```bash
bifrost cli-proxy enable
bifrost cli-proxy enable --shell zsh --host 127.0.0.1 --port 9900
bifrost cli-proxy enable --no-proxy "localhost,127.0.0.1,::1,*.local"
bifrost cli-proxy enable --ca-file /path/to/custom.pem --ca-dir /path/to/certs
bifrost cli-proxy disable
```

Without `--shell`, Bifrost detects Bash, Zsh, Fish, or PowerShell. Bash updates `~/.bashrc` and the first existing login profile in Bash precedence order (`.bash_profile`, `.bash_login`, `.profile`), creating `.bash_profile` only when none exists. Zsh updates `.zshrc` and `.zprofile`; Fish updates `~/.config/fish/config.fish`; PowerShell updates its platform profile paths.

Managed values include upper- and lower-case proxy variables and CA variables such as `NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE`, `SSL_CERT_DIR`, `REQUESTS_CA_BUNDLE`, `CURL_CA_BUNDLE`, `PIP_CERT`, `NPM_CONFIG_CAFILE`, `GIT_SSL_CAINFO`, `AWS_CA_BUNDLE`, `GRPC_DEFAULT_SSL_ROOTS_FILE_PATH`, `CARGO_HTTP_CAINFO`, `COMPOSER_CAFILE`, and `DENO_CERT`. Override-style variables point to a combined system-roots-plus-Bifrost bundle; the command does not disable TLS verification.

Open a new shell or reload the profiles printed by the command. `disable` removes only complete Bifrost marker blocks and cannot mutate the environment of an already-running parent shell. If automatic editing fails, the CLI prints the target profiles, a complete copyable block, or exact marker removal instructions. Normal stop, foreground exit, and crash cleanup remove all managed shell blocks; restart handoff preserves them for the replacement process.

## IM Gateway

`bifrost im` manages chat providers and agent-facing IM channels.

```bash
bifrost im provider list
bifrost im provider add feishu-main --type feishu --runner traex
bifrost im provider add weixin-main --type weixin --runner codex
bifrost im provider update feishu-main --mode manager --manager-max-concurrency 8 --show-worker-progress-card true
bifrost im provider add feishu-main --type feishu --app-id cli_xxx --secret env:FEISHU_APP_SECRET --owner-open-id ou_xxx --runner "Claude Code"
bifrost im target add oncall --receive-id-type chat_id --receive-id oc_xxx
bifrost im send --provider feishu-main --text "hello owner"
bifrost im send --provider feishu-main --chat-id oc_xxx --post "**Update**: `cargo test` passed" --file ./report.pdf
bifrost im route add deploy --provider feishu-main --event message.receive --regex '^/deploy' --script-file ./deploy.sh
bifrost im schedule add agent-daily --target oncall --cron '0 9 * * *' --agent-prompt 'Summarize traffic' --agent-runner-id codex --agent-model gpt-5 --agent-reasoning-effort high
bifrost im messages list --provider feishu-main --direction inbound
```

`bifrost im send` supports repeatable `--text`, `--post` / `--post-file` (native Feishu rich-text Markdown bubble), `--markdown` / `--markdown-file`, `--image` / `--image-file`, `--file` (including automatic `video/*` MIME classification for `.mp4`/`.mov`/`.webm`), and `--card-file` / `--card-json`. Bifrost does not auto-extract or auto-send files from paths mentioned in reply text; agents explicitly invoke `bifrost im send` whenever delivering files or images.

## Agent Manager (`bifrost agent`)

IM providers default to **Agent Manager mode** (`--mode manager|direct` or in-chat `/mode`), giving each provider an isolated workspace, asynchronous background workers with adaptive Feishu Card 2.0 progress cards, card-thread Priority Worker Context, Git worktree isolation, local CLI session adoption, cross-device dispatch, and isolated Manager/Worker CLI concurrency pools. See the [IM Agent Manager guide](./agent-manager.md) for the full workflow and configuration reference.

```bash
bifrost agent spawn "Fix flaky concurrency test" --name "fix-flaky-test" --provider feishu-main --cwd /path/to/repo --worktree --json
bifrost agent list --provider feishu-main --json                           # Compact view by default (omits prompt/summary)
bifrost agent list --provider feishu-main --status active --status-only --json
bifrost agent list --provider feishu-main --runner codex --search feat --limit 10 --offset 0 --json
bifrost agent list --provider feishu-main --full --json                    # Include full prompt/summary on demand
bifrost agent status <task_id> --json
bifrost agent logs <task_id> --json
# Read one turn using worker and resultId from a Codex Manager callback
bifrost agent result <worker> --run <resultId>
bifrost agent guide "Add a repro unit test first" --task <task_id> --json
bifrost agent send <task_id> "Check Windows path portability too" --json
bifrost agent stop <task_id>
bifrost agent archive <task_id> --cleanup-worktree
bifrost agent sessions --json
bifrost agent adopt <session_id> --adapter codex --provider feishu-main --json
bifrost agent devices --json
```

Feishu providers support a configurable non-owner P2P DM policy (`non_owner_dm_policy`), managed through either the CLI (`bifrost im provider add/update ... --non-owner-dm-policy <deny|allow|create_group>` and `bifrost im provider get <id>`) or the Web UI Settings tab. The default is `deny` (reject non-owner DMs with a polite reply without running any task). Setting `allow` permits non-owner DMs inside an isolated per-sender session while keeping Owner approval gating active. Setting `create_group` automatically creates an isolated private group containing the Owner, bot, and requester and starts the task directly in that group (requiring Feishu app scope `im:chat:create` or `im:chat`), failing closed if `owner_open_id` is unset or group creation fails. Owner DMs and existing group chats are unaffected.

For Feishu and Weixin, the shortest interactive setup only needs a provider ID, `--type`, and a Runner. Feishu prints an authorization URL plus a terminal QR code, then keeps the CLI running until the authorization completes and the provider is created and connected. Weixin prints a terminal QR code and waits for scan confirmation before finishing the same provider creation and connection flow.

Runner selection is explicit. In an interactive terminal, omitting `--runner` opens a keyboard-selectable list of enabled runners. In non-interactive stdin, `--runner` is required and the error lists available runners. Invalid or disabled runners are rejected with the same available-runner list. Common aliases such as `codex`, `traex` / `trae`, and `Claude Code` are accepted when the corresponding runner exists. Provider base URLs are fixed by provider type; the CLI rejects `--base-url` for provider creation and updates.

When an IM channel comes online, Bifrost sends the online notification followed by help for the bound external Runner. All runners receive channel commands such as `/help`, `/status`, `/pwd`, `/cwd`, `/runner`, `/q`, `/rq`, and `/stop`. Bare `/q` lists the current thread queue, `/pwd` prints the current thread working directory, and bare `/runner` prints the effective Runner. Feishu also advertises `/new <group-name>`, restricted to the current Provider's `owner_open_id`. For example, `/new Release Project` creates a same-name private chat, makes the sender its owner, and automatically adds the current app bot as a chat manager; replaying the same Feishu message does not create another chat. The Feishu app needs the chat-creation capability (`im:chat:create`), while its existing message-send permission is used for the welcome message. Codex, Traex, and Claude Code advertise `/models`, `/model`, `/efforts`, and `/effort` only when the adapter supports them. Codex runners additionally support `/fast`, `/fast on`, `/fast off`, and `/fast status` to switch or inspect fast mode for the current IM session; other runners return an explicit unsupported-command reply.

When a Feishu bot joins a group, each group gets an independent session key, context cursor, runner binding, and working directory. Slash commands without mentions are broadcast to every bot; once a bot is explicitly mentioned, only that bot consumes the command and other bots neither fetch its reference nor mutate state. Ordinary group messages are recorded without invoking the model. An explicit bot mention, `/g`, `/q`, or an existing slash command triggers processing. A model turn receives only the effective multi-party conversation accumulated after the previous execution and before the current trigger; the final trigger appears exactly once. Each line uses `<at id=sender-open-id>display-name</at>: message`, allowing the Agent to mention the original sender accurately. When an event has no display name, Bifrost uses `<at id=sender-open-id></at>` instead of duplicating the long open ID as visible text. The first prompt that starts a model session for the group adds only the resolved chat name and chat ID. Later prompts do not repeat group information and never expose provider IDs, session keys, message IDs, sequence numbers, timestamps, or mention arrays. When no background messages were delivered, the background section is omitted entirely and the prompt contains only the final attributed trigger. Available tools are injected by installed runtime skills rather than prescribed by Bifrost's business prompt. Group chats and direct messages share the same slash command set; `/cwd` and `/runner` only change the current group binding. To receive non-mention group messages, subscribe to `im.message.receive_v1`, grant the sensitive `im:message.group_msg` scope, and republish the Feishu app. With only `im:message.group_at_msg:readonly`, Feishu does not deliver ordinary group messages to Bifrost, so they cannot appear in the accumulated context. When `im.chat.member.bot.added_v1` is also subscribed and `im:chat.members:bot_access` is granted, Bifrost automatically checks `im:message.group_msg` after joining a group. If missing, it posts one warning with a direct `https://open.larkoffice.com/app/<app_id>/auth` application link; if granted, it stays silent. API failures never become false missing-permission warnings, and groups that predate the feature are checked lazily on their first visible message. The local `event_types` field does not replace the Feishu Open Platform subscription. Chat-name resolution also needs the “read chat information” capability (for example, `im:chat:readonly`).

For a quoted message, Bifrost reads the authoritative text or visible interactive-card content from Feishu and verifies that it belongs to the current group, so bots on different machines do not need shared memory, JSON, or SQLite. The app needs `im:message:readonly` and `im:message.group_msg`, followed by creating and publishing a new app version; missing scopes produce those actionable instructions. Bifrost-generated Feishu cards omit the large root title bar. Replies triggered by a group or direct message use Feishu's native message-reply relationship, so the client renders a compact quote above the card. Titles inside collapsible plan and tool panels remain. Proactive online notifications, schedules, and management API sends have no source message to quote and are sent directly to their target, while still using the headerless card style.

## Verify rule share links

After `bifrost rule share <name> <target-url> --file rules.txt`, always run `bifrost rule verify '<final-share-url>' --json` before handing the URL to a recipient. Generation validates rule syntax. Verification is offline and read-only; it validates the payload, version, hash, syntax and query uniqueness. Success returns `valid=true`; failure returns `valid=false`, `error`, `next_action` and a nonzero exit code. Fix the reported problem, regenerate, and verify again.

Invalid HTTP or intercepted HTTPS share requests return a visible HTTP 400 error page with repair instructions instead of silently opening the website. Apply revalidates the payload. Verification does not establish target reachability, intended domain spelling, rule matching, or receiver-local references. HTTPS query inspection requires TLS interception.
