---
title: "Matching Patterns"
description: "Complete specification for domain, IP/CIDR, wildcard, path wildcard, regex, and negated patterns."
editLink: false
---

> This page is automatically synced from `docs-en/pattern.md`.
> **English** | [中文](../../reference/patterns)

# Matching Patterns

The `pattern` is the first part of a Bifrost rule and decides which requests match.

## Pattern Types and Detection Order

Bifrost supports five matcher types, detected automatically in this order:

| Type | Trigger | Priority Range |
| --- | --- | --- |
| Regex | Starts with `/` and ends with `/`, `/i`, `/u`, or `/iu` | `80` |
| PathWildcard | Starts with `^` | `60–70` |
| IP | Valid IPv4, IPv6, or CIDR block | `70–95` (IPv4) |
| Wildcard | Contains `*` or `?`, or starts with `$` | `40–60` |
| Domain | Default fallback | `100+` |

Every type also accepts a leading `!` to form a same-protocol exclusion rule (see [Negated Rules](#negated-rules---prefix)).

## Domain Matching

Format: `[protocol://]domain[:port][/path]`

- **Protocols**: `http://`, `https://`, `ws://`, `wss://`, `tunnel://`, `http*://` (HTTP+HTTPS), `ws*://` (WS+WSS), `//` or omitted (all schemes).
- **Port wildcards**: `*` (any explicit port), `8*`, `*80`, `8*8`.
- **Path matching**: `/api` matches `/api`, `/api/...`, and `/api?...` without matching `/apitest`. Note that adding `*` (such as `example.com/api/*`) classifies the pattern as a **Wildcard** (priority `60`) rather than a Domain matcher.

```txt
example.com/api               # matches /api, /api/users, /api?q=1
example.com/api/*             # matches /api/ and subpaths (Wildcard type)
https://example.com:8443/api  # exact scheme + host + port + path
```

## IP and CIDR Matching

| Form | Examples | Description |
| --- | --- | --- |
| IPv4 | `192.168.1.1` | Exact IPv4 address |
| IPv6 | `::1`, `2001:db8::1` | Exact IPv6 address |
| CIDR | `192.168.0.0/16`, `10.0.0.0/8` | Subnet match |

## Wildcard Matching

| Token | Meaning | Example |
| --- | --- | --- |
| `*` | Single label (does not span `.`) | `*.example.com` matches `www.example.com`, not `a.b.example.com` |
| `**` | Multi-label (spans `.`) | `**.example.com` matches `a.b.c.example.com` |
| `?` | Single character | `example?.com` matches `example1.com` |
| `$` | Domain wildcard prefix | `$*.example.com` matches single-level subdomains and all paths |

### Wildcard Host with a URL-Fragment Path

A wildcard host may be followed by a normal path fragment. When the path itself has no wildcard, it acts as a boundary-aware prefix matching the path itself, its query string, and child paths, but not a longer lookalike path:

```txt
*/get_domains/v5   # matches host `api`; does not match /get_domains/v50
**/get_domains/v5  # also matches dotted hosts such as api.example.com
```

### Caveat: Do Not Prefix Wildcard Patterns with a Scheme

Scheme prefixes (`http://`, `https://`, `http*://`, `ws*://`, `//`) are reliable only on Domain and PathWildcard (`^`) patterns. Combined with a wildcard host pattern they misbehave:

| Form | Actual behavior |
| ---- | --------------- |
| `*.example.com` (bare, recommended) | Correctly matches one subdomain level (HTTP + HTTPS) |
| `http://*.example.com` / `https://*.example.com` | Matches, but the single `*` also spans `.`, behaving like `**` |
| `http*://*.example.com` / `ws*://*.example.com` | **Never matches** (silently) |
| `//*.example.com` | **Matches every host** (over-broad — can hijack unrelated traffic) |

Write wildcard host patterns bare. To restrict by scheme, use a Domain pattern (`http*://api.example.com`) or PathWildcard (`^http*://example.com/api/*`).

## PathWildcard Matching (`^` Prefix)

| Token | Regex Equivalent | Meaning |
| --- | --- | --- |
| `*` | `[^?/]*` | Single path segment (no `/` or `?`) |
| `**` | `[^?]*` | Multiple path segments (no `?`) |
| `***` | `.*` | Anything, including `/` and `?` |

```txt
^example.com/api/*/info   # matches /api/users/info, not /api/a/b/info
^example.com/api/**       # matches /api/a/b/c, not /api/a?q=1
^example.com/api/***      # matches everything including /api/a/b?q=1
```

## Regex Matching

Format: `/pattern/[flags]` (`i` case-insensitive, `u` Unicode).

```txt
/\.example\.com/
/api\/v\d+/i
/^https?:\/\/.*\.example\.com/
```

## Negated Rules (`!` Prefix)

A `!`-prefixed pattern acts as a **same-protocol exclusion rule**: when a request matches the negated target, it blocks other rules of the same protocol from applying (it does **not** act as a standalone “match every other host” router):

```txt
# Route example.com/api/** except /api/admin
!^example.com/api/admin http://127.0.0.1:3000
^example.com/api/**     http://127.0.0.1:3000
```

To exclude a subset from a single positive rule, prefer `excludeFilter://` (for example `example.com host://127.0.0.1:3000 excludeFilter:///admin`), which is clearer and self-contained.

## Capture Variables (`$1`–`$9`)

Wildcard, PathWildcard, and Regex patterns expose capture groups as `$1`–`$9`:

```txt
*.example.com file:///data/$1
^example.com/api/*/info file:///mock/$1.json
/api\/v(\d+)\/users\/(\d+)/ reqHeaders://(X-Version=$1&X-ID=$2)
```

Use JSON or a multi-line Value when a header value itself must contain a literal `&`.

## Priority Table

| Type | Priority | Notes |
| --- | --- | --- |
| Domain (with path) | `111+` | `100` base `+5` scheme `+10` port `+(10+segments)` prefix or `+(15+segments)` exact path |
| Domain (bare) | `100` | Domain only |
| IP (exact) | `95` | Single IP |
| Regex | `80` | Regular expression |
| IP (CIDR) | `70 + prefix_len / 4` | `70–78` for IPv4; higher for long IPv6 prefixes |
| PathWildcard | `60–70` | `*` (`70`) > `**` (`65`) > `***` (`60`) |
| Wildcard | `40–60` | Path (`60`) > Prefix/Suffix (`55`) > `$` Domain (`50`) > Mixed (`45`) > Contains (`40`) |

## Further Reading

- [Rule Engine & Syntax](./rule-engine)
- [Operations & Templates](./operations)
- [Pattern Cookbook & Examples](./rules/patterns)
- [Rules Protocol Reference](./rules/)
