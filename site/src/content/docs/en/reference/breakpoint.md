---
title: "Breakpoint Debugging"
description: "Pause, inspect, edit, and resume matched HTTP requests and responses."
editLink: false
---

> This page is automatically synced from `docs-en/breakpoint.md`.
> **English** | [中文](../../reference/breakpoint)

# Breakpoint User Guide

Breakpoint pauses selected HTTP requests or responses while Bifrost forwards traffic. You can inspect and edit headers or bodies, then resume delivery. It is designed for interactive API debugging, upstream parameter verification, downstream response simulation, auth/header troubleshooting, and temporary rewrite experiments without modifying application code.

## Common Use Cases

- Inspect the exact request headers and body sent to an upstream server.
- Modify request method, URL/query, headers, or body before forwarding upstream.
- Edit response status, headers, or body before the client receives them to test edge cases or error handling.
- Scope interactive pauses to a single host, port, or path instead of interrupting unrelated traffic.

Avoid keeping Breakpoint enabled on overly broad patterns. Because matched traffic waits for manual resume or timeout, wide patterns can pile up connections and increase CPU/memory overhead.

## How It Works

Breakpoint has two gates:

1. The Breakpoint switch in the Traffic toolbar must be enabled.
2. The request must match a rule containing `breakpoint://request` or `breakpoint://response`.

Enabling only the toolbar switch never pauses traffic. Both gates must be active for a request or response phase to pause. Disabling Breakpoint stops new pauses and immediately releases existing pending items.

## Web UI Workflow

1. Open the Web UI and go to Traffic.
2. Enable `Breakpoint` in the toolbar.
3. Add a narrow rule on the Rules page.
4. Send a matching request.
5. Return to Traffic. The first matching pause after enabling the gate automatically selects the request and opens its phase detail once.
6. Later concurrent hits highlight their rows without stealing focus. Select any paused row manually to edit; drafts survive row switches and push reconnects for the same pause.
7. Edit request method, URL/query, headers/body, or response status, headers/body.
8. Click `Resume unchanged` to forward untouched, or `Apply & Resume` to apply your edits.

The entire pending Network row uses a theme-aware pale warning background, including rows shown by Fuzzy Search, and keeps the request/response phase indicator. It disappears immediately after resume, disabling Breakpoint, or timeout. Light and dark themes use their own warning tokens rather than a fixed light color.

The “Only paused breakpoints” checkbox combines with regular filters and Fuzzy Search. Resumed, expired, and gate-released rows leave this view immediately.

## Rule Examples

```text
api.example.com/v1/users breakpoint://request
api.example.com/v1/users breakpoint://response
api.example.com/v1/users breakpoint://request,response
```

Supported values:

- `request` or `req`: pause before sending the request upstream.
- `response` or `res`: pause after receiving the upstream response and before returning it to the client.
- `request,response`, `req,res`, `both`, or `all`: pause at both request and response phases.

Narrow patterns to an explicit host, port, path, or method. Empty or unrecognized values do not trigger Breakpoint.

## Request Breakpoint

`breakpoint://request` pauses before upstream forwarding. After resume, the upstream receives the edited method, URL/query, headers, and body. If the body exceeds the safe capture limit, the UI marks it as omitted; you can still edit method, URL/query, and headers while preserving the original body.

## Response Breakpoint

`breakpoint://response` pauses after the upstream responds and before delivery to the client. A response body is editable when it declares an explicit `Content-Length` within the byte limit, including binary payloads. Unknown-length, oversized, or continuous streaming responses pause immediately at the header stage as header-only, preserving the original stream after resume. Supported compression is decoded for UTF-8/Base64 editing and re-encoded according to the final `Content-Encoding` on resume. Unknown or invalid encodings expose bounded raw bytes as Base64. Response status edits must be in 200–599; 1xx interim statuses cannot be submitted as final responses. Changing the status to 204 or 304 clears the body and removes `Content-Length` / `Transfer-Encoding`.

## Body Format and Validation

Select UTF-8 or Base64 in the body editor. `body_encoding` is `utf8` or `base64`; `body_representation` is `decoded` for supported compression and `raw` for unknown encodings. Base64 preserves bytes that cannot be decoded as UTF-8.

Capture and edits share `max_body_bytes` (1 MiB default, 10 MiB maximum). Invalid Base64, oversized edits, edits to omitted/bodyless bodies, and unsupported encoding conversions return an error while keeping the pause open for correction rather than silently discarding edits. Infinite streams are never fully buffered. Declared-length capture has a 2-second deadline; a stalled sender converts to header-only pause, and resume replays the captured prefix plus the remaining stream. HEAD response bodies are not editable; 204 and 304 responses discard payloads on resume.

## Timeout Configuration

Configure **Breakpoint Auto-Resume Timeout** in `Settings -> Performance`:

- Default: 30 seconds.
- Allowed range: 5 seconds to 5 minutes.
- On timeout: Bifrost resumes the original request or response automatically without applying uncommitted edits.

The countdown derives the remaining duration from the server time and deadline returned by the proxy, so clock skew between a remote Web UI and the proxy does not make the pause appear expired early.

## Performance and Safety Recommendations

- Keep Breakpoint disabled by default and enable it only during active debugging.
- Use precise patterns instead of pausing an entire domain or all traffic.
- Pause only the phase you need (`breakpoint://request` or `breakpoint://response`).
- Disable Breakpoint or the rule when finished.
- Lower the Auto-Resume Timeout or narrow your rule scope if request queuing increases.

## API Automation

Enable or disable the global Breakpoint gate:

```bash
curl -sS -X POST http://127.0.0.1:9900/_bifrost/api/breakpoint/settings \
  -H 'Content-Type: application/json' \
  --data '{"enabled":true,"max_body_bytes":1048576}'
```

Update Auto-Resume Timeout:

```bash
curl -sS -X PUT http://127.0.0.1:9900/_bifrost/api/config/performance \
  -H 'Content-Type: application/json' \
  --data '{"breakpoint_timeout_ms":30000}'
```

Resume a paused item:

```bash
curl -sS -X POST http://127.0.0.1:9900/_bifrost/api/breakpoint/resume \
  -H 'Content-Type: application/json' \
  --data '{
    "request_id": "REQ-xxxx",
    "phase": "request",
    "headers": [["X-Debug", "1"]],
    "body": "edited body"
  }'
```

Query current pending pauses (also used by the UI after refresh or push reconnect):

```bash
curl -sS http://127.0.0.1:9900/_bifrost/api/breakpoint/pending
```

Full API schemas are available in Web UI Swagger or at `/_bifrost/api/openapi.json`.

## Troubleshooting

**Why did traffic not pause after enabling Breakpoint?**

Confirm the request matched a rule containing `breakpoint://request` or `breakpoint://response`. On standard and nonstandard TLS ports, an enabled matching Breakpoint rule automatically requests scoped TLS interception unless `tlsIntercept://false` explicitly wins. HTTP/1.1 clients that omit ALPN (including some Windows Schannel flows) are also detected after decryption. The client must trust the Bifrost CA; the toolbar reminds you when global TLS interception is off.

**Why is the body not editable?**

Usually the body exceeds `max_body_bytes`, the response must remain streaming, or it is a bodyless response (`HEAD`, `204`, `304`). Binary payloads within the size limit can be edited in Base64 mode.

**What if requests stay pending too long?**

Click Resume or wait for the Auto-Resume Timeout, then reduce the timeout in `Settings -> Performance` and narrow your Breakpoint rule.
