# UDP transport listeners

## Contract

A sing-box client can send TCP and UDP to a dedicated Hysteria 2, TUIC v5 or WireGuard port. The server has no dependency on a sing-box process. Each listener is opt-in and independent of the HTTP management address. On startup the server validates credentials and binds all configured sockets before reporting readiness. Restart without the corresponding listen setting to disable an endpoint. Existing upstream schemes and the system network configuration stay unchanged.

## Dispatch

- Hysteria 2 authenticates the HTTP/3 request with the listener password or a named account. Retain the HTTP/3 connection, leaving QUIC DATAGRAM frames to Hysteria. Enabling the HTTP/3 datagram extension can cause a second consumer to discard fragments. TCP connections use bidirectional streams with a status reply.
- TUIC v5 verifies the UUID and TLS exporter token before forwarding. TCP uses bidirectional streams. UDP replies follow the client's datagram or unidirectional stream mode. A dissociate command releases flows for that association.
- Each QUIC listener has a separate persisted CA, automatic leaf renewal, TLS 1.3 with h3, and a Quinn BBR controller. The certificate API exposes public data. Bind identities to policies using the Hysteria account or canonical TUIC UUID.
- BoringTun authenticates one configured WireGuard peer. Only explicitly permitted tunnel source addresses reach the user-space smoltcp stack. The default policy name is `peer`. The stack handles TCP and UDP with MTU 1280. There is no TUN interface, kernel forwarding, cross-peer routing or general ICMP support.
- The authenticated protocol and user select the existing encrypted listener policy. TCP goes through the existing connect and sniff path. Each UDP association keeps separate flows for original destinations, retaining the original address in replies even after a rule rewrite. The routing layer can select an existing upstream. These three new protocols are inbound only.

See [managed listeners and shared inspection](vpn-listeners.md) for the combined startup profile, port changes and HTTP processing after authentication. With inspection disabled the listeners retain the original relay path.

## Hysteria 2 TCP status

Each authenticated TCP stream gets one final status. With HTTP inspection disabled, a request with a domain, an explicit IP decision, or an IP whose route is independent of the application hostname can connect immediately. An unavailable selection or required subscription remains a refusal. For relayed traffic, send success only after the selected connection opens. For an inspected request, the selected endpoint is the local HTTP handler. It can generate a response without an upstream connection. On failure send an error and finish that stream. Other streams and UDP remain available.

For IP requests with sniffing enabled, the CLI records whether the active rules in that publication can select a host rewrite or proxy, including a PAC or selected exit. Automatic device policies can also use a name. Unknown resolvers retain the bounded read. If a name can affect the route, allow a pipelined HTTP Host or TLS SNI within the existing window of 500 ms for standard ports or 100 ms for the first byte on other enabled ports, with 500 ms total. Recheck IP priority and active policies before dialing. Replay any buffered bytes once after success, including a partial prefix that yielded no name.

Inspection uses the same bounded lookahead for early application data. A client waiting for status before sending any bytes stays on the relay path. A waiting client cannot supply a name following success to choose the upstream for that same status. A name is a hint, and the sniff switch does not make one mandatory. When no hint is available, apply the original IP decision including any mandatory subscription, device binding or unavailable exit. Do not treat the presence of an unrelated hostname rule as a denial. Late HTTP Host and TLS SNI never reroute an established stream. To enforce a particular exit for all requests, cover IP destinations or bind the device as well. To use hostname rules with a waiting client, include the destination name in TCPRequest.

## Limits and verification

QUIC handshakes and authentication each have a ten-second deadline. Bound each endpoint to 128 sessions, each session to 128 TCP relay tasks and 128 UDP flows. Backpressure uses bounded queues. UDP flows idle out after 90 seconds. At most 32 fragmented packets per session can be in progress, with a five-second lifetime and a 65507-byte reassembled payload limit.

Validate startup failures, protocol framing, reassembly, WireGuard source filtering and real relay traffic with Rust tests. Run [the independent client matrix](../human_tests/udp-endpoints.md) to check authentication, CA fingerprints, rule rewrites, fragmented datagrams and both TUIC modes. Local interoperability does not measure a public network path.

See the [server and client configuration](../docs-en/rules/proxy-setup.md) and the [Hysteria 2](https://v2.hysteria.network/docs/developers/Protocol/) and [TUIC v5](https://github.com/tuic-protocol/tuic/blob/master/SPEC.md) specifications.
