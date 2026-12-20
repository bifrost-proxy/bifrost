# Policy Center

The policy registry belongs to one AdminState and one data directory. CLI and WebUI share the guarded admin API. A draft has a base revision. Publication validates all references, persists a bounded journal by atomic rename, then swaps the active snapshot. Rollback creates a revision. Credentials stay outside the document. Invalid storage blocks routing until repaired.

A named Trojan or SS2022 account selects a binding after authentication. A fixed binding takes precedence over ordered domain / CIDR routes. Auto bindings fall through to existing encrypted-listener rules. Unknown accounts retain legacy behavior. Disabled bindings deny new flows. Existing TCP sessions are not migrated. No TLS inspection. Client profiles use existing authorized inbound accounts as choices. Remote SRS rules belong to sing-box. The server can continue using subscribe:// for native text sources.

## Verification
- Check duplicate IDs, invalid references, stale writers, rollback, disabled accounts, fail-closed storage and selector output with unit tests.
- Exercise a real isolated server using CLI, API and both browser themes. Verify rules and routing with synthetic local peers, no system proxy or trusted CA.
- Run encrypted listener regressions, TypeScript, build, formatting, clippy and changed coverage. Review identity isolation and subscription privacy, then repeat after fixes.

## Native rule delivery over TUIC

After authenticating a TUIC UUID, the TCP stream dispatcher reserves the virtual HTTP destination `rules.bifrost.invalid`. It serves one bounded HTTP/1 request inside that stream before any outbound dial, sniffing or rewrite. No TCP listener, admin API forwarding, feed token, sidecar or network DNS lookup is involved. Other destinations and Hysteria 2 keep their normal handling.

The policy center reads an immutable snapshot on every request. Only an active `auto` binding for the authenticated TUIC UUID can read the shared published route sets. These sets are shared across eligible accounts in that center. They must not contain secrets. Revocation takes effect on the next fetch, including requests with an ETag. Existing cached client rules follow the client refresh schedule.

Selection and serialization are separate. `rule` projects a role across the route groups. `set` selects one referenced inline set, including IP networks. The client and format select a serializer, currently sing-box source JSON v3. Remote SRS inputs stay in the client. The full Trojan profile listener remains independent.
