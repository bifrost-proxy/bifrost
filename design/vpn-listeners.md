# Managed listeners and shared inspection

## Startup and changes

`start --vpn` opts in to six authenticated listeners. `start --https [PORT]` manages only the HTTPS proxy. Plain starts preserve the environment-driven behavior. The main listener defaults to loopback in managed mode. Its address is independent of `--vpn-bind`. No system proxy change or local trust installation is required.

The optional `[vpn]` table in config.toml holds ports, bind address and server name. Explicit arguments override saved values. The bare flags reuse the saved values on startup. Runtime metadata carries the mode across a daemon restart. Bootstrap credentials live in a separate private file created atomically. Explicit credentials take precedence. The settings API never returns that file or modifies listener authentication. Transport roots use the existing per-protocol CA directories.

A single supervisor owns the accept loops. The settings API compares the caller's expected port set with the active set and serializes updates. The supervisor prebinds every changed socket, refreshes staged certificate metadata, persists via ConfigManager and replaces the affected loops. A failed bind or save drops the staged sockets. Sessions on changed listeners can close. Others stay live. Swapping ports that require releasing a live socket first needs a temporary unused port. Changing the main admin port with extra listeners requires a restart.

## QUIC tunnel transport

Each Hysteria 2 or TUIC listener takes its own snapshot from `[vpn.quic.hysteria2]` or `[vpn.quic.tuic]` on a new handshake. The listener reuses its Quinn server configuration until this snapshot changes. Existing connections retain their controller and recovery settings. Neither the stream relay nor the datagram path reads the configuration manager. The [configuration reference](../docs-en/rules/proxy-setup.md) lists the defaults and limits. In automatic mode Quinn starts with BBR. When a packet in the first flight is acknowledged within the configured threshold (5 ms by default), the connection adopts Cubic before processing that ACK. Quinn updates its RTT estimator later in the same batch, so use the packet's elapsed time. An earlier congestion signal or slower ACK keeps BBR. There is no repeated switching or congestion state reset. Explicit BBR, Cubic and NewReno selections bypass this decision. Loss detection uses Quinn's packet, time and persistent congestion thresholds. QUIC stream recovery leaves unreliable datagrams unchanged.

`GET /_bifrost/api/config/vpn/quic` returns both snapshots without credentials. A PUT checks the client's previous snapshot for the selected protocol, validates a partial update and checks the stored pair again under the configuration write lock. A stale write fails with 409. The file is saved before publication. Rebinding ports changes only ports so that an intervening tuning update survives. Run the [live configuration test](../e2e-tests/tests/test_quic_tuning.py) with the client and candidate paths below.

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

Use `--samples` to include request indices, monotonic nanosecond marks and
error classes for the measured requests. The marks are comparable within a
run and do not represent wall-clock time. Each interval is computed within
one successful request before sorting. `headers_to_last_p95_ms` measures
header parsing completion to the last body read. `body_p95_ms` starts at
the first body read. `last_p95_ms` excludes validation and socket cleanup.
The historical `full_p95_ms` includes both. `first_body_p95_ms` measures
time to the first application body byte. P99 is null below 100 successes.

Measured failures count toward attempts and elapsed time. Only verified MiB
count toward throughput. Warmup errors are reported separately. Expected
request errors do not cancel other workers or later rounds. Any measured or
warmup failure causes a nonzero exit after the run. With the VPN test
dependencies installed, run the timing tests on loopback with
`python3 e2e-tests/tests/test_vpn_benchmark_timings.py`.

The synthetic HTTP origin requests a TCP listen backlog at least as large
as `--workers`. Smaller runs retain the Python server default. This keeps a
burst of simultaneous connects from overflowing a small fixture queue.
`origin_backlog` in each result records the requested value. The operating
system can cap it. Keep it consistent when comparing high-concurrency runs.
