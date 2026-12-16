#!/usr/bin/env python3
"""Paired macOS system-proxy measurements for #574. See macos_proxy_benchmark.md.

The built-in probe runs *status only*. A separately reviewed isolated UI fixture
can call collect() with its own driver. There is no proxy mutation or elevation
code in this collector. Importing it never touches the OS proxy configuration.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import re
import stat
import subprocess
import sys
import tempfile
import time
from pathlib import Path

COUNTS = (1, 4, 12, 24)
ROLES = ("main", "candidate")
LIMIT_US = 300_000_000
TARGET = {"p50": 1_000_000, "p95": 2_000_000}


class AuthorizationCancelled(Exception):
    """The external UI driver observed a user cancellation, not a timeout."""


def require(condition, reason):
    if not condition:
        raise ValueError(reason)


def check_runner():
    expected = {
        "GITHUB_ACTIONS": "true", "RUNNER_ENVIRONMENT": "github-hosted",
        "RUNNER_OS": "macOS", "GITHUB_REPOSITORY": "bifrost-proxy/bifrost",
        "BIFROST_NATIVE_PROXY_CI": "1",
    }
    require(sys.platform == "darwin" and os.geteuid() != 0
            and all(os.getenv(k) == v for k, v in expected.items())
            and re.fullmatch("[1-9][0-9]*", os.getenv("GITHUB_RUN_ID", "")),
            "requires an opted-in disposable GitHub-hosted macOS runner, not root")


def snapshot():
    """Current-set enabled IDs and proxy dictionaries; never save raw values."""
    import ctypes as c
    import plistlib
    from contextlib import ExitStack

    def framework(name):
        return c.CDLL(f"/System/Library/Frameworks/{name}.framework/{name}")

    cf, sc = framework("CoreFoundation"), framework("SystemConfiguration")
    ptr, idx = c.c_void_p, c.c_long

    def bind(lib, name, result, *args):
        fn = getattr(lib, name)
        fn.argtypes, fn.restype = args, result
        return fn

    release = bind(cf, "CFRelease", None, ptr)
    make_str = bind(cf, "CFStringCreateWithCString", ptr, ptr, c.c_char_p, c.c_uint32)
    serialize = bind(cf, "CFPropertyListCreateData", ptr, ptr, ptr, idx, idx, ptr)
    length = bind(cf, "CFDataGetLength", idx, ptr)
    data = bind(cf, "CFDataGetBytePtr", ptr, ptr)
    count = bind(cf, "CFArrayGetCount", idx, ptr)
    item = bind(cf, "CFArrayGetValueAtIndex", ptr, ptr, idx)
    enabled = bind(sc, "SCNetworkServiceGetEnabled", c.c_ubyte, ptr)
    identifier = bind(sc, "SCNetworkServiceGetServiceID", ptr, ptr)
    protocol = bind(sc, "SCNetworkServiceCopyProtocol", ptr, ptr, ptr)
    configured = bind(sc, "SCNetworkProtocolGetConfiguration", ptr, ptr)
    active = bind(sc, "SCNetworkProtocolGetEnabled", c.c_ubyte, ptr)
    with ExitStack() as resources:
        def owned(ref):
            require(ref, "native snapshot unavailable")
            resources.callback(release, ref)
            return ref

        def read(ref):
            require(ref, "null property list")
            blob = owned(serialize(None, ref, 200, 0, None))  # binary plist v1
            size = length(blob)
            require(0 < size <= 1024 * 1024 and data(blob), "invalid native snapshot")
            return plistlib.loads(c.string_at(data(blob), size))

        name = owned(make_str(None, b"Bifrost benchmark", 0x08000100))
        prefs = owned(bind(sc, "SCPreferencesCreate", ptr, ptr, ptr, ptr)(None, name, None))
        current = owned(bind(sc, "SCNetworkSetCopyCurrent", ptr, ptr)(prefs))
        services = owned(bind(sc, "SCNetworkSetCopyServices", ptr, ptr)(current))
        proxy_type = ptr.in_dll(sc, "kSCNetworkProtocolTypeProxies")
        result = {}
        for i in range(count(services)):
            service = item(services, i)
            require(service, "missing service")
            if not enabled(service):
                continue
            service_id = read(identifier(service))
            require(type(service_id) is str and service_id and service_id not in result,
                    "missing or duplicate service ID")
            proxy = owned(protocol(service, proxy_type))
            config = configured(proxy)
            result[service_id] = (bool(active(proxy)), read(config) if config else None)
        effective = owned(bind(sc, "SCDynamicStoreCopyProxies", ptr, ptr)(None))
        return result, read(effective)


def fingerprint(services):
    return hashlib.sha256(json.dumps(sorted(services)).encode()).hexdigest()


def clean_fixture(services, effective):
    for cfg in [effective] + [cfg or {} for _, cfg in services.values()]:
        require(not any(cfg.get(key) for key in (
            "HTTPEnable", "HTTPSEnable", "SOCKSEnable", "ProxyAutoConfigEnable",
            "ProxyAutoDiscoveryEnable", "HTTPUser", "HTTPSUser")),
            "pre-existing routing or identity; refusing UI driver")


def verify_active(services, effective, before, port):
    """A successful Apply request alone does not prove configd activation."""
    require(type(port) is int and 1024 <= port <= 65535 and port != 9900, "invalid test port")
    require(services.keys() == before.keys(), "active service IDs changed")
    managed = {"HTTPEnable", "HTTPProxy", "HTTPPort", "HTTPSEnable", "HTTPSProxy", "HTTPSPort",
               "ExceptionsList"}
    for service_id, (_, cfg) in services.items():
        old = before[service_id][1] or {}
        require({k: v for k, v in (cfg or {}).items() if k not in managed}
                == {k: v for k, v in old.items() if k not in managed},
                "untouched proxy fields changed")
    for config in [effective] + [cfg if active else None for active, cfg in services.values()]:
        for scheme in ("HTTP", "HTTPS"):
            require(isinstance(config, dict) and config.get(scheme + "Enable") == 1
                    and config.get(scheme + "Proxy") == "127.0.0.1"
                    and config.get(scheme + "Port") == port, "routing not active")


def status(binary):
    import resource
    with tempfile.TemporaryDirectory() as home:
        env = {
            "PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "LC_ALL": "C", "HOME": home,
            "BIFROST_DATA_DIR": home + "/data", "BIFROST_DISABLE_TRAY": "1",
            "BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT": "1",
            "BIFROST_SYSTEM_PROXY_DISABLE_LAUNCHD_INSTALL": "1",
            "BIFROST_SYSTEM_PROXY_DISABLE_LIFECYCLE_HELPER": "1",
        }
        before = resource.getrusage(resource.RUSAGE_CHILDREN)
        start = time.monotonic_ns()
        proc = subprocess.run([binary, "--port", "18889", "system-proxy", "status"], capture_output=True,
                              stdin=subprocess.DEVNULL, timeout=120, env=env, cwd=home, check=True)
        elapsed = (time.monotonic_ns() - start) // 1000
        after = resource.getrusage(resource.RUSAGE_CHILDREN)
        # CLI status can exit 0 even when get_current failed.
        lines = proc.stdout.splitlines()
        require(b"Supported: true" in lines and b"Failed to get system proxy" not in proc.stderr
                and any(re.fullmatch(rb"Enabled:\s+(true|false)", line) for line in lines),
                "status unavailable")
        cpu = after.ru_utime - before.ru_utime + after.ru_stime - before.ru_stime
        live = []
        for field in (b"Enabled:", b"Host:", b"Port:", b"Bypass:"):
            match = [line for line in lines if line.startswith(field)]
            require(len(match) == 1, "incomplete or duplicate status")
            live.extend(match)
        return {"wall_us": elapsed, "cpu_us": round(cpu * 1e6),
                "live_sha256": hashlib.sha256(b"\n".join(live)).hexdigest()}


def order(rounds):
    for i in range(1, rounds + 1):
        for role in ROLES if i % 2 else reversed(ROLES):
            yield i, role


def hex_value(value, size):
    return type(value) is str and value != "0" * size and re.fullmatch(f"[0-9a-f]{{{size}}}", value)


def validate_header(h):
    require(set(h) == {"schema", "kind", "auth", "services", "rounds", "ids_sha256",
                       "macos", "arch", "run_id", *ROLES}, "unknown header")
    require(h["schema"] == "bifrost-macos-current-set/1" and h["kind"] in ("status", "web", "desktop")
            and h["auth"] in (("none",) if h["kind"] == "status" else ("direct", "sudo", "gui")),
            "invalid source or authorization mode")
    require(type(h["services"]) is int and h["services"] in COUNTS
            and type(h["rounds"]) is int and 30 <= h["rounds"] <= 1000
            and hex_value(h["ids_sha256"], 64), "invalid service inventory or round count")
    require(re.fullmatch(r"[0-9]+(?:\.[0-9]+){1,2}", h["macos"])
            and h["arch"] in ("arm64", "x86_64")
            and re.fullmatch("[1-9][0-9]*", h["run_id"]), "missing host")
    require(all(set(h[r]) == {"sha", "binary_sha256"} for r in ROLES), "invalid build identity")
    for key, size in (("sha", 40), ("binary_sha256", 64)):
        require(all(hex_value(h[r][key], size) for r in ROLES)
                and h["main"][key] != h["candidate"][key], "missing or identical builds")


def validate_sample(h, row, pair, paths):
    i, role = pair
    require(set(row) == {"round", "role", "sha", "ids_sha256", "sample"}, "incomplete attempt")
    require(type(row["round"]) is int and row["round"] == i and row["role"] == role
            and row["sha"] == h[role]["sha"] and row["ids_sha256"] == h["ids_sha256"],
            "wrong pair order, build or service set")
    m = row["sample"]
    require(type(m["wall_us"]) is int and 0 < m["wall_us"] <= LIMIT_US
            and type(m["cpu_us"]) is int and 0 < m["cpu_us"] <= LIMIT_US * 256,
            "invalid elapsed time or CPU")
    if h["kind"] == "status":
        require(set(m) == {"wall_us", "cpu_us", "live_sha256"} and hex_value(m["live_sha256"], 64)
                and paths.setdefault("live", m["live_sha256"]) == m["live_sha256"],
                "live status differs; not comparable")
        return
    require(set(m) == {"wall_us", "cpu_us", "ui_us", "prompt_windows_us", "subprocesses", "path",
                       "auth", "owned", "restored", "route_verified", "trace_sha256", "counter_source"}
            and m["owned"] is True and m["restored"] is True and m["route_verified"] is True
            and m["auth"] == h["auth"]
            and m["counter_source"] == "complete-process-tree-trace"
            and hex_value(m["trace_sha256"], 64), "invalid UI evidence")
    require(m["path"] in ("legacy", "batch-read", "batch-write", "fallback")
            and paths.setdefault(role, m["path"]) == m["path"], "mixed execution paths")
    require(type(m["ui_us"]) is int and 0 < m["ui_us"] <= LIMIT_US
            and type(m["subprocesses"]) is int and 0 <= m["subprocesses"] <= 100_000,
            "invalid UI or process count")
    windows = m["prompt_windows_us"]
    require(type(windows) is list and (not windows or h["auth"] == "gui"), "unjustified prompt")
    previous = 0
    for start, end in windows:
        require(type(start) is int and type(end) is int and
                previous <= start < end < min(m["ui_us"], m["wall_us"]), "invalid prompt interval")
        previous = end


def binary_identity(path, sha):
    mode = path.stat().st_mode
    require(path.is_absolute() and stat.S_ISREG(mode) and os.access(path, os.X_OK)
            and not mode & (stat.S_ISUID | stat.S_ISGID), "invalid or privileged binary")
    digest = hashlib.sha256()
    marker = b"BIFROST_PROXY_TEST_IO_CAPABILITY_V1"
    tail = b""
    with path.open("rb") as file:
        for block in iter(lambda: file.read(1024 * 1024), b""):
            require(marker not in tail + block, "refusing fixture binary")
            digest.update(block)
            tail = block[-len(marker):]
    return {"sha": sha, "binary_sha256": digest.hexdigest()}


def collect(output, builds, services, rounds=30, *, kind="status", auth="none", driver=None):
    """builds: role -> (absolute binary Path, full SHA). driver runs one UI cycle."""
    check_runner()
    require((kind == "status") == (driver is None), "wrong driver for capture")
    initial = snapshot()
    if driver is not None:
        clean_fixture(*initial)
    require(len(initial[0]) == services, "wrong actual enabled service count")
    h = {"schema": "bifrost-macos-current-set/1", "services": services, "rounds": rounds,
         "ids_sha256": fingerprint(initial[0]), "kind": kind, "auth": auth,
         "run_id": os.environ["GITHUB_RUN_ID"], "macos": platform.mac_ver()[0],
         "arch": platform.machine(), **{r: binary_identity(*builds[r]) for r in ROLES}}
    validate_header(h)
    paths = {}
    with output.open("x", encoding="utf-8") as raw:
        def emit(record):
            print(json.dumps(record, sort_keys=True), file=raw, flush=True)
        emit(h)
        completed = 0
        try:
            for i, role in order(rounds):
                require(snapshot() == initial, "fixture drift before attempt")
                started = time.monotonic_ns()
                clicked = observed = None

                def begin():
                    nonlocal clicked
                    require(clicked is None, "multiple UI attempts")
                    clicked = time.monotonic_ns()

                def confirm_active(port):
                    nonlocal observed
                    require(clicked is not None and observed is None, "missing or repeated UI attempt")
                    verify_active(*snapshot(), initial[0], port)
                    observed = time.monotonic_ns()

                binary = builds[role][0]
                if driver is None:
                    measurement = status(binary)
                else:
                    measurement = driver(binary, begin, confirm_active)
                    require(observed is not None and "wall_us" not in measurement,
                            "missing activation witness")
                    measurement["wall_us"] = (observed - clicked) // 1000
                finished = time.monotonic_ns()
                require(snapshot() == initial, "fixture not restored after attempt")
                row = {"round": i, "role": role, "sha": h[role]["sha"],
                       "ids_sha256": h["ids_sha256"], "sample": measurement}
                validate_sample(h, row, (i, role), paths)
                if driver is not None:
                    require(started <= clicked <= observed <= finished
                            and measurement["ui_us"] <= (finished - clicked) // 1000,
                            "inconsistent activation witness")
                emit(row)
                completed += 1
            require(all(binary_identity(*builds[r]) == h[r] for r in ROLES), "binary changed")
        except BaseException as error:
            emit({"failed": type(error).__name__, "completed_attempts": completed,
                  "failed_attempts": int(completed < rounds * 2), "accepted": 0,
                  "timeouts": int(isinstance(error, (TimeoutError, subprocess.TimeoutExpired))),
                  "cancelled": int(isinstance(error, AuthorizationCancelled))})
            raise
        emit({"complete": True})


def percentiles(values):
    values = sorted(values)
    return {f"p{p}": values[(p * len(values) - 1) // 100] for p in (50, 95, 99)}


def report(files):
    """Reject the whole matrix before publishing *any* percentiles on failure."""
    shards, traces = {}, set()
    common = None
    for path in files:
        with path.open(encoding="utf-8") as raw:
            h = json.loads(raw.readline())
            validate_header(h)
            count = h["services"]
            require(count not in shards, "duplicate shard")
            identity = {k: v for k, v in h.items() if k not in ("services", "ids_sha256", "run_id")}
            common = common or identity
            require(common == identity, "mixed host/build/mode")
            paths, metrics = {}, {r: {} for r in ROLES}
            for pair in order(h["rounds"]):
                row = json.loads(raw.readline())
                validate_sample(h, row, pair, paths)
                m = row["sample"]
                selected = {"wall_us": m["wall_us"], "cpu_us": m["cpu_us"]}
                if h["kind"] != "status":
                    require(m["trace_sha256"] not in traces, "reused trace")
                    traces.add(m["trace_sha256"])
                    wait = sum(end - start for start, end in m["prompt_windows_us"])
                    selected.update(ui_us=m["ui_us"], auth_us=wait, subprocesses=m["subprocesses"],
                                    effective_net_us=m["wall_us"] - wait, ui_net_us=m["ui_us"] - wait,
                                    ready_net_us=max(m["wall_us"], m["ui_us"]) - wait)
                for key, value in selected.items():
                    metrics[pair[1]].setdefault(key, []).append(value)
            footer = json.loads(raw.readline())
            require(set(footer) == {"complete"} and footer["complete"] is True and not raw.read(1),
                    "failed or incomplete shard")
            shards[count] = {"run_id": h["run_id"], "rounds_per_build": h["rounds"],
                             "failed_attempts": 0, "timeouts": 0, "cancelled": 0,
                             "ids_sha256": h["ids_sha256"],
                             "paths": paths if h["kind"] != "status" else {},
                             **{r: {k: percentiles(v) for k, v in metrics[r].items()} for r in ROLES}}
    require(set(shards) == set(COUNTS), "need 1/4/12/24 actual services")
    met = None
    if common["kind"] == "desktop":
        timing = shards[12]["candidate"]["ready_net_us"]
        met = all(timing[key] <= value for key, value in TARGET.items())
    return {"comparison": common, "shards": shards, "desktop_12_target_met": met,
            "counter_source": ("RUSAGE_CHILDREN; subprocess count unavailable" if common["kind"] == "status"
                               else "complete-process-tree-trace"),
            "desktop_12_ready_net_us_threshold": TARGET}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_subparsers(dest="mode", required=True)
    modes.add_parser("inventory")
    probe = modes.add_parser("status")
    for r in ROLES:
        probe.add_argument(f"--{r}", type=Path, required=True)
        probe.add_argument(f"--{r}-sha", required=True)
    probe.add_argument("--services", type=int, choices=COUNTS, required=True)
    probe.add_argument("--rounds", type=int, default=30)
    probe.add_argument("--out", type=Path, required=True)
    modes.add_parser("report").add_argument("raw", nargs=4, type=Path)
    args = vars(parser.parse_args())
    try:
        if args["mode"] == "inventory":
            check_runner()
            services, _ = snapshot()
            require(services, "empty current set")
            print(json.dumps({"enabled_services": len(services), "ids_sha256": fingerprint(services)}))
            return 0
        if args["mode"] == "status":
            builds = {r: (args[r].resolve(strict=True), args[r + "_sha"]) for r in ROLES}
            collect(args["out"], builds, args["services"], args["rounds"])
            return 0
        summary = report(args["raw"])
    except (ValueError, KeyError, TypeError, AttributeError, OSError, subprocess.SubprocessError) as error:
        # Never echo native configuration, process output, credentials or traces.
        print(f"Invalid benchmark: {type(error).__name__}; no accepted matrix", file=sys.stderr)
        return 2
    print(json.dumps(summary, indent=2, sort_keys=True))
    if summary["desktop_12_target_met"] is None:
        return 3
    return int(summary["desktop_12_target_met"] is False)


if __name__ == "__main__":
    sys.exit(main())
