---
title: "Response Modification"
description: "Response headers, cookies, CORS, cache, downloads, trailers, and content-type rewrites."
editLink: false
---

> This page is automatically synced from `docs-en/rules/response-modification.md`.
> **English** | [中文](../../../reference/rules/response-modification)

# Response Modification Rules

This guide covers rules that modify upstream responses before Bifrost delivers them to the client.

## `resHeaders`

Set or overwrite response headers:

```txt
example.com resHeaders://X-Proxy=Bifrost
example.com resHeaders://(X-Proxy=Bifrost&X-Debug=1)
example.com resHeaders://{"X-Env":"ppe","X-Flag":"1"}
example.com resHeaders://({"Cache-Control":"max-age=3600, public"})
example.com resHeaders://{my-res-headers}
```

For single-line inline maps, `&` separates independent headers. Use parenthesized JSON or a multi-line/referenced Value when a header value itself contains commas or literal ampersands.

## `resCookies`

Set `Set-Cookie` response headers. Simple cookies can use inline or `&`-separated syntax; cookies with attributes (`path`, `httpOnly`, `secure`, etc.) must use the JSON object form:

````txt
example.com resCookies://session=abc123
example.com resCookies://(session=abc123&theme=dark)
example.com resCookies://{auth-cookie}

``` auth-cookie
{"auth": {"value": "token123", "path": "/", "httpOnly": true, "secure": true}}
```
````

## `resCors`

Append CORS response headers (`Access-Control-Allow-Origin`, `Methods`, `Headers`, `Credentials`, `Expose-Headers`, `Max-Age`):

````txt
www.example.com resCors://*
www.example.com resCors://https://app.example.com
www.example.com resCors://{cors-config}

``` cors-config
origin: *
credentials: true
methods: GET,POST,PUT
headers: X-Custom
maxAge: 86400
expose: X-Trace-Id
```
````

Notes:

- With `resCors://*`, Bifrost echoes the incoming `Origin` header when present (so credentialed requests work) and returns `*` when no `Origin` header is sent. `credentials` defaults to `true`.
- `resCors` appends headers to upstream responses; it does **not** automatically answer `OPTIONS` preflight requests without contacting upstream.

## `resType`, `resCharset`, `cache`, `attachment`, `responseFor`, `trailers`

| Protocol | Syntax & Effect |
| --- | --- |
| `resType` | Override response `Content-Type` (`resType://application/json`) |
| `resCharset` | Set response charset (`resCharset://utf-8`) |
| `cache` | Set `Cache-Control` max-age in seconds (`cache://3600`; `cache://0` sets `no-cache, no-store, must-revalidate`) |
| `attachment` (`download`) | Set `Content-Disposition: attachment` (`attachment://report.csv`) |
| `responseFor` | Set `x-bifrost-response-for` diagnostic header |
| `trailers` | Set HTTP response trailers (`trailers://(X-Trace=abc&X-Checksum=xyz)`) |

## `headerReplace`

Replace substrings inside response headers with the `res.` prefix:

```txt
www.example.com headerReplace://res.content-type:text/plain=application/json
```

## Status & Body Helpers

- For synthetic status codes (`statusCode://503`), status replacement (`replaceStatus://200`), and redirects (`redirect://`), see [Status & Redirect](./status-redirect).
- For mock bodies (`resBody://`, `file://`, `tpl://`), replacements (`resReplace://`), JSON merging (`resMerge://`), and HTML/CSS/JS injection, see [Body & Content Injection](./body-manipulation).

```txt
example.com resHeaders://X-Proxy=Bifrost
example.com resHeaders://(X-Proxy=Bifrost&X-Debug=1)
example.com resCookies://(session=debug&theme=dark)
example.com trailers://(X-Trace=abc&X-Checksum=xyz)
example.com statusCode://503
example.com replaceStatus://200
example.com resBody://({"ok":true})
example.com file://./fixtures/mock.json
```

Use `statusCode` to return a synthetic status without contacting upstream. Use `replaceStatus` when the upstream request should still be sent but the returned status should be changed. Use `file`, `tpl`, or `resBody` for mock bodies.

For single-line inline `resHeaders` maps, separate independent headers with
`&`. Use JSON or a multi-line/referenced Value when a header value itself must
contain a literal ampersand.

Authored single-line `resCookies` and `trailers` maps also use `&` between
fields. Attribute-bearing response cookies remain JSON objects; referenced,
multiline, file/remote, and template-produced ampersands remain value data.
