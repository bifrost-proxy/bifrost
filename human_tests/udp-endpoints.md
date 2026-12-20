# UDP transport listeners

Use a local release build and a separate sing-box installation with the WireGuard endpoint enabled. Set `BIFROST_BIN` and `SING_BOX_BIN` to absolute paths. Do not reuse an active Bifrost data directory. The driver launches real CLI processes on ephemeral loopback ports and removes temporary keys and profiles when it exits.

Run `python3 e2e-tests/tests/test_udp_tunnels.py` and inspect each case's output. The echo targets bind only on loopback. Clients send to 192.0.2.33, which must match the Bifrost test rule to reach those targets. Each rejection test checks the destination for unexpected traffic.

1. **UDP-01 · Opt-in and trust.** With no UDP settings, check that `account certificates --json` is empty. Restart with all three listeners. Export both QUIC public CAs using the CLI, compare them with the on-disk public certificates and verify each DER SHA-256 against `--pin-only`.
2. **UDP-02 · Hysteria 2.** Connect through sing-box, verify the TCP echo and a fragmented 2698-byte UDP echo byte for byte. With a wrong password, neither request may arrive.
3. **UDP-03 · TUIC v5.** Repeat TCP and 2698-byte UDP in native and QUIC stream modes. Verify rejection with the right UUID and a wrong password.
4. **UDP-04 · WireGuard.** Exchange public keys between separate processes. Verify both echoes using 10.31.0.2. Repeat with a different private key and then with the original key but 10.31.0.9. Both negative cases must be rejected for TCP and UDP.
5. **UDP-05 · Live policy.** Publish a deny binding for each authenticated identity. Verify both transports stop reaching the targets with valid credentials. Roll back to the original revision and recheck all six echoes.
6. **UDP-06 · Management.** Run the browser checks below. Check the HTTPS-only trust instruction, distinct protocol labels and CA download names in Access Control. In Policy → Devices, select each new protocol in dark mode. The settings fixture uses public sample certificates. Cases 1–5 use the live server.

```bash
BIFROST_UI_TEST_PREBUILT_BINARY="$BIFROST_BIN" pnpm -C web exec playwright test admin-settings.spec.ts policy-center.spec.ts --grep '仅为 HTTPS|UDP listener'
```

7. **UDP-07 · Hysteria 2 TCP status.** Set `HYSTERIA_BIN` to the official Hysteria 2 client and run `python3 -Bu e2e-tests/tests/test_hysteria_status.py` with the same `BIFROST_BIN`. The main client disables update checks and Fast Open, trusts the test listener CA, and waits for the SOCKS reply before sending application data. Check that a server-first IP request still succeeds after an unrelated rule is published. A matching Host sent after the status stays on that IP connection. Verify that requests containing a domain use the named route. The upstream CONNECT must complete before the waiting client sees success.
8. **UDP-08 · Hysteria 2 route priority.** In the same script, a second client with Fast Open checks early HTTP Host and TLS SNI using a local origin with strict certificate verification. Verify early names can select a route and explicit IP rules retain priority. Check that failure, timeout, missing selection and device denial do not dial any alternative origin. Check rule removal, an empty automatic policy, subsequent TCP and UDP traffic, and zero unexpected connections on the unselected listeners.
9. **UDP-09 · Device exit and inspected WebSocket.** In the same script, bind the test device to its own exit and verify the expected origin accepts the request despite an unavailable ordinary selection. Restore automatic routing and verify the original refusal returns. With inspection enabled for the temporary instance, check the loopback DNS fixture receives a query, the WebSocket client sees a 101 response, and one complete frame arrives in each direction.
