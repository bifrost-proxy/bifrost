---
title: "Status & Redirect"
description: "Synthetic status codes, status replacement, and URL redirects."
editLink: false
---

> This page is automatically synced from `docs-en/rules/status-redirect.md`.
> **English** | [中文](../../../reference/rules/status-redirect)

# Status Code and Redirect Rules

This guide covers synthetic HTTP status codes, upstream status-code replacement, and URL redirects.

## `statusCode` (alias `status`)

Immediately return a synthetic HTTP status code **without** contacting upstream:

```txt
www.example.com/maintenance statusCode://503
www.example.com/forbidden statusCode://403
www.example.com/missing statusCode://404 resBody://({"error":"not found"})
```

- Default body is the standard reason phrase (e.g. `404` -> `Not Found`, empty for `204`); combine with `resBody://` to customize.
- Request/response header, body, and script rules matched on the same rule still execute, but no upstream connection is opened.

## `replaceStatus`

Forward the request to upstream normally, then replace the returned HTTP status code before delivering the response to the client:

```txt
www.example.com replaceStatus://200 includeFilter://s:500
www.example.com/api replaceStatus://200
```

## `redirect`

Return an HTTP redirect (`302` by default) to a new URL:

```txt
example.com/maintenance statusCode://503
example.com/old redirect://https://example.com/new
/api\/v(\d+)\/(.*)/ redirect://https://api-v$1.example.com/$2
```

## Caveats

- `redirect://` short-circuits immediately with `302` + `Location`; response-rewrite rules such as `resCors://*` are not applied to synthetic redirect responses.
- Prefer `302` over `301` during debugging to avoid aggressive browser redirect caching.
