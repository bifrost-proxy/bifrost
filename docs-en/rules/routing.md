> Language: **English** | [中文](../../docs/rules/routing.md)

# Routing Rules

Routing rules decide the upstream target or downstream proxy path.

[Proxy protocols, accounts and certificates](./proxy-setup.md) covers the complete server and client setup.

[Policy Center](policy-center.md) covers account routing, client subscriptions and rollback.

## Standalone switches and dynamic routing

Put each switch on its own line without a matcher. Separate feature names with commas or pipes. The last active declaration wins per feature. Remove the declaration to restore the default. Changes apply to new requests on this instance.

```text
disable://processInfo
enable://sniff,subscription,autoSelect
```

| Feature | Default | When disabled |
| --- | --- | --- |
| `processInfo` | Attribute clients to processes. The rule overrides `BIFROST_PROCESS_ATTRIBUTION`. | Skip display-only lookups while keeping the lookups required for application TLS policies. |
| `sniff` | For IP destinations on Trojan and Shadowsocks listeners, inspect TCP 80 and 443 and UDP 443. Enable to include other ports. | Ignore HTTP Host and TLS or QUIC SNI hints. Explicit IP routes retain priority. |
| `subscription` | Download and periodically update declared sets. | Stop fetching. Keep a valid snapshot for the same name and source. |
| `autoSelect` | Choose a reachable upstream by TCP connect time. | Use the first declared node without probing. |

### Control process identification with a standalone directive

In **Rules**, open an enabled file and save either complete example below. Each directive applies to all new requests on this instance. Use one line without a matcher. A domain, `*`, a filter or a bare `enable://` or `disable://` fails validation. Ordinary forwarding rules still require a matcher.

Enable optional lookups to diagnose the source of traffic.

```text
enable://processInfo
```

Skip optional lookups while keeping those required by TLS application policies.

```text
disable://processInfo
```

The last active declaration wins for each feature. Startup rules load first, followed by enabled saved rules in order. The following example leaves sniffing enabled and disables optional process lookups.

```text
enable://sniff,processInfo
disable://processInfo
```

The next two lines turn identification on. Reverse their order to turn it off.

```text
disable://processInfo
enable://processInfo
```

Across files, Bifrost follows the manual order in the rules list, skipping disabled files. The global Default file comes before other saved files. Reordering files can change the result. Later directives override only the named features.

Remove the last line to restore the earlier declaration. Remove all `processInfo` directives to fall back to `--process-attribution`, then `BIFROST_PROCESS_ATTRIBUTION`, then [the latest CLI or WebUI default](../cli.md). Check the source under **Settings → Performance**. Enabling selects `full` even if the default is off. Disabling selects `policy-only` even if the default is on.

Disabling skips optional queries and background retries. TLS application policies may still require a lookup. Information already known for a tunnel can remain available. Existing records stay intact. Use PIDs for diagnostics only, never for authentication. This switch is independent of [Super Performance Mode](../cli.md), which retains live request metadata and usage in memory. In that mode, **Network** can filter opaque VPN flows by TCP, UDP, client IP, account, device, host and directional bytes even when process attribution is disabled.

Temporary ports inherit the instance's startup options, environment and current saved default. Each port applies its own active rules. The settings page reports the main listener's effective mode.

### Dynamic routing example

HTTP and HTTPS nodes can use a single [environment profile](#proxy-environment-profiles) bound to the endpoint, for example `hk node://https://proxy.example.net:443?env=HK`. Node URLs reject inline credentials and other query parameters. HTTPS profiles require a certificate pin.

Use separate rule files for the two instances below. Replace the example addresses and configure each [upstream profile](./proxy-setup.md) with a matching endpoint. Keep each group within the intended region. Unmatched traffic leaves directly from the current instance.

The local client sends the overseas set to Hong Kong. Include the second-hop domains in this set too.

```text
overseas subscribe://https://rules.example.net/overseas.txt|3600
hk node://trojan://hk1.example.net:443?env=HK1
hk node://trojan://hk2.example.net:443?env=HK2
set://overseas select://hk
```

The Hong Kong instance sends only the service set to Singapore.

```text
ai subscribe://https://rules.example.net/ai.txt|1800
sg node://shadowsocks://sg.example.net:8388?env=SG
set://ai select://sg
```

- Use UTF-8 plain text with one exact host, `*.example.net` for subdomains, `.example.net` for both apex and subdomains, IP address or IPv4/IPv6 CIDR per line. Blank lines and comments starting with `#` are ignored. CIDRs match literal destinations without resolving names. Sets take priority over `*`. Specific domains and domain wildcards take priority over sets. You can also use `set://overseas dns://192.0.2.53`.
- Subscriptions use direct HTTPS with redirects disabled. The default refresh interval is 3600 seconds, adjustable from 60 to 86400. Only loopback IPs allow HTTP and intervals as short as 2 seconds. Each update accepts up to 4 MiB and 100,000 entries. An invalid line or empty list rejects the entire update and preserves the last good version. Logs include the set name, version and entry counts. Until all referenced sets have a valid snapshot, the instance refuses routed requests to avoid accidental direct connections. The main listener saves the last valid list under `route-sets/` in its data directory. On restart it checks the name and full source URL, verifies the digest and parses the list again. A renamed set, a different URL or a damaged file cannot reuse that snapshot. Disabling downloads still allows snapshot reads. First use requires direct access to the source. Without a snapshot, retries start at five seconds and double up to 60 seconds or the configured interval, whichever is shorter. A valid list restores the configured interval. Temporary listeners keep snapshots in memory only.
- Names use 1 to 64 ASCII letters, digits, underscores or hyphens. Automatic selection supports up to 32 nodes per group. Concurrent TCP probes have a 2 second timeout and a normal interval of 5 seconds between rounds. The current node stays selected if within 10 ms of the fastest. Logs include the group, node index and connect time. Probes do not validate credentials, target services or UDP. If all candidates fail, matching requests fail until a node recovers. Existing streams stay on their current node. HTTP and HTTPS proxies support TCP only and reject UDP.
- In automatic mode, a failed TCP connection or TLS handshake to the proxy, including a Trojan UDP association, starts a five-second cooldown for that node and prompts a new probe round. The failed request returns an error without replay. New connections can use another node from the last successful probe round. Origin errors, rejected CONNECT requests and local resource exhaustion do not trigger this switch.

If the group name, ordered list of distinct nodes and automatic mode are unchanged, a reload retains the selected exit, probe results and cooldowns. A changed group selects again. Probes cannot guarantee application availability. Snapshots have no automatic expiry. Check refresh logs after extended outages. Removing a subscription leaves its cache file on disk.

**Protocol and exit precedence**

- HTTP, SOCKS5, Shadowsocks and Trojan can use an active host rewrite while a matching proxy group is still starting. Requests still fail if the chosen group is unavailable or a required subscription has no snapshot.
- CONNECT merges the HTTPS and tunnel rules before checking the final exit. An explicit `tunnel://` exit takes precedence. An unavailable winning group fails the request.
- WebSocket uses the WS or WSS exit first and falls back to HTTP or HTTPS rules when no exit was specified. An unavailable proxy blocks the connection. Existing connections retain their original exit.
- SOCKS5 TCP uses an active host rewrite first. Otherwise an HTTP or HTTPS exit takes priority over the SOCKS5 exit. A missing required subscription or an unavailable winning group blocks the request.
- SOCKS5 UDP applies an active `host://` rewrite first. If the selected proxy only supports HTTP CONNECT, the datagram is rejected.
- Shadowsocks and Trojan rewrites use explicit ports first. HTTP and WS default to 80, HTTPS and WSS to 443. A plain `host://` keeps the original port.

When hot reload is active, the rules API waits for the main listener to publish its new snapshot before acknowledging a save. HTTP 503 means the file was saved but publication could not be confirmed within five seconds. Check the active rules before retrying. Initial automatic probes and additional listeners may take longer.

### DNS at the final exit

```text
one.example dns://192.0.2.53:5353,tcp://[2001:db8::53]:53
two.example dns://tls://192.0.2.53:853?name=dns.example.net
three.example dns://https://dns.example.net/dns-query?ip=192.0.2.53
four.example dns://quic://192.0.2.53?name=dns.example.net
five.example dns://h3://dns.example.net/dns-query?ip=192.0.2.53
```

Bare IPs and `udp://` use UDP. Encrypted transports verify certificates. Use `name` for certificate names on DoT or DoQ and supply a bootstrap `ip` for named HTTPS and HTTP/3 endpoints. DoQ and HTTP/3 require the `http3` build feature. Resolvers are tried in order. If all fail, the request fails without system resolution. Cached addresses expire at the earlier of the DNS TTL and the local cap. TCP can try other addresses while UDP sends once. Configure DNS at the final exit because proxy hops forward hostnames.

## Common Protocols

```txt
example.com host://127.0.0.1:3000
example.com xhost://127.0.0.1:3001
example.com proxy://127.0.0.1:8080
example.com https://backend.example.com
ws://example.com/socket ws://127.0.0.1:9001/socket
```

`host` redirects to a target host while preserving request path. `xhost` is a stronger redirect operation. `proxy` forwards through another proxy. `http` and `https` explicitly rewrite the upstream scheme and target. WebSocket routing uses `ws` and `wss`.

## Exact Resource Forwarding for Regex and Path-Wildcard Matchers

When the pattern is a regex (`/.../`) or a `^` path wildcard and the `http://` / `https://` target contains a non-root path, that path is treated as the complete target resource. Bifrost does not append the original directory, filename, hash, or query.

```txt
/\/component-custom-mix-eu-fest-track-load-comp-index\.[^\/]*\.js/ http://127.0.0.1:9798/component-custom-mix-eu-fest-track-load-comp-index.js
```

A request such as:

```txt
https://cdn.example.com/obj/.../component-custom-mix-eu-fest-track-load-comp-index.9230df8f.js?source=cdn
```

is forwarded directly to:

```txt
http://127.0.0.1:9798/component-custom-mix-eu-fest-track-load-comp-index.js
```

This is an internal upstream rewrite, not an HTTP 301/302 response. Use `redirect://` when the client must follow a 3xx redirect.

Compatibility boundaries:

- A regex or `^` path-wildcard target containing only an origin, such as `http://127.0.0.1:9798`, still preserves the original path and query.
- Domain, IP, and ordinary wildcard forwarding keeps the existing prefix-rewrite behavior.
- A query in the exact target URL is preserved; the original request query is not appended.
- Existing priority and first-win route selection remain unchanged.

For HTTPS path-aware routing, enable TLS interception for the relevant host or use rule-level `tlsIntercept://`.

## HTTPS upstream proxies

> HTTPS proxy, Shadowsocks and Trojan support requires a build that includes [PR #580](https://github.com/bifrost-proxy/bifrost/pull/580).

```txt
example.com proxy-https://user:pass@proxy.example:443
```

The client authenticates the proxy over TLS before sending credentials. The site's TLS session stays inside the CONNECT tunnel. HTTPS defaults to port 443 and public roots. For a self-signed proxy, append `?pin-sha256=<64 hex digits>` using the SHA-256 digest of the DER leaf certificate obtained through a trusted channel. Pinning still checks the name, validity period and handshake signature. Update the pin on certificate rotation. Rules contain plaintext credentials. Keep them out of shared or synced files.

### Proxy environment profiles

```txt
example.com proxy-https://proxy.example:443?env=SG
internal.example proxy://127.0.0.1:8080?env=LOCAL
```

```sh
export BIFROST_PROXY_SG_ENDPOINT=https://proxy.example:443
export BIFROST_PROXY_SG_USERNAME='demo'
export BIFROST_PROXY_SG_PASSWORD='<password>'
export BIFROST_PROXY_SG_PIN='ca-sha256=<64 hex digits>'

export BIFROST_PROXY_LOCAL_ENDPOINT=http://127.0.0.1:8080
export BIFROST_PROXY_LOCAL_USERNAME='demo'
export BIFROST_PROXY_LOCAL_PASSWORD='<password>'
```

Set these variables before launching the client. Profile names accept uppercase ASCII letters, digits and underscores. Only the profile name appears in the rule. The client reads its environment when opening an upstream connection. Restart the client after changing its launch environment. Supply raw credentials without URL encoding. Usernames cannot contain a colon.

`ENDPOINT` must match the scheme, host and port. HTTPS profiles require a `PIN` with either `ca-sha256=` for rotation or `pin-sha256=` for a fixed leaf. Missing or empty required values, mismatches and mixing inline credentials with `?env=` fail the connection. HTTP profiles ignore pins and send credentials without transport encryption. Use them only on trusted networks.

### Native Bifrost listener

For a native Bifrost pair, bind the main port to loopback and configure proxy accounts. Set `BIFROST_HTTPS_LISTEN` to the dedicated address (for example `127.0.0.1:8443`) and `BIFROST_HTTPS_NAME` to the DNS name or IP clients use. The additional TLS 1.3 listener requires proxy authentication. Restart to change the main port.

Each new handshake checks the configured CA fingerprint. A client can stay offline across multiple leaf rotations and verify the current chain on reconnect. The fingerprint does not derive session keys. If the CA is replaced or lost, redistribute its verified fingerprint through a trusted channel.

On first start Bifrost creates a separate CA under `https-proxy/` in the data directory. Keep the private key on the server. Distribute the SHA-256 digest of the DER form of `ca.crt` through a trusted channel. Append `?ca-sha256=<64 hex digits>` to verify the certificate chain received in the handshake. This pin survives automatic daily leaf and key rotation. Leaves last 48 hours. Existing tunnels stay connected. Rotating the CA requires updating the pin.

## Native Shadowsocks and Trojan

Bifrost can accept either protocol on a dedicated listener or use it as an upstream for HTTP, CONNECT and SOCKS5 traffic.

- CONNECT tunnels preserve the client's TLS session with the destination.
- For an absolute HTTPS request such as `GET https://api.example/status HTTP/1.1`, Bifrost establishes TLS with the destination inside the tunnel. It uses the explicit port or defaults to 443, sends the destination DNS name as SNI, and verifies the certificate and hostname. A proxy certificate pin applies only to the proxy.
- SOCKS5 clients use `UDP ASSOCIATE` to forward datagrams. The Admin traffic list shows the session, request count and upload and download totals. Byte counts include only successfully forwarded payloads.

### Server

Set one or both groups before starting Bifrost. Each listener has its own credentials, separate from `--proxy-user`. These examples accept only local clients. Keep the main management port on loopback.

```sh
export BIFROST_SS_LISTEN=127.0.0.1:8388
export BIFROST_SS_METHOD=aes-256-gcm
export BIFROST_SS_PASSWORD='<shared secret>'

export BIFROST_TROJAN_LISTEN=127.0.0.1:8444
export BIFROST_TROJAN_NAME=127.0.0.1
export BIFROST_TROJAN_PASSWORD='<separate shared secret>'
```

Shadowsocks binds TCP and UDP on the same port. Single-user clients use the server method and password. The Bifrost client sends the target address during connection setup for all supported methods, including Shadowsocks 2022. Applications can wait for a server greeting before sending data.

| Methods | Password |
| --- | --- |
| `aes-128-gcm`, `aes-256-gcm`, `chacha20-ietf-poly1305`, `xchacha20-ietf-poly1305` | Shared passphrase |
| `2022-blake3-aes-128-gcm` | 16 random bytes encoded as Base64 |
| `2022-blake3-aes-256-gcm`, `2022-blake3-chacha20-poly1305` | 32 random bytes encoded as Base64 |

Trojan carries TCP and UDP over a TLS 1.3 connection. Set `BIFROST_TROJAN_NAME` to the hostname or IP clients use. The server keeps a separate CA under `trojan/` in its data directory and rotates the leaf certificate and private key every 24 hours. Give sing-box clients the public `trojan/ca.crt` through a trusted channel. Keep `ca.key` private.

### Multiple users on one listener

Use a JSON object mapping account names to secrets. Assign a unique, nonempty secret to every account. Bifrost rejects empty maps, duplicate names and repeated credentials. Names label the accounts on the server. A client sends proof of its credential without a separate username field. Restart Bifrost to apply changes, including revocation.

For Shadowsocks 2022, keep the server key in `BIFROST_SS_PASSWORD` and add a separate key for each user. The AES-128 and AES-256 methods support extensible identity headers (EIH). Generate each key independently with `openssl rand -base64 16` for AES-128 or `openssl rand -base64 32` for AES-256. The 2022 ChaCha20 and traditional AEAD methods use single-user authentication.

```sh
export BIFROST_SS_METHOD=2022-blake3-aes-128-gcm
export BIFROST_SS_PASSWORD='<server key>'
export BIFROST_SS_USERS='{"alice":"<alice key>","bob":"<bob key>"}'
```

For Trojan, replace the single password with the account list. Setting both variables is an error. The CA and rotating server identity are independent of user passwords.

```sh
unset BIFROST_TROJAN_PASSWORD
export BIFROST_TROJAN_USERS='{"alice":"<alice password>","bob":"<bob password>"}'
```

### Client

In the rule editor, select the `shadowsocks://` or `trojan://` completion and replace the example host and port with the listener address. These rules match the local listeners above.

```txt
api.example shadowsocks://127.0.0.1:8388?env=SS
media.example trojan://127.0.0.1:8444?env=TR
```

Before starting the client, set the environment variables for the `?env=SS` or `?env=TR` profile in your rule.

```sh
export BIFROST_PROXY_SS_ENDPOINT=shadowsocks://127.0.0.1:8388
export BIFROST_PROXY_SS_METHOD=aes-256-gcm
export BIFROST_PROXY_SS_PASSWORD='<shared secret>'

export BIFROST_PROXY_TR_ENDPOINT=trojan://127.0.0.1:8444
export BIFROST_PROXY_TR_PASSWORD='<separate shared secret>'
export BIFROST_PROXY_TR_PIN='ca-sha256=<64 hex digits>'
```

For the multi-user examples above, change the client method and credentials as follows. Each client receives only its own user credential and, for Shadowsocks, the common server key. The same password formats work in sing-box with multiplexing disabled.

```sh
export BIFROST_PROXY_SS_METHOD=2022-blake3-aes-128-gcm
export BIFROST_PROXY_SS_PASSWORD='<server key>:<alice key>'
export BIFROST_PROXY_TR_PASSWORD='<alice password>'
```

Both rules require `?env=PROFILE`. Use the exact endpoint from the rule without its query. Inline credentials are rejected.

For a Bifrost Trojan server, run `openssl x509 -in trojan/ca.crt -outform DER | openssl dgst -sha256` from the server data directory. Set the client pin to `ca-sha256=` followed by the verified digest. This pin survives leaf rotation. A fixed `pin-sha256=` leaf digest requires a client update when the leaf changes.
