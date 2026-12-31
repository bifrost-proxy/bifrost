> **English** | [中文](../../docs/rules/proxy-setup.md)

# Proxy protocols, accounts and certificates

Start the listeners you need on the server, then configure the matching client credentials and trust settings. The examples use Bash and loopback addresses. They leave system proxy and trust settings unchanged.

| Connection | Example port | Client credentials | Certificate |
| --- | --- | --- | --- |
| HTTP proxy or HTTPS CONNECT | 9900 | Proxy account, subject to access policy | For passthrough CONNECT the application verifies the destination |
| SOCKS5 TCP or UDP | 9900 | Same accounts and access policy as HTTP | None |
| HTTPS proxy | 8443 | An enabled proxy account is required | HTTPS listener CA |
| Shadowsocks TCP or UDP | 8388 | Method and passphrase or 2022 keys | None |
| Trojan TCP or UDP | 8444 | Separate shared or per-user password | Trojan listener CA |
| Hysteria 2 | 8445/UDP | Shared or per-user password | Hysteria 2 listener CA |
| TUIC v5 | 8446/UDP | UUID and password | TUIC listener CA |
| WireGuard | 51820/UDP | Client private key and server public key | None |

## Start managed listeners and update ports

Choose one command. These examples bind only to loopback. For remote clients, set `--vpn-bind` to the required interface and restrict access at the firewall. Its initial default is `0.0.0.0`. The main proxy and control listener default to loopback in either managed mode.

```bash
bifrost start --vpn --vpn-bind 127.0.0.1 --vpn-name localhost
bifrost start --vpn --vpn-bind 127.0.0.1 --https 9443 --ss-port 9388 --trojan-port 9444 --hysteria2-port 9445 --tuic-port 9446 --wireguard-port 51821
bifrost start --https --vpn-bind 127.0.0.1
bifrost start --https 9443 --vpn-bind 127.0.0.1
```

- `--vpn` enables six additional listeners with the initial ports in the table. Standalone `--https` enables the HTTPS proxy, initially on 8443. Match the certificate name on the client. It defaults to `bifrost.local`.
- Edit **Settings → Access Control → Listener ports**. A successful change updates the `[vpn]` table in the data directory's `config.toml`. Explicit arguments take precedence. Omitted ports reuse saved settings. A conflict leaves the old listeners and file intact. Update the affected clients after a change. Existing sessions on a moved port may disconnect.
- Keep `vpn/credentials.json` private. The HTTPS proxy uses existing proxy accounts, or user `vpn` with `https_password` when none are configured. Shadowsocks uses multi-user `2022-blake3-aes-256-gcm`. The bootstrap `ss_password` contains the server identity key and the user key separated by a colon. Before starting this mode with a previous single-password file, back it up, replace only `ss_password` with two independent standard Base64-encoded 32-byte random keys separated by a colon, and update Shadowsocks clients. Use `trojan_password`, `hysteria2_password` and `tuic_users` for the other encrypted proxies. The first WireGuard peer uses `client_private_key`, `wireguard_public_key` and address `10.31.0.2/32`. Only provision the credentials needed by the device. Never share the file or the server's private key. Explicit credentials take precedence. Remove conflicting `BIFROST_*_LISTEN` settings for managed protocols.
- A plain start still uses the environment-driven configuration below. Saving ports alone does not enable a listener.

<a id="hy2-http3"></a>

### Optional Hysteria 2 static page

The page is off by default. For an enabled Hysteria 2 listener, set one public UTF-8 HTML document before startup. It must contain non-whitespace text and fit in 64 KiB. Restart after changing or unsetting the variable. Keep secrets out of this page. Inline styles are supported.

```bash
export BIFROST_HYSTERIA2_WEB_HTML='<!doctype html><meta charset="utf-8"><title>Welcome</title><p>Welcome</p>'
```

The existing UDP socket serves HTTP/3 `GET` and `HEAD` for `/` and `/index.html` on the listener's certificate name and actual port. Other hosts, query strings, cookies, authentication headers and admin paths cannot retrieve the page. The service reads no directories and forwards no requests. A browsing connection stays in HTTP/3 mode. A tunnel still requires the original authentication on the first request of a fresh connection.

The client must trust the listener CA and verify the certificate name. Browsers typically discover h3 via a DNS HTTPS record or an `Alt-Svc` response from an existing HTTPS service. This option only uses UDP and opens no TCP site. For a local listener named `127.0.0.1` on port `8445`, use an HTTP/3 build of curl with a verified public CA file to check the result.

```bash
curl --http3-only --cacert hysteria2/ca.crt https://127.0.0.1:8445/
```

### Hysteria 2 and TUIC transport settings

Both inbound listeners (`hysteria2`, `tuic`) and upstream clients (`upstream_hysteria2`, `upstream_tuic`) live in `<data_dir>/config.toml` alongside the existing `[vpn]` port and bind settings. Omitted fields inherit the defaults. When you edit `config.toml` directly on disk, the running instance hot-reloads validated `[vpn.quic.*]` and `[vpn.tunnel]` changes on a 2-second throttle while ignoring invalid or out-of-range edits. Saving settings alone does not enable a listener.

Auto requests a maximum ACK delay of 5 ms when the peer supports ACK_FREQUENCY. Other peers use normal acknowledgments. Explicitly saved window and loss settings retain their values.

```toml
[vpn.quic.hysteria2]
congestion_control = "auto"
auto_cubic_max_rtt_ms = 5
bbr_initial_window_bytes = 131072
send_window_bytes = 16777216
stream_receive_window_bytes = 4194304
receive_window_bytes = 16777216
initial_rtt_ms = 100
initial_mtu = 1350
mtu_upper_bound = 1380
max_udp_payload_size = 1380
udp_socket_buffer_bytes = 4194304
packet_threshold = 8
time_threshold_permille = 1250
persistent_congestion_threshold = 3
segmentation_offload = false
max_idle_timeout_secs = 90
keep_alive_interval_secs = 15
hysteria_cc_rx_bps = 0

[vpn.quic.tuic]
congestion_control = "auto"

[vpn.quic.upstream_hysteria2]
congestion_control = "auto"

[vpn.quic.upstream_tuic]
congestion_control = "auto"
```

| Setting | Meaning and accepted values |
| --- | --- |
| `congestion_control` | Sender congestion control algorithm, `auto`, `bbr`, `cubic` or `newreno` |
| `auto_cubic_max_rtt_ms` | In auto mode, select Cubic once if the first acknowledgement arrives within this interval and no congestion was reported. Otherwise keep BBR. Range 1–5000 ms |
| `bbr_initial_window_bytes` | Initial congestion window for BBR, 12000–1048576 bytes (default 131072, 128 KiB) |
| `send_window_bytes` | Maximum buffered unacknowledged stream data per connection, 16384–67108864 bytes (default 16 MiB) |
| `stream_receive_window_bytes` | Per-stream QUIC receive flow-control window, 65536–33554432 bytes (default 4 MiB) |
| `receive_window_bytes` | Connection-level receive flow-control window, 262144–134217728 bytes and `>= stream_receive_window_bytes` (default 16 MiB) |
| `initial_rtt_ms` | Initial round-trip estimate until measurements arrive, 1–5000 ms (default 100 ms) |
| `initial_mtu` | Initial QUIC path MTU, 1200–1452 bytes (default 1350) |
| `mtu_upper_bound` | PLPMTUD upper bound, 1200–1452 bytes and `>= initial_mtu` (default 1380) |
| `max_udp_payload_size` | Advertised QUIC `max_udp_payload_size` limit sent to peers, 1200–1472 bytes (default 1380, takes effect on listener restart or rebind for inbound listeners and on new dials for upstream clients) |
| `udp_socket_buffer_bytes` | Requested UDP socket `SO_RCVBUF` / `SO_SNDBUF` size, 65536–67108864 bytes (default 4 MiB, clamped by OS sysctl limits, takes effect on listener restart or rebind for inbound listeners and on new dials for upstream clients) |
| `packet_threshold` | Packet reordering threshold for declaring loss, 3–64 (default 8) |
| `time_threshold_permille` | Time loss threshold as thousandths of RTT, 1001–4000 (default 1250, 1.25× RTT) |
| `persistent_congestion_threshold` | Persistent congestion threshold in probe timeout periods, 1–16 |
| `segmentation_offload` | Enable UDP segmentation offload (GSO), `true` or `false`. Defaults to `false` to prevent software GSO burst loss on cloud `virtio_net` NICs and can be enabled on bare-metal NICs with hardware UDP GSO |
| `max_idle_timeout_secs` | QUIC max idle timeout in seconds, 10–600 (default 90) |
| `keep_alive_interval_secs` | QUIC keepalive interval in seconds, 0 disables keepalive, otherwise 1–300 and `< max_idle_timeout_secs` (default 15) |
| `hysteria_cc_rx_bps` | Hysteria 2 `hysteria-cc-rx` advertised receive rate in bytes/sec, 0 sends `auto`, nonzero range 125000–1250000000 (default 0) |

### Tunnel and UDP relay settings

`[vpn.tunnel]` is stored in the same `<data_dir>/config.toml` file and exposes dynamic tuning for UDP relay socket buffers, flow queues, idle timeouts, upstream dial timeouts, WireGuard listener socket buffers, and direct IPv4 preference.

```toml
[vpn.tunnel]
udp_relay_socket_buffer_bytes = 2097152
udp_relay_idle_timeout_secs = 90
udp_relay_loopback_idle_timeout_secs = 300
udp_flow_channel_capacity = 256
udp_reply_queue_capacity = 1024
udp_max_flows = 256
upstream_connect_timeout_secs = 10
wireguard_socket_buffer_bytes = 4194304
prefer_ipv4_direct = true
```

| Setting | Meaning and accepted values | When it takes effect |
| --- | --- | --- |
| `udp_relay_socket_buffer_bytes` | Outbound direct UDP relay `SO_RCVBUF` / `SO_SNDBUF` size, 65536–67108864 bytes (default 2 MiB, clamped by host sysctl limits) | Next new UDP flow |
| `udp_relay_idle_timeout_secs` | Idle eviction timeout for regular direct UDP relay flows, 15–3600 seconds (default 90) | Next new UDP flow |
| `udp_relay_loopback_idle_timeout_secs` | Idle timeout for loopback UDP relays (`127.0.0.1` / `::1`, such as nested `via_proxy` WireGuard), 30–3600 seconds and `>= udp_relay_idle_timeout_secs` (default 300) | Next new UDP flow |
| `udp_flow_channel_capacity` | Per-flow outbound UDP channel capacity, 32–4096 (default 256) | Next new tunnel session |
| `udp_reply_queue_capacity` | UDP reply queue capacity, 64–16384 (default 1024) | Next new tunnel session |
| `udp_max_flows` | Maximum concurrent UDP flows per tunnel session, 16–2048 (default 256) | Next new tunnel session |
| `upstream_connect_timeout_secs` | Upstream TCP and proxy connect timeout, 2–120 seconds (default 10) | Next upstream dial |
| `wireguard_socket_buffer_bytes` | WireGuard listener `SO_RCVBUF` / `SO_SNDBUF` size, 262144–67108864 bytes (default 4 MiB) | WireGuard listener restart or rebind |
| `prefer_ipv4_direct` | Order IPv4 addresses ahead of IPv6 with Happy Eyeballs fallback for direct dual-stack dials, `true` or `false` (default `true`) | Next direct dial |

#### Live tuning via CLI, Admin API, and config.toml hot-reload

You can tune `[vpn.quic.*]` and `[vpn.tunnel]` through three paths that all persist atomically to `<data_dir>/config.toml`.

1. **CLI commands** (pass `--port <port>` before `config` when targeting a custom admin port)
   ```bash
   bifrost config show --section vpn
   bifrost config get vpn.tunnel.udp-relay-socket-buffer-bytes
   bifrost config set vpn.tunnel.udp-relay-socket-buffer-bytes 4MB
   bifrost config set vpn.tunnel.prefer-ipv4-direct true
   bifrost config get vpn.quic.hysteria2.max-idle-timeout-secs
   bifrost config set vpn.quic.hysteria2.max-idle-timeout-secs 120
   bifrost config set vpn.quic.hysteria2.hysteria-cc-rx-bps 12500000
   bifrost config reset vpn.tunnel.udp-relay-socket-buffer-bytes -y
   bifrost config reset vpn.quic.hysteria2 -y
   ```
2. **Admin API**
   - For QUIC settings, read `GET /_bifrost/api/config/vpn/quic` and send a JSON `PUT` with `protocol` (`hysteria2`, `tuic`, `upstream_hysteria2`, or `upstream_tuic`), `expected` (the full object returned for that protocol), and `changes` (only the fields to update).
   - For tunnel settings, read `GET /_bifrost/api/config/vpn/tunnel` and send a JSON `PUT` with `expected` (the full object returned) and `changes` (only the fields to update).
   - Browser and remote admin sessions include the `X-Bifrost-CSRF` header from `GET /_bifrost/api/security/csrf` (`csrf_token`). Invalid changes return 400 and stale writes return 409.
3. **Direct `config.toml` disk hot-reload**
   - Editing and saving `[vpn.quic.*]` or `[vpn.tunnel]` in `<data_dir>/config.toml` automatically refreshes in-memory values within about 2 seconds after validation.
   - Transport and runtime parameters apply to new QUIC connections, UDP flows, and upstream dials (upstream pools isolate and dial fresh connections automatically by tuning fingerprint). Inbound QUIC `max_udp_payload_size` and `udp_socket_buffer_bytes` and WireGuard `wireguard_socket_buffer_bytes` are socket-bind parameters that apply on listener restart or port rebind. Reconnect the client to test new QUIC transport settings on an existing tunnel. QUIC recovers lost stream data and unreliable DATAGRAM payloads remain unreliable.

### Inspect your mobile test traffic

Route the test app's traffic through one of the five tunnels. Enable TLS inspection or select test domains in the TLS settings. The device must trust the inspection CA exported by `bifrost ca export`. The listener CA authenticates the proxy itself. Remove inspection trust after testing.

HTTP, HTTPS and native HTTP/3 share the existing traffic view, interception and request/response transformations. The ingress handles QUIC directly. Normal [routing rules](./routing.md) determine the upstream transport. Plain UDP, unknown hosts, explicit passthrough and application-layer encryption remain opaque. Pinned apps may reject interception. Exclude their domains. Reconnect after policy changes if needed. Traffic sent directly by the phone never reaches the server.

## 1. Start a local server

For HTTP and SOCKS5 alone, run just the last line. For other protocols, set the corresponding variables first. The single-user example reads two different passwords with terminal echo disabled. Disable shell tracing. For multiple users, replace the single-user settings as described in step 3 before starting. Keep real credentials out of rules, shell history, logs and repositories.

```bash
export BIFROST_HTTPS_LISTEN=127.0.0.1:8443
export BIFROST_HTTPS_NAME=127.0.0.1
export BIFROST_TROJAN_LISTEN=127.0.0.1:8444
export BIFROST_TROJAN_NAME=127.0.0.1
export BIFROST_SS_LISTEN=127.0.0.1:8388
export BIFROST_SS_METHOD=aes-256-gcm
read -rs -p 'Shadowsocks: ' BIFROST_SS_PASSWORD && echo
read -rs -p 'Trojan: ' BIFROST_TROJAN_PASSWORD && echo
export BIFROST_SS_PASSWORD BIFROST_TROJAN_PASSWORD
bifrost start -H 127.0.0.1 -p 9900 --access-mode local_only --no-system-proxy --no-intercept --skip-cert-check
```

The main port accepts both HTTP and SOCKS5 by default. Select HTTP proxy or SOCKS5 in your application and enter `127.0.0.1:9900`. Datagram forwarding requires a SOCKS5 client with `UDP ASSOCIATE` support. Use plain HTTP and SOCKS5 only on trusted networks because the proxy connection is unencrypted. An HTTPS proxy protects the client-to-proxy connection. HTTPS destinations have their own certificate checks.

Loopback listeners accept local clients only. For a separate device, keep the management port on loopback. Bind each dedicated listener to a controlled server address and restrict access to the intended clients. Set `BIFROST_HTTPS_NAME` and `BIFROST_TROJAN_NAME` to the actual DNS name or IP used for each connection. Avoid wildcard bind addresses as certificate names.

## 2. Manage HTTP, SOCKS5 and HTTPS proxy accounts

Open **Settings → Access Control** on the server, enable username and password authentication, add each account and save. Alternatively, open another terminal and use the commands below. The dedicated HTTPS proxy always requires authentication. The main port follows the access policy. Run `bifrost -p 9900 account set-loopback-auth true` to require credentials for local clients too.

```bash
read -rs -p 'Alice: ' alice_pw && echo
printf '%s' "$alice_pw" | bifrost -p 9900 account add alice --password-stdin --enable-auth
unset alice_pw
read -rs -p 'Bob: ' bob_pw && echo
printf '%s' "$bob_pw" | bifrost -p 9900 account add bob --password-stdin
unset bob_pw
bifrost -p 9900 account list --json
```

Use a different password for every user. The list shows only whether a password is set. Choose the relevant command below to rotate a password, disable, re-enable or remove an account. Repeated `--proxy-user USER:PASS` startup options override saved accounts for that launch and may expose credentials in process arguments. Prefer standard input or the Web UI.

```bash
read -rs -p 'Bob: ' new_pw && echo
printf '%s' "$new_pw" | bifrost -p 9900 account update bob --password-stdin
unset new_pw
bifrost -p 9900 account update bob --disable
bifrost -p 9900 account update bob --enable
bifrost -p 9900 account remove bob
```

## 3. Configure multiple Shadowsocks and Trojan users

These protocols manage their own credentials independently of the accounts above. Inject the real values through a protected launch environment. Stop the original instance, update the environment using this template and run the last command in step 1 again. Restart after removing a user or rotating credentials.

```bash
export BIFROST_SS_METHOD=2022-blake3-aes-128-gcm
export BIFROST_SS_PASSWORD='<server-key>'
export BIFROST_SS_USERS='{"alice":"<alice-key>","bob":"<bob-key>"}'
unset BIFROST_TROJAN_PASSWORD
export BIFROST_TROJAN_USERS='{"alice":"<alice-password>","bob":"<bob-password>"}'
```

- **Shadowsocks** supports multiple users with the 2022 AES-128 and AES-256 methods. Each server and user key is Base64-encoded random data. Use 16 bytes for AES-128 or 32 bytes for AES-256. Run `openssl rand -base64 16` or `openssl rand -base64 32` independently for each key, directing output to protected secret storage. Set the client password to `server-key:user-key`. Traditional AEAD and 2022 ChaCha20 are single-user only.
- **Trojan** requires `BIFROST_TROJAN_PASSWORD` to be unset in multi-user mode. Alice supplies only her own password, with no username or server key. Use distinct nonempty names and credentials in each JSON object.

## 4. Obtain and verify public CAs

On the server, open **Settings → Access Control → Proxy certificates**. Check the address and certificate name for each protocol. Copy the complete `ca-sha256=` value, expand the PEM or download the public CA. All accounts on one listener share its CA. Rotating a password leaves the CA unchanged.

```bash
bifrost -p 9900 account certificates
bifrost -p 9900 account certificates --protocol https --pin-only
bifrost -p 9900 account certificates --protocol trojan --pin-only
bifrost -p 9900 account certificates --protocol https --output ./https-ca.crt
bifrost -p 9900 account certificates --protocol trojan --output ./trojan-ca.crt
openssl x509 -in ./trojan-ca.crt -outform DER | openssl dgst -sha256
```

### First HTTPS WebUI visit

Verify the SSH host identity first. Download the HTTPS CA through the loopback admin page over SSH forwarding, or run the first command locally to save the CA directly. Replace 9900 with the server’s main port.

```bash
ssh user@server 'bifrost -p 9900 account certificates --protocol https --output -' > bifrost-https-ca.crt
ssh user@server 'bifrost -p 9900 account certificates --protocol https --pin-only'
openssl x509 -in bifrost-https-ca.crt -outform DER | openssl dgst -sha256
```

Compare the 64 hex digits from the last two commands. Only if they match, trust this CA for websites in a dedicated browser profile with a separate trust store. Only trust servers you control, since a CA can sign certificates for other sites. Open `https://<BIFROST_HTTPS_NAME>:<HTTPS port>/_bifrost/` with the IP or DNS name on the certificate. Remote administration still requires enabling access and signing in. Restarts with the same data directory and leaf renewals preserve trust. Remove old trust and verify again when the CA changes.

`--output -` writes the PEM to stdout. A file path creates a new file only. `--json` lists the public PEMs and pins. Offline, read `https-proxy/ca.crt` and `trojan/ca.crt` under the data directory, which defaults to `~/.bifrost` and can be set with `BIFROST_DATA_DIR`. Never share `ca.key`. Verify the SHA-256 digest of the DER certificate through a trusted channel. Its 64 hex digits should match the CLI output. Third-party clients can trust the appropriate CA within their proxy profile. Avoid installing proxy CAs as system roots. The interception certificate exported by `bifrost ca export` serves a separate purpose.

Bifrost creates independent CAs on first start and rotates leaf certificates and keys every 24 hours. CA pins survive leaf rotation. If a CA changes, redistribute its verified pin. A fixed leaf pin with `pin-sha256=` requires a new check after each rotation.

## UDP listeners for sing-box clients

All three listeners are off by default and carry both TCP and UDP. Set only the desired blocks before starting the server in section 1. Replace placeholders and supply secrets via a protected environment file. For remote clients change the bind addresses and certificate names, restrict UDP ingress and keep the management port local. Section 5 lists the supported upstream schemes. The new protocols are inbound only.

```bash
export BIFROST_HYSTERIA2_LISTEN=127.0.0.1:8445
export BIFROST_HYSTERIA2_NAME=127.0.0.1
export BIFROST_HYSTERIA2_USERS='{"phone":"<unique-password>"}'

export BIFROST_TUIC_LISTEN=127.0.0.1:8446
export BIFROST_TUIC_NAME=127.0.0.1
export BIFROST_TUIC_USERS='{"<uuid>":"<another-password>"}'

export BIFROST_WIREGUARD_LISTEN=127.0.0.1:51820
export BIFROST_WIREGUARD_PRIVATE_KEY='<server-private-key>'
export BIFROST_WIREGUARD_PEER_PUBLIC_KEY='<client-public-key>'
export BIFROST_WIREGUARD_PEER_IPS=10.31.0.2
```

- **Hysteria 2** uses a `hysteria2` outbound with the matching password. For a single shared password set `BIFROST_HYSTERIA2_PASSWORD` in place of `BIFROST_HYSTERIA2_USERS`. Use named accounts such as `phone` for per-user rules.
- **TUIC v5** uses a `tuic` outbound with `uuid` and `password`. Set `udp_relay_mode` to `native` or `quic`. Use the lowercase hyphenated UUID for policy bindings.
- **WireGuard** requires one key pair per side. Run `sing-box generate wg-keypair` on each side and exchange only public keys. Add a `wireguard` entry under `endpoints` with the client private key, `address: ["10.31.0.2/32"]` and `mtu: 1280`. Configure the server address, port, public key and desired `allowed_ips` under `peers`. The server accepts one peer. List its exact tunnel source IPs separated by commas in `BIFROST_WIREGUARD_PEER_IPS` without CIDR suffixes. If using `BIFROST_WIREGUARD_PRESHARED_KEY`, configure the same key on both sides. `BIFROST_WIREGUARD_USER` defaults to `peer`. Verify with TCP and UDP traffic. The user-space stack does not forward ping.

Hysteria 2 inspection needs early HTTP or TLS data. Clients that wait for status before sending application data use the relay path. For inspected requests, Bifrost accepts the connection locally and can return a blocked response without contacting the origin.

**Hysteria 2 hostname routing.** To route by name, pass the destination hostname in the connection request. For example, curl can use `socks5h` on the local SOCKS5 listener. For relayed streams, Bifrost sends a single successful `TCPResponse` only after the selected upstream connects. A failed or timed-out connection, device denial, unavailable exit or missing required subscription returns an error without falling back to a direct connection.

For IP destinations, explicit IP decisions take priority. When sniffing is enabled (ports 80 and 443 by default), an early HTTP Host or TLS SNI can supply a routing hint. If the client waits for success before sending data and provides no usable name in advance, Bifrost keeps the existing IP route and device policy even when other hostname rules exist. A name sent after success cannot change the established route. Hostname rules alone cannot enforce a particular exit for such IP requests. To require a specific exit, also configure the IP route or bind the device to that exit.

For Hysteria 2 and TUIC configure `server`, `server_port` and TLS with `alpn` set to `["h3"]` and `server_name` matching the respective `_NAME`. Export the public CAs after startup. Verify each fingerprint with the matching protocol and `--pin-only` as in section 4, transfer the CA to the client and set its TLS `certificate_path`. In the policy center's Devices tab, bind the protocol and user identifier to the desired exit.

```bash
bifrost -p 9900 account certificates --protocol hysteria2 --output ./hysteria2-ca.crt
bifrost -p 9900 account certificates --protocol tuic --output ./tuic-ca.crt
```

## 5. Configure the Bifrost client and routing rules

Set these client variables in a separate terminal. The example matches the single-user server in step 1. Replace the placeholders with the real values. Use the two complete pins from step 4, including the prefix only once. A client running on the same machine needs its own data directory and port. On another device, replace the example addresses consistently with the server addresses.

```bash
export BIFROST_PROXY_EDGE_ENDPOINT=https://127.0.0.1:8443
export BIFROST_PROXY_EDGE_USERNAME=alice
export BIFROST_PROXY_EDGE_PASSWORD='<alice-proxy-password>'
export BIFROST_PROXY_EDGE_PIN='ca-sha256=<https-ca-digest>'

export BIFROST_PROXY_SS_ENDPOINT=shadowsocks://127.0.0.1:8388
export BIFROST_PROXY_SS_METHOD=aes-256-gcm
export BIFROST_PROXY_SS_PASSWORD='<shadowsocks-password>'

export BIFROST_PROXY_TR_ENDPOINT=trojan://127.0.0.1:8444
export BIFROST_PROXY_TR_PASSWORD='<trojan-password>'
export BIFROST_PROXY_TR_PIN='ca-sha256=<trojan-ca-digest>'
```

For multiple users, set `BIFROST_PROXY_SS_METHOD` to the server's 2022 method, `BIFROST_PROXY_SS_PASSWORD` to `<server-key>:<alice-key>` and `BIFROST_PROXY_TR_PASSWORD` to Alice's Trojan password. Save these rules in `proxy-rules.txt` and replace the example targets with domains you are authorized to use.

```txt
api.example.com proxy-https://127.0.0.1:8443?env=EDGE
files.example.com shadowsocks://127.0.0.1:8388?env=SS
media.example.com trojan://127.0.0.1:8444?env=TR
```

```bash
BIFROST_DATA_DIR="$HOME/.bifrost-client" bifrost start -H 127.0.0.1 -p 9901 --rules-file ./proxy-rules.txt --no-system-proxy --no-intercept --skip-cert-check
```

Point your application's HTTP or SOCKS5 proxy to `127.0.0.1:9901` and open a matching destination. Check the destination and matched rules in the client's traffic list. For UDP, check the request count and uploaded and downloaded payload bytes on the same session.

### Select the next hop at an encrypted listener

Load ordinary text rules on the Trojan or Shadowsocks ingress. Replace these example addresses and configure the EAST and WEST profiles as above.

```text
east.example trojan://192.0.2.10:8444?env=EAST
west.example shadowsocks://192.0.2.20:8388?env=WEST
```

Wildcard host rules without a port also match explicit ports. For example, `**.example.com` matches `api.v1.example.com:443`. Use `**.example.com:443` to restrict the rule to port 443.

The listener checks the supplied address first. For IP destinations without a host or proxy match, TCP ports 80 and 443 allow up to 500 ms for HTTP Host or TLS SNI. UDP port 443 checks visible QUIC v1/v2 Initial SNI. A name selects rules only. The original address is retained unless an explicit host rule rewrites it. ECH can hide the inner name. Prefer sending the domain from the client.

An active host override takes precedence. Unmatched traffic stays direct. Proxied domains are resolved at the exit. Direct domains honor dns:// rules and fail if all selected resolvers fail. A proxy pointing back to the same protocol, local listener address and port represents a completed hop. Avoid cycles between different servers.

TCP supports HTTP, HTTPS, Shadowsocks and Trojan upstreams. Use Shadowsocks or Trojan for UDP. HTTP CONNECT cannot carry UDP. Matching datagrams are dropped with a warning. Failed upstreams never fall back to direct.

### Diagnose routing

Temporarily start with `RUST_LOG=warn,bifrost_proxy::proxy::encrypted=trace,bifrost_proxy::proxy::socks::udp=debug`. Check `encrypted ingress` for the name source and `encrypted route` for the destination, outbound protocol and TCP connect timing. Local connection success does not prove delivery. Check the exit logs, response status and byte counts in `encrypted relay finished`. Look for failures at dns, connect or udp_associate. Disable verbose logs after troubleshooting because they include destinations.

## Troubleshooting

- **Empty certificate list**. Check the server's management port and confirm that the HTTPS, Trojan, Hysteria 2 or TUIC listener started. Shadowsocks and WireGuard do not use certificates.
- **Proxy status 407**. Check the authentication switch, account status and client password. The Web UI login and proxy credentials are separate.
- **Certificate validation fails**. Check the protocol, hostname, system clock and CA pin. HTTPS and Trojan pins are distinct. Destination certificate verification is independent.
- **Rule does not match**. Use uppercase letters, digits and underscores after `?env=`. Match the proxy scheme, host and port in `ENDPOINT`, omitting query parameters. Restart after environment changes. See [Routing rules](./routing.md).

### Experimental WireGuard private device network (opt-in)

Create separate managed WireGuard accounts first. Set the startup environment
variable `BIFROST_WIREGUARD_PRIVATE_NETWORK_ACL` to enable the private
10.77.0.0/24 network on the WireGuard listener, e.g.:

```bash
export BIFROST_WIREGUARD_PRIVATE_NETWORK_ACL='{"rules":[{"from":"00000000-0000-0000-0000-000000000001","to":"00000000-0000-0000-0000-000000000002","tcp":[7455]}]}'
```

Replace the example UUIDs with actual managed device account IDs. TCP and UDP
ports are explicit; an empty rule list denies all peer connections. Re-export
WireGuard profiles to place the private CIDR ahead of private-address DIRECT.
Mac hosts serving native applications need an OS-level WireGuard interface.
Keep Sill's pairing and TLS enabled; never expose its service directly.
This is IPv4 TCP/UDP on the same listener only, not a general-purpose mesh
with ICMP, subnet routing or direct NAT traversal.
See [design](https://github.com/bifrost-proxy/bifrost/blob/main/design/wireguard-private-network.md).


Private access can use either client mode:

- **Mixed sing-box profile:** select the WireGuard account assigned to the
  same device when exporting a managed proxy account. Only the private CIDR
  uses WireGuard; other destinations retain the existing gateway and rules.
- **Proxy-only private access:** explicitly associate the managed HY2, TUIC,
  Trojan, or Shadowsocks credential with its actual private WireGuard
  device identity, then export the proxy account. Private destinations are
  bridged at the server; direction and target ports are still enforced by
  the canonical UUID ACL. An association does not make a proxy-only client
  an inbound-reachable L3 peer or grant any port permission. Unbinding,
  disabling, or rotating credentials invalidates old authorization.

Use `device-<UUID>.bifrost.internal` or an unambiguous simple ASCII device
name. Private DNS uses the virtual gateway at `10.77.0.1:53` and does not
forward to public DNS. Private UDP payloads are currently limited to 1252
bytes. Verify actual applications and clients before relying on the
candidate; the multi-gateway control plane is not yet verified HA. Never
publish the private application's service port directly to the internet.
