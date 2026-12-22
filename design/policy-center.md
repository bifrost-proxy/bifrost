# Policy Center

The policy registry belongs to one AdminState and one data directory. CLI and WebUI share the guarded admin API. A draft has a base revision. Publication validates all references, persists a bounded journal by atomic rename, then swaps the active snapshot. Rollback creates a revision. Credentials stay outside the document. Invalid storage blocks routing until repaired.

A named Trojan or SS2022 account selects a binding after authentication. A fixed binding takes precedence over ordered domain / CIDR routes. Auto bindings fall through to existing encrypted-listener rules. Unknown accounts retain legacy behavior. Disabled bindings deny new flows. Existing TCP sessions are not migrated. No TLS inspection. Client profiles use existing authorized inbound accounts as choices. Remote SRS rules belong to sing-box. The server can continue using subscribe:// for native text sources.

## Verification
- Check duplicate IDs, invalid references, stale writers, rollback, disabled accounts, fail-closed storage and selector output with unit tests.
- Exercise a real isolated server using CLI, API and both browser themes. Verify rules and routing with synthetic local peers, no system proxy or trusted CA.
- Run encrypted listener regressions, TypeScript, build, formatting, clippy and changed coverage. Review identity isolation and subscription privacy, then repeat after fixes.

## Rule delivery for startup accounts

After authenticating a TUIC, Hysteria 2, Trojan or multi-user Shadowsocks account, the TCP stream dispatcher reserves the virtual HTTP destination `rules.bifrost.invalid`. It serves one bounded HTTP/1 request inside that stream before any outbound dial, sniffing or rewrite. No TCP listener, admin API forwarding, feed token, sidecar or network DNS lookup is involved. Other destinations keep their normal handling.

The policy center reads an immutable snapshot on every request. For startup accounts, only an active `auto` binding for the authenticated protocol and account ID can read the shared published route sets. These sets are shared across eligible accounts in that center. They must not contain secrets. Revocation takes effect on the next fetch, including requests with an ETag. Existing cached client rules follow the client refresh schedule.

Selection and serialization are separate. `rule` projects a role across the route groups. `set` selects one referenced inline set, including IP networks. The client and format select a serializer, currently sing-box source JSON v3. Remote SRS inputs stay in the client. The full Trojan profile listener remains independent.

## Device issuance

The loopback-only `/_bifrost/api/policy/devices` endpoint requires a loopback Host, a matching browser origin and the existing admin write guard. GET lists listener capabilities, detected effective LAN IPv4 addresses (`local_ips`), and device metadata. Each listener's suggested `host` decouples client dial addresses from TLS SNI: a real non-local TLS `server_name` (public domain or non-loopback IP) is kept, while placeholder/local names such as `bifrost.local` and non-TLS listeners fall back to the preferred effective LAN IP. POST expects JSON with the current account revision and one action from `create`, `edit`, `enable`, `rotate`, `delete`, `export` or `export_startup`. Only explicit export returns credentials. Responses use `no-store`. An atomic, owner-only `devices.json` holds the current account names, exit choices and credentials outside policy history. Protect this file like the startup credentials. Policy rollback cannot revive a deleted credential. An unavailable fixed exit denies new flows.

`export_startup` selects the live account by protocol and ID, rechecks the published binding, and returns the same sing-box formats as managed export. It never writes a device record or changes authorization. The account list reports the reason when an export is blocked. A WireGuard startup peer has no client key or dedicated rule credential in the device registry.

`GET /_bifrost/api/config/vpn/listeners` returns only the protocol, IP address and port for each running HTTPS or VPN socket group. The serving task owns the registration, so staging a port change has no effect until the new task starts. Dropping the task removes its registration. The UI separates server bindings from system proxy preferences.

Issued accounts authenticate at the bound listener. Revoking the credential cancels its active sessions. Shadowsocks uses distinct AES 2022 user keys. Each WireGuard peer has its own tunnel and source address. BoringTun identifies the peer during handshake and its receiver index selects the established tunnel. Traffic counters are process-local. QUIC counts transport bytes and stream relays count decoded traffic, so use the figures for activity rather than billing.

The exporter builds one sing-box local profile and rejects `.local`, `.invalid`, and `localhost` server addresses that cannot resolve through the profile's `CN-DNS` default domain resolver (while keeping `tls.server_name` and the embedded CA PEM intact for direct-IP TLS verification, and continuing to allow explicit loopback IP literals such as `127.0.0.1` for isolated testing). QRS frames encode the same BPF offered for download. The browser renders the frames locally, auto-generates the QR code on modal open when a default address is available, and lets users switch detected `local_ips` or enter a custom public IP/domain. Normal profiles fetch five shared projections and ten account projections through their own encrypted outbound. WireGuard starts after remote rule initialization in sing-box 1.14. Its dedicated TUIC credential has a separate password and shares the device revocation signal. Its server handler only accepts rule streams. No public HTTP listener or subscription token is needed.

## Account policy subscriptions

Publish plans and assignments with the regular document and revision. One assignment is keyed by the authenticated protocol and user, never a query parameter or display name. Its ordered rules precede the referenced plan, then the existing shared routes. Each dimension uses its first matching rule. The phone holds credentials, DNS resolvers, TUN exclusions and allowed actions. A separate policy query returns only match conditions. Named public sets cannot address private plan data. Managed and startup accounts use the same selection. Account disable and pinned exits take precedence over automatic routing.

Extra role feeds distribute local, gateway, reject, DNS selection, IPv4 and UDP 443 controls. IP networks are used for routing and transport only. Keep the five original feeds for installed profiles. The fetch ledger records authenticated HTTP 200/304 responses by account and role with server time and revision. It cannot attest to application or offline use. Version conflicts, incomplete refresh across roles, rollback, a second identity, local IPv4 and IPv6, and old clients require independent checks.
