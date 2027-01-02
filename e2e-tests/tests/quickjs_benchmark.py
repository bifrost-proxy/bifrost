"""Measure the real CLI on Linux or macOS. Run at repo root, loopback only.

The direct probe deliberately speaks the private worker protocol to separate
startup, first evaluation and warm jobs. The proxy probe also covers parent
serialization, admission, request forwarding and worker retirement.
"""

import contextlib
import json
import math
import os
import socket
import statistics
import struct
import subprocess as sp
import tempfile
import threading
import time
import concurrent.futures as cf
import http.client
import http.server
from pathlib import Path

BIN = os.path.abspath(os.environ.get("BIFROST_BIN", "target/ci-release/bifrost"))
now = time.perf_counter_ns
results = {}


def record(key, value):
    if not math.isfinite(value) or value < 0 or (value == 0 and key != "parent_growth_mib"):
        raise ValueError(f"Invalid {key}: {value}")
    results[key] = round(value, 6)
    print(key, results[key], flush=True)


def stats(name, s):
    a = sorted(s)
    record(name + "_p50_ms", statistics.median(a) / 1e6)
    for q in (95, 99):
        record(name + f"_p{q}_ms", a[math.ceil(len(a) * q / 100) - 1] / 1e6)


def rss(pid):
    out = sp.run(["ps", "-p", str(pid), "-o", "rss="], stdout=sp.PIPE).stdout
    return round(int(out) / 1024, 2) if out.strip() else 0


def workers(pid):
    return [
        int(w)
        for w in sp.run(
            ["pgrep", "-P", str(pid), "-f", "__sandbox-worker"], stdout=sp.PIPE
        ).stdout.split()
    ]


def snap(proc, label):
    pids = workers(proc.pid)
    record(label + "_parent_mib", rss(proc.pid))
    print(label, "workers", pids, flush=True)
    return pids


def frame(n):
    job = {
        "Script": {
            "config": {
                "timeout_ms": 1000,
                "max_memory": 33554432,
                "file_root": None,
                "file_allowed_dirs": [],
                "allow_network": False,
                "allow_private_network": False,
                "network_timeout_ms": 5000,
                "max_file_bytes": 102400,
                "max_net_request_bytes": 262144,
                "max_net_response_bytes": 1048576,
            },
            "lookup": False,
            "source": "request.headers['x-sandbox']='applied';",
            "context": {
                "request_id": "bench",
                "script_name": "q",
                "script_type": "request",
                "values": {},
                "matched_rules": [],
            },
            "input": {
                "Request": {
                    "url": "http://rule.local/",
                    "method": "POST",
                    "host": "rule.local",
                    "path": "/",
                    "protocol": "http",
                    "client_ip": "127.0.0.1",
                    "client_app": None,
                    "headers": {},
                    "body": "x" * n if n else None,
                }
            },
        }
    }
    data = json.dumps(job, separators=(",", ":")).encode()
    return struct.pack("<IQ", len(data), 0) + data


def read(p):
    h = p.stdout.read(12)
    assert len(h) == 12, h
    n, i = struct.unpack("<IQ", h)
    assert i == 0 and n <= 64 * 1024**2
    d = p.stdout.read(n)
    assert len(d) == n
    return d


@contextlib.contextmanager
def worker():
    t = now()
    p = sp.Popen(
        [BIN, "__sandbox-worker", "script"],
        stdin=sp.PIPE,
        stdout=sp.PIPE,
        env={"TMPDIR": tempfile.gettempdir()},
    )
    try:
        hello = json.loads(read(p))
        assert hello.get("protocol") == "bifrost-sandbox-v2", hello
        assert isinstance(hello.get("isolation"), dict), hello
        yield p, now() - t
    finally:
        p.stdin.close()
        try:
            p.wait(timeout=3)
        except sp.TimeoutExpired:
            p.kill()
            p.wait()
        p.stdout.close()


def once(p, b):
    t = now()
    p.stdin.write(b)
    p.stdin.flush()
    r = read(p)
    elapsed = now() - t
    assert json.loads(r)["Ok"][0]["headers"]["x-sandbox"] == "applied", r[:160]
    return elapsed


def direct():
    b = frame(0)
    startup = []
    first = []
    both = []
    for _ in range(50):
        with worker() as (p, t):
            v = once(p, b)
            startup.append(t)
            first.append(v)
            both.append(v + t)
    stats("startup", startup)
    stats("first", first)
    stats("cold", both)
    with worker() as (p, t):
        record("ready_mib", rss(p.pid))
        for n in [0, 1024, 65536, 1048576]:
            data = frame(n)
            for _ in range(10):
                once(p, data)
            duration = [once(p, data) for i in range(300 if n < 65536 else 100)]
            stats("worker_" + str(n), duration)
            record("worker_" + str(n) + "_mib", rss(p.pid))


http.server.ThreadingHTTPServer.request_queue_size = 64


class Echo(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"
    disable_nagle_algorithm = True

    def do_POST(self):
        n = int(self.headers.get("content-length", "0"))
        buf = self.rfile.read(n)
        body = (self.headers.get("x-sandbox", "plain") + "-" + str(len(buf))).encode()
        self.send_response(200)
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *a):
        pass


def send(c, host, data):
    t = now()
    c.request(
        "POST",
        "http://" + host + "/test",
        body=data,
        headers={"Host": host, "content-type": "text/plain"},
    )
    r = c.getresponse()
    body = r.read()
    dt = now() - t
    assert (
        r.status == 200
        and body
        == (("plain" if host == "plain.local" else "applied") + "-" + str(len(data))).encode()
    ), (host, r.status, body[:150])
    return dt


def start(stack, server, mode, budget=512, slots=4):
    tmp = Path(
        stack.enter_context(tempfile.TemporaryDirectory(dir=".", prefix=".bifrost-e2e-bench."))
    ).resolve()
    rules = tmp / "rules.txt"
    template = Path("e2e-tests/rules/sandbox/worker_budget.txt").read_text()
    rules.write_text(template.replace("127.0.0.1:3000", f"127.0.0.1:{server.server_port}"))
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
    env = dict(
        os.environ,
        BIFROST_DATA_DIR=str(tmp),
        BIFROST_SANDBOX_WORKERS=str(slots),
        BIFROST_SANDBOX_MEMORY_MB=str(budget),
        BIFROST_SANDBOX_MODE=mode,
        BIFROST_DISABLE_TRAY="1",
        BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT="1",
        NO_PROXY="*",
        no_proxy="*",
    )
    log = stack.enter_context(open("target/bench-" + mode + "-" + str(budget) + ".log", "w"))
    proc = sp.Popen(
        [
            BIN,
            "--host",
            "127.0.0.1",
            "--port",
            str(port),
            "start",
            "--skip-cert-check",
            "--no-system-proxy",
            "--unsafe-ssl",
            "--rules-file",
            str(rules),
        ],
        env=env,
        stdout=log,
        stderr=sp.STDOUT,
    )

    def stop():
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except sp.TimeoutExpired:
            proc.kill()
            proc.wait()

    stack.callback(stop)
    for i in range(200):
        assert proc.poll() is None, log.name
        try:
            c = http.client.HTTPConnection("127.0.0.1", port, timeout=5)
            c.request("GET", "/_bifrost/api/proxy/address")
            r = c.getresponse()
            r.read()
            c.close()
            if r.status == 200:
                break
        except OSError:
            pass
        time.sleep(0.05)
    else:
        raise RuntimeError("startup timeout")
    assert not snap(proc, mode + "_" + str(budget) + "_ready")
    return proc, port


def burst(port, host, count=8, iters=1):
    barrier = threading.Barrier(count)

    def client(_):
        with contextlib.closing(http.client.HTTPConnection("127.0.0.1", port, timeout=10)) as c:
            try:
                send(c, "plain.local", b"")
            except Exception as exc:
                print("warmup error", port, host, repr(exc))
                barrier.abort()
                raise
            barrier.wait(timeout=15)
            return [send(c, host, b"") for i in range(iters)]

    with cf.ThreadPoolExecutor(count) as ex:
        return sum(ex.map(client, range(count)), [])


def large_job(addr, proc):
    # A short task might complete between RSS samples. Exercise both frame
    # directions and check that the result is delivered before retirement.
    with contextlib.closing(http.client.HTTPConnection("127.0.0.1", addr, timeout=10)) as c:
        for request in [
            {
                "content": "request.body=String(request.body.length)",
                "mock_request": {"body": "x" * 4194304},
            },
            {"content": "request.body='a'.repeat(4194304)"},
        ]:
            c.request(
                "POST",
                "/_bifrost/api/scripts/test",
                json.dumps(dict(type="request", **request)),
                {"Content-Type": "application/json"},
            )
            response = c.getresponse()
            data = json.loads(response.read())
            assert response.status == 200 and data["success"], str(data)[:160]
            body = data["request_modifications"]["body"]
            assert body == "4194304" if "mock_request" in request else len(body) == 4194304
            deadline = time.monotonic() + 4
            while workers(proc.pid):
                if time.monotonic() > deadline:
                    raise AssertionError("large worker retained")
                time.sleep(0.05)
            assert proc.poll() is None


def proxy():
    with contextlib.ExitStack() as stack:
        srv = stack.enter_context(http.server.ThreadingHTTPServer(("127.0.0.1", 0), Echo))
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        stack.callback(srv.shutdown)
        procs = {mode: start(stack, srv, mode) for mode in ["auto", "process"]}
        conns = {
            m: stack.enter_context(
                contextlib.closing(http.client.HTTPConnection("127.0.0.1", port, timeout=10))
            )
            for m, (p, port) in procs.items()
        }
        for mode, c in conns.items():
            send(c, "plain.local", b"")
            record(mode + "_first_rule_ms", send(c, "rule.local", b"") / 1e6)
            assert len(snap(procs[mode][0], mode + "_first")) == int(mode == "process")
        for n, num in [(0, 250), (65536, 100), (1048576, 50)]:
            d = b"x" * n
            samples = {m: [] for m in conns}
            for i in range(num + 10):
                for m in (list(conns) if i % 2 == 0 else list(conns)[::-1]):
                    dt = send(conns[m], "rule.local", d)
                    if i >= 10:
                        samples[m].append(dt)
            for m in samples:
                stats(m + "_" + str(n), samples[m])
                snap(procs[m][0], m + "_" + str(n))
        p, port = procs["process"]
        large_job(port, p)
        with contextlib.ExitStack() as limited:
            constrained, addr = start(limited, srv, "process", 64)
            with cf.ThreadPoolExecutor(1) as pool:
                task = pool.submit(burst, addr, "hold.local", 4, 1)
                seen = set()
                while not task.done():
                    seen.update(workers(constrained.pid))
                    time.sleep(0.01)
                task.result()
                seen.update(workers(constrained.pid))
            print("64 MiB budget, workers across four requests", seen)
            assert 1 <= len(seen) <= 2, seen
        for m, (proc, addr) in procs.items():
            stats(m + "_concurrent", burst(addr, "rule.local", 8, 100))
        assert not workers(procs["auto"][0].pid)
        # A LIFO pool under uneven concurrency may leave one rarely used
        # worker. Check rotation deterministically using a single connection
        # on a fresh pool instead of relying on how requests are distributed.
        with contextlib.ExitStack() as rotation:
            single, addr = start(rotation, srv, "process", 128, slots=1)
            with contextlib.closing(http.client.HTTPConnection("127.0.0.1", addr, timeout=10)) as c:
                send(c, "rule.local", b"")
                (first,) = workers(single.pid)
                for _ in range(512):
                    send(c, "rule.local", b"")
                time.sleep(0.15)
                (last,) = workers(single.pid)
                assert first != last, "512-use rotation did not occur"
        samples = []
        maximum = 0
        for i in range(4):
            samples.extend(burst(port, "rule.local", 8, 128))
            time.sleep(0.15)  # allow retiring workers to finish exit + wait
            pids = snap(p, "batch_" + str(i))
            assert 1 <= len(pids) <= 4, pids
            maximum = max(maximum, *(rss(pid) for pid in pids))
        stats("sustained", samples)
        record("pool_worker_max_mib", maximum)
        record(
            "parent_growth_mib",
            max(0, results["batch_3_parent_mib"] - results["batch_0_parent_mib"]),
        )
        print("waiting for idle reap", flush=True)
        time.sleep(62)
        assert not snap(p, "idle")
        assert p.poll() is None
        with contextlib.closing(http.client.HTTPConnection("127.0.0.1", port, timeout=10)) as fresh:
            send(fresh, "rule.local", b"")
        assert len(snap(p, "restarted")) == 1


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("Benchmark checks require Python assertions")
    Path("target").mkdir(exist_ok=True)
    report = Path("target/sandbox-perf.json")
    report.unlink(missing_ok=True)
    direct()
    proxy()
    report.write_text(json.dumps(results, indent=2, sort_keys=True) + "\n")
