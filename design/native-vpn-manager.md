# Native VPN client manager

Run `bifrost vpn manage` and open the printed loopback URL locally. Treat the fragment as a credential. Only the local manager controls the adapter. Remote gateway administrators do not receive this capability. Uploads are bounded and stored without replacement. Service installation is opt-in.

## Toolbox entry

Open **Toolbox → VPN Client** at `/_bifrost/vpn-client` on the local loopback WebUI, including when no VPN listener is configured. VPN routing policies remain a separate server tool. The page shares the current user's profile store and selection with the CLI. Visiting it, importing without Connect, and saving do not start a tunnel. Connect can start the personal manager inside Bifrost. Auto-connect applies at standalone manager startup, never when browsing the toolbox. Disconnect before closing the process.

The local-only POST endpoint accepts named actions and bounded profile bytes. It rejects remote administration even after login. The page does not expose stored profile contents or accept server filesystem paths. If personal adapter creation is denied, the Connect button offers to enable the system service and resume in place. The confirmation names the selected profile and copies only that profile with its current settings, preserving the personal copy. Duplicate names are rejected. Users may also choose existing service profiles without copying. Import, save, connect, disconnect and status use the same controls in either scope.

The native helper authorizes the invoking OS account. The service publishes its loopback descriptor for that account in an administrator-controlled directory, renews it on restart and removes the grant on service removal. A healthy authorized service is reused without a prompt. Only the native process reads the descriptor. The browser receives neither the manager token nor a second URL. The personal store remembers the chosen scope. Mutations include the expected scope and are serialized across tabs. If the system service is offline, the page offers explicit repair or a return to personal profiles and never silently redirects writes. Standalone CLI launchers retain their own browser flow.

## Setup and import

Open the release launcher (`Bifrost-VPN.command`, `Bifrost-VPN.cmd` or `Bifrost-VPN.sh`) or run `bifrost vpn open`. The native OS prompt authorizes a fixed service setup operation. On Linux the desktop needs pkexec and xdg-open. An existing registration is reused. The browser opens only after the system manager responds. A foreground manager can request this setup while idle. The browser never collects an administrator password.

Pick or drop one supported sing-box JSON or binary BPF file up to 1 MiB. The manager validates and stores a private copy. Rename duplicates in the retry form. Import alone leaves an active session intact. Immediate connection requires an explicit choice and an idle manager. The default is private for managed WireGuard profiles and profile routing for gateway-only files.

## Headless CLI

Use a single scope for the whole lifecycle. For a machine service run these commands with administrator privileges. Use `vpn service install` once on a fresh host. For a foreground manager run `bifrost vpn manage` in another terminal under the same user and omit `--system`. The two stores are independent.

```sh
bifrost vpn service install
bifrost vpn check ./studio.bpf
bifrost vpn --system import ./studio.bpf --name studio
bifrost vpn --system import ./gateway.json --name travel
bifrost vpn --system list
bifrost vpn --system save studio --mode private --auto --listen-tcp 7455
bifrost vpn --system start studio
bifrost vpn --system state
bifrost vpn --system switch travel
bifrost vpn --system reconnect
bifrost vpn --system disconnect
bifrost vpn --system remove travel
```

Names accept 1–64 ASCII letters, digits, hyphens or underscores. Use `import FILE --name NAME --connect` to request an immediate start. If starting fails the imported copy is retained. Check `state` for actual handshake and adapter status. Commands requesting a start return before the connection is established.

Import, list, state, save and remove work without a running manager. Save replaces the complete selection including the auto-connect flag. Use `--mode smart --direct CIDR` for direct networks. Private listeners accept `--listen-tcp`, `--listen-udp` or `--outbound-only`. Only the current selection in `connection.json` can auto-connect on manager startup. Switching saves the old preferences separately and validates the target before stopping the session. A failed new handshake does not roll back. Disconnect before editing or removing. Removing clears stored preferences for that profile and keeps the original file. `vpn service remove` unregisters the service and retains the machine store.

## Data path

The importer decodes JSON or BPF into a managed WireGuard identity, an encrypted gateway, or both. An immutable policy plan is shared by preview and forwarding. Downloaded rule sets are replaced together after a successful refresh. The refresh period is 15 minutes. Preview uses the gateway but does not install an adapter.

Private mode restricts forwarding to the managed subnet. A peer may use the gateway UDP relay. Internet modes add IPv4 and IPv6 split defaults on a temporary adapter. A guard removes successful additions in reverse order. Uplink sockets are pinned to the previous interface. The userspace stack dispatches TCP and UDP separately from private packets.

Profile mode uses ordered rules and the configured final action. Global mode sends accepted public flows to the gateway. Smart mode honors explicit rules first and uses IP ranges for unmatched traffic. Synthetic addresses require a cached domain. The bundled CN list uses APNIC delegated allocations, not measured location. Regenerate with data/update.py using the [APNIC delegated file](https://ftp.apnic.net/stats/apnic/delegated-apnic-latest) on standard input.

## Compatibility limits

One Hysteria2, TUIC, Trojan or Shadowsocks gateway is supported with a restricted option set. Managed WireGuard expects one private peer, MTU 1280 and a configurable keepalive (default 25 seconds, zero disables it). Both managed system-interface and userspace exports use the native TUN when connected. Importing a profile does not create an adapter or grant access. General WireGuard default routes, selectors, VMess, VLESS, plugins, scripts and extensions are outside this implementation. DNS and binary rule sets support a subset of sing-box semantics. Do not assume arbitrary profiles are equivalent. Profile mode does not reproduce OS-level route exclusions.

Use isolated loopback gateway and browser tests on a workstation with an active VPN. Reserve privileged adapter, default route, DNS leak and boot service tests for dedicated hosts.
