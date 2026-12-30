# Native Shadowsocks and Trojan interoperability

Verify Bifrost against either a second Bifrost process or an independent sing-box process using loopback TCP and UDP echo targets.

## Prerequisites

Build the current Bifrost CLI and install Python 3, OpenSSL and the official sing-box CLI. From the repository root, set `BIFROST_BIN` and `SING_BOX_BIN` to their executable paths. Use normal Python mode with assertions enabled. Run this command once and inspect its output for all three cases.

```sh
python3 e2e-tests/tests/test_sing_box_encrypted.py --matrix
```

## TC-EPI-01 — Bifrost as the server

Inspect the `Bifrost server` echo lines. The sing-box client sends traffic through each of the seven Shadowsocks methods and through Trojan with the Bifrost CA. Expect one TCP and one UDP echo per method or protocol, with all 16 payload comparisons passing.

## TC-EPI-02 — Bifrost as the client

Inspect the `Bifrost client` echo lines. Bifrost reads endpoint-bound environment profiles and connects to sing-box through Shadowsocks or Trojan with a pinned leaf. Expect 16 successful echoes across the same TCP and UDP combinations.

## TC-EPI-03 — Invalid credentials

Inspect the `wrong password` lines for both roles. The harness repeats each case with a different password or a new key of the correct size. No target may accept a TCP connection or receive a datagram, even if local SOCKS5 negotiation succeeds. Expect 32 rejection checks and an overall exit status of zero.

## TC-EPI-04 — Domain names and IPv6

On a dual-stack machine, add `--dual-stack` to the matrix command. The harness also sends each request to the domain `localhost` and to the IPv6 loopback address. Expect 192 passing checks in total. For UDP, verify that a reply carrying the original domain from sing-box is returned to the SOCKS5 application. An IP reply from Bifrost must match the responding socket.

## TC-EPI-05 — Multi-user authentication

Run `python3 e2e-tests/tests/test_sing_box_encrypted.py --multi-user --dual-stack`. Each listener must accept two independent users on TCP and UDP and reject an unregistered account. Shadowsocks AES-128 and AES-256 must also reject a valid user with the wrong server key. Expect 66 checks per Bifrost role, 132 total.

## TC-EPI-06 — User removal

Start each Bifrost server with Alice and Bob, then verify TCP and UDP echoes for both. Remove Alice and restart with Bob on the same endpoint. Keep the existing Shadowsocks server key or Trojan CA. Bob must still receive both echoes. No traffic from Alice may reach the target. With a Shadowsocks multi-user listener, repeat the rejection check using only the server key.

## TC-EPI-07 — Absolute HTTPS requests and live UDP recording

On Linux, build the CLI and use two loopback instances with separate temporary data directories. Disable system proxy changes, certificate installation, interception, tray and automatic login. Configure the first instance as a Shadowsocks server and the second with the encrypted upstream fixture in `e2e-tests/rules/forwarding/encrypted_upstream.txt`. Repeat with Trojan and its test CA pin. Generate credentials at runtime.

1. Start a local HTTPS responder with a certificate for `localhost`. Trust its test issuer only in the client process via `SSL_CERT_FILE`. Send `GET https://localhost:<port>/check?q=1 HTTP/1.1` to the HTTP proxy. The responder must see TLS with SNI `localhost`, then `GET /check?q=1 HTTP/1.1`. Check that the response body reaches the caller.
2. Through SOCKS5 UDP ASSOCIATE send two three-byte payloads to a loopback UDP responder. Return six bytes for each. While the association is open, check `/_bifrost/api/traffic?limit=100` for one `socks5-udp` entry with six bytes up and twelve down. Check that the SOCKS5 counters in `/_bifrost/api/metrics` increased by two requests, six bytes sent and twelve received. Allow for the metrics cache to refresh.
3. Stop both instances and the local responders. Remove their temporary data directories.

## TC-EPI-08 — Two clients against Bifrost servers

Use a dual-stack host. Run the same acceptance checks with Bifrost on both ends, then repeat with the official sing-box client. The pair mode requires only the Bifrost executable. Each process uses a separate temporary profile. Neither mode changes system proxy settings.

```sh
for role in pair server; do
    python3 e2e-tests/tests/test_sing_box_encrypted.py --role "$role" --matrix --dual-stack
    python3 e2e-tests/tests/test_sing_box_encrypted.py --role "$role" --multi-user --dual-stack
done
```

Expect 96 single-user and 66 multi-user checks per client. Confirm that each valid request reaches the intended target and only the expected replies reach the client. Wrong credentials must never reach the target.

## TC-EPI-09 — Multiple destinations, large transfers and disconnects

1. Send datagrams through a single SOCKS5 UDP association to at least three distinct loopback ports, then revisit each port. Repeat for each Shadowsocks 2022 method. Check the source address, payload and association lifetime for each reply.
2. Send a POST larger than 1 MiB through the HTTP proxy with two independent Shadowsocks 2022 users. Compare the body digests at the application and origin. Check for successful responses from both users.
3. Through both SOCKS5 and HTTP CONNECT, send 8 MiB to a loopback echo server. Pause before reading the response, then compare all bytes. Repeat with parallel connections using Shadowsocks and Trojan. Verify that the response arrives before closing the write side.
4. Stop the Bifrost server during an established TCP exchange. Verify that the application observes EOF or a connection error. Restart the server on the same ports and repeat the exchange without restarting the client. Reopen any UDP association whose SOCKS5 control connection closed.

## TC-EPI-10 — Account certificates in the CLI and Web UI

1. In a fresh data directory, start the CLI on loopback with separate HTTPS, Trojan and multi-user Shadowsocks listeners. Use temporary test credentials, disable system proxy changes and skip certificate installation.
2. Use `account add --password-stdin` for two users and rotate one password with `account update --password-stdin`. Check that `account list --json` shows password presence only.
3. Run `account certificates --json`. For both `--protocol https` and `--protocol trojan`, compare `--pin-only` with the SHA-256 of the DER certificate exported by `--output`. Expect exactly two public CAs, no private keys, passwords or Shadowsocks certificate.
4. Open Settings → Access Control in Chinese and English. Expand each certificate, check the name and pin, download its CA, and compare it with the corresponding active listener CA. Do not install any certificate.

## Cleanup

The harness stops its child processes and deletes the temporary profiles, keys and data directories. Confirm that no test listeners remain. The test leaves system proxy settings unchanged.

## TC-EPI-11 — Server greetings and independent TLS policies

Run the dual-stack matrix for both client and pair roles. For each successful Shadowsocks TCP connection with Bifrost as the client, verify the target can send a greeting before the application sends any bytes. Verify normal payload delivery immediately afterwards, including both AES 2022 users.

Use an isolated self-signed HTTPS origin via Shadowsocks and Trojan. Send an absolute HTTPS URL with the default policy, then with a matching upstreamUnsafeSsl rule and with the global unsafe-ssl flag in separate test instances. Expect rejection by default and a valid origin response in both opt-in cases. Repeat with an incorrect Trojan CA pin. The origin must receive no requests even with origin verification disabled.

## TC-EPI-12 — Direct UDP across address families

Use a single SOCKS5 UDP association with no upstream rule. Alternate IPv4 and IPv6 loopback echo destinations, then send to localhost with both echo sockets listening. Check the source address, port and payload in each reply. Repeat on a dedicated SOCKS5 port.

## TC-EPI-13 — Selective routing across multiple processes

Set BIFROST_BIN and SING_BOX_BIN to the two executables and run
`python3 -B e2e-tests/tests/test_trojan_routing.py` on a dual-stack machine.

1. The first scenario starts four Bifrost processes, one client, one entry and two exits. Use an exact east.example rule and a **.west.example wildcard matching api.v1.west.example on explicit port 443. Each exit rewrites the destination to a different loopback origin. Keep both connections open and verify each origin receives only its own hostname, reading the replies in reverse order.
2. Repeat all four Trojan and Shadowsocks entry and exit combinations with a sing-box client. With an invalid exit password, neither TCP nor UDP may reach the domain target. With the correct password both must echo. Unmatched IPv4 traffic must echo in both runs.
3. For IP-only targets verify a real TLS ClientHello and an HTTP request select the hostname rule and preserve the original bytes. Verify route diagnostics include timing and identification source without exposing passwords or profile URLs. Expect 26 PASS lines and a successful exit.

## TC-EPI-14 — Dual transport port allocation

1. With an isolated data directory and system proxy changes disabled, start a local Shadowsocks listener at `127.0.0.1:0`. Inspect the process sockets. TCP and UDP must share one allocated port.
2. Hold a UDP socket open on loopback. Request that exact port for Shadowsocks. Startup must fail and another TCP listener must be able to bind it immediately.
3. Release the socket and run `test_sing_box_encrypted.py --protocol shadowsocks --role server --method aes-256-gcm`. Verify TCP and UDP payloads against the reference client.
