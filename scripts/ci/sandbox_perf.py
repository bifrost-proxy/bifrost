"""Gate Linux QuickJS measurements against budgets, the local fast path and recent main."""

import argparse
import json
import math
import os
from pathlib import Path
from statistics import median

# Fixed ceilings apply even on a cache miss. Units are part of every key.
LIMITS = {
    "startup_p50_ms": 30,
    "startup_p95_ms": 65,
    "first_p50_ms": 2,
    "cold_p95_ms": 80,
    "worker_0_p50_ms": 0.5,
    "worker_0_p95_ms": 1,
    "worker_1024_p50_ms": 0.6,
    "worker_65536_p50_ms": 2,
    "worker_1048576_p50_ms": 18,
    "auto_0_p50_ms": 3,
    "process_0_p50_ms": 4,
    "auto_65536_p50_ms": 6,
    "process_65536_p50_ms": 8,
    "auto_1048576_p50_ms": 35,
    "process_1048576_p50_ms": 45,
    "auto_concurrent_p50_ms": 15,
    "process_concurrent_p50_ms": 20,
    "sustained_p95_ms": 40,
    "sustained_p99_ms": 100,
    "ready_mib": 48,
    "worker_0_mib": 48,
    "worker_1048576_mib": 80,
    "pool_worker_max_mib": 64,
    "parent_growth_mib": 64,
}
# Absolute tolerance for timing noise in paired runs on the same machine.
PAIRED = {"0": 0.20, "65536": 0.35, "1048576": 2, "concurrent": 1}
WINDOW = 5


def validate(report):
    for name in LIMITS:
        value = report.get(name)
        if (
            type(value) not in (int, float)
            or not math.isfinite(value)
            or value < 0
            or (value == 0 and name != "parent_growth_mib")
        ):
            raise ValueError(f"Missing or invalid measurement: {name}")


def evaluate(report, history):
    validate(report)
    for sample in history:
        validate(sample)
    failures = []
    for key, cap in LIMITS.items():
        value = report[key]
        if value > cap:
            failures.append(f"{key} {value} exceeds ceiling {cap}")
        # Ignore noisy individual tails for cross-run comparisons.
        if len(history) >= 3 and key != "parent_growth_mib" and key.endswith(("_p50_ms", "_mib")):
            base = median(row[key] for row in history)
            limit = base * 1.25 + 2 if key.endswith("_mib") else base * 1.50 + 0.05
            if value > limit:
                failures.append(f"{key} {value} exceeds main limit {limit:.3f} (median {base:.3f})")
    for workload, margin in PAIRED.items():
        fast = report[f"auto_{workload}_p50_ms"]
        process = report[f"process_{workload}_p50_ms"]
        limit = fast * 1.60 + margin
        if process > limit:
            failures.append(f"process {workload} {process} ms exceeds paired limit {limit:.3f} ms")
    return failures


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--report", type=Path, default=Path("target/sandbox-perf.json"))
    parser.add_argument("--history", type=Path, default=Path("target/sandbox-history/window.json"))
    parser.add_argument("--record", action="store_true")
    args = parser.parse_args()
    report = json.loads(args.report.read_text())
    history = json.loads(args.history.read_text())[-WINDOW:] if args.history.exists() else []
    failures = evaluate(report, history)
    print(f"QuickJS benchmark: {len(history)} previous main samples")
    if summary := os.getenv("GITHUB_STEP_SUMMARY"):
        with open(summary, "a") as output:
            print("## QuickJS benchmark", file=output)
            print("| Metric | Measured | Ceiling | Main median |", file=output)
            print("|---|---:|---:|---:|", file=output)
            for key, cap in LIMITS.items():
                base = median(row[key] for row in history) if history else "—"
                print(f"| {key} | {report[key]} | {cap} | {base} |", file=output)
    if failures:
        raise SystemExit("\n".join(failures))
    if args.record:
        args.history.parent.mkdir(exist_ok=True, parents=True)
        args.history.write_text(json.dumps((history + [report])[-WINDOW:]))
    print("Sandbox performance checks passed")


if __name__ == "__main__":
    main()
