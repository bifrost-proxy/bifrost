#!/usr/bin/env python3
"""Mac mini ABBA. Run manually, never point at an existing proxy."""
import argparse
import http.client
import json
import math
import os
from pathlib import Path
import socket
import socketserver
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread

V4 = "127.0.0.1"


class Origin(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_GET(self):
        self.send_response(200)
        self.send_header("Content-Length", "4")
        self.end_headers()
        self.wfile.write(b"pong")

    def log_message(self, *args):
        pass


class Echo(socketserver.StreamRequestHandler):
    def handle(self):
        while data := self.rfile.read(4):
            assert data == b"ping"
            self.wfile.write(b"pong")


@contextmanager
def destination(protocol):
    server, handler = ((ThreadingHTTPServer, Origin) if protocol == "HTTP"
                       else (socketserver.ThreadingTCPServer, Echo))
    with server((V4, 0), handler) as origin:
        origin.request_queue_size = 64
        origin.socket.listen(64)
        thread = Thread(target=origin.serve_forever, daemon=True)
        thread.start()
        try:
            yield origin.server_address[1]
        finally:
            origin.shutdown()
            thread.join()


def cpu_ms(pid):
    # macOS ps time is accumulated user + system CPU with 10 ms resolution.
    raw = subprocess.check_output(["ps", "-p", str(pid), "-o", "time="], text=True).strip()
    return round(1000 * sum(float(v) * 60 ** k for k, v in enumerate(reversed(raw.split(":")))))


def api(addr, path):
    # Keep the existing admin Host policy and exercise the selected family.
    c = http.client.HTTPConnection("localhost", addr[1], timeout=5)
    try:
        c.sock = socket.create_connection(addr, timeout=5)
        assert c.sock.getpeername()[0] == addr[0]
        c.request("GET", "/_bifrost/api/" + path)
        r = c.getresponse()
        assert r.status == 200, (r.status, path)
        return json.loads(r.read())
    finally:
        c.close()


@contextmanager
def isolated(binary, host):
    with tempfile.TemporaryDirectory(prefix="bifrost-process-abba-") as tmp:
        family = socket.AF_INET6 if host == "::1" else socket.AF_INET
        with socket.socket(family) as probe:
            probe.bind((host, 0))
            addr = (host, probe.getsockname()[1])
        env = {k: v for k, v in os.environ.items()
               if not k.startswith("BIFROST_") and not k.lower().endswith("_proxy")}
        env.update(HOME=tmp, BIFROST_DATA_DIR=tmp + "/data", BIFROST_DISABLE_TRAY="1",
                   BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT="1",
                   BIFROST_SYSTEM_PROXY_DISABLE_LAUNCHD_INSTALL="1",
                   BIFROST_SYSTEM_PROXY_DISABLE_LIFECYCLE_HELPER="1")
        command = [binary, "--log-level", "warn", "start", "--port", str(addr[1]),
                   "--host", "[::1]" if family == socket.AF_INET6 else host,
                   "--no-system-proxy", "--no-intercept", "--skip-cert-check",
                   "--access-mode", "local_only", "--app-intercept-include", "",
                   "--app-intercept-exclude", "", "--process-attribution", "full"]
        if sys.platform == "darwin":
            command.append("--no-tray")
        with tempfile.TemporaryFile() as log:
            child = subprocess.Popen(command, env=env, cwd=tmp, stdout=log, stderr=log)
            try:
                deadline = time.monotonic() + 20
                while True:
                    if child.poll() is not None or time.monotonic() > deadline:
                        log.seek(0)
                        raise RuntimeError(log.read().decode(errors="replace")[-1500:])
                    try:
                        api(addr, "diagnostics/process-resolver")
                        break
                    except OSError:
                        time.sleep(0.05)  # startup only
                yield child.pid, addr
            finally:
                if child.poll() is None:
                    child.terminate()
                    try:
                        child.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        child.kill()
                        child.wait()


def exchange(addr, target, protocol, count):
    samples = []
    authority = f"{V4}:{target}"
    stream = None
    try:
        for i in range(count):
            start = time.perf_counter_ns()
            if not stream:
                stream = socket.create_connection(addr, timeout=10)
                stream.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
                reader = stream.makefile("rb")
            if protocol == "HTTP" or not i:
                request = (f"GET http://{authority}/sample-{i}" if protocol == "HTTP"
                           else "CONNECT " + authority)
                stream.sendall(f"{request} HTTP/1.1\r\nHost: {authority}\r\n\r\n".encode())
                first = reader.read(1)
                received = time.perf_counter_ns()
                assert b" 200 " in first + reader.readline()
                while (line := reader.readline()) != b"\r\n":
                    assert line
            if protocol == "CONNECT":
                stream.sendall(b"ping")
                first = reader.read(1)
                received = time.perf_counter_ns()
                assert first + reader.read(3) == b"pong"
            else:
                assert reader.read(4) == b"pong"
            samples.append((received - start) / 1e6)
    finally:
        if stream:
            stream.close()
            reader.close()
    return samples


def measure(binary, host, protocol, mode, n):
    with destination(protocol) as target, isolated(binary, host) as (pid, addr):
        diag = "diagnostics/process-resolver"
        before = api(addr, diag)
        start_cpu = cpu_ms(pid)
        if mode == "reuse":
            samples = exchange(addr, target, protocol, n)
        elif mode == "new":
            samples = [exchange(addr, target, protocol, 1)[0] for _ in range(n)]
        else:
            with ThreadPoolExecutor(max_workers=8) as pool:
                samples = list(pool.map(lambda _: exchange(addr, target, protocol, 1)[0], range(n)))
        end_cpu = cpu_ms(pid)
        expected = 1 if protocol == "CONNECT" and mode == "reuse" else n
        deadline = time.monotonic() + 5
        while True:
            after = api(addr, diag)
            records = api(addr, f"traffic?limit={n+5}")["records"]
            pending = (after.get("background_started_total", 0) -
                       after.get("background_resolved_total", 0) - after.get("background_unknown_total", 0))
            if (len(records) >= expected and not pending) or time.monotonic() >= deadline:
                break
            time.sleep(0.05)  # poll diagnostics after all clients have disconnected
        drained_cpu = cpu_ms(pid)
        owners = [api(addr, "traffic/" + r["id"]).get("client_pid") for r in records]
        ordered = sorted(samples)
        return dict(host=host, protocol=protocol, mode=mode, samples=n, expected=expected,
                    records=len(records), unique=len({r["id"] for r in records}),
                    correct=owners.count(os.getpid()), unknown=sum(not x for x in owners),
                    wrong=sum(1 for x in owners if x and x != os.getpid()), pending=pending,
                    cpu_ms=end_cpu-start_cpu, cpu_with_drain_ms=drained_cpu-start_cpu,
                    latency_ms={f"p{q}": round(ordered[math.ceil(n*q/100)-1], 4) for q in (50, 95, 99)},
                    counters={k: after.get(k, 0)-before.get(k, 0) for k in (
                        "lookup_requests_total", "snapshot_refreshes_total", "policy_waits_total",
                        "script_waits_total", "background_skipped_total", "background_unknown_total")})


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("baseline", type=Path)
    parser.add_argument("candidate", type=Path)
    parser.add_argument("-n", type=int, default=100)
    args = parser.parse_args()
    assert args.n >= 100, "each scenario requires at least 100 samples"
    if sys.platform != "darwin":
        print("SKIP Mac mini attribution matrix requires macOS", file=sys.stderr)
        return
    bad = 0
    for index, tag in enumerate("ABBA"):
        binary = (args.baseline if tag == "A" else args.candidate).resolve(strict=True)
        for host in (V4, "::1"):
            for protocol in ("HTTP", "CONNECT"):
                for mode in ("new", "reuse", "burst"):
                    result = measure(binary, host, protocol, mode, args.n)
                    print(json.dumps(dict(block=index+1, version=tag, **result)), flush=True)
                    bad += int(result["correct"] != result["expected"] or result["wrong"]
                               or result["unknown"] or result["pending"]
                               or result["unique"] != result["expected"]
                               or result["records"] != result["expected"]
                               or result["counters"]["script_waits_total"]
                               or result["counters"]["policy_waits_total"])
    if bad:
        raise SystemExit(f"{bad} scenarios require investigation")


if __name__ == "__main__":
    main()
