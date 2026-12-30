# WireGuard private network (opt-in)

The existing WireGuard endpoint terminates each peer's traffic into the TCP/UDP
proxy. It now optionally routes managed accounts' IPv4 packets to other
authenticated peers on the same listener. A fresh, unreserved store is disabled
by default. For first initialization, the operator supplies an explicit
`BIFROST_WIREGUARD_PRIVATE_NETWORK_ACL` startup seed as a JSON object with a
`rules` array; an empty array reserves the managed private namespace without
any grants. Subsequent single-gateway startup loads the persisted policy, not
the environment seed. The managed allocation is reserved for private routing;
the bootstrap account is not a managed member.

Each legacy seed rule binds a source account UUID to a destination account UUID and exact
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

A burst can arrive while the destination is encrypting earlier packets.
Both the managed peer ingress queue on a mesh-capable listener and the registered
destination queue hold up to 2048 packets. The old 512/128 split lost runs
of consecutive segments and could trigger repeated TCP retransmission
timeouts. The shared UDP reader never waits for a peer. Bootstrap peers keep
512 slots. After 512 queued datagrams, private ingress admits only datagrams
up to 1500 bytes, limiting extra pre-authentication payload to 2.25 MiB per
peer. The 1280-byte inner MTU bounds the destination queue to 2.5 MiB of
IP data, excluding metadata. Slots are populated on demand. Both stages
drop new arrivals at saturation. Queue admission does not bypass policy,
generation or revocation checks.

On a direct native WireGuard connection, the client requests a 4 MiB
UDP receive buffer if the default is smaller. This absorbs a burst while
the adapter writer is busy. The request is per socket and best effort.
Kernel caps or refusal do not prevent connection.

Established TCP entries expire after two hours idle. Unanswered SYNs and
entries with FINs in both directions expire after 30 seconds. At capacity,
the gateway can reuse the least recently active entry with both FINs after
successfully queuing an authorized replacement. At the initiating account's
limit, only that account's closed entries qualify. Half-closed and unanswered
connections retain their slots. UDP expires after 60 seconds. RST removes the flow. Forwarded packet TTL and IPv4 checksum are
updated. This is an access-control tuple tracker, not a full TCP firewall.
The existing proxy/sniff/MITM/traffic recording pipeline is not used for these
packets; the existing authenticated byte counters still apply. WireGuard
terminates at the trusted server; applications such as Sill should retain
their independent end-to-end TLS authentication.

The existing managed allocation is reused rather than introducing a second address pool. Account IDs can be read from the authenticated `/_bifrost/api/policy/devices` response; it does not return private keys. When exporting the WireGuard profile, the private CIDR is routed to its
WireGuard endpoint before private-address DIRECT routing. Server ACLs remain
authoritative. On an unreserved instance, existing exports and listeners remain
unchanged. After initialization, disabling private grants preserves the reserved
namespace rather than making it ordinary proxy or direct traffic.
For a mixed HY2/TUIC + WireGuard profile, import the WireGuard peer's settings
as a distinct endpoint and route only 10.77.0.0/24 to it before general private
DIRECT; do not create a second system VPN on iOS. Use an OS-level WireGuard
interface on a Mac that needs to *accept* connections to local applications.
The server does not provision the Mac's OS tunnel or grant application permissions.

Live ACL configuration for an initialized single gateway uses the revisioned
management policy below. Broken policy storage or an explicit account target
of deny also blocks private traffic. Normal proxy exit rules do not select the
private path. Account disabling/deletion/rotation uses existing account
revocation. Use distinct managed credentials and restrict the administration
endpoint. For immediate containment, disable private access through the same
WebUI/CLI/API policy and confirm the acknowledged effective status and denial
of private connections. For a deny-all replacement, submit an explicit empty
rule and group list with the current revision. Removing or changing the
startup environment variable and restarting does not replace a saved policy.
The reservation and saved disabled policy survive restart. Verify ordinary
proxy traffic remains available and never remove client routing safeguards as
an access-control rollback. For an isolated candidate that must be stopped,
stop only that candidate. HA policy transitions are coordinated separately.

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
direct dialing of resolved addresses. After initialization the persisted namespace reservation keeps private
destinations fail-closed, including listener loss and process restart. This rejects unbridged requests; it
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

## Live private policy management

The private policy is independent of internet exit selection. A device identity
is the managed WireGuard account UUID. When a proxy credential is explicitly
bound to a device, Hysteria2, TUIC, Trojan and Shadowsocks reuse the same private
authorization rather than maintaining separate port policies. A proxy-only
client remains an initiating client, not an inbound IP endpoint. A mixed
profile combines any one of those proxy protocols with a WireGuard endpoint
on a single system tunnel; accepting a local service requires an OS interface
that actually delivers incoming packets.

For a capable single-gateway runtime, the authenticated administration endpoint
`GET /_bifrost/api/policy/private-network` reports the persisted policy,
revision, listener availability, HA mode, and whether hot updates are supported
and currently effective. The corresponding POST replaces the complete policy
with its expected `revision`, `enabled`, `rules`, and `groups`. Account IDs
must denote managed private identities; group membership alone grants nothing.
The optional boolean `full` on an exact pair or a mutual group authorizes
bidirectional TCP and UDP on nonzero ports and IPv4 Echo. This flag is
exclusive with nonempty port lists in the same grant and defaults to false.
Otherwise a group can explicitly enable mutual access on selected ports.
Legacy seed rules and HA policy do not gain this mode. Removing a member
clears both mutual and full flags when fewer than two members remain.
Echo requests and replies must have code zero and valid checksums. Match the
identifier and sequence within the existing generation and revision fences,
then remove state on a matching reply. Other private traffic is denied. An empty policy never grants access.

Use the Private Network panel under Devices & Accounts, or
`bifrost policy private-network show` to view the current revision.
`bifrost policy private-network apply <file> --revision <revision>` submits a
complete JSON policy with `enabled`, `rules`, and `groups`.
`bifrost policy private-network enable --revision <revision>` and
`disable --revision <revision>` preserve the configured grants, changing only
whether they are effective. The operator must review a new revision after a
conflict rather than automatically overwriting it. The WebUI similarly
separates a local draft from the server's acknowledged effective policy.

The startup ACL environment variable is a backwards-compatible initial seed,
not an override of an existing persisted policy. Initial namespace reservation
must occur before the server accepts ordinary connections (an opt-in startup
seed with no grants is safe); an unreserved live instance cannot guarantee
revocation of already admitted ordinary flows and rejects first hot activation.
Once initialized, enable/disable and policy replacements do not require restart.
Once private namespace
reservation has been recorded, it remains a fail-closed boundary across
disablement and restart. Policy replacement is revisioned and durable before
acknowledgement; all prior private flow authorizations become obsolete, so
existing connections may need to reconnect. Client profile changes are still
required if the client did not already route the private CIDR to WireGuard.
Host firewalls, service bind addresses, and application authentication remain
independent. The gateway never exposes application ports on the public
interface merely because a private policy is enabled.

HA configuration is not a single-instance transactional store. Live policy
mutation is not offered in that mode until the shared authority can publish
and fence revisions. Read-only status must not be presented as successful hot
application. This boundary does not remove the existing offline HA operator
procedure or relax its authorization checks.

## Paired devices

A managed proxy device can own one WireGuard endpoint. The proxy UUID is the
stable management handle. The private UUID is the canonical ACL member.
`devices.json` stores an optional `pairs` map from the former to the latter,
plus the assigned address, transport choice and local receiver ports. Legacy
accounts and explicit proxy-only bindings retain their behavior. Pairing never
implicitly authorizes a proxy credential to impersonate a WireGuard peer.

The revision-checked devices endpoint accepts an optional `network` object on
create or edit. Omitting it preserves existing pairing. A supplied object
replaces the receiver settings. An IP is optional at initial allocation and
immutable thereafter. The listener's reserved addresses and every occupied
address are excluded. Device list responses include `pair` and `private_ip`
on the owner and `owner_id` on the WireGuard row. The private policy editor
continues to select that row by UUID. Creating a device returns `created_id`
so callers can export safely even when names repeat.

The writer serializes both credentials in one atomic file replacement.
Disable, enable, rotate and delete publish both account generations together.
Deleting a pair removes its directional rules and group membership, turns off
mutual access for undersized groups and advances the policy revision if needed.
An HA authority that forbids policy edits rejects such deletions. The
existing private-policy API remains the authority for live ACL changes.

Export reuses the mixed sing-box profile. The peer accepts only
`10.77.0.0/24`. Optional proxy transport addresses the gateway's loopback
WireGuard listener via the existing encrypted outbound. Incoming traffic on
the private endpoint is restricted to the selected protocol and ports on
loopback, with all other private inbound traffic rejected before LAN shortcuts.
Changing a downloaded profile requires reimporting it. Enforce revocation
at the gateway even if a client retains an older file. No device grants
access by default.

The loopback integration test in
`e2e-tests/tests/test_managed_devices.py` checks both native files before
replacing only OS-dependent inputs/cache for unprivileged traffic checks.
The WebUI regression in `web/tests/ui/managed-devices.spec.ts` uses an
isolated VPN backend.
