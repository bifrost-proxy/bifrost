# Managed listeners and shared inspection

## Startup and changes

`start --vpn` opts in to six authenticated listeners. `start --https [PORT]` manages only the HTTPS proxy. Plain starts preserve the environment-driven behavior. The main listener defaults to loopback in managed mode. Its address is independent of `--vpn-bind`. No system proxy change or local trust installation is required.

The optional `[vpn]` table in config.toml holds ports, bind address and server name. Explicit arguments override saved values. The bare flags reuse the saved values on startup. Runtime metadata carries the mode across a daemon restart. Bootstrap credentials live in a separate private file created atomically. Explicit credentials take precedence. The settings API never returns that file or modifies listener authentication. Transport roots use the existing per-protocol CA directories.

A single supervisor owns the accept loops. The settings API compares the caller's expected port set with the active set and serializes updates. The supervisor prebinds every changed socket, refreshes staged certificate metadata, persists via ConfigManager and replaces the affected loops. A failed bind or save drops the staged sockets. Sessions on changed listeners can close. Others stay live. Swapping ports that require releasing a live socket first needs a temporary unused port. Changing the main admin port with extra listeners requires a restart.

## QUIC tunnel transport

Each Hysteria 2 or TUIC listener takes its own snapshot from `[vpn.quic.hysteria2]` or `[vpn.quic.tuic]` on a new handshake. The listener reuses its Quinn server configuration until this snapshot changes. Existing connections retain their controller and recovery settings. Neither the stream relay nor the datagram path reads the configuration manager. The [configuration reference](../docs-en/rules/proxy-setup.md) lists the defaults and limits. In automatic mode Quinn starts with BBR. When a packet in the first flight is acknowledged within the configured threshold (5 ms by default), the connection adopts Cubic before processing that ACK. Quinn updates its RTT estimator later in the same batch, so use the packet's elapsed time. An earlier congestion signal or slower ACK keeps BBR. There is no repeated switching or congestion state reset. Explicit BBR, Cubic and NewReno selections bypass this decision. Loss detection uses Quinn's packet, time and persistent congestion thresholds. QUIC stream recovery leaves unreliable datagrams unchanged.

`GET /_bifrost/api/config/vpn/quic` returns both snapshots without credentials. A PUT checks the client's previous snapshot for the selected protocol, validates a partial update and checks the stored pair again under the configuration write lock. A stale write fails with 409. The file is saved before publication. Rebinding ports changes only ports so that an intervening tuning update survives. Run the [live configuration test](../e2e-tests/tests/test_quic_tuning.py) with the client and candidate paths below.

### QUIC real-time connection metrics

`GET /_bifrost/api/config/vpn/quic/connections` (paginated, filterable by `role=inbound|upstream`, `protocol=hysteria2|tuic`, `include_closed`) and `GET /_bifrost/api/config/vpn/quic/connections/{id}` expose per-connection, per-direction QUIC telemetry under the standard admin auth gate. `DELETE /_bifrost/api/config/vpn/quic/connections/{id}/sampling` immediately releases detail time-series buffers when the detail drawer closes.

- **Identifiers & sanitization**: Connections receive process-local anonymous IDs (`qc-000001`), role (`inbound` / `upstream`), protocol, safe node tag, establishment timestamp, config version, and explicit `correlation_scope: "local_hop_only"`. Passwords, URIs, tokens, payloads, private keys, and raw user IDs are never stored or serialized.
- **Direction & overhead**: Both local `rx/tx` and phone-perspective `client_upload / client_download` are tracked, separating business payload bytes, outer QUIC/UDP tunnel bytes, and retransmission overhead (`lost_bytes`). Windowed throughput uses monotonic clock deltas and resets on connection switch.
- **Quinn 0.11 field mapping**: Samples record `rtt_ms`, `min_rtt_ms`, `cwnd_bytes`, `current_mtu`, `sent_packets`, `lost_packets`, cumulative `estimated_loss_rate = lost_packets / sent_packets`, `congestion_events`, `tx_data_blocked_frames`, `rx_data_blocked_frames`, `active_streams`, `reused_streams`, `handshake_ms`, `auth_ms`, `close_reason`, `udp_queue_overflows`, and `datagram_drops` (kept separate from QUIC sender loss). Fields not exposed by Quinn 0.11 (`bytes_in_flight`, `flow_control_blocked_ms`, `recovery_events`, peer send window) are serialized as `null` and rendered as "Unavailable / 不可用" instead of `0`.
- **Sampling cost & bounds**: Hot-path stream/datagram forwarding only performs relaxed atomic increments. Periodic sampling runs every 2 seconds, keeping up to 150 samples (5 minutes) only while a detail lease is active (30 s TTL, renewed by polling, released on close), with a global cap of 256 tracked connections.

### Receive windows, UDP socket buffers, and WAN transport optimization

`QuicTuning` exposes explicit `stream_receive_window_bytes` (default 4 MiB, range 64 KiB–32 MiB), `receive_window_bytes` (default 16 MiB, range 256 KiB–128 MiB, must be `>= stream_receive_window_bytes`), `send_window_bytes` (default 16 MiB), `initial_rtt_ms` (default 100 ms), `initial_mtu` (default 1350, range 1200–1452), and `mtu_upper_bound` (default 1380, range 1200–1452, `>= initial_mtu`), applied to Quinn's `TransportConfig` alongside `send_fairness(true)` and 4 MiB datagram send/receive buffers.

- **Kernel UDP socket sizing**: `quic::socket::{bind_server_endpoint, bind_client_endpoint}` requests 4 MiB `SO_RCVBUF` / `SO_SNDBUF` (clamped safely by OS sysctl limits) instead of leaving Linux sockets at the 212 KiB default (`net.core.rmem_default`), eliminating kernel UDP receive queue overflow under high-BDP WAN bursts.
- **Apple `sendmsg_x` checksum corruption bypass**: On Apple platforms (`target_vendor = "apple"`), QUIC endpoints use a plain `tokio::net::UdpSocket` `AsyncUdpSocket` adapter instead of `quinn-udp`'s `sendmsg_x` batch path. Live WAN testing to Singapore (`52 ms` RTT) showed `sendmsg_x` triggered 30–53% `InCsumErrors` on the remote Linux virtio_net host, collapsing upload from ~10–15 MiB/s to `<1.8 MiB/s`; bypassing `sendmsg_x` drops `InCsumErrors` to `0` and restores full upload throughput.
- **Safe stream receive window & peer `max_udp_payload_size` cap**: Keeping `stream_receive_window_bytes` at 4 MiB, capping PLPMTUD `mtu_upper_bound` at 1380, and advertising `EndpointConfig::max_udp_payload_size(1380)` prevents peers (including `sing-box` / `quic-go`) from escalating UDP payloads to ~1441–1452 B after downloads where WAN NAT/GRO paths cause `[bad udp cksum]` drops (`InCsumErrors`) and post-download upload collapse (0.69–1.02 MiB/s → 9–15+ MiB/s), while avoiding Quinn's `MAX_CHUNKS = 1024` assembler abort (`too many gaps in stream buffer`).
- **Relay copy & UDP flow queues**: Bidirectional TCP tunnel copy buffers use 128 KiB per direction and UDP association flow channels use 256 / 64 slots so sustained downloads and post-download uploads drain promptly. Run `cargo test -p bifrost-proxy tuic_upload_after_download_same_connection_regression` and `python3 e2e-tests/tests/benchmark_tuic_upload_after_download.py` for regression and cross-environment validation.

### Upstream Hysteria 2 and TUIC v5 forwarding

Policy nodes accept `trojan://`, `shadowsocks://`, `hysteria2://`, and `tuic://` endpoints (without inline credentials) alongside optional `tls.server_name` (SNI) and TUIC `udp_relay_mode` (`native` QUIC DATAGRAM default, or explicit `quic` reliable uni-stream). Upstream credentials are resolved exclusively from server-side environment profiles (`BIFROST_PROXY_<PROFILE>_ENDPOINT`, `PASSWORD`, optional `UUID` for TUIC, `SNI`, `CA_CERT`/`CA_PEM`, `UDP_RELAY_MODE`) and never leak into device subscriptions.

- **Optional TCP socket abstraction**: `proxy_transport::ProxyStream` supports `QuicClientStream` alongside TCP, TLS, and Shadowsocks streams; `proxy_transport::socket()` returns `Option<&TcpStream>` so callers apply `TCP_NODELAY` only to TCP-backed streams.
- **Connection pool isolation**: Upstream QUIC connections are pooled by `(protocol, host, port, server_name, credential_hash, ca_hash, tuning_hash)` with concurrent dial deduplication, 60 s idle eviction, bounded exponential backoff on failures, and no automatic fallback to direct when an explicit upstream fails.
- **Independent upstream tuning**: `VpnQuic` stores `upstream_hysteria2` and `upstream_tuic` separately from inbound listener snapshots (`GET`/`PUT /_bifrost/api/config/vpn/quic` with `protocol: "upstream_hysteria2" | "upstream_tuic"`).
- **Loop prevention**: QUIC listeners wrap their rules resolver with `quic_listener_rules` so rules pointing back to the listener's own scheme/host/port terminate their hop instead of recursing.

## Optional HTTP/3 resource and QUIC diagnostics

The Hysteria listener reuses its existing Quinn endpoint, certificate rotation and h3 parser. The first request fixes the connection mode. Only a successful Hysteria POST with one valid credential receives 233 and can enter the existing account and relay path. An optional `BIFROST_HYSTERIA2_WEB_HTML` snapshot enables a read-only response for the exact listener authority. The request gate discards credentials, cookies, query strings and private routes. The responder sees only immutable bytes and a HEAD flag or a miss. The visitor loop never creates a session, processes datagrams or attempts authentication again. Without the snapshot the original rejection path remains in effect.

The document is bounded at 64 KiB. At most 16 visitors per listener may keep browsing after the first response. The permit is acquired without waiting and never applies to an authenticated tunnel. Each connection admits at most 32 requests including the first, with a 16 KiB field limit, ten seconds for the first request or an idle accept, and a 30-second budget for subsequent requests. Responses disable caching and scripts. HEAD omits the optional length because some clients compare it to the absent body and close unrelated streams. Browser discovery and trust requirements are in the [setup guide](../docs-en/rules/proxy-setup.md#hy2-http3).

The existing admin endpoint for live sockets stays passive. Only an explicit `POST /_bifrost/api/config/vpn/quic/diagnose` starts a check. The body is a single protocol field such as `{"protocol":"tuic"}`. The router applies its normal admin and browser write guards. Refuse queries, extra fields, bodies over 256 bytes and reads over two seconds. A live registration holds one permit per protocol and a five-second cooldown. A concurrent request returns 429. A missing or replaced registration returns 409 even if the port was reused. The request owns the check and the temporary sockets. A ten-second total deadline surrounds the individual two-second steps.

| Evidence | Source |
|---|---|
| Listening | A live listener task owns this registration. |
| Local client | A fresh loopback client received QUIC handshake data. A non-loopback-only bind produces no claim. |
| QUIC / TLS | The handshake completed using the listener CA, configured name, TLS 1.3 and h3 ALPN. |
| Authentication | The selected enabled test account reached the ordinary authenticated session on the same local socket. Hysteria also requires 233. TUIC has no separate success frame. |
| TCP | A unique payload made a round trip through a new tunnel stream. Hysteria waits for a successful TCPResponse before sending it. |
| UDP | A separate datagram round trip matched association, address and payload. |

`BIFROST_HYSTERIA2_PROBE_USER` and `BIFROST_TUIC_PROBE_USER` select existing accounts by ID. The check never guesses a user. Account rules and revocation remain active. The test session limits the resolver to its two temporary loopback destinations and rejects rewrites and upstream proxies. It skips application sniffing. There is no user-supplied destination, logging of secrets, background polling or route change. Unobserved steps stay unknown. Timings cover local operations only. Public reachability, device paths, wireless handoff and sleep require independent evidence.

Use [the real client cases](../human_tests/quic-health.md) for validation. The [recovery fixture](../e2e-tests/tests/test_quic_recovery.py) keeps the original clients alive across a one-second interruption, a translated source-port change, 92 seconds of UDP idle and a listener restart. It checks an unavailable exit, an unacknowledged application write and dropped datagrams. Each new attempt uses fresh payloads.

### Verification and maintenance

1. Review authority matching, authentication, rule selection, concurrency and the failure paths. Fix any divergence and rerun `cargo test -p bifrost-proxy udp_tunnel_tests`, `cargo test -p bifrost-admin quic` and `python3 e2e-tests/tests/test_hysteria_status.py`.
2. Recheck the final diff for rebind and cancellation races, stale UI results, client interoperability and changes to defaults. Rerun `BIFROST_QUIC_UI=1 python3 e2e-tests/tests/test_quic_web_health.py` and `python3 e2e-tests/tests/test_quic_recovery.py` after corrections. Validate with `rust-project-validate` and the unfiltered `make coverage-changed` gate.
3. Keep the admin OpenAPI operation, both READMEs, both languages of the setup and policy guides, and the manual cases in sync with the server. The independent HTTP/3 client uses aioquic. Client and Chromium requirements are listed in the [E2E guide](../e2e-tests/readme.md).

## Request path

1. Each transport authenticates and unwraps the client's TCP stream or UDP association. Device policy remains attached to the rules resolver. Account decisions constrain the route and denial wins. An explicit device exit replaces a failed selection from an unused rule. Missing required subscription data still blocks the request. Responses and request-phase filters use the same resolver.
2. When enabled, inspection reuses the bounded Host, SNI and ALPN classifier. Explicit destination overrides, passthrough rules, exclusions and non-HTTP traffic keep the relay path. With inspection disabled, only the existing routing hints apply. The original SS copier continues to respect encrypted frame boundaries.
3. Plain HTTP enters the HTTP handler with the listener’s shared DNS resolver, including on WebSocket upgrades. TLS uses the existing certificate generator and HTTP/1.1 or HTTP/2 service. Native client HTTP/3 terminates through Quinn and h3 on an in-memory datagram socket, with bounded queues and concurrent request streams. After the final DATA frame, the ingress adapter delivers optional trailing headers once and then ends the request body. No TCP retry is required on the phone. HTTP/3 streams and TLS requests enter the same decoded request handler, including response filters, breakpoints, scripts, rewrite and recording. Upstream transport follows the usual forwarding rules.
4. A decoded stream cannot invoke the internal administration or rule-import paths. Require matching authorities, reject nested CONNECT and register inspected connections for the existing disconnect policy. WireGuard attributes the validated tunnel source. Private-key material and credentials never enter the public settings response.

## Limits

Use only on authorized debugging devices that trust the inspection CA. No pinning override. Application-level payload encryption and arbitrary UDP payloads are opaque. H3 requires a supported QUIC Initial, readable SNI and h3 ALPN. Each authenticated association has at most eight H3 endpoints, with eight connections per endpoint and 64 concurrent requests per connection. A flow uses a single destination authority. The server omits optional HTTP/3 GREASE frames at the end of a response because aioquic 1.2 otherwise misses the end-of-stream event. Test both the blocked and rewritten response on the same QUIC connection. Idle endpoint and handshake limits are ten seconds, with a 30-second QUIC idle timeout. A new transport connection may be necessary after changing policy.

WireGuard sends UDP to the shared datagram stack. Each inner TCP tuple has an independent smoltcp socket stack with bounded channels and a limit of 128 active flows. The stack handles sequence numbers, acknowledgements and retransmission. A 192 KiB send window keeps data in flight on longer paths. To protect the receiving UDP queue, pause output from a single tuple after 24 KiB of TCP payload until a new ACK releases credit or the next timer tick. Duplicate and reordered ACKs release no credit. Inbound packets, unrelated connections and UDP datagrams remain runnable. Duplicate opening SYNs share the existing slot. Release buffers after both FINs have been acknowledged and the application has finished, or after the bounded drain period. This prevents a recycled client port from landing on an old TIME_WAIT socket.

Measure forwarding separately from inspection. Use a local origin and compare complete response bytes, throughput, first-byte latency, CPU and memory. The [interoperability test](../e2e-tests/tests/test_vpn_inspection.py) uses simultaneous HTTP/2 and HTTP/3 streams. The [benchmark](../e2e-tests/tests/benchmark_vpn_inspection.py) checks each full 1 MiB response and reports aggregate throughput, time to response headers, RSS and CPU snapshots. Use the same worker count and a warmed client for comparisons. A loopback measurement excludes carrier conditions and device costs.

## Comparing server performance

Run the [Linux comparison](../e2e-tests/tests/benchmark_vpn_compare.py) in a disposable network namespace with loopback, a private interface and a default route with no external uplink. This keeps the reference WireGuard listener isolated. Run as an unprivileged user. Install OpenSSL and the Python dependencies listed in the [verification guide](../human_tests/vpn-inspection.md). Set the following environment variables to absolute executable paths.

- `BIFROST_BASE_BIN` points to the prior build with the five environment-configured endpoints. Pass `--managed-baseline` when both versions support `--vpn` to start them with identical arguments apart from ports and paths.
- `BIFROST_BIN` points to the candidate with managed listeners.
- `SING_BOX_BIN` points to the sing-box executable used as both the independent reference server and the client of all three services.

```bash
python3 e2e-tests/tests/benchmark_vpn_compare.py --count 40 --workers 2 --rounds 6
```

To compare all six managed listeners including the authenticated HTTPS proxy, add `--managed-baseline --protocol https --protocol ss --protocol trojan --protocol wireguard --protocol hysteria2 --protocol tuic`. The HTTPS client connects directly to the loopback origin through CONNECT, since HTTP headers are available only after tunnel setup. The five other clients exercise hostname sniffing.

Use identical release profiles and machines for both builds. All services relay to the same HTTP origin with inspection off. Each sample warms up the connection path and verifies every 1 MiB download. Rotate service order between rounds. The JSON lines report header and complete-download latency, aggregate throughput, process CPU time per MiB, resident memory and kernel UDP drops. Report per-round variation and repeat suspected regressions at other concurrency levels. UDP receive losses include the test clients. The listener counter covers just the server port. Timing on a shared CPU is sensitive to scheduling and should be kept separate from WAN measurements.
