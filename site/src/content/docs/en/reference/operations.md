---
title: "Operations & Templates"
description: "Operation syntax, value types, template variables, data formats, and complete protocol index."
editLink: false
---

> This page is automatically synced from `docs-en/operation.md`.
> **English** | [中文](../../reference/operations)

# Operation Reference

Every Bifrost rule pairs a matching **pattern** with one or more **operations** in `protocol://[value]` form.

## Value Types and Precedence

Bifrost detects six value forms in the following precedence order:

| # | Type | Format | Example | Notes |
| --- | --- | --- | --- | --- |
| 1 | Remote URL | `http(s)://url` | `https://example.com/data.json` | Loads content from a remote URL |
| 2 | Local file | `/path/to/file` | `/path/to/mock.json` | Loads content from an absolute path starting with `/` (not `//`) |
| 3 | Parenthesized | `(content)` | `({"ec": 0})` | Parsed as one token; may contain spaces |
| 4 | Value reference | `{key}` | `{config.json}` | Resolves an embedded rule-file block or a global Value |
| 5 | Inline params | `k=v&k2=v2` | `q=keyword&page=1` | Key/value pairs containing `=` (no `/` or `{`) |
| 6 | Inline string | plain text | `127.0.0.1:8080` | Direct string value (cannot contain unparenthesized spaces) |

Guidance: keep short values inline, use embedded blocks in the same rule file for multi-line values belonging to one rule, and reserve global Values (`bifrost value add`), local files, or remote URLs for large or broadly shared payloads. Note that `file://` and `tpl://` treat `{key}` as a file path; use `resBody://{key}` to return a Value as a response body.

```txt
pattern reqHeaders://X-Debug=1
pattern file://({"ec": 0, "data": null})
pattern resBody://(/path/to/file.txt)     # literal path text, NOT loaded from disk
pattern resBody://{mock-response.json}    # embedded block or global Value
pattern reqHeaders:///path/to/headers.txt # loaded from local file
```

## Data Object Formats

Protocols that accept key/value maps support three formats:

- **JSON object**: `api.example.com reqHeaders://{"X-Env":"ppe","X-Flag":"1"}` or parenthesized JSON `resHeaders://({"Cache-Control":"max-age=3600, public"})`. Header/cookie JSON expects scalar values (except `resCookies`, which accepts attribute objects). `reqReplace`, `resReplace`, and `urlReplace` also accept referenced strict JSON objects (`{ "old": "new" }`).
- **Line format** (inside embedded blocks / global Values): `Key: value` lines (splits on `: ` first, then first `:`).
- **Inline `&` pairs**: single-line `urlParams`, `params`, `reqHeaders`, `resHeaders`, `reqCookies`, `resCookies`, and `trailers` split multiple pairs on `&` (e.g. `reqCookies://(sessionid=xxx&a=c)`). Use JSON or multi-line Values when a value itself must contain a literal `&`.

## Template Variables

Template variables (`${...}`) expand unconditionally inside any value — backticks are not required to trigger template parsing and pass through literally if present.

### Supported Variables

| Category | Variables |
| --- | --- |
| Basic | `${now}` (epoch ms), `${random}`, `${randomUUID}`, `${randomInt(n)}`, `${randomInt(n1-n2)}`, `${version}`, `${id}` / `${reqId}` |
| URL | `${url}`, `${host}`, `${hostname}`, `${port}`, `${path}`, `${pathname}`, `${search}`, `${query}`, `${query.xxx}`, `${queryString}` / `${searchString}` |
| Network | `${method}`, `${clientIp}` / `${ip}`, `${clientPort}`, `${serverIp}`, `${serverPort}`, `${remoteAddress}`, `${remotePort}`, `${statusCode}` / `${status}` (response phase) |
| Headers & Cookies | `${reqHeaders.xxx}` / `${reqHeader.xxx}` / `${reqH.xxx}`, `${resHeaders.xxx}` / `${resHeader.xxx}` / `${resH.xxx}` (response phase), `${reqCookies.xxx}` / `${reqCookie.xxx}` |
| Client & Env | `${clientId}`, `${localClientId}`, `${env.xxx}` |

Notes:

- Response variables (`${statusCode}` / `${status}`, `${resHeaders.xxx}`) remain unexpanded during the request phase and expand once the upstream response arrives. `${resCookies.xxx}` and `${realHost}` / `${realPort}` / `${realUrl}` are not populated in proxy runtime context.
- **URL-encoding**: double braces `${{url}}` URL-encode the expanded value (e.g. `redirect://https://example.com?url=${{url}}`).
- **Escaping**: `$${host}` outputs the literal string `${host}`.
- **String replacement**: `${hostname.replace(example,test)}`, `${hostname.replace(/\./g,-)}`, `${hostname.replace(/ABC/i,xyz)}`.
- **Capture groups**: `$1`–`$9` reference captures from Regex, Wildcard, and PathWildcard patterns.

## Protocol Aliases

| Alias | Canonical Protocol |
| --- | --- |
| `hosts` | `host` |
| `ignore` | `passthrough` |
| `status` | `statusCode` |
| `download` | `attachment` |
| `html` / `js` / `css` | `htmlAppend` / `jsAppend` / `cssAppend` |
| `http-proxy` | `proxy` |
| `h3` | `http3` |
| `pathReplace` | `urlReplace` |
| `reqMerge` | `params` |

## Protocol Catalog

### Control & TLS

| Protocol | Description |
| --- | --- |
| `tlsIntercept` / `tlsPassthrough` | Enable or disable TLS interception for matched traffic |
| `tlsOptions` / `sniCallback` | Configure CONNECT upstream TLS options / SNI callback metadata |
| `upstreamUnsafeSsl` | Skip upstream HTTPS certificate verification for matched rules only (see [Routing](./rules/routing)) |
| `devtools` | Grant explicit DevTools control authorization for matched proxied pages |
| `breakpoint` | Authorize Breakpoint request/response pauses (see [Breakpoint](./breakpoint)) |
| `passthrough` | Direct passthrough without modification |
| `tunnel` | Redirect CONNECT tunnel destination |
| `delete` | Delete request headers, response headers, or URL params (`delete://reqHeaders.X`, `delete://resHeaders.Y`, `delete://urlParams.k`) |
| `skip` | Skip a matched pattern or operation and continue matching |
| `enable` / `disable` | Standalone instance switches (`processInfo`, `sniff`, `subscription`, `autoSelect`) |

### Routing & Forwarding

| Protocol | Description |
| --- | --- |
| `host` / `xhost` | Forward request to target host (`xhost` takes priority over `host`) |
| `http` / `https` / `ws` / `wss` | Explicit-scheme HTTP/HTTPS/WebSocket forwarding |
| `http3` (`h3`) | Enable upstream HTTP/3 attempt (see [Routing](./rules/routing)) |
| `proxy` / `proxy-https` | Forward through an HTTP or HTTPS upstream proxy (`?env=PROFILE` supported) |
| `shadowsocks` / `trojan` | Forward TCP/UDP through encrypted upstream proxies (`?env=PROFILE` required) |
| `subscribe` / `node` / `select` | Route-set subscriptions and dynamic egress node selection |
| `pac` | PAC script routing (`FindProxyForURL` via inline, Value, file, or remote URL) |
| `dns` | Custom DNS resolver (UDP, TCP, DoT, DoH, DoQ, H3) |
| `redirect` | HTTP 301/302 redirect |
| `file` / `tpl` / `rawfile` | Return local/inline/template mock responses |

### Request Modification

`reqHeaders`, `reqBody`, `reqPrepend`, `reqAppend`, `reqCookies`, `reqCors`, `reqDelay`, `reqSpeed`, `reqType`, `reqCharset`, `reqReplace`, `forwardedFor`, `method`, `auth`, `ua`, `referer`, `urlParams`, `params` (`reqMerge`), `urlReplace` (`pathReplace`), `headerReplace`.

### Response Modification & Content Injection

- Response modification: `resHeaders`, `resBody`, `resPrepend`, `resAppend`, `resCookies`, `resCors`, `resDelay`, `resSpeed`, `resType`, `resCharset`, `resReplace`, `replaceStatus`, `statusCode`, `cache`, `attachment`, `responseFor`, `trailers`, `resMerge`, `headerReplace`.
- Content injection: `htmlAppend`, `htmlPrepend`, `htmlBody`, `jsAppend`, `jsPrepend`, `jsBody`, `cssAppend`, `cssPrepend`, `cssBody`.

### Scripts & Decoding

- `reqScript`: execute request-phase QuickJS script.
- `resScript`: execute full-body response-phase QuickJS script.
- `resStreamScript`: execute true incremental SSE streaming QuickJS script (Transform / Mock).
- `decode`: execute body decode script before persistence/display.
- `bp`: bind binary protocol parser script (used with `decode://bp`; affects stored/displayed traffic and search only).

See the [Rules Protocol Reference](./rules/) for category-by-category details and examples.
