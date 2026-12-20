# Managed listeners and shared HTTP inspection

Use a release build, sing-box with WireGuard support and a Python environment with aioquic and h2. Set `BIFROST_BIN` and `SING_BOX_BIN` to their absolute paths. Run from the repository root. The tests create temporary accounts and local trust roots. They use only loopback listeners and isolated data directories. The client sends a reserved test IP to each listener. Do not import the test roots into the system trust store.

Run `python3 e2e-tests/tests/test_vpn_inspection.py` for VPN-01 through VPN-04 and check the per-protocol results.

1. **VPN-01 · HTTPS.** Start normally and verify managed mode is inactive. Start with `--https PORT`. Check unauthenticated requests return 407, authenticated requests hit the 451 rule, then move the port, verify the old socket closed and restart with bare `--https`.
2. **VPN-02 · Six listeners.** Start with explicit ports. Try an occupied port, update all six, then submit stale values. Confirm conflicts preserve the previous listeners and the successful values and credentials survive a restart. Verify the credentials file is private.
3. **VPN-03 · Shared rules.** On each of Shadowsocks, Trojan, Hysteria 2, TUIC and WireGuard, verify disabled and excluded HTTP traffic reaches the test origin unchanged. Re-enable inspection and verify the block, request and response headers, and both body replacements over HTTP/1.1, TLS and two simultaneous HTTP/2 streams.
4. **VPN-04 · Native HTTP/3.** Send QUIC through the same five real clients using UDP only. Verify the block and rewrites on concurrent streams, then compare two simultaneous 256 KiB responses byte for byte. Repeat the inspection script with aioquic 1.2.0 and 1.10.0 in separate Python environments. The first blocked response must end normally alongside the rewritten response, including on clients that ignore optional HTTP/3 frames. Check the traffic list for all five actual listener ports.
5. **VPN-05 · Download integrity and latency.** Run both benchmark commands below. Require 25 successful rows with 40 complete 1 MiB downloads apiece and 420 additional short WireGuard connections. Compare throughput, response header latency, memory and CPU with two workers. Repeat the WireGuard check on Linux. Confirm that late ACKs do not stall short connections. Follow the [server comparison](../design/vpn-listeners.md#comparing-server-performance) to check full download P95 and UDP receive drops with the 24 KiB per-connection burst budget. Record all timeouts and mismatches separately from completed rounds. Results describe this host and runtime only.
6. **VPN-06 · Browser.** Run the Playwright command below against a real managed backend. Confirm six port controls, collision validation, retention of edits after an occupied port, dark-mode editing, successful apply, persistence after reload and refreshed certificate metadata.

```bash
python3 e2e-tests/tests/benchmark_vpn_inspection.py --count 40
python3 e2e-tests/tests/benchmark_vpn_inspection.py --protocol wireguard --mode decode --count 420
BIFROST_UI_TEST_VPN=1 BIFROST_UI_TEST_PREBUILT_BINARY="$BIFROST_BIN" pnpm -C web exec playwright test vpn-ports.spec.ts
```
