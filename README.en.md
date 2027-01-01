# Bifrost

<p align="center">
  <strong>High-performance HTTP/HTTPS/SOCKS5 proxy server</strong>
</p>

<p align="center">
  <a href="https://github.com/bifrost-proxy/bifrost/actions"><img src="https://github.com/bifrost-proxy/bifrost/workflows/CI/badge.svg" alt="CI Status"></a>
  <a href="https://github.com/bifrost-proxy/bifrost/releases"><img src="https://img.shields.io/github/v/release/bifrost-proxy/bifrost" alt="Release"></a>
  <a href="https://github.com/bifrost-proxy/bifrost/releases"><img src="https://img.shields.io/github/downloads/bifrost-proxy/bifrost/total" alt="Downloads"></a>
  <a href="https://github.com/bifrost-proxy/bifrost/blob/main/LICENSE"><img src="https://img.shields.io/badge/license-MITNC--1.1-blue.svg" alt="License"></a>
</p>

> Language: **English** | [中文](README.md)
>
> · [Documentation site](https://bifrost-proxy.github.io/)

Bifrost is a high-performance, AI-friendly proxy server written in Rust and inspired by [Whistle](https://github.com/avwo/whistle). It provides request interception, rule-based modification, TLS MITM, script extensions, traffic inspection, request replay, and Web UI management.


## Quick Start

Install the CLI and, on macOS and Windows, the desktop app with the same script:

macOS / Linux / Git Bash:

```bash
curl -fsSL https://raw.githubusercontent.com/bifrost-proxy/bifrost/main/install-binary.sh | bash
```

Windows PowerShell:

```powershell
irm https://raw.githubusercontent.com/bifrost-proxy/bifrost/main/install-binary.ps1 | iex
```

The installer always installs the CLI and automatically installs the matching desktop app on macOS and Windows; platforms without a desktop release, such as Linux, remain CLI-only. Use `--no-desktop` in Bash/Git Bash or set `BIFROST_INSTALL_AUTO_DESKTOP=0` in Bash/PowerShell for a CLI-only install. The installer can also install and trust the CA certificate, install Bifrost AI skills, and start Bifrost as a background service. Bash and PowerShell installers probe GitHub and built-in mirrors, then use the fastest available release source. Use `BIFROST_GITHUB_MIRROR` when your network needs a preferred mirror. On Windows, the PowerShell installer adds the install directory to both the current session and the Windows User `Path`; the Git Bash installer also updates the Windows User `Path`, so newly opened PowerShell/CMD windows can run `bifrost` directly.

Install a specific version:

macOS / Linux / Git Bash:

```bash
curl -fsSL https://raw.githubusercontent.com/bifrost-proxy/bifrost/main/install-binary.sh | bash -s -- --version v0.0.96
```

Windows PowerShell:

```powershell
$installer = irm https://raw.githubusercontent.com/bifrost-proxy/bifrost/main/install-binary.ps1
& ([scriptblock]::Create($installer)) -Version v0.0.96
```

Install with npm:

```bash
npm i -g @bifrost-proxy/bifrost
```

More installation options: [`docs-en/getting-started.md`](docs-en/getting-started.md)

Check the proxy:

```bash
bifrost status
```

Open the Admin UI after startup:

```text
http://127.0.0.1:9900/_bifrost/
```

For direct browser access, configure the [dedicated HTTPS admin port](docs-en/client-admin.md), for example `https://admin.example.net:9443/_bifrost/`. It is off by default. Configure a dedicated server identity and an admin password, then use `bifrost admin remote enable --https-only` to restrict remote administration to HTTPS.

## Local Plugin Center

Open Plugin Center from Toolbox or AI. Run `bifrost plugin init` once and protect the returned credential. Install a local package with `bifrost plugin install <directory>`. See the [studio template and development guide](examples/plugins/README.md) for QuickJS actions, declarative cards, sandboxed React and scoped Agent access.

The [synthetic family ledger](examples/plugins/family/README.md) combines row and field policies, revocable background jobs, independent review and compensation.

See [collections](examples/plugins/records.md), [Space and Skills](examples/plugins/identity.md), [events and tasks](examples/plugins/async.md) and [offline releases and recovery](examples/plugins/lifecycle/README.md).

## AI Integration

```bash
bifrost install-skill -y
```

## Features

![network.png](assets/network.png)
![scripts.png](assets/scripts.png)
![rules.png](assets/rules.png)
![replay.png](assets/replay.png)
![metrics.png](assets/metrics.png)

- High-performance proxy core based on Tokio and Hyper.
- Multi-protocol support: HTTP/1.1, HTTP/2, HTTP/3, HTTPS, SOCKS5, Shadowsocks (TCP/UDP), Trojan (TCP/UDP), [Hysteria 2, TUIC v5 and WireGuard listeners](docs-en/rules/proxy-setup.md) (TCP/UDP), WebSocket, SSE, and gRPC.
- Hysteria 2 can serve an optional [static HTTP/3 page](docs-en/rules/proxy-setup.md#hy2-http3) on its UDP port. [Protocol listeners](docs-en/rules/policy-center.md) can check the local handshake, authentication and TCP/UDP replies for Hysteria 2 and TUIC on demand.
- Device and private-network management: manage paired proxy and WireGuard devices, export one-step native sing-box `.bpf` profiles, and update directional private port ACLs live via [`bifrost device`](docs-en/cli.md#device-management) or [Policy Center Devices & Accounts](docs-en/rules/policy-center.md).
- [Routing and recovery](docs-en/rules/routing.md) supports offline restarts with cached sets, exit continuity on reload and WebSocket routing.
- TLS interception with CA generation, dynamic certificates, rule-level intercept or passthrough, and explicit unsafe upstream certificate allowance per rule.
- Rules engine for routing, request/response rewriting, injection, delay, throttling, mock responses, and scripts.
- Built-in Web UI for rule editing, traffic inspection, script management, and request replay.
- Customize the Network table from **Column settings** in the toolbar or by right-clicking the header. Toggle columns, drag headers or handles to reorder, and drag a header edge to resize. Double-click an edge to reset one width. Layouts are saved locally. **Restore defaults** resets the entire layout.
- Breakpoint support for pausing matched HTTP requests or responses, editing headers/body, then resuming.
- Resource risk warnings for body/ws file writers and file-handle pressure in the Performance page and `/_bifrost/api/system/memory`.
- QuickJS-based script sandbox with `reqScript`, `resScript`, and `decode` support.

## Development Setup

Initialize repository hooks after cloning:

```bash
bash scripts/setup-git-hooks.sh
# or
make setup
```

This sets `core.hooksPath=.githooks` for the repository. The default pre-commit hook checks workspace formatting, desktop Tauri formatting, and `cargo clippy --workspace --all-targets --all-features -- -D warnings`.

## Prefer the Desktop App?

Use the desktop app when you want traffic capture, rule editing, replay, and updates without memorizing CLI commands:

1. Open [GitHub Releases](https://github.com/bifrost-proxy/bifrost/releases).
2. Choose the latest release and expand `Assets`.
3. On macOS, download the `.dmg` that matches your chip: `aarch64-apple-darwin` for Apple Silicon or `x86_64-apple-darwin` for Intel.
4. On Windows, download the `.msi`: `x86_64-pc-windows-msvc` for most PCs or `aarch64-pc-windows-msvc` for ARM devices.
5. On macOS, open the `.dmg` and drag `Bifrost.app` to `Applications`. On Windows, double-click the `.msi` and follow the installer.
6. Launch Bifrost and wait for the bundled proxy backend to start. The first launch checks and installs the Bifrost CA asynchronously.

To make the CLI available from a desktop-first install, open Settings in the desktop app and click `Install CLI & Skills` in `Desktop Proxy Core`. See [`docs-en/desktop.md`](docs-en/desktop.md) for the full guide.

## Common Commands

```bash
# Status and lifecycle
bifrost status
bifrost stop
bifrost restart

# Admin remote access and authentication
bifrost admin remote status
bifrost admin remote enable
bifrost admin passwd
bifrost admin revoke-all

# Traffic inspection
bifrost traffic list
bifrost traffic search "keyword" --method POST --host api.openai.com --path /v1/responses
bifrost search "keyword" --req-header
bifrost search "keyword" --res-body

# Add a rule
bifrost rule add local-dev --content "example.com host://127.0.0.1:3000"
```

Traffic list/search defaults to newest request time first (`timestamp DESC, sequence DESC`); list `--direction forward` explicitly uses ascending order. `--path` is a literal substring filter, not a glob. Search `--limit` defaults to 50, explicit `--max-results` overrides it, and `--max-scan` independently limits scans. For filter-only automation, use `bifrost search --req-json '$.user.id=42' --format json` to avoid the terminal TUI. JSONPath roots/arrays, case-insensitive header equality, time windows, and output formats are detailed in the [CLI reference](docs-en/cli.md).

On macOS, Computer Use marks the target window with a thin glow and a virtual pointer. When the Helper locates all three window controls, a small teal indicator appears over them. It disappears as either pointer approaches. The indicator does not start a screen sharing session.

When the last host using a data directory exits, the Helper allows about 3 seconds for a restart. A standalone CLI launch with no host times out after 5 idle minutes. Pending operations get time to finish. Run `bifrost remote setup --launch-helper` to restart it. To update an older Helper, run `bifrost remote setup --install-helper --launch-helper`. macOS may ask for permission again.

Hovering over a hidden tab dispatches DOM events without bringing it forward. When the result contains `status: "partial"` and `hovered.css_hover: "unsupported"`, activate that tab explicitly and hover again to open menus driven by CSS `:hover`.

Dragging in a hidden tab also dispatches only DOM events. When you receive `status: "partial"` and `dragged.native_drag: "unsupported"`, check whether the page already handled the events. Activate the tab explicitly for native actions such as moving a slider or selecting text.

**Edit selected text in a browser tab**

For a field containing “甲 CUA 乙 CUA 丙”, set `TAB_ID` to the target ID from `bifrost browser tabs`. Use the surrounding text to select only the second occurrence, then type into the selection.

```bash
bifrost browser select-text --tab-id "$TAB_ID" --selector '#field' --text CUA --prefix '乙 ' --suffix ' 丙'
bifrost browser type-text --tab-id "$TAB_ID" 'Bifrost'
```

The match must be unique. To insert beside it, use `--selection-type cursor_before` or `cursor_after`. The REPL method `browser.selectText` and MCP tool `browser_select_text` require control access and write permission for the target origin. See the [automation design](design/remote-computer-browser-use.md) for background actions and tab cleanup.

**Unified Local & Remote Automation MCP (`bifrost mcp`)**

`bifrost mcp` defaults to the lean 8-tool `repl` mode (`list_devices`, `automation_repl`, `automation_docs`, `computer_status`, `browser_status`, `remote_file`, `remote_exec`, `remote_job`), exposing per-device permission `scopes`, session-level `device` binding in `automation_repl`, `interactive_only` AX filtering, `snapshot_id` stale-element guards, and automatic `coordinate_space: "image"` pixel-to-viewport mapping for browser pointer actions. Use `--device` (alias `--target` / `--client-id`) consistently across CLI commands, or run `bifrost install-mcp` to register with local coding agents.

### Reuse a remote pairing across cloud machines

Set `BIFROST_REMOTE_DIR` on each trusted caller to the same private NAS directory, for example `export BIFROST_REMOTE_DIR="$HOME/nas/bifrost-controller"` (missing directories are auto-initialized with `0700`; invalid, uncreatable, or unsafe paths log a warning and fall back to the default local data directory). Pair once with `bifrost remote conn up <pair-code>` and approve on the target. Other callers can then run `bifrost remote conn status` without a sync login. For a custom relay, pass the same `--relay-url` on both machines.

Use matching user mappings, private permissions (recommended `0700`), cross-host file locking and atomic renames. All callers share one identity and revocations apply to all of them. Account sessions, target identities and job history stay local. Unset the variable to use the original location. Existing pairings are never migrated automatically.

## Documentation Index

- Documentation overview: [`docs-en/README.md`](docs-en/README.md)
- Project overview: [`docs-en/overview.md`](docs-en/overview.md)
- Installation and startup: [`docs-en/getting-started.md`](docs-en/getting-started.md)
- CLI command reference: [`docs-en/cli.md`](docs-en/cli.md)
- Desktop installation and build: [`docs-en/desktop.md`](docs-en/desktop.md)
- Rule syntax: [`docs-en/rule.md`](docs-en/rule.md)
- [Upstream routing and recovery](docs-en/rules/routing.md) explains automatic failover and how to check whether saved rules are active.
- Operation reference: [`docs-en/operation.md`](docs-en/operation.md)
- Matching patterns: [`docs-en/pattern.md`](docs-en/pattern.md)
- Rules protocol reference: [`docs-en/rules/README.md`](docs-en/rules/README.md)
- Scripts module and script development: [`docs-en/scripts.md`](docs-en/scripts.md)
- Values guide: [`docs-en/values.md`](docs-en/values.md)
- Request replay guide: [`docs-en/replay.md`](docs-en/replay.md)
- Breakpoint user guide: [`docs-en/breakpoint.md`](docs-en/breakpoint.md)
- Project structure and modules: [`docs-en/architecture.md`](docs-en/architecture.md)
- Agent Skill installation guide: [`docs-en/agent-skill.md`](docs-en/agent-skill.md)

## License

This project is licensed under the **MIT + No Capture License (MITNC-1.1)** (`SPDX-License-Identifier: LicenseRef-MITNC-1.1`). See [`LICENSE`](LICENSE) for the full text.
