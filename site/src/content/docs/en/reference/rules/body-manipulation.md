---
title: "Body & Content Injection"
description: "File/template mocks, request and response body manipulation, and HTML/CSS/JS injection."
editLink: false
---

> This page is automatically synced from `docs-en/rules/body-manipulation.md`.
> **English** | [中文](../../../reference/rules/body-manipulation)

# Body Manipulation Rules

This guide covers mock responses (`file`, `rawfile`, `tpl`), request/response body rewrites (`reqBody`, `resBody`, `reqReplace`, `resReplace`, `params`/`reqMerge`, `resMerge`, `reqPrepend`/`reqAppend`, `resPrepend`/`resAppend`), and HTML/CSS/JS content injection.

## `file`, `rawfile`, and `tpl` (Mock Responses)

Return local, inline, remote, or template-rendered responses directly without contacting upstream:

```txt
www.example.com/api/config file:///path/to/config.json
www.example.com/api/status file://({"status": "ok"})
www.example.com/mock file://http://mock-server.example.com/data.json
www.example.com/raw rawfile:///path/to/data.bin
www.example.com tpl://({"time": ${now}, "id": "${randomUUID}", "path": "${path}"})
```

- `file://` and `tpl://` treat `{varName}` as a literal file path (returning 404). To return an embedded block or global Value as a response body, use `resBody://{varName}`.
- `rawfile://` skips default Bifrost wrappers; inline `rawfile://(...)` omits `Content-Type` unless the content itself includes HTTP headers.
- Supported `tpl://` variables include `${now}`, `${random}`, `${randomUUID}`, `${url}`, `${host}`, `${path}`, `${method}`, `${query.key}`, and `${reqHeaders.name}`.

## `reqBody` and `resBody`

Replace the entire request or response body (supports inline parenthesized content, local files, or embedded/global Values):

````txt
www.example.com reqBody://({"key": "value"})
www.example.com reqBody://()                        # empty body
www.example.com resBody:///path/to/response.json
www.example.com resBody://{hello-response}

``` hello-response
hello world
```
````

## `reqReplace` and `resReplace`

Replace substrings or regex matches inside request or response bodies. Supports inline `old=new`, regex `(/pattern/g=replacement)`, and a referenced strict JSON object in Values:

````txt
www.example.com reqReplace://old_value=new_value
www.example.com resReplace://(/https:\/\//g=http://)

```replace
{
  ".example.com\"": ".staging.example.com\"",
  "\"api.example.net\"": "\"staging-api.example.net\""
}
```

*/get_domains/v5 resReplace://{replace}
````

JSON string escaping is decoded before matching; regex-literal keys such as `"/foo/g"` use regex replacement. This JSON mode requires valid double-quoted JSON. To replace substrings inside headers rather than bodies, use `headerReplace://{headerRules}` with `req.header-name:old=new` or `res.header-name:old=new`.

## `params` (`reqMerge`) and `resMerge`

Merge key/value fields into JSON object or `application/x-www-form-urlencoded` bodies (plain text or empty bodies are left unchanged; injected values are merged as JSON strings):

```txt
www.example.com params://(version: 2.0)
www.example.com reqMerge://{merge-data}
www.example.com resMerge://(_proxy: true)
www.example.com resMerge://{res-merge}
```

## `reqPrepend` / `reqAppend` and `resPrepend` / `resAppend`

Prepend or append text to request or response bodies:

```txt
www.example.com reqPrepend://{prefix-content}
www.example.com reqAppend://(\n--appended--)
www.example.com resPrepend://{res-prepend}
www.example.com resAppend://(\n<!--proxy-->)
```

## HTML, CSS, and JS Content Injection

Applies only when the response `Content-Type` matches the target media type and the status code carries a body (ignored on `204` / `304`):

| Protocol | Target & Behavior |
| --- | --- |
| `htmlAppend` (`html`) | Inserts content before the closing `</html>` tag |
| `htmlPrepend` | Inserts content right after the opening `<html>` tag |
| `htmlBody` | Replaces the inner contents of `<body>...</body>` while preserving outer `<html>`/`<head>`/`<body>` |
| `jsAppend` (`js`) / `jsPrepend` / `jsBody` | Appends to, prepends to, or replaces JavaScript responses |
| `cssAppend` (`css`) / `cssPrepend` / `cssBody` | Appends to, prepends to, or replaces CSS responses |

```txt
www.example.com htmlAppend://(<script>console.log('debug')</script>)
www.example.com/app.js jsPrepend://(window.__START__=Date.now();)
www.example.com/style.css cssAppend://(.debug{outline:2px solid red;})
```

For large, binary, or streaming bodies, prefer file-based mocks or scripts (`resScript` / `resStreamScript`). Keep body rewrites scoped to precise patterns.
