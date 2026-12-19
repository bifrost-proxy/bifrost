#!/usr/bin/env python3
"""Real loopback CONNECT and SOCKS5 data, attribution and policy regression."""
import json
import os
import socket
import ssl
import statistics
import subprocess
import sys
import tempfile
import time
import http.client
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from pathlib import Path

from test_sing_box_encrypted import HOST, ROOT, bifrost, certificate, free_port, read_exact

BINARY = Path(os.environ.get("BIFROST_BIN", ROOT / "target/release/bifrost")).resolve()


def api(port, path):
    conn = http.client.HTTPConnection("localhost", port, timeout=5)
    try:
        conn.sock = socket.create_connection((HOST, port), timeout=5)
        conn.request("GET", "/_bifrost/api/" + path)
        response = conn.getresponse()
        assert response.status == 200, (response.status, path)
        return json.loads(response.read())
    finally:
        conn.close()


def counters(port):
    return api(port, "diagnostics/process-resolver")


def pending(data):
    return (data.get("background_started_total", 0) - data.get("background_resolved_total", 0)
            - data.get("background_unknown_total", 0))


def rows(port):
    return api(port, "traffic?limit=100")["records"]


def inspect_batch(port, before, previous, urls, label, times, required=True, super_mode=False,
                  policy=False):
    # Start the reporting window only AFTER the last timed socket has closed.
    # The independent held control deliberately calls this with its socket open.
    started = time.monotonic()
    initial = after = counters(port)
    expected = 0 if super_mode else len(urls)
    while True:
        ids = [r["id"] for r in rows(port) if r["id"] not in previous]
        records = [api(port, "traffic/" + str(rid)) for rid in ids]
        owners = [r.get("client_pid") for r in records]
        found = after["resolved_total"] - before["resolved_total"]
        # A completed lookup can still have a queued Traffic writer update.
        if (not pending(after) and len(ids) >= expected and
                sum(bool(x) for x in owners) >= min(expected, found)):
            break
        if time.monotonic() - started >= 5:
            break
        time.sleep(0.05)
        after = counters(port)
    delta = {k: v - before.get(k, 0) for k, v in after.items()}
    wrong = [pid for pid in owners if pid and pid != os.getpid()]
    missing = max(0, expected - len(set(ids)))
    url_match = Counter(r["url"].rstrip("/") for r in records) == Counter([] if super_mode else urls)
    result = dict(case=label, samples=len(times), expected_records=expected, records=len(ids),
                  unique=len(set(ids)), missing=missing, urls_match=url_match, expected_pid=os.getpid(),
                  correct=owners.count(os.getpid()), unknown=sum(not p for p in owners),
                  wrong_pids=wrong, initial_pending=pending(initial), pending=pending(after),
                  initial_resolved=initial["resolved_total"] - before["resolved_total"],
                  initial_lookups=initial["lookup_requests_total"] - before["lookup_requests_total"],
                  drain_ms=round((time.monotonic() - started) * 1000, 3),
                  median_ms=round(statistics.median(times), 3), max_ms=round(max(times), 3),
                  counters={k: v for k, v in delta.items() if k.endswith("_total") or k.startswith("scan_")})
    print(json.dumps(result, sort_keys=True), flush=True)
    lookups = delta["lookup_requests_total"]
    valid = (not pending(after) and not pending(before) and not wrong and url_match
             and len(ids) == len(set(ids)) == expected and not delta.get("script_waits_total", 0)
             and (policy or (not delta.get("policy_waits_total", 0)
                             and not delta.get("foreground_wait_us_total", 0))))
    if required:
        return valid and found == len(times) and lookups <= len(times) + 2 and (
            super_mode or result["correct"] == expected)
    return valid and lookups == 0 and not any(owners)


def echo(sock):
    assert read_exact(sock, 4) == b"ping"
    sock.sendall(b"pong")


def serve_tls(origin, context):
    with origin.accept()[0] as raw:
        raw.settimeout(5)
        with context.wrap_socket(raw, server_side=True) as peer:
            echo(peer)


def read_header(sock):
    data = b""
    while not data.endswith(b"\r\n\r\n"):
        assert len(data) < 8192
        data += read_exact(sock, 1)
    return data


def exchange(port, kind, tls_client, tls_server):
    with socket.socket() as origin:
        origin.bind((HOST, 0))
        origin.listen()
        origin.settimeout(5)
        target = origin.getsockname()[1]
        name = f"{HOST}:{target}"
        start = time.monotonic()
        with socket.create_connection((HOST, port), timeout=5) as client:
            if kind == "HTTP":
                client.sendall(
                    f"GET http://{name}/ HTTP/1.1\r\nHost: {name}\r\nConnection: close\r\n\r\n".encode()
                )
                with origin.accept()[0] as peer:
                    peer.settimeout(5)
                    assert read_header(peer).startswith(b"GET / HTTP/")
                    peer.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\npong")
                assert b" 200 " in read_header(client)
                assert read_exact(client, 4) == b"pong"
            else:
                if kind.startswith("SOCKS"):
                    client.sendall(b"\x05\x01\x00")
                    assert read_exact(client, 2) == b"\x05\x00"
                    addr = socket.inet_aton(HOST) + target.to_bytes(2, "big")
                    client.sendall(b"\x05\x01\x00\x01" + addr)
                    assert read_exact(client, 10)[:4] == b"\x05\x00\x00\x01"
                else:
                    client.sendall(f"CONNECT {name} HTTP/1.1\r\nHost: {name}\r\n\r\n".encode())
                    assert b" 200 " in read_header(client)
                if kind == "SOCKS-TLS":
                    with ThreadPoolExecutor(1) as workers:
                        serving = workers.submit(serve_tls, origin, tls_server)
                        with tls_client.wrap_socket(client, server_hostname=HOST) as secure:
                            secure.sendall(b"ping")
                            assert read_exact(secure, 4) == b"pong"
                        serving.result()
                else:
                    client.sendall(b"ping")
                    with origin.accept()[0] as peer:
                        peer.settimeout(5)
                        echo(peer)
                    assert read_exact(client, 4) == b"pong"
        elapsed = (time.monotonic() - start) * 1000
        scheme = {"CONNECT": "tunnel", "HTTP": "http"}.get(kind, "socks5")
        return elapsed, f"{scheme}://{name}"


def run(policy_only, policy, super_mode=False):
    port = free_port()
    # The nonmatching exclusion requires a real app lookup without enabling MITM.
    args = ["--app-intercept-include", "", "--app-intercept-exclude",
            "TestNonMatchingApp*" if policy else ""]
    if super_mode:
        args.append("--super-performance-mode")
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-process-") as tmp:
        cert, _ = certificate(Path(tmp))
        tls_server = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        tls_server.load_cert_chain(cert["certificate_path"], cert["key_path"])
        tls_client = ssl.create_default_context(cafile=cert["certificate_path"])
        env = {"BIFROST_PROCESS_ATTRIBUTION": "policy-only"} if policy_only else {}
        with bifrost(Path(tmp), BINARY, port, *args, log_level="warn", **env):
            failures = []
            for kind in ("CONNECT", "SOCKS", "HTTP", "SOCKS-TLS"):
                previous = {row["id"] for row in rows(port)}
                before = counters(port)
                times, urls = zip(*(exchange(port, kind, tls_client, tls_server) for _ in range(12)))
                needs_policy = kind in ("CONNECT", "SOCKS-TLS") and policy
                label = f"{kind} policy_only={policy_only} super={super_mode} app_policy={policy}"
                if not inspect_batch(port, before, previous, urls, label, times,
                                     not policy_only or needs_policy, super_mode, needs_policy):
                    failures.append(label)
            return failures


def held_connect():
    # Separate instance: the control cannot seed the short-connection PID cache.
    port = free_port()
    with tempfile.TemporaryDirectory(prefix=".bifrost-held-") as tmp, ExitStack() as stack:
        stack.enter_context(bifrost(Path(tmp), BINARY, port, "--app-intercept-include", "",
                                    "--app-intercept-exclude", "", log_level="warn"))
        origin = stack.enter_context(socket.socket())
        origin.bind((HOST, 0))
        origin.listen()
        origin.settimeout(5)
        name = f"{HOST}:{origin.getsockname()[1]}"
        before = counters(port)
        start = time.monotonic()
        client = stack.enter_context(socket.create_connection((HOST, port), timeout=5))
        client.sendall(f"CONNECT {name} HTTP/1.1\r\nHost: {name}\r\n\r\n".encode())
        assert b" 200 " in read_header(client)
        client.sendall(b"ping")
        peer = stack.enter_context(origin.accept()[0])
        peer.settimeout(5)
        echo(peer)
        assert read_exact(client, 4) == b"pong"
        elapsed = (time.monotonic() - start) * 1000
        ok = inspect_batch(port, before, set(), [f"tunnel://{name}"], "held CONNECT", [elapsed])
        client.sendall(b"ping")
        echo(peer)
        assert read_exact(client, 4) == b"pong"
        return ok


def owner_client(trace=False):
    for line in sys.stdin:
        port, target, case = line.split()
        with socket.create_connection((HOST, int(port)), timeout=5) as client:
            name = f"{HOST}:{target}"
            if trace:
                source_port = client.getsockname()[1]
            client.sendall(
                f"GET http://{name}/{case} HTTP/1.1\r\nHost: {name}\r\n"
                "Connection: close\r\n\r\n".encode()
            )
            assert b" 200 " in read_header(client)
            assert read_exact(client, 4) == b"pong"
        print(f"ok {source_port}" if trace else "ok", flush=True)


def check_twelve_owners(trace=False):
    # The same 12 independently started processes serve both orders. Get all
    # imports out of the measured interval; every request opens a fresh socket.
    failures = []
    with ExitStack() as pool:
        clients = [pool.enter_context(subprocess.Popen(
            [sys.executable, "-B", __file__, "--pool-trace" if trace else "--pool-client"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
        )) for _ in range(12)]
        for child in clients:
            assert child.stdout.readline().strip() == "ready"
        assert len({c.pid for c in clients}) == 12
        for order in ("ABCDEFGHIJKL", "LKJIHGFEDCBA"):
            try:
                # A cold proxy per order, keeping all twelve clients alive.
                check_owner_batch(clients, order * 2, trace)
            except AssertionError as error:
                failures.append((order, str(error)))
    assert not failures, failures


def check_alternating_owners(trace=False, order="ABAB"):
    if order not in ("ABAB", "BABA", "AABB"):
        raise ValueError("Choose ABAB, BABA or AABB")
    check_owner_batch(None, order * 5, trace)


def check_owner_batch(clients, sequence, trace):
    # The same executable name must not cause the last caller's PID to leak
    # into the next caller's traffic record.
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-owners-") as tmp, ExitStack() as stack:
        port = free_port()
        options = {"RUST_LOG": "warn,bifrost_proxy::utils::process_info=trace"} if trace else {}
        log = stack.enter_context(bifrost(Path(tmp), BINARY, port, log_level="warn", **options))
        origin = stack.enter_context(socket.socket())
        origin.bind((HOST, 0))
        origin.listen()
        origin.settimeout(5)
        if clients is None:
            clients = [stack.enter_context(subprocess.Popen(
                [sys.executable, "-B", __file__, "--owner-trace" if trace else "--owner-client"],
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
            )) for _ in range(2)]
        before = counters(port)
        expected, ports = {}, {}
        started = time.monotonic()
        for index, label in enumerate(sequence):
            client = clients[ord(label) - ord("A")]
            case = f"owner-{index:03}"
            expected[case] = client.pid
            print(port, origin.getsockname()[1], case, file=client.stdin, flush=True)
            with origin.accept()[0] as peer:
                peer.settimeout(5)
                assert read_header(peer).startswith(f"GET /{case} HTTP/".encode())
                peer.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\npong")
            reply = client.stdout.readline().strip()
            if trace:
                reply, source = reply.split()
                ports[case] = int(source)
            assert reply == "ok"

        elapsed = time.monotonic() - started
        deadline = time.monotonic() + 5
        while True:
            after = counters(port)
            records = [api(port, "traffic/" + str(r["id"])) for r in rows(port)]
            if not pending(after) and len(records) == len(expected) and all(
                    r.get("client_pid") for r in records):
                break
            if time.monotonic() >= deadline:
                break
            time.sleep(0.05)
        actual = {record["url"].rsplit("/", 1)[-1]: record.get("client_pid") for record in records}
        print("alternating", "records", len(records), "missing", len(expected.keys() - actual.keys()),
              "unknown", sum(not pid for pid in actual.values()), "wrong", sum(
                  bool(pid) and pid != expected.get(case) for case, pid in actual.items()),
              "pending", pending(after), "lookups", after["lookup_requests_total"] - before["lookup_requests_total"],
              flush=True)
        # Report after all clients have closed. Do not insert diagnostics
        # between requests, as that changes the snapshot refresh timing.
        delta = {k: v - before.get(k, 0) for k, v in after.items()
                 if k.endswith("_total") or k == "scan_duration_total_us"}
        print(json.dumps(dict(case="alternating", order=sequence, source_ports=ports,
                              clients=len(clients), correct=sum(actual.get(case) == pid
                                                               for case, pid in expected.items()),
                              batch_ms=round(elapsed * 1000, 3),
                              expected=expected, actual=actual, counters=delta,
                              pending=pending(after)), sort_keys=True), flush=True)
        if trace:
            # The subprocess shares this file offset. Do not seek its live log.
            messages = ("Verified live socket owner", "Verified process while",
                        "No verified live socket owner", "Refreshed macOS client socket",
                        "Rechecked initial socket candidates", "Reusing socket snapshot",
                        "Joining socket snapshot", "TCP_PEER_PID")
            size = os.fstat(log.fileno()).st_size
            content = os.pread(log.fileno(), min(size, 2**20), max(0, size - 2**20))
            for line in content.decode(errors="replace").splitlines():
                if any(msg in line for msg in messages):
                    print(line, flush=True)
        assert not pending(after) and len(records) == len(expected) and actual == expected, actual
        assert not any(delta.get(k, 0) for k in
                       ("script_waits_total", "policy_waits_total", "foreground_wait_us_total")), delta
        print(f"{len(sequence)}/{len(sequence)} alternating client PIDs matched traffic details")


if __name__ == "__main__":
    if sys.argv[1:] in (["--owner-client"], ["--owner-trace"]):
        owner_client(trace=sys.argv[1] == "--owner-trace")
    elif sys.argv[1:] in (["--pool-client"], ["--pool-trace"]):
        print("ready", flush=True)
        owner_client(trace=sys.argv[1] == "--pool-trace")
    elif sys.platform != "darwin":
        print("SKIP macOS process attribution")
    elif sys.argv[1:] in (["--twelve-owners"], ["--twelve-trace"]):
        check_twelve_owners(trace=sys.argv[1] == "--twelve-trace")
    elif sys.argv[1:2] in (["--alternating-only"], ["--alternating-trace"]):
        check_alternating_owners(trace=sys.argv[1] == "--alternating-trace",
                                 order=sys.argv[2] if len(sys.argv) > 2 else "ABAB")
    else:
        failures = run(False, False)
        if not held_connect():
            failures.append("held CONNECT")
        failures += run(False, False, super_mode=True)
        failures += run(True, False)
        failures += run(True, True)
        if failures:
            print("FAILED", failures, flush=True)
        check_alternating_owners()
        check_twelve_owners()
        assert not failures, failures
