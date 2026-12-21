---
title: "Rule Engine & Syntax"
description: "Bifrost rule syntax, global Default rule, share verification, and auto TLS interception boundaries."
editLink: false
---

> This page is automatically synced from `docs-en/rule.md`.
> **English** | [中文](../../reference/rule-engine)

# Rule Syntax

Bifrost uses concise rule files to route, inspect, and rewrite traffic.

[Standalone switches](./rules/routing) such as `enable://processInfo` and `disable://processInfo` sit on their own line without a domain or `*`. The last declaration wins for each capability; removing it falls back to the next level.

## Rule Line Anatomy

```txt
pattern operation [operations...] [filters...] [lineProps://...]
```

| Component | Required | Description |
| --- | --- | --- |
| **pattern** | Yes | Expression that matches the request URL. See [Matching Patterns](./patterns). |
| **operation** | Yes | Action in `protocol://value` form. See [Operations & Templates](./operations). |
| **filters** | No | `includeFilter://` and `excludeFilter://` conditions. See [Filters & Control](./rules/filters). |
| **lineProps** | No | Line-level metadata such as `important` or `disabled`. |

## Pattern Types Overview

| Type | Examples | Priority |
| --- | --- | --- |
| Domain | `example.com`, `example.com/api` | `100+` |
| IP (exact) | `192.168.1.1` | `95` |
| Regex | `/pattern/`, `/pattern/i` | `80` |
| CIDR | `192.168.0.0/16` | `70 + prefix_len / 4` (IPv4: 70–78) |
| PathWildcard | `^example.com/api/*`, `^example.com/api/**` | `60–70` |
| Wildcard | `*.example.com`, `$example.com`, `example?.com` | `40–60` |

Domain priority starts at `100` (`+5` explicit scheme, `+10` explicit port, `+(10 + segments)` prefix path, `+(15 + segments)` exact path). Negated (`!`) rules act as **same-protocol exclusion rules** that block other rules of the same protocol on the negated target rather than matching every other host. See [Matching Patterns](./patterns) for the complete specification.

## Advanced Syntax

### 1. Multiple Operations

```txt
www.example.com file:///static-files cache://3600 resCors://*
chatgpt.com http3://
```

### 2. Swapped Order (Operation First)

```txt
proxy://127.0.0.1:8080 www.example.com api.example.com
```

### 3. Host Shorthand

Bare `host:port[/path]` targets (or bare `domain[/path]` / `localhost[/path]` / IP targets on the right side) automatically resolve as `host://`:

```txt
example.com 127.0.0.1:3000/api
# Equivalent to:
example.com host://127.0.0.1:3000/api
```

### 4. Multi-line Rules

Use trailing `\` continuation or a `line` block (newlines become spaces):

```txt
example.com \
host://127.0.0.1 \
reqHeaders://X-Test=1
```

```txt
line`
proxy://127.0.0.1:8080
www.example.com
api.example.com
includeFilter://m:GET
excludeFilter:///admin/
`
```

### 5. Filters

```txt
example.com host://127.0.0.1 includeFilter://m:GET excludeFilter:///admin/
```

| Prefix | Meaning | Examples |
| --- | --- | --- |
| `m:` | HTTP method | `m:GET`, `m:GET,POST,PUT` |
| `s:` | Response status code (evaluated in response phase) | `s:200`, `s:200-299`, `s:200,404,500` |
| `h:` | Request header presence or value match (case-insensitive header name) | `h:User-Agent=curl`, `h:X-Debug` |
| `reqH:` | Request header text/regex match | `reqH:User-Agent=/curl/` |
| `resH:` | Response header text/regex match (evaluated in response phase) | `resH:Content-Type=/json/` |
| `i:` | Client IP or CIDR | `i:192.168.1.1`, `i:192.168.0.0/16` |
| `/path` | Path prefix | `/api` |
| `/regex/` | Path regex | `/^\/api\/v\d+/` |
| `domain.com/path` | URL host/path | `api.example.com/v1` |

Multiple `includeFilter` conditions combine with OR; any matching `excludeFilter` wins. Response-phase filters (`s:`, `resH:`) are evaluated once the upstream response arrives. Body filters (`b:` / `B:`) are parsed but not evaluated at runtime; use `bifrost search --req-body/--res-body` for body search. See [Filters & Control](./rules/filters).

### 6. Line Properties

| Property | Effect |
| --- | --- |
| `important` | Boosts rule priority by `+10000` |
| `disabled` | Disables the rule line |

```txt
example.com host://127.0.0.1 lineProps://important
example.com host://127.0.0.1 lineProps://important,disabled
```

### 7. Variable Expansion

`{varName}` expands embedded value blocks or global Values (nested up to 10 levels). `${varName}` is a runtime template variable expanded per request/response rather than during preprocessing.

### 8. Rule References (`@rule` and `@group/rule`)

Write `@rule-name` on its own line to include a personal rule, or `@group-name/rule-name` to include a locally cached group rule before parsing:

```txt
@shared-headers # inline comment ignored
@team-alpha/shared-headers
example.com host://127.0.0.1:3000
```

- Keep reusable fragments disabled so they only apply where referenced.
- `@comment` remains a comment directive; real rule names such as `commented-*` work normally.
- Nested references are supported. Missing references are skipped at runtime so one missing fragment does not break the entry rule, while the Rules editor reports error `E020`. Circular references fail parsing.

### 9. Save-time Syntax Validation

Admin API, Group Rule API, and CLI saves run the unified syntax checker before writing to disk:

- Valid rules save normally and return `syntax.valid=true`, `rule_count`, `warnings`, and `guidance`.
- Invalid rules are rejected by default (HTTP 422 with `saved=false` in Admin API; exit code `2` in CLI), with structured `syntax.errors[]` (`line`, `start_column`, `end_column`, `code`, `message`, `suggestion`).
- Pass `allow_invalid=true` (API) or `--allow-invalid` (CLI) only when saving a temporary draft; `syntax.valid` remains `false`.

```bash
bifrost rule add bad --json --content "@missing-shared"
# exit code 2, saved=false, syntax.errors[0].code=E020

bifrost rule add draft --json --allow-invalid --content "@missing-shared"
# exit code 0, saved=true, syntax.valid=false
```

### 10. Global Default Rule (`Default`)

Bifrost automatically maintains a reserved global rule named `Default` for baseline configuration shared across every listener (such as DNS, common headers, or baseline TLS policies):

- Automatically created on first startup or rule access (and restored if `rules/Default.bifrost` is removed).
- Always enabled and pinned at the top; cannot be disabled, deleted, renamed, reordered, or synced remotely, though its content can be edited or emptied.
- Case-insensitively reserved (`Default`, `default`, `DEFAULT`).
- Automatically loaded ahead of main-port enabled rules and every temporary port's explicit bindings (`bifrost port bind --rule Default` fails because `Default` is inherited automatically).
- Group rules with the same name do not gain global `Default` semantics.

```bash
bifrost rule show Default
bifrost rule update Default --content "internal.example.test dns://10.0.0.53"
```

### 11. Rule Share Links and Verification

Encode a personal rule into any HTTP/HTTPS URL via the `__bifrost_rule` URL-safe base64 JSON query parameter:

```bash
bifrost rule share local-dev https://example.com/app
bifrost rule share adhoc-debug https://example.com/app --content "api.example.com reqHeaders://X-Debug=1"
bifrost rule verify '<share-url>' --json
```

- When Bifrost intercepts a request carrying `__bifrost_rule`, it redirects to the local `/_bifrost/share/rule` confirmation page displaying rule name, content hash, exclusive scope (`mode=enable_exclusive`, `exclusive_scope=my_rules`), clean return URL, and full content. Nothing is written until the user clicks **Apply Rule**.
- Imported rules live under `share/<name>` (with `-2`, `-3` suffixes for different content under the same name, or in-place reuse for identical content) and never mutate Group rules. Re-sharing strips the local `share/` prefix.
- Bare target hosts (e.g. `example.com/path`) normalize to `http://...` so plain HTTP proxy traffic can intercept the share query without requiring TLS interception; explicit `https://...` stays HTTPS.
- Always run `bifrost rule verify '<share-url>' --json` after generation (offline, read-only check of payload, version, hash, syntax, and query uniqueness). Invalid intercepted share requests return a visible HTTP 400 error page rather than forwarding to the target site.

## HTTPS Automatic TLS Interception Boundary

Even when global TLS interception is disabled, Bifrost automatically intercepts TLS for rules that must inspect inner HTTPS HTTP data (path-level `http://`/`https://` routing, headers, bodies, scripts, mocks, status codes), subject to strict boundaries:

- Rules with a **concrete host scope** (Domain, IP/CIDR, or Wildcard/PathWildcard with concrete host segments) can trigger automatic TLS interception even without an `https://` prefix on the pattern.
- Pure `proxy://` rules strictly **never** trigger automatic TLS interception; HTTPS `CONNECT` stays an opaque tunnel forwarded to the downstream proxy.
- Overly broad patterns without a concrete host scope (`* resHeaders://...`, `*/api/* resHeaders://...`, `/api\/v\d+/ resHeaders://...`) never trigger automatic TLS interception on their own. Narrow the pattern or configure explicit `tlsIntercept://` / global TLS include rules.
- `passthrough://` follows the same priority first-win semantics as routing rules: a higher-priority concrete route still wins over a broader `passthrough://`.

## Further Reading

- [Matching Patterns](./patterns) — Complete matcher syntax, priority formula, and capture groups
- [Operations & Templates](./operations) — Value types, template variables, and complete protocol index
- [Routing & Forwarding](./rules/routing) — Standalone switches, `http3://`, `upstreamUnsafeSsl://`, dynamic egress, and encrypted upstreams
- [Rule Priority](./rules/rule-priority) — Priority order and merge behavior
- [Rules Protocol Reference](./rules/) — Protocol-by-protocol rule handbook
