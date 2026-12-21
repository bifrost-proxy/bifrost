# Persistent forwarding statistics

Use the existing usage meter as the sole source of aggregate requests, flows, upload,
download and three-second rates in live, pushed and history samples. Do not add the
protocol collector again. Protocol diagnostics, QPS, peaks, active connections and
retained-record queries remain scoped to their respective lifetimes.

One writer per data directory checkpoints changed counters every five seconds and on
orderly shutdown. Write a private temporary file then atomically replace the previous
snapshot. Persist aggregate keys and counters only. Never persist the request ledger,
speed samples, per-connection metadata, headers, bodies or frames in that snapshot.
Restarts retain totals, including unknown and overflow groups. A full clear resets the
checkpoint before acknowledging the API. Each proxy hop measures its own transfers.
Tests cover two live processes, mixed HTTP and VPN traffic, abrupt and graceful stops,
clear and resume, bad input, concurrency and absence of captured details.
