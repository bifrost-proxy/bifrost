# Native private network client

The local `vpn` command owns a single ephemeral layer-3 adapter. The existing `start --vpn` listeners and the gateway policy remain independent. A client consumes a managed direct WireGuard endpoint from a local BPF and ignores all internet routes and proxy credentials. A detour has different transport semantics and must be rejected. Imported profiles use a private directory with no overwrite and never appear in the dashboard.

BoringTun handles the session over connected UDP. The adapter receives a managed IPv4 address, prefix 24 and MTU 1280. macOS uses utun, Linux uses TUN and Windows uses an adjacent Wintun DLL. The client checks for address conflicts and verifies the selected source address before use. Closing the adapter releases the route. Neither the default route nor global DNS changes. While reconnecting the adapter stays up and traffic can only enter the encrypted link. Drop frames with unexpected addresses, fragments and protocols. An explicit port list limits inbound requests to those ports plus the gateway grant. Without a local list the receiver accepts new requests only from peers with a current, explicit full grant. Outbound-only mode keeps return flows and denies all new requests. Hosts must bind the private IP or a suitable wildcard address and enforce their own firewall.

Private DNS queries travel inside the encrypted session. Service records are short-lived, filtered by the existing gateway and resolved to individual private addresses. Peer observations are scoped to this client. A diagnostic probe uses the same handshake and DNS code without creating an interface. Running two copies of an identity can move its WireGuard session. Use a dedicated identity.

The optional desktop dashboard runs on loopback and controls the single selected profile. A random per-process capability stays in a private state file and browser fragment. Requests must match the listener and authorization header. No file paths, credentials or arbitrary host commands pass through this surface. The CLI and dashboard share lifecycle and statistics. For unattended use the foreground client can be supervised by the OS.

Tests cover parser rejection, both packet directions, private directory changes, two real BoringTun peers, a managed Bifrost listener, desktop controls and adapter setup on disposable platform runners. No deployment or automatic startup installation belongs to the build.

## Mutual grants and discovery

The direct client queries `_peers.bifrost.internal.` (IN TXT) over its authenticated WireGuard connection to 10.77.0.1. Only the single-gateway managed policy publishes this record. It contains three binary strings, the version `BF1` and two lists of last octets for online full-access peers and peers visible by ordinary directional grants. A device cannot be in both lists. No addresses outside the managed /24, self, duplicates or unknown encodings are accepted. Refresh every four seconds and expire within eight seconds. Reconnect clears grants. A missing or invalid record cannot open ports. The gateway independently checks each packet and fences revocations immediately, even before a cached directory entry expires.

The client also validates IPv4 Echo checksums and matches replies against outstanding requests. An explicit port restriction or outbound-only mode still allows responses to locally initiated ping. Application discovery uses the separate, existing service registry. A mutual grant never advertises a service or changes the system firewall.

### DNS loss recovery

During each four-second lookup, retry only outstanding DNS questions after intervals of 500, 1000 and 1500 ms. This includes SRV targets and follow-up A lookups. Reuse the serialized packet inside a fresh WireGuard frame. The first matching valid response (including a negative answer) consumes the transaction. End retries at round replacement or disconnect. Each round permits 17 service/address retries and independently reserves 3 retries for the single peer question. Measure peer grant expiry from the first request, so a delayed response cannot prolong the grant. A retry never extends cached service lifetime.
