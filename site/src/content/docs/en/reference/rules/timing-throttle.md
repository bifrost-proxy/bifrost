---
title: "Delay & Throttling"
description: "Request/response delays and upload/download throughput limiting."
editLink: false
---

> This page is automatically synced from `docs-en/rules/timing-throttle.md`.
> **English** | [中文](../../../reference/rules/timing-throttle)

# Delay and Throttling Rules

This guide covers rules for simulating network latency (`reqDelay`, `resDelay`) and upload/download bandwidth limits (`reqSpeed`, `resSpeed`).

## Syntax and Units

| Protocol | Unit | Effect |
| --- | --- | --- |
| `reqDelay://ms` | Milliseconds | Delay before forwarding the request upstream (HTTPS + TLS interception only; see caveat below) |
| `resDelay://ms` | Milliseconds | Delay before returning the response to the client |
| `reqSpeed://kb_per_sec` | KB/s (`value * 1024` bytes/s) | Limit upload throughput |
| `resSpeed://kb_per_sec` | KB/s (`value * 1024` bytes/s) | Limit download throughput |

> **Caveat (`reqDelay`)**: `reqDelay` takes effect only on TLS-intercepted (HTTPS) traffic; on plain HTTP requests it is currently a no-op. `resDelay`, `reqSpeed`, and `resSpeed` work on both plain HTTP and HTTPS.

## Examples

```txt
www.example.com reqDelay://1000
www.example.com/api resDelay://2000
www.example.com/upload reqSpeed://50
www.example.com/download resSpeed://100
www.example.com host://backend.local resDelay://1000 includeFilter://m:POST
```

## Typical Network Simulation Profiles

| Network Profile | Example Rule (use HTTPS + `tlsIntercept://` for `reqDelay`) |
| --- | --- |
| 2G (GPRS) | `www.example.com reqDelay://500 resDelay://1000 reqSpeed://5 resSpeed://10` |
| 3G | `www.example.com reqDelay://100 resDelay://200 reqSpeed://50 resSpeed://100` |
| 4G | `www.example.com reqDelay://50 resDelay://50 reqSpeed://500 resSpeed://1000` |
| High latency | `www.example.com reqDelay://1000 resDelay://1000` |

Ensure client timeouts exceed the configured delay when testing timeout or retry behavior.
