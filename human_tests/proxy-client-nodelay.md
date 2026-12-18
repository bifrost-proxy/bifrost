# Small writes to proxy clients

Bifrost enables TCP_NODELAY on accepted TCP sockets before protocol detection.
An accept error still uses the listener's backoff. A socket option error logs
a warning and leaves the connection open.

## Preparation

Build the base and candidate CLI with the same toolchain, features and build
profile. Run one at a time, with an empty temporary data directory per launch.
Choose two unused loopback ports for the main and dedicated SOCKS5 listeners.

```sh
BIFROST_DATA_DIR="$data" BIFROST_DISABLE_TRAY=1 BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1 \
  "$binary" start -H 127.0.0.1 -p "$main" --socks5-port "$socks" \
  --access-mode local_only --no-system-proxy --skip-cert-check --no-intercept
```

## TC-NODELAY-01 · Accepted sockets and split responses

1. Run `cargo test -p bifrost-proxy --all-features --lib -- nodelay both_proxy_listeners_negotiate_socks5`.
   The accepted socket must report TCP_NODELAY and both listeners must negotiate SOCKS5.
2. Use a loopback TCP origin and a client with TCP_NODELAY enabled at both ends.
   Keep one connection open per scenario. Send ordinary HTTP GETs through the
   main port and return a short response with Content-Length in one write.
3. Repeat with two small server-sent events, then with two short payloads
   inside CONNECT and SOCKS5 tunnels. Test SOCKS5 on each port. Send the second
   payload 1 ms after the client reads the first, without sending an intervening
   request. Verify both parts byte for byte before starting the next request.
4. Alternate the order of the two builds across four rounds. Discard five warmups
   and collect 50 requests per scenario per build per round. Record median, p95,
   p99 and counts at or above 35 ms. For split writes, also measure from the second
   origin write until the client receives the complete second part.
5. Expect every response in order with no timeout. With delayed ACKs the base
   can stall on its second write. Compare the distributions on the same host.
   A host that acknowledges immediately may show no stall on either build.
   The socket option test is the deterministic regression check.

## Cleanup

Stop only the test processes, verify their ports close and discard the
temporary data directories. Leave system proxy and TCP settings unchanged.
