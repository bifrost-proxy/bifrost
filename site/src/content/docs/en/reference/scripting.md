---
title: "Scripting & Sandbox"
description: "QuickJS script management, runtime objects, recipes, and sandbox configuration."
editLink: false
---

> This page is automatically synced from `docs-en/scripts.md`.
> **English** | [中文](../../reference/scripting)

# Scripts Management and Development Guide

This guide covers the Admin UI **Scripts** module (creating, saving, organizing, and testing scripts), runtime objects, common code recipes, and QuickJS sandbox configuration.

> For rule-side syntax (`reqScript://`, `resScript://`, `resStreamScript://`, `decode://`, `bp://`), see the [Script Rules reference](./rules/scripts). For rules generated or shared through CLI or AI, prefer inline script blocks inside the rule file; use the Scripts page primarily for interactive testing, manual editing, and reusable local named scripts.

## Script Types

1. **Request Script**: runs before forwarding upstream and can modify method, headers, or body.
2. **Response Script**: runs after receiving the upstream response and can modify status, statusText, headers, or body.
3. **Streaming Response Script**: attached via `resStreamScript://` to transform upstream SSE events incrementally or emit mock SSE streams without buffering the entire response.
4. **Decode Script**: decodes, redacts, or formats request/response bodies prior to display and persistence.
5. **Parser Script**: invoked via `bp://...` + `decode://bp` for binary protocol parsing. It affects stored/displayed traffic and search, never the live client/upstream wire stream.

The Admin UI Scripts page organizes files into four storage categories: `request`, `response` (shared by normal and streaming response scripts), `decode`, and `parser`, managed via `/_bifrost/api/scripts/*`. Streaming scripts using `stream.mode` must be verified with a `resStreamScript://` rule against real SSE traffic rather than full-body Response Script dry runs.

## Creating, Naming, and Testing in Admin UI

1. Open **Scripts** in the Admin UI and click `Req`, `Res`, or `Dec` to create a script from a default template.
2. Script names map to `{data_dir}/scripts/{type}/{name}.js` (default `data_dir` is `~/.bifrost`, overridable via `BIFROST_DATA_DIR`), where `type` is `request`, `response`, `decode`, or `parser`. Remote parser caches are stored in `{data_dir}/scripts/_remote-cache/parser/`.
3. Names may include `/` for nested folders, must be 1–128 characters, must not start or end with `/`, must not contain `..` or `//`, and may only contain ASCII letters, digits, `-`, `_`, and `/`.
4. Use the built-in test runner to inspect `log.debug/info/warn/error` output and mutations. QuickJS execution is strictly synchronous (`async/await` is not supported).

## Runtime Objects and Limits

### Common Globals

- `ctx`: execution context (`requestId`, `scriptName`, `scriptType`, `values`, `matchedRules`, `phase`).
- `log` / `console`: structured logging (`log.debug`, `log.info`, `log.warn`, `log.error`).
- `file`: sandboxed file API restricted to `sandbox_dir` and `allowed_dirs` (`readText`, `writeText`, `appendText`, `exists`, `remove`, `listDir`). Check `file.enabled` before use.
- `net`: optional HTTP/HTTPS client (`net.fetch(url, optionsJson)`). Check `net.enabled` before use.

### Phase-Specific Globals

- **Request Script (`request`)**: mutable `request.method`, `request.headers`, `request.body`; read-only snapshots `url`, `host`, `path`, `protocol`, `clientIp`, `clientApp`.
- **Response Script (`response`)**: mutable `response.status`, `response.statusText`, `response.headers`, `response.body`; read-only snapshot `response.request`.
- **Streaming Response Script (`stream`)**: persistent per-stream QuickJS context with `stream.mode` (`"transform"` or `"mock"`), `stream.onEvent`, `stream.next`, and `stream.onEnd`. See [Script Rules](./rules/scripts#true-sse-streaming-with-resstreamscript) for full API details, return shapes, and backpressure limits.
- **Decode & Parser Scripts**: inspect `ctx.phase` (`"request"`, `"response"`, `"websocket_send"`, `"websocket_recv"`). Binary/large-body helpers expose `bodyHex`, `bodyBase64`, `bodySize`, `bodyHexTruncated`, and `bodyTextTruncated`. Output results by assigning `ctx.output = { code: "0", data: "...", msg: "" }` (do **not** use top-level `return`, because scripts are evaluated at top level rather than inside a function wrapper).

## Common Recipes

### Request: Inject Auth and Tracing Headers

```javascript
request.headers["X-Request-ID"] = ctx.requestId;

var apiToken = ctx.values["API_TOKEN"];
if (apiToken) {
  request.headers["Authorization"] = "Bearer " + apiToken;
}
log.info("request prepared", request.method, request.url);
```

### Request / Response: Case-Insensitive JSON Mutation or Redaction

```javascript
function getHeader(headers, name) {
  var target = String(name || "").toLowerCase();
  for (var k in headers) {
    if (String(k).toLowerCase() === target) return headers[k];
  }
  return "";
}

var ct = getHeader(response.headers, "content-type");
if (response.body && String(ct).toLowerCase().includes("application/json")) {
  try {
    var data = JSON.parse(response.body);
    if (data && data.token) data.token = "***";
    if (data && data.password) data.password = "***";
    response.body = JSON.stringify(data);
  } catch (e) {
    log.error("json parse failed:", e.message);
  }
}
```

### Decode: Safe Text Preview

```javascript
var text = ctx.phase === "request"
  ? (request.body || "")
  : ((response && response.body) ? response.body : "");

ctx.output = { code: "0", data: text, msg: "" };
```

### Using `file` and `net` Safely

```javascript
if (file.enabled) {
  file.appendText("state/trace.log", ctx.requestId + "\n");
}

if (net.enabled) {
  // net.fetch requires two arguments: URL and options JSON string (pass "{}" when no options are needed).
  var resp = JSON.parse(net.fetch("https://httpbin.org/get", "{}"));
  log.info("net status:", resp.status);
}
```

## Sandbox Configuration and Security

Sandbox settings live under `[sandbox]` in `~/.bifrost/config.toml` and can also be viewed or updated live via the gear icon in the Scripts page or `GET/PUT /_bifrost/api/config/sandbox`:

```toml
[sandbox.file]
sandbox_dir = "_sandbox"          # Relative to scripts/ or an absolute path
allowed_dirs = []                 # Optional absolute paths allowed for read/write
max_bytes = 1048576               # 1 MiB per file read/write

[sandbox.net]
enabled = true
timeout_ms = 5000                 # 5s per request
max_request_bytes = 262144        # 256 KiB
max_response_bytes = 1048576      # 1 MiB

[sandbox.limits]
timeout_ms = 10000                # 10s CPU execution timeout
max_memory_bytes = 33554432       # 32 MiB QuickJS heap limit
max_decode_input_bytes = 2097152  # 2 MiB decode input limit
max_decompress_output_bytes = 10485760 # 10 MiB decompression cap (zip-bomb guard)
```

Security recommendations:

- Store secrets in Values and read them through `ctx.values[...]` instead of hardcoding credentials in scripts.
- Restrict or disable `sandbox.net` when scripts do not need outbound HTTP calls.
- Relative file paths reject `..`; absolute paths are limited to `allowed_dirs`.
- Use `bodyHex` and truncation flags for large or binary payloads to avoid hitting `timeout_ms` or `max_memory_bytes`.
