# UDP transport listeners

## Contract

A sing-box client can send TCP and UDP to a dedicated Hysteria 2, TUIC v5 or WireGuard port. The server has no dependency on a sing-box process. Each listener is opt-in and independent of the HTTP management address. On startup the server validates credentials and binds all configured sockets before reporting readiness. Restart without the corresponding listen setting to disable an endpoint. Existing upstream schemes and the system network configuration stay unchanged.

## Dispatch

- Hysteria 2 authenticates the HTTP/3 request with the listener password or a named account. Retain the HTTP/3 connection, leaving QUIC DATAGRAM frames to Hysteria. Enabling the HTTP/3 datagram extension can cause a second consumer to discard fragments. TCP connections use bidirectional streams with a status reply.
- TUIC v5 verifies the UUID and TLS exporter token before forwarding. TCP uses bidirectional streams. UDP replies follow the client's datagram or unidirectional stream mode. A dissociate command releases flows for that association.
- Each QUIC listener has a separate persisted CA, automatic leaf renewal, TLS 1.3 with h3, and a Quinn BBR controller. The certificate API exposes public data. Bind identities to policies using the Hysteria account or canonical TUIC UUID.
- BoringTun authenticates one configured WireGuard peer. Only explicitly permitted tunnel source addresses reach the user-space smoltcp stack. The default policy name is `peer`. The stack handles TCP and UDP with MTU 1280. There is no TUN interface, kernel forwarding, cross-peer routing or general ICMP support.
- The authenticated protocol and user select the existing encrypted listener policy. TCP goes through the existing connect and sniff path. Each UDP association keeps separate flows for original destinations, retaining the original address in replies even after a rule rewrite. The routing layer can select an existing upstream. These three new protocols are inbound only.

## Limits and verification

QUIC handshakes and authentication each have a ten-second deadline. Bound each endpoint to 128 sessions, each session to 128 TCP relay tasks and 128 UDP flows. Backpressure uses bounded queues. UDP flows idle out after 90 seconds. At most 32 fragmented packets per session can be in progress, with a five-second lifetime and a 65507-byte reassembled payload limit.

Validate startup failures, protocol framing, reassembly, WireGuard source filtering and real relay traffic with Rust tests. Run [the independent client matrix](../human_tests/udp-endpoints.md) to check authentication, CA fingerprints, rule rewrites, fragmented datagrams and both TUIC modes. Local interoperability does not measure a public network path.

See the [server and client configuration](../docs-en/rules/proxy-setup.md) and the [Hysteria 2](https://v2.hysteria.network/docs/developers/Protocol/) and [TUIC v5](https://github.com/tuic-protocol/tuic/blob/master/SPEC.md) specifications.
