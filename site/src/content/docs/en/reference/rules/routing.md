---
title: "Routing"
description: "Rule routing, forwarding, and proxy control."
editLink: false
---

> This page is automatically synced from `docs-en/rules/routing.md`.
> Language: **English** | [中文](../../../reference/rules/routing)

# Routing Rules

Routing rules decide the upstream target or downstream proxy path.

[Proxy protocols, accounts and certificates](./proxy-setup) covers the complete server and client setup.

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
