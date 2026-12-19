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
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from pathlib import Path

from test_sing_box_encrypted import HOST, ROOT, bifrost, certificate, free_port, read_exact

BINARY = Path(os.environ.get("BIFROST_BIN", ROOT / "target/release/bifrost")).resolve()
HTTP = urllib.request.build_opener(urllib.request.ProxyHandler({}))


def counters(port):
    url = f"http://{HOST}:{port}/_bifrost/api/diagnostics/process-resolver"
    with HTTP.open(url, timeout=5) as response:
        return json.load(response)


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
        return (time.monotonic() - start) * 1000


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
            for kind in ("CONNECT", "SOCKS", "HTTP", "SOCKS-TLS"):
                before = counters(port)
                times = [exchange(port, kind, tls_client, tls_server) for _ in range(12)]
                after = counters(port)
                lookups = after["lookup_requests_total"] - before["lookup_requests_total"]
                found = after["resolved_total"] - before["resolved_total"]
                print(kind, "policy_only", policy_only, "super", super_mode, "app_policy", policy, "lookups", lookups,
                      "resolved", found, "median_ms", round(statistics.median(times), 3), flush=True)
                if policy_only and not (kind in ("CONNECT", "SOCKS-TLS") and policy):
                    assert lookups == 0, (kind, lookups)
                else:
                    assert found == len(times), (kind, found)
                    assert lookups <= len(times) + 2, (kind, lookups)


def owner_client():
    for line in sys.stdin:
        port, target, case = line.split()
        with socket.create_connection((HOST, int(port)), timeout=5) as client:
            name = f"{HOST}:{target}"
            client.sendall(
                f"GET http://{name}/{case} HTTP/1.1\r\nHost: {name}\r\n"
                "Connection: close\r\n\r\n".encode()
            )
            assert b" 200 " in read_header(client)
            assert read_exact(client, 4) == b"pong"
        print("ok", flush=True)


def check_alternating_owners():
    # The same executable name must not cause the last caller's PID to leak
    # into the next caller's traffic record.
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-owners-") as tmp, ExitStack() as stack:
        port = free_port()
        stack.enter_context(bifrost(Path(tmp), BINARY, port, log_level="warn"))
        origin = stack.enter_context(socket.socket())
        origin.bind((HOST, 0))
        origin.listen()
        origin.settimeout(5)
        clients = [
            stack.enter_context(subprocess.Popen(
                [sys.executable, "-B", __file__, "--owner-client"],
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
            ))
            for _ in range(2)
        ]
        expected = {}
        for index in range(20):
            client = clients[index % 2]
            case = f"owner-{index:03}"
            expected[case] = client.pid
            print(port, origin.getsockname()[1], case, file=client.stdin, flush=True)
            with origin.accept()[0] as peer:
                peer.settimeout(5)
                assert read_header(peer).startswith(f"GET /{case} HTTP/".encode())
                peer.sendall(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\npong")
            assert client.stdout.readline().strip() == "ok"

        def traffic(suffix):
            url = f"http://{HOST}:{port}/_bifrost/api/traffic{suffix}"
            with HTTP.open(url, timeout=4) as response:
                return json.load(response)

        for _ in range(50):
            rows = traffic("?limit=100")["records"]
            if len(rows) >= len(expected):
                break
            time.sleep(0.1)
        for row in rows:
            record = traffic("/" + str(row["id"]))
            case = record["url"].rsplit("/", 1)[-1]
            if case in expected:
                assert record["client_pid"] == expected.pop(case), case
        assert not expected, list(expected)
        print("20/20 alternating client PIDs matched traffic details")


if __name__ == "__main__":
    if sys.argv[1:] == ["--owner-client"]:
        owner_client()
    elif sys.platform != "darwin":
        print("SKIP macOS process attribution")
    else:
        run(False, False)
        run(False, False, super_mode=True)
        run(True, False)
        run(True, True)
        check_alternating_owners()
