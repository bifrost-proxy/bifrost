---
title: "Rule Engine"
description: "Bifrost rule system overview and configuration entry points."
editLink: false
---

> This page is automatically synced from `docs-en/rule.md`.
> Language: **English** | [中文](../../reference/rule-engine)

# Rule Syntax

[Global switches](./rules/routing) such as `enable://processInfo` and `disable://processInfo` stand alone on a line without a domain or `*`. The last declaration wins for each feature. Removing it restores the next applicable value.

An ordinary Bifrost rule line combines a pattern with one or more operations and optional filters or line properties.

```txt
pattern operation [operations...] [filters...] [lineProps://...]
```

## Examples

```txt
example.com host://127.0.0.1:3000
api.example.com reqHeaders://x-debug=1
chatgpt.com http3://
internal-api.example.test https://10.37.102.138:8080 upstreamUnsafeSsl://true
api.example.com/v1/users tlsIntercept:// host://127.0.0.1:3000
```

## Upstream HTTP/3

For matching traffic, `http3://` (also `h3://`) lets Bifrost try HTTP/3 to the origin. Responses stream by default without a total download size limit. Optional body capture can stop buffering and continue forwarding the original response. Explicit rules that need a complete body report a failure if the body cannot be buffered within the configured budget. Bifrost can fall back to HTTP/1.1 or HTTP/2 before it starts sending the upstream request, not after.

## Rule Types

- Routing operations such as `host://`, `proxy://`, `http://`, `https://`, `ws://`, and `wss://` decide where traffic goes.
- Modification operations such as `reqHeaders://`, `resHeaders://`, `statusCode://`, `reqBody://`, and `resBody://` change traffic.
- Filters narrow when a rule applies.
- Line properties control metadata such as disabled or important status.

Read [Operation reference](./operations) and [Rules protocol reference](./rules/) for details.
