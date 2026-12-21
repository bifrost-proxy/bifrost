---
title: "Values Guide"
description: "Values storage, rule references, CLI management, and script access."
editLink: false
---

> This page is automatically synced from `docs-en/values.md`.
> **English** | [中文](../../reference/values)

# Values Guide

Values are reusable configuration snippets that rules and scripts can reference. They are stored under the Bifrost data directory.

## Storage

```text
~/.bifrost/values/
```

Each key maps to one file; the file content is the value.

## Rule References

> `{key}` resolves both **embedded value blocks defined in the same rule file** and **global Values created with `bifrost value add`** (for example, `resBody://{myval}` returns the stored content). Because `file://` and `tpl://` treat their value as a file path, use a content protocol such as `resBody://{key}` when returning a Value as a response body.

Define the value as an embedded block in the rule file and reference it with `{name}`:

````txt
``` ua.txt
Mozilla/5.0 (iPhone; CPU iPhone OS 16_6 like Mac OS X)
```
pattern ua://{ua.txt}
````

Embedded blocks also work for response bodies and multi-line headers:

````txt
``` mockResponse
{"ec":0,"data":"mocked"}
```
pattern resBody://{mockResponse}
````

````txt
``` customHeaders
X-Injected: from-value
```
pattern host://127.0.0.1:3000 resHeaders://{customHeaders}
````

Guidance: keep short values inline, use embedded rule-file blocks for multi-line values belonging to one rule file, and reserve global Values for large payloads or configuration shared across many rules. See [Operations & Templates](./operations) and [Rule Engine & Syntax](./rule-engine) for details.
## CLI Management

```bash
bifrost value list
bifrost value show <name>
bifrost value add <name> <value>     # `set` is a hidden alias of `add`
bifrost value update <name> <value>
bifrost value delete <name>
bifrost value import <file>
```

The canonical subcommands are `list`, `show`, `add`, `update`, `delete`, and `import`. `get` (alias of `show`) and `set` (alias of `add`) work but are not shown by `bifrost value --help`.

## Script Access

The script sandbox populates `ctx.values` from global Values (`ctx` exposes `requestId`, `scriptName`, `scriptType`, `phase`, `values`, and `matchedRules`):

```javascript
var token = ctx.values["API_TOKEN"];
if (token) {
  request.headers["Authorization"] = "Bearer " + token;
}
```

After running `bifrost value add API_TOKEN ...`, scripts can read `ctx.values["API_TOKEN"]` directly. See [Scripts Management and Development Guide](./scripting) for more scripting details.
