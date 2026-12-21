---
title: "WebSocket Rules"
description: "WebSocket routing, path concatenation, and tunnel behavior."
editLink: false
---

> This page is automatically synced from `docs-en/rules/websocket.md`.
> **English** | [中文](../../../reference/rules/websocket)

# WebSocket Rules

This guide covers `ws://` and `wss://` routing rules for WebSocket upgrade requests.

## Syntax and Examples

```txt
# Forward ws:// to another ws:// backend
ws://www.example.com/socket ws://ws-server.example.com/socket

# Downgrade wss:// to local ws:// for development
wss://www.example.com/chat ws://internal-ws.example.com/chat

# Upgrade ws:// to wss://
ws://api.example.com/realtime wss://secure-api.example.com/realtime

# Combine with header modification
wss://api.example.com/ws wss://internal-ws.example.com/ws reqHeaders://(X-Forwarded-For: client-ip)
```

## Path Concatenation

Remaining path segments and original query parameters are appended automatically:

| Incoming URL | Rule | Upstream URL |
| --- | --- | --- |
| `ws://www.example.com/path1` | `ws://www.example.com/path1 ws://www.test.com/path/xxx` | `ws://www.test.com/path/xxx` |
| `ws://www.example.com/path1/a/b?q=1` | `ws://www.example.com/path1 ws://www.test.com/path/xxx` | `ws://www.test.com/path/xxx/a/b?q=1` |
| `wss://www.example.com/path2/a?q=1` | `wss://www.example.com/path2 wss://www.abc.com/path3/yyy` | `wss://www.abc.com/path3/yyy/a?q=1` |

There is no `<...>` or `(...)` path-pinning syntax for `ws`/`wss`: angle brackets break routing (`502`), and parentheses are stripped while path concatenation still occurs.

## `ws` vs `wss`

| Property | `ws` | `wss` |
| --- | --- | --- |
| Transport | Unencrypted WebSocket | TLS-encrypted WebSocket Secure |
| Default port | `80` | `443` |
| Certificate requirement | None | Valid TLS certificate on target |

## Non-WebSocket and Tunnel Behavior

- **Passthrough CONNECT tunnels**: ignored by `ws`/`wss` rules; once a tunnel is TLS-intercepted, inner WebSocket upgrades are matched and rewritten normally.
- **Ordinary HTTP/HTTPS requests**: `ws://` / `wss://` patterns do not match plain HTTP; if an HTTP pattern targets `ws://` or `wss://`, it forwards as ordinary HTTP (TLS handshake failure on non-TLS targets returns `502`).
- **Timing rules**: HTTP-phase rules such as `reqDelay://` do not delay WebSocket upgrade handshakes.

## Related Protocols

- [host](./routing) — HTTP/HTTPS host forwarding
- [proxy](./routing) — Upstream proxy forwarding
