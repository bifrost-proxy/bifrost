# Encrypted egress and native VPN policy lifecycle

A listener may already forward to a named encrypted node. To build A → B, bind
a user on A to the named B exit. For a longer chain use a separate service
identity on B with its own fixed exit. Do not distribute B's credentials to
A's users. Validate the entire topology before publishing from the last hop
backwards. Independent servers cannot detect cycles in each other's policies.

A server-side weighted group maps each new route decision to a single exit.
Each policy publication owns its own counters. Previews must never consume
turns. Zero weight removes a node from new decisions. If all are drained,
deny traffic. Never reinterpret a pool as permission to route directly.
A client export references the ingress, never the server pool credentials.

On the native client, preserve outbound identities through policy compilation.
Resolve group references before opening the adapter. Keep subscriptions tied
to their authenticated gateway. The running session owns its update worker.
Startup and first connect share one initial load. Manual and lifecycle events
wake the worker without reinstalling routes. Publish only a complete snapshot.
A request arriving after a configuration change must not be lost behind an
old in-flight download. On failure retain the last working policy.

Verification covers isolated loopback relays, group validation and selection,
authorization, manual refresh, stale updates, reconnection and single-node
compatibility. Host VPN and production services are outside test scope.

## Native path selection

The client compiles references to stable indices and rejects duplicate tags,
missing references, cycles, more than 256 outbounds or a path deeper than 16.
A selector starts with its default or first member. An active URL test measures
HTTP success through each candidate in batches of up to eight and keeps the
current selection within the configured tolerance. This is a TCP measurement,
not a separate UDP quality score. Group changes preserve established flows
unless the group requests interruption. Disabling an encrypted hop interrupts
its routes, including a WireGuard detour. A failed proxy path does not imply
permission to dial directly.

For a client-owned chain, add `"detour": "A"` to outbound B, then route to B.
A caller can select B or a group containing B. Preflight resolves the hosts
before installing routes. The client caches transports by concrete path.
Inner QUIC endpoints use a bounded virtual datagram socket over the outer
transport. A direct node has no encrypted hops. The CLI preview reports the
client's configured path in forwarding order. It cannot infer any extra hops
that an independently managed gateway applies.

## Server policy

With existing named nodes east and west, the following entry belongs under
`groups` in the published gateway policy.

```json
{
  "id": "exits",
  "mode": "weighted",
  "options": ["east", "west"],
  "default": "east",
  "weights": { "east": 3, "west": 2 }
}
```

Bind an account to `exits`, or use a route referencing it under automatic
policy. The default field remains required for document compatibility. Pool
membership is limited to 128 named encrypted nodes. Missing weights mean one.
A group in `least` mode minimizes (open + pending + 1) / weight and rotates
ties. An `affinity` group uses weighted rendezvous by protocol and account.
A pool's reservation lives through the encrypted stream or UDP worker.
Subsequent datagrams reuse the reservation only after checking the current
policy and group. On upstream failure feedback, exclude the node from new
assignments for 15 seconds. This is passive feedback, with no active server
probe or automatic replay of partially sent traffic. Counters are per process
and per published policy, not cluster-wide. Client URL tests are separate.

## Refresh lifecycle

The initial load finishes before adapter installation. Offline import,
opening Toolbox, and an idle manager without a selected connection perform
no subscription downloads. A managed restart runs initial load again.
Foreground reconnect, changing an eligible rule, switching a selector and
enabling or disabling a gateway wake the same worker. Repeated identical
settings are no-ops. Rule rejection and private inbound ACLs are locked.
Manual requests coalesce while work is pending or running. A newer state
change invalidates the in-flight result and queues the latest generation.
A failed update retains the previous snapshot. The enabled flags still
take effect. The automatic refresh waits 900 seconds after the last attempt.

Explicit `http_client` references resolve through their own detour.
Credential-bearing feeds cannot silently fall back to a different account.
The UI reports requested intervals separately from the fixed interval.
Rule and node overrides belong to one session, with no saved profile rewrite.
The version counter measures successful loads, including identical content.

This implementation covers the existing supported Bifrost feeds and DNS
transports. It does not add arbitrary remote rule sources, more proxy protocols,
scripts, extension execution, durable cross-session overrides or arbitrary
sing-box configuration compatibility.

## Compatibility and session changes

A rule-feed HTTP client may explicitly request version 2. HTTPS uses ALPN to
negotiate HTTP/2 or HTTP/1.1. The local cleartext rules service uses HTTP/1.1.
Other explicit versions remain unsupported. FakeIP must be selected by a DNS
rule with a real fallback resolver.

For direct Shadowsocks and Trojan UDP replies, return the requested socket
address after a destination rewrite. Named requests keep the resolved IP and
the original port. A Trojan association rejects ambiguous reverse mappings.

A zero weight drains new requests without terminating existing TCP streams.
Publishing an explicit account deny closes pooled TCP streams for that
protocol and user, including streams opened before the drain. This guarantee
does not cover arbitrary edits to domain rules or existing direct connections.

## UDP flow pressure and TUN ownership

A HY2 session does not notify the gateway when a client stops using a UDP
association. Each connection defaults to 128 flows. A server may set
`BIFROST_HY2_UDP_FLOWS` to 8–512. Missing or invalid values use 128.
At capacity, the gateway can retire the oldest association with exactly one
request and one forwarded reply. Multiple requests or replies, unanswered
requests and private overlay flows stay protected until normal expiration.
This is a heuristic. A later packet on a retired association may receive
a new upstream source port. Replies queued by an old task are discarded
on tuple reuse. TUIC and WireGuard retain their existing limits. QUIC details
report active flows, reclaims, capacity drops and queue overflow separately.

A TUN inbound defines one IPv4 and optionally one IPv6 interface address,
an optional OS-compatible name, and an MTU between 1280 and 65535. Up to
16 non-overlapping adapters share the egress policy and run separate IP
stacks. A profile with no explicit TUN keeps the built-in adapter and routes.
In combined mode the first adapter also owns the managed private IPv4 address.
WireGuard accepts an endpoint MTU from 1280 through 1420, defaulting to
1280. An explicit TUN MTU configures the shared OS interface. The WireGuard
packet filter also applies the endpoint limit in both directions. With
no explicit TUN, the interface inherits the endpoint MTU. The optional
peer `pre_shared_key` must be a nonzero base64-encoded 32-byte key and
is passed to BoringTun for every handshake. It is never sent to the
management API or printed by profile validation.

With auto_route enabled, install the requested prefixes minus exclusions,
or the configured address families when no prefixes were specified.
Represent a full default by two /1 routes to preserve the system default.
The first adapter owns identical prefixes. Distinct prefixes use ordinary
longest-prefix routing. With auto_route disabled, only connected routes are
created by the OS. The strict routing and system TCP options below have additional platform requirements. Failed setup or shutdown
releases only the routes successfully installed by this session.

## Native matching and DNS resolver selection

A destination carries the TUN source IP, destination socket, network, DNS
name and, when available, a bounded HTTP or TLS hint. Domain alternatives
and IP prefixes form one destination group. Exact ports and inclusive
ranges form one port group. Match source prefixes, address family and
protocol independently. Compile regexes before installing routes.
A route-options override changes the destination for subsequent rules and
the upstream socket. The original client tuple still identifies replies.

An explicit empty outbound array or an all-direct list can run in profile
mode. Neither an invalid encrypted node nor a failed gateway preflight can
turn a profile into a direct session. A direct session requires local rule
sets and cannot rely on private DNS or FakeIP.

DNS supports static records, REFUSED, UDP, TCP, DNS over TLS and DNS over
HTTPS. A missing static name falls through to later rules. A DoH endpoint
may use a local bootstrap resolver before adapter creation. TLS verifies
the configured name against public roots or an explicit PEM trust store.
A failed handshake never downgrades to plaintext. The supported IPv4
FakeIP pool allocates from 198.19.0.0/16 for that prefix and its existing
198.18.0.0/15 parent. Other custom pools remain unsupported.

Native DNS also accepts IP-based DoQ (`quic`, port 853) and HTTP/3
(`h3`, port 443, same bootstrap and path rules as DoH). Both use the
configured trust store and SNI without fallback. DoQ carries one
length-prefixed DNS message per bidirectional stream with a zero ID.
Check the length, wire ID and FIN before restoring the caller ID. HTTP/3
requires a 200 DNS message response and limits the body to 65535 bytes.
Profile mode binds the socket to the original uplink. Global mode and
HTTP/3 detours send datagrams through the selected proxy transport.
Each exchange owns its QUIC connection and shares the DNS timeout.

For TUIC, the optional outbound `congestion_control` selects `bbr`,
`cubic`, or `new_reno` for that hop's Quinn transport. Omitting it keeps
the existing Bifrost tuning. The connection pool already includes tuning
in its identity. Unknown controllers and use on unrelated protocols fail
import. A TUIC controller does not enable early data.

A route `resolve` action continues at the next rule after looking up the
domain using the requested DNS server or the DNS policy. Without a domain
there is nothing to resolve. A and AAAA lookups follow the original
address family. Only the first usable result participates in subsequent
CIDR matching. A sniffed host never replaces a real destination IP.
A synthetic destination needs a non-synthetic answer before direct use.
A missing reference, timeout, or unusable answer fails closed. The
managed private DNS path remains separate. Preview follows the same
resolution steps and reports the address used for matching.

## Foreground client in Toolbox

A personal `vpn connect` process owns the adapter independently of the
manager. When its session lock is held and a local endpoint exists, Toolbox
and `vpn state` query that session directly. The result has `foreground`
and `running` set to true and a null selection. The saved selection belongs
to the manager and may refer to another profile. The current session accepts
rule operations, reconnect and disconnect. Disconnect before changing
profiles. An unlocked descriptor alone cannot mark a session active.
The system service continues to use its own manager and store.

## Native sing-box compatibility

Keep parsing and execution together. A binary remote rule set is fetched over
the selected authenticated proxy, with WebPKI validation and no redirects.
Decode the complete bounded payload before publishing. Support a union of
default domain, keyword, regex and destination range rules. Unknown or
inverted rules fail the update and preserve the active policy.

An explicit loopback HTTP, SOCKS or mixed listener is a local client entry
point. An inbound-only profile must never acquire the system routes. Use the
same live policy, path selection, and interruption logic as TUN traffic.
Bind all requested listeners before reporting a running session. Reject
non-loopback binds, duplicate credentials and conflicting addresses. HTTP
Basic and SOCKS5 username/password negotiation run before outbound selection.
Inbound route selectors are checked against configured listener tags. Keep
the existing WireGuard ACL parser separate from these selectors.

For HY2, TUIC and Trojan, validate optional SHA-256 public key pins after
certificate and name checks and before gateway authentication. Include pins
in QUIC pool identity. Trojan WebSocket upgrades an already verified TLS
stream. Reject failed upgrades and non-binary traffic. Keep both halves of
the connection owned by the flow so cancellation closes the tunnel.

### Process rules

Only profiles with process_name route rules request a socket owner. Match
the original TCP tuple or UDP source before address rewriting. For a local
proxy, use the TCP connection that negotiated the request or UDP association.
Resolve a unique process and compare the executable basename. Missing or
ambiguous ownership fails closed. Process names are routing hints and must
never replace authentication. DNS rules and downloaded sets cannot request
process inspection. Bound concurrent blocking lookups and never cache an
owner across port reuse.

### Optional Clash HTTP controller

The public/profile session owns an optional loopback listener configured by
`experimental.clash_api.external_controller`. It shares the route graph and
flow journal with CLI and managed sessions. Worker tasks inherit the journal
explicitly. Viewing active connections must preserve closed entries until the
traffic store consumes them. The counter stream emits one NDJSON object per
second. It ends on disconnect or after five minutes and can be reopened.

Only the exact loopback Host is accepted. Requests carrying Origin, Sec-Fetch-Site
or Upgrade are denied. With a secret, all requests require a Bearer token.
Without one, local processes can read metadata, but cannot change the selector
or initiate network probes. Bound concurrent connections, header time and
request sizes. This subset does not serve a dashboard, support WebSockets,
replace profiles or operate the private-only WireGuard session.

### Native QUIC transport options

Keep the logical QUIC peer stable while a datagram adapter maps its packets
to HY2 port aliases. Accept only the resolved server IP and configured ports.
Keep normal uplink pinning, TLS authentication, and the single UDP dispatcher.
Apply Salamander to individual QUIC datagrams after segmentation. Discard
malformed packets without exposing them to Quinn. The 8-byte envelope is
outside QUIC's payload budget. An encrypted parent with a fixed destination
may carry Salamander, but cannot carry a rotating port set. Reject that
combination before installing routes.

The pool identity includes the wire options without retaining the raw secret
in the key. TUIC resumption state belongs to one immutable client. Only send
a replay-safe heartbeat before handshake confirmation. Application bytes and
the exporter-based authentication frame wait for confirmation and pin checks.
No replay of connection requests or UDP payloads on early-data rejection.

### Native stream framing

A Trojan node with default multiplexing opens the sing-mux reserved destination
over its existing authenticated stream. One h2 session per resolved client
carries independent CONNECT streams with per-stream destination and response
framing. TCP uses flow control. Each UDP association has a dedicated stream
with length-prefixed datagrams. Losing the session fails existing streams and
new calls reconnect. Never retry transmitted application bytes.

Shadowsocks obfs-local HTTP is a built-in TCP framing option. It wraps the
first encrypted write, bounds and consumes the response header, and keeps
subsequent bytes intact. UDP continues to use normal Shadowsocks. Profile
input cannot name an executable. Reject other plugins, unknown options,
unsupported multiplexers, and invalid combinations.

### WireGuard interface and peer prefixes

A local private IPv4 /32 can sit outside the managed peer prefix. Keep
10.77.0.0/24 as the default destination network and 10.77.0.1 as its
DNS server. Reject an overlapping local interface or explicit TUN inbound.
Install the peer route only after checking the dedicated interface address.
Check OS source selection for DNS and a second destination before publishing
the session. Hold the route guard through reconnects and drop it on setup
failure or shutdown. Continue to check both packet addresses against the
configured local IP and the managed peer scope. The server must support
this return address independently of the client.

The first peer owns the directory, service authorization, and managed DNS.
An extended profile is direct-only. Pin each resolved outer socket to its
pre-TUN uplink. Install additional private routes on the dedicated device
and use the same longest-prefix lookup on outbound destinations and
authenticated inbound sources. Reject duplicate keys, identical prefixes,
and additional networks overlapping the managed network or the local IP.
Each worker retains its own bounded queue, handshake, return-flow state and
retry clock. Only the primary worker updates directory status. Secondary
peers cannot initiate inbound sessions. The primary IPv4 wildcard requires
explicit global mode, installs two temporary /1 routes, and leaves IPv6 alone.
Reject managed sync for these layouts so a snapshot cannot change route ownership.

### System TCP and strict routes

An IPv4 system stack reserves a spare address on the TUN subnet. Translate
outgoing TCP tuples to that address and a port mapped to a listener on the
adapter. Restore the source and destination on the way back and recompute
both checksums. Bound the table to 1024 slots, retaining active relays and
reclaiming inactive mappings after two minutes under pressure. The same
policy, metering and UDP relay paths serve both stacks. Windows Firewall
needs an inbound rule for the reflected SYN. Scope it to the executable,
interface, address pair and local TCP port in ActiveStore. The built-in
PowerShell process removes its own unique rule on stdin EOF.

Strict routing is limited to a single auto-routed adapter. Without an IPv6
address, route both IPv6 halves to that adapter and discard those packets.
On macOS the kernel needs an IPv6 address on the route interface. Assign
and verify a temporary fd77:bf::2/128 on the utun device in this case only.
Keep the configured IPv6 address absent in packet policy. Treat a diagnostic
on stderr from Darwin route(8) as a setup failure even on exit code zero
and unwind previously installed routes.
More-specific OS routes can still win. Windows also owns a dynamic WFP
session blocking off-adapter connections to port 53 for both families.
Closing the session releases its filters, including after setup errors.

### Encrypted ClientHello

Read an inline ECHConfigList or select the lowest-priority-number usable
HTTPS service record through the system resolver before installing routes.
Use the same ECH configuration with rustls on TLS and QUIC. Include its
wire bytes in the QUIC pool identity. Reuse a prepared lookup only for the
same query during live reload. Require a fresh session for a changed query.
Never retry an ECH rejection without ECH. Browser fingerprint emulation
and disabled certificate validation remain explicit import errors.
