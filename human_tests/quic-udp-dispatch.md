# Pooled QUIC UDP replies

Use an isolated Linux VM with TUN support. Run a Bifrost gateway and a native client in separate temporary network namespaces joined by a veth pair. Give each process a temporary data directory. Leave the host routes and any existing VPN untouched. Start a UDP echo server and an HTTP server returning a known 12 KiB body in the gateway namespace.

Export a fresh private client profile from the test gateway, direct the test destinations through the gateway and import it with `vpn import`. Use `vpn connect` in profile mode. Repeat each case for Hysteria 2 and for TUIC with `udp_relay_mode` set to `native` and `quic` separately. Confirm the route with `vpn preview`.

## 1. Concurrent associations

Use six separate UDP sockets to the same echo destination. Every 300 ms send one packet per socket with a unique socket index, round index and fixed payload. Verify every byte and receiving socket over 30 rounds. Expect 30 replies on each socket, 180 unique replies overall and a successful HTTP request.

## 2. TCP coexistence

Run 40 rounds of an HTTP GET and a UDP echo. Compare the HTTP body and random UDP payloads of 32, 128, 512 and 1024 bytes in rotation. Expect 40 valid replies per transport and a connected client.

## 3. Link recovery

Verify HTTP and UDP, then take only the temporary client veth down for 12 seconds. Bring it up and check HTTP, the existing UDP socket and a new UDP socket for up to 24 rounds. All three must recover while the client reports connected. Allow reuse of a surviving QUIC connection. Disconnect the test client, stop the gateway and remove temporary namespaces and profiles.
