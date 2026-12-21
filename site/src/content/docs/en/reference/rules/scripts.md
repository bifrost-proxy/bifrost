---
title: "Script Rules"
description: "Attach reqScript, resScript, resStreamScript, decode, and bp protocols in rules."
editLink: false
---

> This page is automatically synced from `docs-en/rules/scripts.md`.
> **English** | [中文](../../../reference/rules/scripts)

# Script Rules

Script rules attach QuickJS scripts to request, response, streaming response, decode, or binary parser phases.

````txt
example.com reqScript://{my_request_script}
example.com resScript://{my_response_script}
example.com resStreamScript://{my_stream_script}
example.com decode://utf8
example.com bp://my-parser decode://bp

```my_request_script
request.headers["X-Trace-Id"] = ctx.requestId;
```

```my_response_script
response.headers["X-Processed-By"] = "bifrost";
```

```my_stream_script
stream.mode = "transform";
stream.onEvent = (event) => ({ event: event.event, data: event.data });
```
````

For rules created by a CLI or AI, prefer inline blocks like the example above. The rule remains self-contained and can be copied or shared without a separate script file. The Scripts page remains useful for interactive testing, manual editing, and locally reusable named scripts.

Named scripts are still supported under `~/.bifrost/scripts/<dir>/<name>.js`, where the on-disk directory is `request`, `response`, `decode`, or `parser` — not the protocol prefix. The mapping is `reqScript://` → `scripts/request/`, `resScript://` and `resStreamScript://` → `scripts/response/`, `decode://` → `scripts/decode/`, and `bp://` (parser) → `scripts/parser/`.

## True SSE streaming with resStreamScript

`resStreamScript` creates one persistent QuickJS context per HTTP response. State and closures persist between events in that response but are isolated from other requests. The worker lives for the entire HTTP response. `timeout_ms` applies independently to each JavaScript callback; waiting 10 or 20 minutes for the next upstream SSE event does not consume that callback timeout.

Transform an upstream SSE stream event by event:

```javascript
stream.mode = "transform";
let index = 0;

stream.onEvent = (event) => ({
  event: "mapped.delta",
  data: JSON.stringify({ index: ++index, upstream: event.data }),
});

stream.onEnd = () => "data: [DONE]\n\n";
```

Bifrost buffers only an incomplete SSE event. As soon as it sees `\n\n` or `\r\n\r\n`, it invokes `stream.onEvent(event)` and forwards the returned output immediately. It never waits for upstream EOF or `[DONE]`.

Generate a mock stream one step at a time:

```javascript
stream.mode = "mock";
let index = 0;

stream.next = () => ({
  output: { event: "mock.delta", data: String(++index) },
  delayMs: 100,
  done: index === 3,
});
```

Each callback may return a raw SSE string, an event object `{ id?, event?, data, retry? }`, an array of those values, a step object `{ output }` or `{ outputs: [...] }` with optional `delayMs` and `done`, or `null`/`undefined` for no output.

Backpressure is propagated through a bounded downstream queue. When the client disconnects, Bifrost stops reading the upstream stream, interrupts any pending mock delay, and releases that response's script worker. Arbitrarily split network body frames are reassembled without truncation. A complete SSE event may be up to 16 MiB; an oversized event produces an explicit SSE error and terminates the stream rather than silently truncating or dropping bytes. Use `resScript` only for whole-body response changes, because it collects the body; use `resStreamScript` for realtime SSE. One matched response currently supports one stateful stream script.

## `decode`

Decode, redact, or format captured request/response bodies prior to persistence:

```txt
example.com decode://my-decode
example.com decode://utf8        # built-in lossy UTF-8 decoder (alias: decode://default)
```

- Phases (`ctx.phase`): `"request"` (`response === null`), `"response"` (`response.request` carries request snapshot), `"websocket_send"`, and `"websocket_recv"` (WebSocket phases expose frame payload on `request.bodyBase64` / `request.body` while `response === null`).
- Output contract: assign `ctx.output = { code: "0", data: "decoded text", msg: "" }` (do **not** use top-level `return`). When `code === "0"`, `data` becomes the stored body; otherwise HTTP bodies stay untouched and `msg` is recorded as the error.

## `bp` (Binary Protocol Parser)

Bind a parser script to decode binary RPC/protocol payloads for Traffic display and `bifrost search --req-body/--res-body` without altering the wire bytes (must be paired with `decode://bp`):

```txt
api.example.com bp://build_in_bp decode://bp
api.example.com bp://build_in_bp?idl=file:///path/to/project/idl/order.thrift&service=OrderService&method=GetOrder decode://bp
api.example.com bp://https://example.com/parser.js?sha256=<64-hex-chars> decode://bp
```

- Built-in adapter: Bifrost extracts `scripts/parser/build_in_bp.js` automatically on startup. Create a custom script name if you do not want upgrades to overwrite it.
- Query parameters after `?` remain in `ctx.scriptName` for the parser script to interpret; long parameter lists can be stored in an embedded Value block (`bp://{order_bp} decode://bp`).
- Remote parser scripts must use HTTPS (HTTP is permitted only on `127.0.0.1`, `localhost`, or `::1`) and include a 64-character hex `sha256` checksum; verified downloads cache under `scripts/_remote-cache/parser/`.
- Raw binary payloads remain accessible via raw body inspection while decoded output populates the default Traffic view and search index. Note that opaque SOCKS5/CONNECT TCP tunnels do not capture raw TCP payloads for `decode://bp`.

## Sandbox API and Configuration

For the `file` / `net` runtime APIs, WebUI editor workflow, recipes, and `[sandbox]` settings in `~/.bifrost/config.toml`, see the [Scripts Management and Development Guide](../scripting).
