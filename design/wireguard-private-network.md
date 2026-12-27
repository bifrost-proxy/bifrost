# WireGuard private network (opt-in)

The existing WireGuard endpoint terminates each peer's traffic into the TCP/UDP
proxy. It now optionally routes managed accounts' IPv4 packets to other
authenticated peers on the same listener. The feature is disabled unless the
operator sets `BIFROST_WIREGUARD_PRIVATE_NETWORK_ACL` at startup to a JSON object
with a `rules` array. The fixed 10.77.0.0/24 managed-account allocation is
reserved for private routing in this mode. The bootstrap account is not a
managed member. An empty array is a deny-all network.

Each rule binds a source account UUID to a destination account UUID and exact
TCP and/or UDP destination ports. A new TCP flow must begin with a SYN; return
traffic is allowed only for an authorized live flow's reverse tuple and current
peer generations. UDP return traffic is similarly tuple-bound. No public
listener, system routes, credentials or encryption defaults are changed.
Private pool packets that are unauthorized, malformed, fragmented, oversized
or destined to offline peers are dropped rather than dialed through the proxy.
No general ICMP, IPv6 peer routing, subnet routers, discovery broadcast, NAT
traversal or inter-listener routing is included in this first increment.

The data plane checks the authenticated account's assigned source, retains
one registered generation per IPv4 address, uses bounded queues and at most
4096 associations (256 per initiating account), checks account revocation
before enqueue and delivery, drops queued data after generation replacement, and never queues a private frame inside BoringTun without an established session.
TCP state expires after two hours idle (30 seconds after both FINs), UDP after
60 seconds; RST removes the flow. Forwarded packet TTL and IPv4 checksum are
updated. This is an access-control tuple tracker, not a full TCP firewall.
The existing proxy/sniff/MITM/traffic recording pipeline is not used for these
packets; the existing authenticated byte counters still apply. WireGuard
terminates at the trusted server; applications such as Sill should retain
their independent end-to-end TLS authentication.

The existing managed allocation is reused rather than introducing a second address pool. Account IDs can be read from the authenticated `/_bifrost/api/policy/devices` response; it does not return private keys. When exporting the WireGuard profile, the private CIDR is routed to its
WireGuard endpoint before private-address DIRECT routing. Server ACLs remain
authoritative. Existing exports and listeners are unchanged when disabled.
For a mixed HY2/TUIC + WireGuard profile, import the WireGuard peer's settings
as a distinct endpoint and route only 10.77.0.0/24 to it before general private
DIRECT; do not create a second system VPN on iOS. Use an OS-level WireGuard
interface on a Mac that needs to *accept* connections to local applications.
The server does not provision the Mac's OS tunnel or grant application permissions.

ACL configuration is restart-scoped; broken policy storage or an explicit account target of deny also blocks private traffic. Normal proxy exit rules do not select the private path. Account disabling/deletion/rotation
uses the existing account revocation. Use distinct managed device credentials,
keep the gateway management API restricted, and check that local networks do
not overlap the managed address pool. For immediate containment, replace the ACL with an explicit empty rule list and restart the candidate. For rollback, stop the scoped instance and start it afresh without the opt-in variable in its actual service environment (a normal restart may preserve the previous WireGuard environment). Re-export affected client profiles and verify the private-CIDR override is absent; existing internet proxy behavior remains the baseline.

## Validation
- Real BoringTun peers: authenticated TCP SYN/SYN-ACK and UDP reply, wrong port,
  wrong account, spoofed source, unsolicited reverse traffic, ordinary proxy flow.
- Unit checks: invalid config and packet headers, deny-all, offline peer,
  duplicate registration, generation replacement and queued delivery.
- Profile export and account rotation regression.
- Real operating-system WireGuard clients, Sill pairing, public WAN and
  sleep/roaming are separate acceptance steps; do not claim them based on unit tests.

## Compatibility extension under review

The mixed-profile export accepts an explicitly selected managed internet
proxy account and a separate managed WG credential assigned to the same
physical client. Its public proxy and remote rule-feed continue to use the
existing gateway. A userspace WireGuard endpoint carries only the private
CIDR; this works through one configured sing-box TUN rather than two system
VPNs. The two credentials remain independent and are not silently matched
by device name. A standard HY2/TUIC-only proxy client does not yet obtain
a WireGuard virtual address or an authorized L4-to-overlay bridge.

The private gateway reserves 10.77.0.1:53 for authenticated, nonrecursive
IPv4 UDP DNS. Stable names use device-<account-uuid>.bifrost.internal;
an unambiguous simple ASCII display name can also resolve. Only the
authenticated owner or a source with at least one explicit destination
ACL grant may look up a device. Name resolution is not port authorization.
Unknown, ambiguous, and ungranted names are not forwarded to public DNS.
Exports put private DNS before FakeIP/general DNS and intercept unresolved
private domains rather than allowing public/direct fallback. Answers have
a brief TTL; server ACL/revocation still applies after DNS caching.
TCP DNS, IPv6 private names, and a real client compatibility matrix are
not yet verified.

The device API separates the assigned private IP from the observed public
peer IP. WireGuard liveness uses the last authenticated inbound packet or
keepalive and monotonic freshness, not outbound bytes or rules-only TUIC
downloads. A missing passive handshake RTT is unknown, not zero. Reconnect
and endpoint-change counters indicate authenticated traffic resuming;
they do not prove the destination application is reachable.

Multi-gateway HA is a separate implementation stage. See
`design/wireguard-private-ha.md` for the proposed topology, ownership/fencing
and tests. Replicating an independent gateway without authoritative identity
and policy state is not HA. Real SFM/SFI, system interface inbound service
reachability, multi-gateway failover, hot ACL updates, and all-protocol
private destination containment remain acceptance requirements.

Reserved namespace containment: authenticated encrypted ingress now checks
the private IPv4 pool (including mapped IPv6) and private DNS suffix before
normal encrypted routing or sniffing, after host rewrite, and before local
direct dialing of resolved addresses. The reservation latches until process
restart if the WG listener is lost. This rejects unbridged requests; it
does not turn HY2/TUIC/Trojan/SS client credentials into overlay identities.
The remaining unified policy enforcement must cover inspection paths,
ordinary HTTP/SOCKS ingress and upstream gateway resolution as applicable;
none of these should be claimed cross-protocol bridge support.

An explicit revisioned private-identity association now links a managed
proxy credential UUID to a managed WireGuard device UUID. It is never
inferred from the display name, a supplied IP, or a rules-only TUIC
credential. Old databases migrate with no bindings. Listener and credential
generation checks invalidate tokens on detach, rebind, enable/disable,
rotation or deletion; identity association is not a port ACL. The
production cross-protocol TCP/UDP transport must use these tokens and
recheck both endpoints at delivery. The association alone does not make
a proxy-only client a reachable private host.
