# Private network: multi-gateway availability and reconnect

Status: design proposal. The single-gateway implementation in PR #651 is
the baseline. Cluster failover, cross-gateway forwarding, automatic endpoint
switching, and real Apple-client behavior are not claimed implemented or
verified here.

## Goals

A private device keeps its overlay address and policy identity when its
transport endpoint changes. Access between devices is denied unless explicitly
authorized, including during gateway recovery, split-brain partitions, and
credential/policy changes. Private destinations never silently fall back to
the host LAN, ordinary outbound, or public DNS. Internet routing retains its
own policy.

Standard WireGuard and sing-box clients should not require a custom wire
protocol. WireGuard rekeys and learns a peer's authenticated endpoint; it
does not allocate IPs, replicate policy, coordinate gateway ownership, or
generally perform WAN endpoint failover. An HTTP URL test is not proof of
private network or inbound service availability. See
[WireGuard protocol](https://www.wireguard.com/protocol/),
[sing-box WireGuard endpoint](https://sing-box.sagernet.org/configuration/endpoint/wireguard/),
[sing-box URLTest](https://sing-box.sagernet.org/configuration/outbound/urltest/),
and [WireGuard DNS re-resolution helper](https://github.com/WireGuard/wireguard-tools/blob/master/contrib/reresolve-dns/README).
DNS-only endpoint failover is not a portable client contract.

## Baseline implementation

- crates/bifrost-admin/src/policy/devices.rs: local versioned device store
  and managed WireGuard identity/IP allocation; protocol-keyed listener
  registry; revocable account handles. Traffic status also observes outgoing
  activity and is not a reliable authenticated liveness signal.
- crates/bifrost-admin/src/policy/devices/export.rs: single peer export with
  25-second keepalive; full tunnel currently allows IPv4 default routing.
  Mixed profile needs dedicated private WireGuard endpoint restricted to
  private CIDR and unchanged internet gateway. Put private route before
  general local/private DIRECT and prevent outer-socket recursion.
- crates/bifrost-proxy/src/proxy/encrypted/tunnels/wireguard.rs: BoringTun
  authentication, peer worker and learned UDP endpoint. Worker creation
  is not authenticated online state: parse_handshake_anon extracts claimed
  static pubkey; full authentication follows in tunnel. Current timer
  branch does not mark expired sessions offline.
- crates/bifrost-proxy/src/proxy/encrypted/tunnels/wireguard/private_network.rs:
  local IP/account registry, generation-bound TCP/UDP flow table, bounded
  queues and default-deny port ACL. These are process/listener-local, not a
  distributed network.

## Stage A: authenticated liveness and reconnect

Separate worker existence, handshake establishment, authenticated inbound
data, and application reachability. Track monotonic last authenticated RX,
confirmed session generation, authenticated external endpoint, and optional
handshake RTT. On valid authenticated IP data or verified empty keepalive,
update RX and roaming endpoint.

BoringTun 0.7.1 returns TunnResult::Done from an authenticated empty data
packet (nonempty original WireGuard type-4 datagram). Do not infer
authenticated RX from cookie replies (type 3), or empty-input queued-packet
drains. A valid handshake can update diagnostics, but the responder should
not claim a confirmed data channel until key confirmation.

Expose unknown/no observation, handshaking, online (recent authenticated
RX), stale (lease elapsed) and offline (known expired/revoked). Outbound
encryption, socket send and traffic metering must not refresh RX. RTT and
application health are separate nullable values: BoringTun handshake RTT
is often absent on a passive gateway. No guessed values as measurements.

Expire live registration and flow authority on session/key/liveness expiry;
drop pending private queues and invalidate stale generations. Preserve
bounded per-authorized-peer BoringTun handshake replay protection across
idle where feasible; don't blindly discard greatest handshake timestamp to
reset timers. Allow fresh valid handshake plus confirmed data to reacquire
a lease. Authenticated outer-address change within still-valid device
generation preserves IP and need not invalidate flows. Rotation, disable,
delete, reassignment and new ownership epochs invalidate authorization.
No unbounded offline worker/queue growth.

Suggested configurable starting bounds, not guarantees: keepalive 25 s,
stale 75 s, offline 180 s. Keep coherent with profiles. Use monotonic
elapsed time for decisions; wall-clock date is display/audit only.

## Stage B: interoperable active/standby

A practical first HA topology works with stock clients by keeping a stable
reachable UDP service endpoint and a trusted active/standby pair behind a
suitably redundant L4 service/VIP:

    stock clients -- stable UDP endpoint -- fenced active gateway
                         |                 (all overlay peers)
                         +---------------- standby gateway
                                           (not serving)
                         authoritative lease/control plane

Don't distribute members independently with round-robin load balancing:
local registry cannot reach members anchored on the other process. All
members of one network must be routed to the active anchor, consistently
switching on failover. Stable ingress cannot itself be an unprotected SPOF.

Provision the same service identity securely on primary/standby to remain
compatible with stock clients pinning the WireGuard public key. Explicitly
accept and contain shared service-key blast radius to this network; isolate
keys from other networks. Do not copy ephemeral session keys, counters,
replay windows, or plaintext packet queues. Promotion requires fresh
handshakes; existing TCP/UDP associations may reset. Recover new connections,
do not promise zero interruption or replay application requests.

Canonical control plane atomically allocates device/IPs, stores policy and
revocation revisions, commits one owner and monotonically increasing
fencing epoch per network. Promoted standby must have current committed
snapshot before admission; old owner must be fenced. This requires an
authoritative lease service, majority quorum or external witness. Two
independent peers cannot guarantee partition safety and availability.
No quorum/expired lease means fail closed for private traffic. Ordinary
internet routing is independent unless operator explicitly binds them.

Stable endpoint is a deployment capability, not something JSON creates.
One SG server, two listeners on the same machine, DNS-round-robin, or a
generic L4 load balancer alone are not verified cross-failure-domain HA.

## Stage C: simultaneously active regional gateways (separate increment)

For simultaneously active SG/HK gateways with clients anchored at distinct
locations, use shared authoritative control plane and authenticated
gateway-to-gateway links. Don't accept client-supplied gateway identity.
Use independent service keys on distinct gateway endpoints where possible.
Canonical device identity and stable address are distinct from per-protocol
credential binding IDs.

Live device lease: network ID, logical device ID, overlay IP, owning
gateway ID, ownership epoch, credential generation, committed ACL revision.
A handoff invalidates old ownership and queued associations. Old owner
must not transmit even with an old valid snapshot/client key. During
uncertain handoff deny.

Mutually authenticated inter-gateway link forwards restricted private
frames/session records; verify gateway membership, network scope, fenced
origin identity, source/destination ownership epochs, bounded flow ID,
current ACL revision before admission and delivery. No arbitrary open
relay. Cap queues, packet sizes, hops, flows and rates. Protect replay,
duplicate forwarding, route loops, malformed traffic, policy revocation,
stale snapshots and cross-network source spoofing. Gateway compromises
remain a trust concern; retain independent application TLS authentication.

Managed clients can switch endpoints explicitly, but stock clients with
one peer endpoint cannot discover alternate gateway membership/keys/policy.
sing-box selector/URLTest may evaluate internet outbounds, not inbound
service continuity or stable private identity. Validate multiple endpoint
alternatives on exact client version; fail closed if none viable. SFM/SFI
can contain a private WireGuard endpoint plus regular HY2/TUIC outbounds;
receiving Mac needs host-level access to Sill, not just userspace outbound.

## Configuration proposal (not current supported syntax)

Structured, validated, versioned config integrated with policy management
instead of restart-only environment ACLs. This JSON illustrates the schema;
startup must reject unsupported mode or inconsistent configuration instead
of silently downgrading.

    {
      "private_network": {
        "schema_version": 1,
        "enabled": true,
        "network_id": "<uuid>",
        "address_pool": "10.77.0.0/24",
        "default_access": "deny",
        "dns_suffix": "mesh.example.invalid",
        "liveness": {
          "keepalive_seconds": 25,
          "stale_seconds": 75,
          "offline_seconds": 180
        },
        "gateways": {
          "mode": "single",
          "node_id": "<uuid>",
          "service_endpoint": "vpn.example.invalid:51820"
        },
        "limits": {
          "peer_queue_packets": 128,
          "max_flows": 4096,
          "max_flows_per_device": 256
        },
        "rules": [
          {
            "from_device": "<uuid>",
            "to_device": "<uuid>",
            "tcp_ports": [7455],
            "udp_ports": []
          }
        ]
      }
    }

For active_standby only after corresponding implementation exists, add
stable ingress, gateway membership, lease authority config, lease TTL/
renewal bounds, readiness probes and secret references outside public
policy. Use active_multi_gateway only once inter-gateway forwarding and
per-device fenced ownership implemented/tested. Local store is authority
only in single mode; cluster requires canonical transactional authority,
not multiple writable devices.json copies. Never export service private
key or lease/API credentials to clients or logs.

Private DNS publishes approved names within authenticated network using
stable device IDs, unique controlled aliases, short TTL and ACL-filtered
answers. Unknown, unauthorized, disabled/revoked fail in private resolver
without public fallback. Reachability separate from DNS resolution.

Private CIDR reservation is shared across all ingress protocols: before
generic proxy/DNS/egress, prevent HY2/TUIC/Trojan/SS/HTTP/SOCKS from dialing
private range via host LAN/public route. Cross-protocol private access is
allowed only through authenticated canonical device binding and explicit
private relay using same ACL/flow/lease authority.

## Implementation order

1. Add authenticated liveness separate from generic traffic counters in
   device API. Expose nullable diagnostics. Register mesh peers on
   confirmed session; test bounded timeout/reacquisition and authenticated
   roaming.
2. Version canonical network/device/ACL store; hot-reload policy with
   revision/generation invalidation of queued traffic. Reserve CIDRs across
   ingress protocols before generic routing; add private naming and mixed
   profile export restricted to private route.
3. Define GatewayAuthority abstraction with local/single mode and
   deterministic test fixture; implement lease acquisition/renewal/fencing,
   latest revision gate, status and readiness. Add stable endpoint export
   and document actual deployment prerequisites.
4. Implement distributed transactional authority and active/standby
   integration in isolated two-node failure-domain test; gate HA release
   on authenticated failover, stale owner fencing and revocation.
5. Add real inter-gateway transport only after explicit identity/lease
   protocol, authenticated membership, bounded flows/replay and security
   review; build independent end-to-end tests.

Stage 3 is not an HA deployment merely because abstraction/config exists.
Control-plane implementation, independent gateways and proven ingress
switch are prerequisites to mark active/standby usable.

## Acceptance matrix (planned, not executed)

Run real clients and independent gateway processes, not only mocks or
in-process packet fixtures. Use owned isolated infrastructure; do not
change production services or personal devices without task-specific
authorization. Report code revision, config, versions, platform, methods
and failures.

| Scenario | Required result |
|---|---|
| Authorized TCP/Sill and UDP | Stable IP, correct device identity, bidirectional data; ungranted port/peer denied. |
| Wrong key, forged source, replay, bogus half-handshake/cookie | Never establishes presence, moves endpoint, renews lease or permits private data; resources bounded. |
| Keepalive-only idle | Authenticated RX updates liveness; outbound activity does not; RTT absent unless measured. |
| Client NAT/source-port change, sleep/wake | Authenticated roam preserves IP; fresh handshake after expiry; stale queue dropped. |
| Gateway crash/restart | Authentication recovery with fresh session; no stale flow reuse; internet routing regression passes. |
| Primary failure, standby promotion | Same stable endpoint and overlay IP; fresh handshake; new Sill/TCP/UDP requests succeed; report existing flow behavior honestly. |
| Leader isolation, lease expiry, quorum loss | No overlapping ownership; expired/stale gateway cannot forward; no direct/public fallback. |
| Disable/rotate/delete and ACL revocation during failover | Old generation/revision denied at ingress and final delivery; queued stale frames don't escape. |
| Cross-network/address spoof and malformed inter-gateway frames | Reject, authenticate gateway membership, no cross-tenant traffic. |
| Unauthorized/private DNS failure, IP collision, LAN overlap | No public DNS/host-LAN fallback; reject ambiguous allocation. |
| HY2/TUIC and WG mixed sing-box profile | One system VPN, private CIDR via WG/authenticated relay, ordinary exits unchanged. Native Mac Sill inbound demonstrated separately. |
| Concurrent churn and high load | Bounded flow/queue/peer state and no starvation/deadlock/unbounded resource growth. |

Over realistic repeated samples, measure outage between last successful
private request and first successful new authenticated application
request, separately handshake re-establishment. Publish P50/P95/P99,
sample size, raw failures/timeouts, CPU/RSS and packet/flow drops. Track
sleep and network transition, plus real WAN distinct from CI loopback.
Green CI or two configured gateways is not proof of WAN reliability.

## Fencing implementation checkpoint

The local authority/fence Rust module is currently included under test
configuration only. Its deterministic tests validate immutable network
metadata, lease owner/epoch and snapshot revision, bounded monotonic expiry,
credential-generation changes, exact pair-bound delivery stamps, failure
and recovery. This is an implementation prerequisite, not a production HA
mode. Cluster operation still needs a concrete shared transactional
authority and verified data-plane integration, and a real two-gateway
partition/failover fixture. No cluster configuration may be advertised as
usable at this point.
