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

The loopback-only `/_bifrost/api/policy/devices` endpoint requires a loopback Host, a matching browser origin and the existing admin write guard. GET lists listener capabilities and device metadata. POST expects JSON with the current account revision and one action from `create`, `edit`, `enable`, `rotate`, `delete`, `export` or `export_startup`. Only explicit export returns credentials. Responses use `no-store`. An atomic, owner-only `devices.json` holds the current account names, exit choices and credentials outside policy history. Protect this file like the startup credentials. Policy rollback cannot revive a deleted credential. An unavailable fixed exit denies new flows.

`export_startup` selects the live account by protocol and ID, rechecks the published binding, and returns the same sing-box formats as managed export. It never writes a device record or changes authorization. The account list reports the reason when an export is blocked. A WireGuard startup peer has no client key or dedicated rule credential in the device registry.

`GET /_bifrost/api/config/vpn/listeners` returns only the protocol, IP address and port for each running HTTPS or VPN socket group. The serving task owns the registration, so staging a port change has no effect until the new task starts. Dropping the task removes its registration. The UI separates server bindings from system proxy preferences.

Issued accounts authenticate at the bound listener. Revoking the credential cancels its active sessions. Shadowsocks uses distinct AES 2022 user keys. Each WireGuard peer has its own tunnel and source address. BoringTun identifies the peer during handshake and its receiver index selects the established tunnel. Traffic counters are process-local. QUIC counts transport bytes and stream relays count decoded traffic, so use the figures for activity rather than billing.

The exporter builds one sing-box local profile. QRS frames encode the same BPF offered for download. The browser renders the frames locally. Normal profiles fetch five shared projections and ten account projections through their own encrypted outbound. WireGuard starts after remote rule initialization in sing-box 1.14. Its dedicated TUIC credential has a separate password and shares the device revocation signal. Its server handler only accepts rule streams. No public HTTP listener or subscription token is needed.

## Account policy subscriptions

Publish plans and assignments with the regular document and revision. One assignment is keyed by the authenticated protocol and user, never a query parameter or display name. Its ordered rules precede the referenced plan, then the existing shared routes. Each dimension uses its first matching rule. The phone holds credentials, DNS resolvers, TUN exclusions and allowed actions. A separate policy query returns only match conditions. Named public sets cannot address private plan data. Managed and startup accounts use the same selection. Account disable and pinned exits take precedence over automatic routing.

Extra role feeds distribute local, gateway, reject, DNS selection, IPv4 and UDP 443 controls. IP networks are used for routing and transport only. Keep the five original feeds for installed profiles. The fetch ledger records authenticated HTTP 200/304 responses by account and role with server time and revision. It cannot attest to application or offline use. Version conflicts, incomplete refresh across roles, rollback, a second identity, local IPv4 and IPv6, and old clients require independent checks.

## Visual workbench and 4-workspace UI

`web/src/pages/Policy/` replaces the flat 12-tab entity menu with a device-first workbench organized into four workspaces built on existing Ant Design components and `DESIGN.md` tokens (full light/dark parity, bilingual `en` / `zh-CN` dictionaries under `web/src/i18n/locales/*/policy.ts`, keyboard navigation, 390px narrow responsive layout, and `prefers-reduced-motion` support):

1. **Overview & Trace (`OverviewTrace.tsx`, `DeviceStageTrace.tsx`, `DualTrackPanel.tsx`)**: Default landing view aggregating `/_bifrost/api/policy`, `/_bifrost/api/policy/stats`, `/_bifrost/api/policy/devices`, and `/_bifrost/api/config/vpn/listeners`. Strictly separates **Published snapshot**, **Fetch evidence** (in-memory HTTP 200/304 since restart), and **Device activation** (`unconfirmed` for third-party SFM / sing-box clients that send no apply receipt). Empty fetch records on an active listener are reported as `no_fetch_recorded` rather than failure; partial fetches (<15 feeds) never claim a proven legacy 5-feed profile. Includes status filter chips, a selectable 4-stage causal graph (`Policy Sources → Rule Overrides → Target Device → Delivery Evidence`) with restrained `opacity`/`transform` connectors, an accessible table equivalent, a stage inspector with the 15-feed ledger, and a dual-track split between **Simulated** config estimation (including live backend `explain` for both managed and startup accounts) and **Gateway Observed** telemetry.
2. **Policy Impact (`PolicyImpact.tsx`)**: Reverse lookup from any plan, set, route, group, or node showing its position in the 5-step evaluation order and per-device impact status (inherited, partially overridden, fixed-exit bypassed/pinned, listener blocked, mixed/stale).
3. **Changes & Rollback (`ChangesRollback.tsx`)**: Computes semantic diffs across all seven policy collections (`nodes`, `sets`, `groups`, `routes`, `bindings`, `plans`, `assignments`) before draft publication or rollback, surfaces high-visibility **Unmatched Default Exit Warnings** (comparing client `final: DIRECT + CN-DNS`, gateway `inherit`, and Trojan private feed `final: auto`), shows full 7-collection history summaries, and reminds operators that rollback creates a new incremented revision without restoring credentials in `devices.json`.
4. **Config & Accounts (`ConfigWorkbench.tsx`)**: Preserves all existing CRUD tables, route reordering, JSON editor with `.json` import/export, Trojan feed summary, delivery ledger, backend explain diagnostics, concept glossary, and mounts `Devices.tsx` without altering device credential export.

### Verification & review
- Unit tests (`web/src/pages/Policy/model.test.ts`, `web/src/api/policy.test.ts`, `web/src/i18n/i18n.test.ts`) verify host/CIDR matching, tri-state semantics, partial/missing record guardrails, layered simulation, reverse impact, and semantic diffs.
- Isolated localhost Playwright UI tests (`web/tests/ui/policy-center-redesign.spec.ts` via `web/playwright.frontend.config.ts`) cover overview filters, 4-stage graph & keyboard navigation, accessible list, raw-key toggle, dual-track explain, impact lookup, pre-publish diff & default-exit warning, publish/rollback, JSON/accounts entry points, light/dark themes, `en`/`zh-CN`, 390px viewport, and `prefers-reduced-motion`; `web/tests/ui/policy-center.spec.ts` tracks backend-backed flows.
