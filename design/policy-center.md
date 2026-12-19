# Policy Center

The policy registry belongs to one AdminState and one data directory. CLI and WebUI share the guarded admin API. A draft has a base revision. Publication validates all references, persists a bounded journal by atomic rename, then swaps the active snapshot. Rollback creates a revision. Credentials stay outside the document. Invalid storage blocks routing until repaired.

A named Trojan or SS2022 account selects a binding after authentication. A fixed binding takes precedence over ordered domain / CIDR routes. Auto bindings fall through to existing encrypted-listener rules. Unknown accounts retain legacy behavior. Disabled bindings deny new flows. Existing TCP sessions are not migrated. No TLS inspection. Client profiles use existing authorized inbound accounts as choices. Remote SRS rules belong to sing-box. The server can continue using subscribe:// for native text sources.

## Verification
- Check duplicate IDs, invalid references, stale writers, rollback, disabled accounts, fail-closed storage and selector output with unit tests.
- Exercise a real isolated server using CLI, API and both browser themes. Verify rules and routing with synthetic local peers, no system proxy or trusted CA.
- Run encrypted listener regressions, TypeScript, build, formatting, clippy and changed coverage. Review identity isolation and subscription privacy, then repeat after fixes.
