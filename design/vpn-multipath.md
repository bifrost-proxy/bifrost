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
