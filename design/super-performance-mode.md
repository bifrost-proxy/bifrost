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
never backfilled to SQLite. Restart discards these records and speed samples. Aggregate counters survive.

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

`GET /_bifrost/api/metrics/usage` returns persistent totals and independent
breakdowns by account, bound device, destination and source IP. Settings →
Observability → Traffic analysis refreshes each second while visible. Existing traffic
statistics describe retained records. Usage survives eviction and resets on
clear-all. See [persistent usage](persistent-usage.md) for the storage boundary. Deleting selected rows leaves totals intact.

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

## Opaque VPN connections in Network

An authenticated relay opens one memory-only row per TCP stream or UDP
association and destination when performance mode is enabled. The lifetime is
the relay's, including cancellation and idle teardown. A packet is not a row.
Inspected HTTP streams continue through their normal request path. Snapshot
the authenticated account, device label, client address, ingress and requested
destination at creation. A name can come from the requested domain or the
existing SNI / Host hint. Otherwise display the IP. Do not perform extra DNS
lookups or infer identity from an IP. The WireGuard listener attaches its
authenticated outer peer as the ingress and preserves the inner source for
routing and the client tooltip. With a shared direct UDP socket the resolved
peer is the accounting key. Aliases to that endpoint share its initial name.

The traffic API exposes an optional `vpn` object with `device_name`, `client_port`,
`target_port` and optional `tunnel_source`. Use `device_name`, `device_name_match`,
`device_name_empty` and inclusive `upload_bytes_min/max` and
`download_bytes_min/max` conditions on GET traffic or POST traffic/query.
The effective connection state is `ss.is_open` in compact rows. Progress
coalesces over 250 ms while the relay is active. On close the final counters
are published immediately without waiting for a scheduled update.

The existing relay meter feeds both aggregate counters and a bounded metadata
window. Coalesce progress and flush the final byte totals at close. Update only
the original in-memory ID, even across mode changes. A removed or evicted row
cannot reappear on a late packet. Keep the listener's socket state independent
of the WebSocket frame monitor. The existing Network page scanner combines
identity, destination, transport and numeric byte filters on initial load,
pagination and pushed updates. The flow has no stored payload, HTTP status or
synthetic request headers.

Verify via [VPN Network scenarios](../human_tests/vpn-network-flows.md),
unit tests of lifecycle, filters and retention, actual TCP/UDP
clients, chained loopback Bifrost instances and the Edge Network page.

## Settings and Network

The existing `settings?tab=metrics` route opens the usage table and a bounded
60-second rate series. Activity and status bar traffic links open this view.
Resource and request links open runtime health. The mode indicator links to
the existing Performance setting without changing it. Return from Network
restores selection, search, sorting, pagination and both scroll offsets.
A single request runs while the analysis view is
visible. Abort on hide, back off on failure and leave gaps across interruptions.
Neither the historical CPU samples nor the proxy byte counters are VPN rates.
The protocol matrix, application and proxy host tables share a second view.
Runtime health owns CPU and memory history, sorted and deduplicated by time.

Keep one drill-down in tab memory. Only a random reference enters the route.
Network applies it together with existing filters on retained and pushed rows.
Match devices on VPN snapshots and include anonymous HTTP in the unassigned
bucket. Avoid guessing a missing device for authenticated inspected requests.
Use the ingress protocol and exact username
for composite account labels. Never expand an overflow bucket to all traffic.
A missing reference on refresh shows a return action. This view does not add
a persistence layer or attempt to correlate labels across relays.

## Verification

See [runtime scenarios](../human_tests/super-performance-mode.md) for HTTP,
Trojan TCP/UDP, WebSocket, SSE, real Edge and a bounded loopback load test.
Unit tests cover mixed pagination, replacement, eviction, expiry, restart,
rate decay, clear during transfer and duplicate updates.
