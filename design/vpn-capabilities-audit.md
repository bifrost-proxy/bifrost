# VPN product capability audit

Baseline: main b0e471808557748ed111995b972e18ed318867ee and the candidate
changes in pull request #651. This is a roadmap and acceptance matrix, not
a claim that the current release or this draft implements every item.

| Capability | Baseline / candidate state | Priority / acceptance |
| --- | --- | --- |
| Authenticated internet ingress | HY2, TUIC, Trojan, SS and WG exist, with managed per-protocol credentials | P0: real client checks, rotation/revoke, bootstrap restrictions, diagnostics |
| Private overlay | #651 starts with IPv4, one WG listener, allocated device IP and directional TCP/UDP ACL | P0: independent address pool, default deny, per-port authorization, no ordinary fallback, source forgery and stale-session tests |
| Shared private identity | Explicit credential-to-device association candidate; separate mixed client profile | P0: authenticate using protocol credential, not display name/IP; managed-only, safe binding, revocation, and generation fences |
| Proxy-to-overlay bridging | Standard client can use WG endpoint plus proxy in one TUN; native HY2/TUIC/SS/Trojan-only bridge still under development | P0: real TCP/UDP transport to peer without OS direct dial; authorized NAT source port and exact reverse tuple, no unsolicited flows |
| Route separation | Existing ordinary public routing; private CIDR and DNS priority in candidate | P0: verify private-first, no system/public resolver or accidental direct fallback, private destination containment on all ingress and rewritten/resolved target paths |
| DNS | Existing server policies and sing-box DNS; candidate nonrecursive ACL-filtered private IPv4 UDP DNS | P0/P1: dynamic private names, TCP DNS/AAAA/HTTPS semantics, public leak tests, DoH policies, split-horizon corporate DNS |
| IPv6 and IP control | Managed WG export IPv4-only; direct private overlay has limited packet support | P0: explicit IPv6 mode and no v6 leak, ICMP/PMTU and fragmentation strategy, MTU testing over real networks |
| Private key enrollment | Existing managed credentials server-generated; QR/BPF sensitive | P0: client-generated WG key onboarding, explicit device pairing, secure storage/access, key lifecycle & immediate revocation, never log credentials |
| VPN lifecycle | Client relies on sing-box/WG; partial status and reconnect telemetry | P0/P1: authenticated inbound freshness and reconnect, sleep/wake, endpoint roam, UDP idle, offline/unknown, real application reachability and latency |
| Control plane | Existing policy publication and client rule-set refresh; downloads are not applied acknowledgments | P1: versioned private ACL and identity changes, strict desired/effective state reporting, audit history, rollback, policy and route consistency |
| Multi-gateway | Only independent single gateway today; local fencing prerequisite under test | P1: authoritative transaction/lease, stable client endpoint, verified ownership and fail-closed partition recovery; new sessions after failover, no seamless stream claim |
| Client platforms | SFM/macOS and SFI/iOS can import standard config; CLI cross-platform | P0/P1: real sing-box release and installed Apple version, system-level Mac inbound service, transport/backpressure, mobile and native TUN strict routing/kill-switch with LAN exceptions |
| Resource control | Queue and flow caps in initial private implementation | P0/P1: configurable limits, rate and backpressure, benchmark TCP/UDP throughput, P50/P95/P99 connect time, CPU/memory/reconnect under loss and concurrency |
| P2P, NAT traversal, relays | Hub-and-spoke only for private overlay | P2: authenticated NAT traversal, direct-vs-relay visibility, encrypted relay fallback, no public Sill exposure |
| Subnet routes and discovery | Individual managed devices, no subnet advertising or broadcast discovery | P2: explicit subnet approval, overlap prevention, route sovereignty, optional multicast/mDNS without exposing private DNS |
| Client-native management | Desktop/UI + external sing-box export, not a native cross-platform full VPN client | P2: client enrollment, actual state reporting, native signed Apple Network Extension only as needed |

## Standard-client compatibility

A single sing-box Apple client TUN can use both a userspace WireGuard
endpoint and an unchanged existing proxy gateway. Put private CIDR and
private DNS before local/private direct and FakeIP rules; explicitly fail
closed for the reserved suffix and address range. Device roles differ:
an iPhone initiating a remote session can use userspace endpoint, but a Mac
receiving traffic for its OS-hosted Sill TCP listener needs a real enabled
system-level WireGuard/private interface. No requirement for two system
VPNs. A working profile export or `sing-box check` is not a proof that a
real Apple client accepts inbound traffic.

- [sing-box Apple clients](https://sing-box.sagernet.org/clients/apple/)
- [WireGuard endpoint](https://sing-box.sagernet.org/configuration/endpoint/wireguard/)
- [sing-box migration notes](https://sing-box.sagernet.org/migration/)
- [WireGuard protocol](https://www.wireguard.com/protocol/)
- [Tailscale high availability](https://tailscale.com/docs/how-to/set-up-high-availability)

Use exact installed client/core versions. The 1.14.x schema must not depend on
1.15-only endpoint semantics; test the newer schema separately rather than
silently changing generated profiles.

## Required release verification

1. Isolated real WG peers and standard proxy clients with positive and
   negative TCP/UDP routes, DNS and credential rotation/revocation.
2. On actual allowed Mac and iPhone client versions, phone can open the
   private Sill service, public routes unchanged, denied ports do not dial
   the host LAN, system/public DNS never receives private names.
3. Two independent gateways with real authority, stale/invalid lease and
   partition, credential revoke, same IP, reconnect via standard client,
   and real application readiness and first successful new connection.
4. Benchmarks at 1/10/100 concurrent peers, connection and forwarding
   latency P50/P95/P99, packet loss, throughput, memory and CPU; verify that
   private-network-disabled ordinary traffic retains baseline performance.
5. Current-head CI fully passing and explicit evidence for excluded or
   unverified cases. SG deployment initially isolated; no production
   listener replacement or public Sill port exposure.
