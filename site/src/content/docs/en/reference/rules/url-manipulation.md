---
title: "URL Manipulation"
description: "URL query-parameter and path replacement capabilities."
editLink: false
---

> This page is automatically synced from `docs-en/rules/url-manipulation.md`.
> **English** | [中文](../../../reference/rules/url-manipulation)

# URL Manipulation Rules

This guide covers rules for modifying query parameters and URL paths before forwarding upstream.

## `urlParams`

Add or override URL query parameters (existing keys of the same name are overwritten and values are URL-encoded automatically):

````txt
www.example.com urlParams://debug=true
www.example.com urlParams://(version: 2)
www.example.com urlParams://t=${now}&id=${randomUUID}
www.example.com urlParams://{my-params}

``` my-params
version: 2
lang: en
```
````

Template variables (`${now}`, `${randomUUID}`) expand inside `urlParams://` values without backticks. Use an embedded block for multiple parameters. To remove a query parameter, use `delete://urlParams.<name>` (see [Filters & Control](./filters)).

## `urlReplace` (alias `pathReplace`)

Replace literal text or regex matches in the request URL path:

```txt
# Literal replacement
www.example.com urlReplace://v1=v2

# Delete a path segment
www.example.com urlReplace://prefix/=

# Regex replacement (supports capture groups $1 and flags such as i)
www.example.com urlReplace://(/v\d+/=v3)
www.example.com urlReplace://(/\/users\/(\d+)/=/api/user/$1)
www.example.com urlReplace://(/\/API/i=/api)

# Referenced strict JSON object in Values (keys = search strings or /regex/g, values = replacements)
www.example.com urlReplace://{replaceMap}
```

## Combining Rules

```txt
www.example.com urlReplace://v1=v2 urlParams://debug=true host://debug-server.local includeFilter://h:X-Test
```
