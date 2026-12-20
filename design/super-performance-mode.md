# Super Performance Mode

## Capture contract

The default is off. `bifrost start --super-performance-mode` persists
`traffic.super_performance_mode`. Settings → Performance and
`PUT /_bifrost/api/config/performance` update the same setting. The mode applies
to traffic capture. It leaves TLS policy, authentication, process identification,
routing, forwarding, rewriting and the separate operational logs unchanged.

The Network list, live updates, filters, header inspection, timing, errors and
rule matches remain available. Headers may be sensitive. Normal capture history
remains visible until explicitly removed or expired. Memory-only records are
never backfilled to SQLite. Restart loses these records and all usage counters.

## Record lifecycle

The admin ingress sends new metadata to a bounded window in TrafficDbStore.
It shares sequence numbers, statistics and notifications with the normal writer.
Readers combine pages by sequence or timestamp with a unique sequence tie-breaker.
Updates use the original slot and never promote it in eviction order. Expiry,
clear, explicit deletion and capacity eviction update the record statistics.
The window uses the record limit and an estimated 32 MiB metadata budget.
This budget covers record structures and the main variable-length fields. It is
not a bound on process RSS or on the separate normal-mode cache.

Streaming paths count progress and completion without creating capture buffers
or body writers. Capture-only decode scripts, frame content and derived bodies
are skipped. A forwarding rule that needs a body may still process it transiently.
Ordinary mode can persist its own traffic before and after the switch.

## Usage

`GET /_bifrost/api/metrics/usage` returns process-local totals and independent
breakdowns by account, bound device, destination and source IP. Settings →
Metrics → Live traffic refreshes each second while visible. Existing traffic
statistics describe retained records. Usage survives eviction and resets on
clear-all or restart. Deleting selected rows leaves totals intact.

* An authenticated encrypted listener supplies protocol and username. Use the
  managed device name first, then the exact published binding. Unknown
  identities stay unassigned.
* Inspected requests count by ID. A bounded 16,384-entry ledger reconciles stream
  progress with cumulative snapshots using positive deltas. Very late updates
  after eviction can be missed. Opaque TCP streams and UDP destinations use
  forwarding counters. No request or domain is inferred from encrypted payloads.
* Upload is toward the upstream, download toward the client. Count HTTP body
  or WebSocket payload bytes, relayed TCP bytes and UDP datagram payloads at
  this instance. Do not add these independent dimensions or different proxy
  hops together. This is operational telemetry, unsuitable for billing.
* Rates in `upload_bps` and `download_bps` use **bytes per second**, averaged
  over three one-second buckets including the current bucket. Idle rates decay
  to zero. Each dimension holds up to 4,096 labels plus unassigned and other.
  A label above 512 bytes also goes to other. Active tunnels keep their counter
  references through clear-all and start contributing new bytes immediately.

## Verification

See [runtime scenarios](../human_tests/super-performance-mode.md) for HTTP,
Trojan TCP/UDP, WebSocket, SSE, real Edge and a bounded loopback load test.
Unit tests cover mixed pagination, replacement, eviction, expiry, restart,
rate decay, clear during transfer and duplicate updates.
