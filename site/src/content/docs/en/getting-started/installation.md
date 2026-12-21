---
title: "Installation and Startup"
description: "Install and start Bifrost via CLI, desktop app, or source build, plus Admin UI and uninstall steps."
editLink: false
---

> This page is automatically synced from `docs-en/getting-started.md`.
> **English** | [中文](../../getting-started/installation)

# Installation and Startup

This guide summarizes installation, startup, Admin UI access, environment variables, and uninstallation.

## Choose an Installation Path

| Scenario | Recommended path | Notes |
| --- | --- | --- |
| Install both CLI and desktop in one step | One-line installer | macOS and Windows get CLI + App; platforms such as Linux get the CLI. |
| Use Bifrost only from terminals, scripts, or CI | CLI-only | Add `--no-desktop` to the installer, or use Homebrew/npm. |
| Hack on Bifrost itself | Build from source | Use `./install.sh` or manually build the Rust/Web/Tauri artifacts. |

## Install the CLI + Desktop App with One Script

### One-line Install

```bash
curl -fsSL https://raw.githubusercontent.com/bifrost-proxy/bifrost/main/install-binary.sh | bash
```

The script always installs the `bifrost` CLI. On macOS and Windows it then uses that CLI to install the matching desktop app version; platforms without desktop release assets, such as Linux, remain CLI-only. It also performs first-run setup: it installs and trusts the Bifrost CA certificate, installs supported Bifrost AI skills, and starts Bifrost as a background service. Bash and PowerShell installers probe GitHub direct access and built-in mirrors, then use the fastest available release source. In restricted networks, set `BIFROST_GITHUB_MIRROR` or tune `BIFROST_MIRROR_PROBE_TIMEOUT`.

When the manually or script-installed CLI runs `bifrost upgrade`, the archive can come from a mirror, but the SHA-256 manifest must come from the official GitHub release. If the direct connection fails, the CLI can retry the manifest request via the HTTPS tunnel configured in `HTTPS_PROXY`, respecting `NO_PROXY`. The proxy must not replace GitHub’s TLS certificate. If no trusted manifest is available, the installed CLI stays unchanged.

Common options:

```bash
# Install into a custom directory
curl -fsSL https://raw.githubusercontent.com/bifrost-proxy/bifrost/main/install-binary.sh | bash -s -- --dir /usr/local/bin

# Install a specific version
curl -fsSL https://raw.githubusercontent.com/bifrost-proxy/bifrost/main/install-binary.sh | bash -s -- --version v0.2.0

# Install the CLI only; skip the desktop app
curl -fsSL https://raw.githubusercontent.com/bifrost-proxy/bifrost/main/install-binary.sh | bash -s -- --no-desktop

# Keep CLI + App installation, but skip CA, skills, and service startup
curl -fsSL https://raw.githubusercontent.com/bifrost-proxy/bifrost/main/install-binary.sh | bash -s -- --no-post-install
```

In Windows PowerShell, set `$env:BIFROST_INSTALL_AUTO_DESKTOP = "0"` before invoking the remote script for a CLI-only install. When running the script from a local file, `-NoDesktop` is also available.

### Homebrew on macOS

```bash
brew tap bifrost-proxy/bifrost
brew install bifrost
```

### npm

```bash
npm i -g @bifrost-proxy/bifrost
```

### Build from Source

Requirements: Rust 1.70+, Cargo, Node.js 22+, and pnpm.

```bash
git clone https://github.com/bifrost-proxy/bifrost.git
cd bifrost
./install.sh

# Or build manually
cd web && pnpm install && pnpm build && cd ..
cargo build --release
```

### Manual Download

Download prebuilt binaries from [GitHub Releases](https://github.com/bifrost-proxy/bifrost/releases).

## Install the Desktop App

The desktop app is built with Tauri. The installer bundles the Web UI and the `bifrost` proxy backend, so it is the easiest path for users who want local traffic debugging, rule editing, replay, and updates without starting from CLI commands.

### Download the Latest Package Directly

Click the installer that matches your device. The page uses the current release naming rules to generate a direct download link.

<div class="desktop-download-grid" data-vp-download-status="loading">
  <a class="desktop-download-card" href="#" aria-disabled="true" data-vp-download-target="mac-arm">
    <img src="https://p1-hera.feishucdn.com/tos-cn-i-jbbdkfciu3/e20a102ae0da492baf4d3b81a9a03c22.png~tplv-jbbdkfciu3-png:0:0.png" alt="" width="52" height="52" loading="lazy" decoding="async" />
    <strong>macOS Apple Silicon</strong>
    <span>M1 / M2 / M3 / M4</span>
  </a>
  <a class="desktop-download-card" href="#" aria-disabled="true" data-vp-download-target="mac-intel">
    <img src="https://p1-hera.feishucdn.com/tos-cn-i-jbbdkfciu3/e20a102ae0da492baf4d3b81a9a03c22.png~tplv-jbbdkfciu3-png:0:0.png" alt="" width="52" height="52" loading="lazy" decoding="async" />
    <strong>macOS Intel</strong>
    <span>Intel Mac</span>
  </a>
  <a class="desktop-download-card" href="#" aria-disabled="true" data-vp-download-target="win-x64">
    <img src="https://p1-hera.feishucdn.com/tos-cn-i-jbbdkfciu3/62baaf31cd8147699516852865782600.png~tplv-jbbdkfciu3-png:0:0.png" alt="" width="52" height="52" loading="lazy" decoding="async" />
    <strong>Windows</strong>
    <span>x64 installer</span>
  </a>
  <a class="desktop-download-card" href="#" aria-disabled="true" data-vp-download-target="win-arm">
    <img src="https://p1-hera.feishucdn.com/tos-cn-i-jbbdkfciu3/62baaf31cd8147699516852865782600.png~tplv-jbbdkfciu3-png:0:0.png" alt="" width="52" height="52" loading="lazy" decoding="async" />
    <strong>Windows ARM64</strong>
    <span>ARM installer</span>
  </a>
</div>

<p class="desktop-download-status" data-vp-download-message>Preparing current release links...</p>

### First Launch Checklist

The desktop app starts the bundled `bifrost` backend inside the app and opens the local management interface. On first launch it checks and installs the Bifrost CA asynchronously; for HTTPS inspection, confirm that the CA is trusted by the system. The default data directory remains `~/.bifrost`, shared with the CLI by default.

To make Bifrost available from terminals and AI coding tools after a desktop-first install, open Settings in the desktop app and click `Install CLI & Skills` in `Desktop Proxy Core`.

For full macOS/Windows installation steps, updates, uninstallation, and source builds, see [Desktop Installation and Build](./desktop).
To connect a phone or tablet to Bifrost on this computer, continue with [Connect a Mobile Device to Bifrost](./mobile-proxy).

## Verify Installation

```bash
command -v bifrost
bifrost --version
```

If `bifrost` is not on `PATH` yet, you can run it from a source checkout:

```bash
cargo run -p bifrost-cli -- --version
```

## Start the Proxy

```bash
# Start in the background. Default listener: 0.0.0.0:9900
bifrost start -d

# Custom port and host
bifrost -p 9000 -H 127.0.0.1 start

# Enable HTTP and SOCKS5
bifrost -p 9900 --socks5-port 1080 start

# Intercept TLS by domain
bifrost start --intercept-include "*.api.local"

# Intercept TLS by application
bifrost start --app-intercept-include "*Chrome,*curl"

# Foreground mode for live logs
bifrost start
```

`bifrost start -d` starts Bifrost as a background service and enables the system proxy by default, so browsers and desktop apps can enter Bifrost without extra configuration. TLS interception is opt-in; prefer domain allowlists, app allowlists, or rule-level `tlsIntercept://` instead of global `--intercept`. Exclude SSL-pinning apps with `--app-intercept-exclude`, `--intercept-exclude`, or rule-level `tlsPassthrough://`. The default access-control mode is `interactive` (loopback allowed directly; non-loopback clients require approval, a whitelist entry, or explicit `--allow-lan` / `--access-mode`). `--no-system-proxy` is for CI, test sandboxes, or explicit diagnostics where you do not want Bifrost to change system networking; it is not the normal first-run path.

## Admin UI

After startup, open:

```text
http://127.0.0.1:9900/_bifrost/
```

Common endpoints:

| Path | Description |
| --- | --- |
| `/_bifrost/` | Web UI |
| `/_bifrost/api/rules/*` | Rule management API |
| `/_bifrost/api/values/*` | Values API |
| `/_bifrost/api/traffic/*` | Traffic API |
| `/_bifrost/api/scripts/*` | Scripts API |
| `/_bifrost/api/replay/*` | Request replay API |

Notes:

- The Admin UI is restricted to `127.0.0.1` and `localhost` by default.
- To connect a phone, tablet, or LAN browser and verify access control and CA trust, use `Settings -> Certificate -> Availability Check`; see [Connect a Mobile Device to Bifrost](./mobile-proxy).
- For direct remote administration or a dedicated HTTPS admin listener, see [Client Remote Administration](../reference/client-admin).
- Incremental SSE stream subscription is available at `/_bifrost/api/traffic/{id}/sse/stream?from=begin`.

In **Settings → Performance**, change **Record client process by default** and check the effective mode and source. Start once with `bifrost start --process-attribution policy-only` to reduce process lookups or save `disable://processInfo` on its own line under **Rules** for a global override. See the [user guide](../reference/cli) and [rules reference](../reference/rules/routing).

## Environment Variables

| Variable | Description | Default |
| --- | --- | --- |
| `BIFROST_DATA_DIR` | Data directory | `~/.bifrost` |
| `RUST_LOG` | Logging level and filters | `info` |
| `WEB_PORT` | Web UI development server port | `3000` |

Example:

```bash
RUST_LOG=debug bifrost start
RUST_LOG=bifrost_proxy=debug,info bifrost start
```

For everyday debugging, avoid creating extra `BIFROST_DATA_DIR` directories. Prefer starting one main service and isolating tasks with `bifrost port bind ...`; use a temporary data directory only for automated tests, concurrent experiments, or destructive config validation.

## Uninstall

```bash
./uninstall.sh
./uninstall.sh --purge
```
