# Private service directory (first increment)

This is opt-in service advertising within an initialized, enabled, single-gateway
managed WireGuard private network. It does not itself grant access or discover
arbitrary hosts/services. No new listener, raw multicast, scanning, or DNS recursion.

The existing protected administration route
`/_bifrost/api/policy/private-services` accepts GET (admin lease view), and
POST with exact fields: `action` publish/withdraw, canonical managed WireGuard
`device_id`, `service` (1–32 lowercase ASCII letters/digits/hyphens, starting
with a letter and ending with letter/digit), `transport` tcp/udp, nonzero
`port`, and publish `ttl_seconds` (5–300). No arbitrary address or metadata.
Use existing origin, authentication and CSRF protection. At most 256 leases
globally and 8 per owner; new port replaces previous same owner/service/transport.
Withdrawal names the exact record. Leases are RAM-only; restart, successful
policy disable, or uncertain policy storage clears ads. Explicit renewal is
required, no implicit scan or health probe.

A direct authenticated WireGuard device can request an exact SRV type at
`_<service>._<transport>.services.bifrost.internal.` through existing private
UDP DNS. At most four records are returned, only where owner and requester
generations still match and the exact directional destination-port ACL
authorizes them. Stable device UUID private DNS targets, TTL up to five seconds.
Unauthorized and unregistered same queries get identical empty NXDomain,
while malformed/invalid identity requests may drop. No public fallback.
Actual TCP/UDP access remains independently governed by the ACL. Directory
responses are constructed and immediately sent under the live guards,
not queued in any cross-protocol bridge. Ordinary private A resolution
unchanged. Proxy-only bridge and HA service discovery remain out of scope.

This is unicast SRV, not Bonjour. Existing private-enabled direct WireGuard
and mixed profiles already route the private suffix; no assertion of stock
SFM/Sill automatic browsing or client interface changes. No Sill fork or
production modifications. Live client UI, reconnect, pairing/TLS and
revocation require separate device acceptance before claiming Sill compatibility.
