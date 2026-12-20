#!/usr/bin/env python3
"""Verified local downloads through real sing-box clients. No remote traffic."""
import argparse
import concurrent.futures
import contextlib
import http.client
import http.server
import math
import os
import ssl
import statistics
import subprocess
import tempfile
import threading
import time
from pathlib import Path

from test_vpn_inspection import HOST, NAME, PROTOCOLS, ROOT, api, client, free_port, running, socks

PAYLOAD = bytes(range(256)) * 4096
MODES = ("off", "exclude", "decode", "rewrite", "tls")


class Origin(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        self.send_response(200)
        if self.headers.get("X-Test-In") == "yes":
            self.send_header("X-Origin", "rewritten")
        self.send_header("Content-Length", str(len(PAYLOAD)))
        self.end_headers()
        self.wfile.write(PAYLOAD)

    def log_message(self, *args):
        pass


def measure(pid):
    rss, cpu = subprocess.check_output(
        ["ps", "-p", str(pid), "-o", "rss=", "-o", "time="], text=True
    ).strip().split()
    return int(rss), cpu


def download(local, dest, mode, ctx, *, timings=None):
    start = time.perf_counter()
    with contextlib.ExitStack() as stack:
        sock, _ = stack.enter_context(socks(local, target=dest))
        if mode == "tls":
            sock = stack.enter_context(ctx.wrap_socket(sock, server_hostname=NAME))
        path = "read" if mode == "decode" else "echo"
        sock.sendall((f"GET /{path} HTTP/1.1\r\nHost: {NAME}:{dest}\r\n"
                      "Connection: close\r\n\r\n").encode())
        response = http.client.HTTPResponse(sock)
        response.begin()
        if timings is not None:
            timings["headers_ns"] = time.perf_counter_ns()
        latency = (time.perf_counter() - start) * 1000
        rewritten = mode in ("rewrite", "tls")
        assert response.status == 200, response.status
        assert (response.getheader("X-Test-Out") == "yes") == rewritten
        assert (response.getheader("X-Origin") == "rewritten") == rewritten
        if timings is None:
            assert response.read() == PAYLOAD, "incomplete or corrupted body"
        else:
            first = response.read(1)
            if not first:
                raise EOFError("empty body")
            timings["first_ns"] = time.perf_counter_ns()
            rest = response.read()
            timings["last_ns"] = time.perf_counter_ns()
            assert first == PAYLOAD[:1] and len(rest) == len(PAYLOAD) - 1 and PAYLOAD.startswith(rest, 1), (
                "incomplete or corrupted body"
            )
            timings["verified_ns"] = time.perf_counter_ns()
        return latency


def run(folder, origin, options):
    data = folder / "data"
    admin = free_port()
    fixture = ROOT / "e2e-tests/rules/udp_tunnels/benchmark.txt"
    rules = folder / "rules.txt"
    rules.write_text(fixture.read_text().replace("__HTTP_PORT__", str(origin)))
    ports = {p + "_port": free_port() for p in PROTOCOLS}
    args = [Path(os.environ["BIFROST_BIN"]).resolve(), "--log-level", "warn", "start",
            "--port", str(admin), "--vpn", "--vpn-bind", HOST, "--vpn-name", HOST,
            "--rules-file", rules, "--no-system-proxy"]
    for key, value in ports.items():
        args += ["--https" if key == "https_port" else "--" + key.replace("_", "-"), str(value)]
    with running(folder, args, admin, BIFROST_DATA_DIR=str(data), BIFROST_DISABLE_TRAY="1",
                 BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT="1"):
        time.sleep(.3)
        pid = int((data / "bifrost.pid").read_text().strip())
        ctx = ssl.create_default_context(cafile=str(data / "certs/ca.crt"))
        ctx.set_alpn_protocols(["http/1.1"])
        for proto in options.protocol or PROTOCOLS[1:]:
            with client(folder, Path(os.environ["SING_BOX_BIN"]).resolve(), proto, ports) as local:
                for mode in options.mode or MODES:
                    api(admin, "/config/tls", dict(enable_tls_interception=mode != "off",
                                                   intercept_exclude=[NAME] if mode == "exclude" else []))

                    def one(_):
                        return download(local, origin, mode, ctx)

                    one(None)
                    rss0, cpu0 = measure(pid)
                    start = time.perf_counter()
                    with concurrent.futures.ThreadPoolExecutor(max_workers=options.workers) as pool:
                        times = sorted(pool.map(one, range(options.count)))
                    elapsed = time.perf_counter() - start
                    rss, cpu = measure(pid)
                    p95 = times[math.ceil(.95 * len(times)) - 1]
                    print(f"{proto} {mode} {len(times)} verified {len(times)/elapsed:.2f} MiB/s "
                          f"headers_ms median={statistics.median(times):.2f} p95={p95:.2f} max={times[-1]:.2f} "
                          f"rss_KiB={rss0}->{rss} cpu={cpu0}->{cpu}", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--protocol", action="append", choices=PROTOCOLS[1:])
    parser.add_argument("--mode", action="append", choices=MODES)
    parser.add_argument("--count", type=int, default=40)
    parser.add_argument("--workers", type=int, default=2)
    options = parser.parse_args()
    if not __debug__ or min(options.count, options.workers) < 1:
        parser.error("use positive counts and keep Python assertions enabled")
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-vpn-bench-", dir=ROOT) as tmp:
        with http.server.ThreadingHTTPServer((HOST, 0), Origin) as server:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                run(Path(tmp), server.server_port, options)
            finally:
                server.shutdown()
                time.sleep(.6)
