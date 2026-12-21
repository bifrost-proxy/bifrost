---
title: "Request Modification"
description: "Request headers, cookies, method, auth, CORS, and encoding rewrite operations."
editLink: false
---

> This page is automatically synced from `docs-en/rules/request-modification.md`.
> **English** | [中文](../../../reference/rules/request-modification)

# Request Modification Rules

This guide covers rules that modify outgoing HTTP requests before Bifrost forwards them upstream.

## `reqHeaders`

Set or overwrite request headers:

```txt
example.com reqHeaders://X-Debug=1                              # inline single header
example.com reqHeaders://(X-Env=test&X-Mode=debug)              # & separated inline headers
example.com reqHeaders://(Host: backend.example.com)            # parenthesized (allows spaces)
example.com reqHeaders://{"X-Env":"ppe","X-Flag":"1"}           # JSON object
example.com reqHeaders://({"X-Note":"value with space"})        # parenthesized JSON
example.com reqHeaders://{my-headers}                           # embedded block or global Value
```

For single-line inline header maps, `&` separates independent headers. Template variables (`${randomUUID}`, `${now}`) expand only after those authored boundaries are parsed, so a copied header or URL containing `&` remains one header value and cannot inject another header. Referenced, multi-line, and JSON Values also preserve literal ampersands.

## `ua`

Set the `User-Agent` request header (`ua://` does not URL-decode values and has no built-in browser aliases; put values containing spaces into an embedded block):

````txt
``` chrome-ua
Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/120.0.0.0
```
www.example.com ua://MyApp/1.0
www.example.com ua://{chrome-ua}
````

## `referer`

Set the `Referer` request header. Note that values starting with `http://` or `https://` are interpreted as remote URLs rather than literal strings (even via an embedded Value). To set a full URL as `Referer`, use `reqHeaders://`:

```txt
www.example.com reqHeaders://(Referer: https://www.example.org/)
www.example.com reqHeaders://Referer=https://www.example.org/
www.example.com referer://example.org/page
```

An empty `referer://` sets `Referer` to an empty string rather than removing it; use `delete://reqHeaders.Referer` to remove the header.

## `auth`

Set HTTP Basic Auth (`Authorization: Basic <base64(user:password)>`). For Bearer tokens or custom `Authorization` headers, use `reqHeaders://Authorization=Bearer ...` or `reqHeaders://{headers}` instead.

```txt
www.example.com auth://user:pass
www.example.com auth://{basic-auth}
```

## `forwardedFor`

Set the `X-Forwarded-For` header:

```txt
www.example.com forwardedFor://203.0.113.10
```

## `method`

Override the HTTP request method (`GET`, `POST`, `PUT`, `DELETE`, `PATCH`, `HEAD`, `OPTIONS`):

```txt
www.example.com/api method://POST
```

## `reqCookies`

Add or override request cookies (merges with existing cookies):

```txt
example.com reqCookies://session=abc123
example.com reqCookies://(session=abc123&theme=dark)
example.com reqCookies://{my-cookies}
```

`&` separates cookies only in authored single-line inline/parenthesized maps; ampersands from Values, files, remote content, multiline blocks, or template expansion remain data.

## `reqCors`

Add CORS preflight request headers (`Origin`, `Access-Control-Request-Method`, `Access-Control-Request-Headers`):

````txt
www.example.com reqCors://*
www.example.com reqCors://https://frontend.example.com
www.example.com reqCors://{cors-config}

``` cors-config
origin: https://frontend.example.com
method: POST
headers: x-trace-id,x-auth-token
```
````

## `reqType` and `reqCharset`

Set request `Content-Type` and charset:

```txt
www.example.com reqType://application/json
www.example.com reqCharset://utf-8
```

## `headerReplace`

Replace a literal substring inside a request header (plain substring replacement; regex is not supported on request headers):

```txt
www.example.com headerReplace://req.accept:text/html=application/json
```

## Combining Rules

```txt
www.example.com host://backend.local reqHeaders://X-Token=abc ua://MyApp/1.0 includeFilter://m:POST
```

Prefer inline values for small changes, embedded rule-file blocks for larger headers belonging to one rule, and global Values only for content shared across many rules.
