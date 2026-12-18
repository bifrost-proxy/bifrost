# Native Shadowsocks and Trojan interoperability

Verify both Bifrost roles against an independent sing-box process using loopback TCP and UDP echo targets.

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

## Cleanup

The harness stops its child processes and deletes the temporary profiles, keys and data directories. Confirm that no test listeners remain. The test leaves system proxy settings unchanged.
