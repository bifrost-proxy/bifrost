---
title: "Filters & Control"
description: "includeFilter, excludeFilter, passthrough, delete, and skip rules."
editLink: false
---

> This page is automatically synced from `docs-en/rules/filters.md`.
> **English** | [中文](../../../reference/rules/filters)

# Filters and Control Rules

This guide covers conditional filters (`includeFilter`, `excludeFilter`) and execution-control rules (`passthrough`, `delete`, `skip`).

## `includeFilter` and `excludeFilter`

Multiple `includeFilter` directives combine with Whistle-compatible **OR** semantics; any matching `excludeFilter` wins and excludes the rule: `!(exclude1 || exclude2 ...) && (include1 || include2 ...)`.

### Supported Filter Conditions

| Type | Syntax | Description |
| --- | --- | --- |
| Method | `m:METHOD`, `m:GET,POST` | Match HTTP request method |
| Status code | `s:CODE`, `s:200-299`, `s:200,404,500` | Match upstream response status (evaluated during response-phase re-resolution) |
| Request header exists | `h:name` | Check request header presence (case-insensitive, including `Content-Type` and custom `X-*` headers) |
| Request header match | `h:name=value`, `reqH:name=/regex/` | Match request header value via substring or regex |
| Response header match | `resH:name=value`, `resH:name=/regex/` | Match upstream response header value (evaluated during response-phase re-resolution) |
| Client IP | `i:ip`, `i:cidr` | Match client IP address or CIDR |
| Path prefix | `/path` | Prefix match (for example `/account` matches `/account`, `/account/...`, and `/account-center`) |
| Bare path target | `webpack-hmr`, `assets/hmr` | Normalized with a leading `/` (`/webpack-hmr`, `/assets/hmr`) |
| Path regex | `/regex/` | Regex match on request path |
| URL host/path | `example.com`, `example.com/api` | Dotted target matches URL host and optional path |
| URL wildcard | `*/api`, `*/resource/`, `*/alice/*` | Whistle-style wildcard filter; trailing `/` matches directory and descendants |

> Note: Response-dependent filters (`s:`, `resH:`) stay pending during request-phase resolution and are evaluated once the upstream response arrives, governing response-modification operations. Body filters (`b:` / `B:`) are parsed but not evaluated at runtime; use `bifrost search --req-body/--res-body` for body filtering.

### Examples

```txt
www.example.com resHeaders://(X-Method: POST) includeFilter://m:POST
www.example.com replaceStatus://200 includeFilter://s:500
www.example.com host://debug.local includeFilter://h:X-Debug=true
www.example.com resBody://(cached) includeFilter://resH:X-Cache=HIT
www.example.com resHeaders://(X-Debug: true) includeFilter://m:POST includeFilter://webpack-hmr
www.example.com http://localhost:5173 excludeFilter://*/static excludeFilter://*/resource/
www.example.com host://backend.local includeFilter://m:POST excludeFilter:///health
```

## `passthrough`

Select direct passthrough at the current rule priority position (legacy `ignore://` automatically converts to `passthrough://` on import, sync, or save). `passthrough://` shares first-win routing priority with `host://`, `http://`, and `https://`: a higher-priority concrete route still wins over a broader passthrough, while a higher-priority passthrough suppresses lower-priority routes.

```txt
internal.example.com passthrough://
*.local/health passthrough://
```

## `delete`

Delete request headers, response headers, or URL query parameters:

| Target | Syntax | Effect |
| --- | --- | --- |
| Request header | `delete://reqHeaders.name` | Removes request header `name` |
| Response header | `delete://resHeaders.name` | Removes response header `name` |
| URL query parameter | `delete://urlParams.name` | Removes query parameter `name` |

```txt
www.example.com delete://reqHeaders.X-Custom delete://resHeaders.Server delete://urlParams.debug
```

## `skip`

Skip a matched pattern or operation and continue evaluating lower-priority rules:

```txt
www.example.com/api/blocked skip://pattern=www.example.com/api/blocked
www.example.com/api skip://operation=resHeaders://X-Debug:first
```
