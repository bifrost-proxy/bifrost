# Native VPN client manager

Run `bifrost vpn manage` and open the printed loopback URL locally. Treat the fragment as a credential. Only the local manager controls the adapter. Remote gateway administrators do not receive this capability. Uploads are bounded and stored without replacement. Service installation is opt-in.

## Data path

The importer decodes JSON or BPF into a managed WireGuard identity, an encrypted gateway, or both. An immutable policy plan is shared by preview and forwarding. Downloaded rule sets are replaced together after a successful refresh. The refresh period is 15 minutes. Preview uses the gateway but does not install an adapter.

Private mode restricts forwarding to the managed subnet. A peer may use the gateway UDP relay. Internet modes add IPv4 and IPv6 split defaults on a temporary adapter. A guard removes successful additions in reverse order. Uplink sockets are pinned to the previous interface. The userspace stack dispatches TCP and UDP separately from private packets.

Profile mode uses ordered rules and the configured final action. Global mode sends accepted public flows to the gateway. Smart mode honors explicit rules first and uses IP ranges for unmatched traffic. Synthetic addresses require a cached domain. The bundled CN list uses APNIC delegated allocations, not measured location. Regenerate with data/update.py using the [APNIC delegated file](https://ftp.apnic.net/stats/apnic/delegated-apnic-latest) on standard input.

## Compatibility limits

One Hysteria2, TUIC, Trojan or Shadowsocks gateway is supported with a restricted option set. Managed WireGuard expects one private peer, MTU 1280 and a configurable keepalive (default 25 seconds, zero disables it). Both managed system-interface and userspace exports use the native TUN when connected. Importing a profile does not create an adapter or grant access. General WireGuard default routes, selectors, VMess, VLESS, plugins, scripts and extensions are outside this implementation. DNS and binary rule sets support a subset of sing-box semantics. Do not assume arbitrary profiles are equivalent. Profile mode does not reproduce OS-level route exclusions.

Use isolated loopback gateway and browser tests on a workstation with an active VPN. Reserve privileged adapter, default route, DNS leak and boot service tests for dedicated hosts.
