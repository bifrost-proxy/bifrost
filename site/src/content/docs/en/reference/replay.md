---
title: "Request Replay"
description: "Request replay capabilities, collections, supported formats, and usage guidance."
editLink: false
---

> This page is automatically synced from `docs-en/replay.md`.
> **English** | [中文](../../reference/replay)

# Request Replay Guide

Bifrost provides Postman-style request management and replay so you can save, organize, edit, and resend captured or custom requests. It is useful for comparing upstream behavior, reproducing failures, and regression-testing rewrite rules.

## Capabilities

- Replay HTTP, HTTPS, SSE, and WebSocket requests.
- Organize saved requests with collections and folders.
- Retain execution history and responses automatically.
- Toggle whether active proxy rules apply during replay for side-by-side comparison.

## Supported Request Types

| Type | Description |
| --- | --- |
| HTTP | Standard HTTP/HTTPS requests |
| SSE | Server-Sent Events streaming requests |
| WebSocket | Bidirectional WebSocket connections |

## Common Request Body Formats

| Format | Content-Type |
| --- | --- |
| JSON | `application/json` |
| XML | `application/xml` |
| Text | `text/plain` |
| HTML | `text/html` |
| JavaScript | `application/javascript` |
| Form Data | `multipart/form-data` |
| URL Encoded | `application/x-www-form-urlencoded` |
| Binary | `application/octet-stream` |

## Recommended Workflow

1. Capture the target request through Bifrost, or create one in the Web UI **Replay / Collections** view.
2. Send captured requests from Traffic details into Replay or save them into a collection.
3. Optionally edit method, URL, headers, or body, and choose whether to apply active proxy rules.
4. Execute and compare status, headers, body, timing, and matched rules.

> Note: Deterministic HTTP requests are the easiest to replay. Streaming, WebSocket, SSE, and one-time authenticated requests may require refreshed credentials or extra session setup. You can also replay from the terminal with `bifrost traffic replay <id> --patch ...`; see the [CLI Command Reference](./cli).
