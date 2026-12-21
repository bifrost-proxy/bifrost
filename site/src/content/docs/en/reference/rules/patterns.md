---
title: "Pattern Cookbook & Examples"
description: "Practical URL matching truth tables, edge cases, and troubleshooting examples."
editLink: false
---

> This page is automatically synced from `docs-en/rules/patterns.md`.
> **English** | [中文](../../../reference/rules/patterns)

# Pattern Cookbook and Examples

This cookbook collects practical match/non-match truth tables and edge cases. For the canonical syntax specification, exact priority scoring, scheme-prefix caveats, and capture groups, see [Matching Patterns](../patterns).

## Quick Reference by Pattern Family

| Family | Example | Matches | Does Not Match |
| --- | --- | --- | --- |
| Exact domain | `www.example.com` | `http://www.example.com/`, `https://WWW.EXAMPLE.COM/a` | `http://api.example.com/`, `http://example.com/` |
| Boundary-aware path prefix | `example.com/api` | `/api`, `/api/users`, `/api?q=1` | `/apitest`, `/v2/api` |
| Explicit port & default port | `example.com:80` | `http://example.com/`, `http://example.com:80/` | `https://example.com/`, `http://example.com:8080/` |
| Port wildcard | `example.com:8*` | `http://example.com:8080/`, `http://example.com/` (default 80) | `http://example.com:9000/`, `https://example.com/` |
| Single-label wildcard | `*.example.com` | `http://api.example.com/` | `http://a.b.example.com/`, `http://example.com/` |
| Multi-label wildcard | `**.example.com` | `http://a.b.example.com/`, `http://api.example.com/` | `http://example.com/` |
| Suffix / contains / single-char | `example.*`, `*example*`, `example?.com` | `example.org`, `myexample.io`, `example1.com` | `my.example.com` (for `example.*`), `example12.com` |
| Wildcard host + path fragment | `*/get_domains/v5`, `**/get_domains/v5` | `http://api/get_domains/v5/sub`, `https://a.b.com/get_domains/v5?k=1` | `http://api/get_domains/v50` |
| PathWildcard `^` (`*` / `**` / `***`) | `^example.com/api/*` | `/api/users` | `/api/a/b`, `/api/users?q=1` (use `***` to include query) |
| Domain wildcard `$` | `$example.com` | `http://example.com/any/path` | `http://other.com/` |
| Exact IP & CIDR | `192.168.1.1`, `192.168.0.0/16` | `http://192.168.1.1/`, `http://192.168.2.5/` | `http://10.0.0.1/` |
| Regex | `/\/api\/v\d+/i` | `http://example.com/API/v2` | `http://example.com/api/beta` |
| Scheme match & wildcard | `http*://example.com`, `ws*://example.com`, `//example.com` | HTTP+HTTPS, WS+WSS, all schemes | Non-matching schemes |

## Negation vs. `excludeFilter://`

A `!`-prefixed rule blocks other rules of the **same protocol** on the negated target; it does not act as a standalone catch-all router for unrelated hosts:

```txt
# Exclude /api/users from the broader same-protocol rule
!^example.com/api/users http://127.0.0.1:3000
^example.com/api/**     http://127.0.0.1:3000

# Simpler single-rule exclusion using excludeFilter://
svc.test host://127.0.0.1 excludeFilter:///account
```

## Priority Resolution Example

```txt
*example*           host://catch-all.local        # priority 40
*.example.com       host://general-backend.local  # priority 55
www.example.com     host://www-backend.local      # priority 100
www.example.com/api host://api-backend.local      # priority 111+ (wins for /api/users)
```

See [Rule Priority](./rule-priority) for merge rules across routing and modification protocols.
