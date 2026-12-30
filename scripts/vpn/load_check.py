"""Check complete load.py JSONL runs. Thresholds refer to the isolated VM."""

import argparse
import json
from pathlib import Path
from statistics import median


def expected(suite, minutes):
    if suite == "overload":
        return [
            ("overload", 2048, 65536, "down"),
            ("recovery", 1, 1 << 20, "down"),
            ("overload", 4096, 65536, "down"),
        ]
    if suite == "reuse":
        return [("reuse", 1, 8192, "reuse")] * 6
    if suite == "multi":
        return [("competing", 32, 8 << 20, "both")]
    if suite == "bulk":
        return [
            ("bulk", n, max(65536, 33554432 // n), "down")
            for n in (1, 8, 32, 64, 128, 256, 512, 1024)
        ] + [
            ("bulk", n, size, d)
            for d in ("up", "both", "down")
            for n, size in ((1, 100 << 20), (32, 2 << 20))
        ]
    if suite == "wan":
        return [
            (f"rtt{d}-loss{loss}", 4, 262144, "both")
            for d, loss in [(d, 0) for d in (1, 20, 50, 100, 200)]
            + [(20, x) for x in (0.1, 1, 3, 5)]
        ]
    if suite == "large":
        return [("gib", 1, 1 << 30, d) for d in ("up", "down", "both")]
    return [(f"minute{i}", 1, 60 << 20, "paced") for i in range(1, minutes + 1)]


def check(rows, suite, minutes, tail_ms):
    cases = [
        ("warmup", 1, 1 << 20, "down"),
        *expected(suite, minutes),
        ("recovery", 1, 1 << 20, "down"),
    ]
    actual = [(r["label"], r["n"], r["size"], r["direction"]) for r in rows]
    if actual != cases:
        return ["missing or unexpected load steps"]
    problems = []
    for r in rows:
        key = f"{r['label']}/{r['n']}/{r['direction']}"
        if r["label"] == "reuse" and (r["max_ms"] is None or r["max_ms"] > 1000):
            problems.append(f"{key} slow tuple reuse")
        if r["label"] == "competing":
            other = r["second"]
            if (
                other["ok"] != 96
                or not other["udp_ok"]
                or other["p99"] is None
                or other["p99"] >= 1000
            ):
                problems.append(f"{key} second client {other}")
        if r["errors"] or r["ok"] != r["n"] or r["mbps"] <= 0:
            problems.append(f"{key} {r['ok']}/{r['n']} {r['errors']}")
        if r["label"] in ("warmup", "recovery") and (
            not r["udp_ok"] or r["seconds"] > 2
        ):
            problems.append(f"{key} health probe failed")
        if r["label"] == "bulk" and r["max_ms"] is not None and r["max_ms"] > tail_ms:
            problems.append(f"{key} tail {r['max_ms']}ms")
        if r["direction"] == "paced" and (
            r["seconds"] < 59.9
            or not r["udp_sent"]
            or r["udp_ok"] < r["udp_sent"] * 0.95
        ):
            problems.append(f"{key} short interval or UDP loss over 5%")
        if any(
            p["queue_peak"] > 2048 or p["bytes_peak"] > 2048 * 1280
            for p in r.get("peers", [])
            if p
        ):
            problems.append(f"{key} queue exceeded capacity")
    if suite == "soak":
        # A response-driven probe can report 100% delivery while waiting
        # for a delayed TCP ACK on every datagram. Ignore isolated spikes.
        latency = [r["udp_p99"] for r in rows[1:-1]]
        if None in latency or median(latency) > 30:
            problems.append("missing UDP latency or median minute P99 over 30ms")
    return problems


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument(
        "suite", choices=["bulk", "large", "wan", "soak", "multi", "reuse", "overload"]
    )
    cli.add_argument("files", nargs="+", type=Path)
    cli.add_argument(
        "--minutes", type=int, choices=range(1, 1441), metavar="1..1440", default=30
    )
    cli.add_argument("--tail-ms", type=int, default=9000)
    args = cli.parse_args()
    missing = {"wireguard", "tuic", "trojan", "ss", "hysteria2"}
    failures = []
    for path in args.files:
        rows = [json.loads(line) for line in path.read_text().splitlines()]
        protocols = {r["protocol"] for r in rows}
        if len(protocols) != 1 or not protocols <= missing:
            failures.append(f"{path} missing, repeated or mixed protocol")
            continue
        missing -= protocols
        failures.extend(
            f"{path} {p}" for p in check(rows, args.suite, args.minutes, args.tail_ms)
        )
    if missing:
        failures.append(f"missing protocols {sorted(missing)}")
    if failures:
        raise SystemExit("\n".join(failures))
    print(f"{args.suite} passed for all five protocols")


if __name__ == "__main__":
    main()
