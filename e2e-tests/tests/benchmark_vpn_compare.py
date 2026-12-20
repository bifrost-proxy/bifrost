#!/usr/bin/env python3
"""Compare passthrough on Linux. Run on an isolated machine with loopback enabled."""
import argparse
import concurrent.futures
import contextlib
import http.client
import http.server
import json
import math
import os
import secrets
import shutil
import statistics
import subprocess
import tempfile
import threading
import time
import uuid
from pathlib import Path

from benchmark_vpn_inspection import Origin, download
from test_sing_box_encrypted import bifrost
from test_udp_tunnels import pair
from test_vpn_inspection import HOST, PROTOCOLS, ROOT, api, client, free_port

ENTRIES = PROTOCOLS[1:]


def sample(pid):
    # Linux process time includes all threads and excludes child processes.
    proc = Path("/proc") / str(pid)
    fields = (proc / "stat").read_text().rsplit(")", 1)[1].split()
    cpu = (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")
    rss = int((proc / "statm").read_text().split()[1]) * os.sysconf("SC_PAGESIZE")
    return cpu, rss / 1048576


def secrets_for_clients(folder, sb):
    server, peer = pair(sb), pair(sb)
    keys = dict(client_private_key=peer[0], wireguard_public_key=server[1],
                ss_password=secrets.token_hex(20), trojan_password=secrets.token_hex(20),
                https_password=secrets.token_hex(20),
                hysteria2_password=secrets.token_hex(20), tuic_users={str(uuid.uuid4()): secrets.token_hex(20)})
    path = folder / "data/vpn"
    path.mkdir(parents=True)
    (path / "credentials.json").write_text(json.dumps(keys))
    return server[0], peer[1], keys


@contextlib.contextmanager
def reference(folder, sb, ports):
    private, remote, keys = secrets_for_clients(folder, sb)
    uid, token = next(iter(keys["tuic_users"].items()))
    cert, key = folder / "cert.pem", folder / "key.pem"
    subprocess.run(["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
                    "-subj", f"/CN={HOST}", "-addext", f"subjectAltName=IP:{HOST}",
                    "-keyout", key, "-out", cert], check=True, stderr=subprocess.DEVNULL)
    tls = dict(enabled=True, certificate_path=str(cert), key_path=str(key))
    cert_dir = folder / "data/https-proxy"
    cert_dir.mkdir()
    shutil.copyfile(cert, cert_dir / "ca.crt")
    inbounds = [dict(type="http", tag="https", listen=HOST, listen_port=ports["https_port"],
                     users=[dict(username="vpn", password=keys["https_password"])], tls=tls)]
    for p in ("trojan", "tuic", "hysteria2"):
        dst = folder / "data" / p
        dst.mkdir()
        shutil.copyfile(cert, dst / "ca.crt")
        user = dict(uuid=uid, password=token) if p == "tuic" else dict(password=keys[p + "_password"])
        inbounds.append(dict(type=p, tag=p, listen=HOST, listen_port=ports[p + "_port"],
                             users=[user], tls=tls if p == "trojan" else dict(tls, alpn=["h3"])))
    inbounds.append(dict(type="shadowsocks", tag="ss", listen=HOST, listen_port=ports["ss_port"],
                         method="aes-256-gcm", password=keys["ss_password"]))
    wg = dict(type="wireguard", tag="wireguard", address=["10.31.0.1/32"], mtu=1280,
              listen_port=ports["wireguard_port"], private_key=private,
              peers=[dict(public_key=remote, allowed_ips=["10.31.0.2/32"])])
    config = dict(log=dict(level="warn"), inbounds=inbounds, endpoints=[wg],
                  outbounds=[dict(type="direct", tag="direct")],
                  route=dict(rules=[dict(action="sniff"),
                                    dict(action="route", outbound="direct", override_address=HOST)]))
    file = folder / "server.json"
    file.write_text(json.dumps(config))
    with tempfile.TemporaryFile() as log:
        process = subprocess.Popen([sb, "run", "-c", file], cwd=folder, stdout=log, stderr=log)
        try:
            time.sleep(.5)
            if process.poll() is not None:
                log.seek(0)
                raise RuntimeError(log.read().decode(errors="replace")[-500:])
            yield process.pid
        finally:
            process.terminate()
            try:
                process.wait(5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()


@contextlib.contextmanager
def proxy(folder, label, sb, origin, ports, *, admin=None, managed_baseline=False):
    if label == "sing-box":
        with reference(folder, sb, ports) as pid:
            yield pid
        return
    args, env = [], {}
    admin = admin or free_port()
    rules = folder / "rules.txt"
    rules.write_text(f"enable://sniff\nvpn.test http://127.0.0.1:{origin}\n")
    if label == "baseline" and not managed_baseline:
        binary = os.environ["BIFROST_BASE_BIN"]
        private, remote, keys = secrets_for_clients(folder, sb)
        for proto in ENTRIES:
            env["BIFROST_" + proto.upper() + "_LISTEN"] = f"{HOST}:{ports[proto + '_port']}"
        env.update(BIFROST_WIREGUARD_PRIVATE_KEY=private, BIFROST_WIREGUARD_PEER_PUBLIC_KEY=remote,
                   BIFROST_WIREGUARD_PEER_IPS="10.31.0.2", BIFROST_SS_METHOD="aes-256-gcm",
                   BIFROST_SS_PASSWORD=keys["ss_password"], BIFROST_TROJAN_NAME=HOST,
                   BIFROST_TROJAN_PASSWORD=keys["trojan_password"], BIFROST_HYSTERIA2_NAME=HOST,
                   BIFROST_HYSTERIA2_USERS=json.dumps({"phone": keys["hysteria2_password"]}),
                   BIFROST_TUIC_NAME=HOST, BIFROST_TUIC_USERS=json.dumps(keys["tuic_users"]))
    else:
        binary = os.environ["BIFROST_BASE_BIN" if label == "baseline" else "BIFROST_BIN"]
        args = ["--vpn", "--vpn-bind", HOST, "--vpn-name", HOST]
        for name, port in ports.items():
            args += ["--https" if name == "https_port" else "--" + name.replace("_", "-"), str(port)]
    with bifrost(folder, Path(binary).resolve(), admin, "--rules-file", rules, *args, log_level="warn", **env):
        api(admin, "/config/tls", dict(enable_tls_interception=False, intercept_exclude=[]))
        yield int((folder / "data/bifrost.pid").read_text().strip())


def udp_losses(port):
    # Counters are for the entire test network namespace, including the client.
    lines = [line.split() for line in Path("/proc/net/snmp").read_text().splitlines()
             if line.startswith("Udp:")]
    counters = dict(zip(lines[0], lines[1]))
    listener_drops = 0
    for table in ("/proc/net/udp", "/proc/net/udp6"):
        if Path(table).exists():
            for line in Path(table).read_text().splitlines()[1:]:
                fields = line.split()
                if int(fields[1].split(":")[1], 16) == port:
                    listener_drops += int(fields[-1])
    return int(counters["RcvbufErrors"]), int(counters["SndbufErrors"]), listener_drops


def summarize(samples, elapsed, cpu_seconds, include_samples=False):
    """Use paired intervals. Failed requests stay in the throughput denominator."""
    valid = [s for s in samples if "error" not in s]
    count = len(valid)
    result = dict(successes=count, failures=len(samples) - count,
                  timeouts=sum(s.get("error") == "TimeoutError" for s in samples),
                  elapsed_s=elapsed, mib_s=round(count / elapsed, 3),
                  cpu_ms_per_mib=round(1000 * cpu_seconds / count, 4) if count else None)
    phases = (
        ("", "start_ns", "headers_ns"),
        ("first_body_", "start_ns", "first_ns"),
        ("headers_to_last_", "headers_ns", "last_ns"),
        ("body_", "first_ns", "last_ns"),
        ("last_", "start_ns", "last_ns"),
        ("verify_", "last_ns", "verified_ns"),
        ("close_", "verified_ns", "closed_ns"),
        ("full_", "start_ns", "closed_ns"),
    )
    for prefix, begin, end in phases:
        values = sorted((s[end] - s[begin]) / 1e6 for s in valid)
        result[prefix + "p50_ms"] = round(statistics.median(values), 3) if count else None
        result[prefix + "p95_ms"] = round(values[math.ceil(.95 * count) - 1], 3) if count else None
        result[prefix + "p99_ms"] = round(values[math.ceil(.99 * count) - 1], 3) if count >= 100 else None
        result[prefix + "max_ms"] = round(values[-1], 3) if count else None
    if include_samples:
        result["samples"] = samples
    return result


def measure(local, origin, pid, port, options):
    def one(index):
        sample = {"index": index, "start_ns": time.perf_counter_ns()}
        try:
            download(local, origin, "off", None, timings=sample)
        except (OSError, http.client.HTTPException, EOFError, AssertionError) as error:
            # Avoid printing socket addresses, response bodies or account data.
            sample["error"] = type(error).__name__
        finally:
            sample["closed_ns"] = time.perf_counter_ns()
        return sample

    with concurrent.futures.ThreadPoolExecutor(max_workers=options.workers) as pool:
        warm = list(pool.map(one, range(2 * options.workers)))
        dropped0, blocked0, listener0 = udp_losses(port)
        cpu0, rss0 = sample(pid)
        start = time.perf_counter()
        samples = list(pool.map(one, range(options.count)))
        elapsed = time.perf_counter() - start
        cpu, rss = sample(pid)
    dropped, blocked, listener = udp_losses(port)
    return dict(listener_drops=listener - listener0, udp_receive_drops=dropped - dropped0,
                udp_send_errors=blocked - blocked0, warmup_failures=sum("error" in s for s in warm),
                rss_start_mib=round(rss0, 2), rss_end_mib=round(rss, 2),
                **summarize(samples, elapsed, cpu - cpu0, options.samples))


def origin_backlog(workers):
    # The origin may have to accept every worker's TCP connection at once.
    return max(http.server.ThreadingHTTPServer.request_queue_size, workers)


def compare(root, origin, options):
    failures = 0
    sb = Path(os.environ["SING_BOX_BIN"]).resolve()
    labels = options.server or ["baseline", "candidate", "sing-box"]
    with contextlib.ExitStack() as stack:
        servers = {}
        for label in labels:
            folder = root / label
            folder.mkdir()
            ports = {p + "_port": free_port() for p in PROTOCOLS}
            pid = stack.enter_context(proxy(folder, label, sb, origin, ports,
                                            managed_baseline=options.managed_baseline))
            servers[label] = (folder, ports, pid)
        for protocol in options.protocol or ENTRIES:
            with contextlib.ExitStack() as clients:
                active = {}
                for label, (folder, ports, pid) in servers.items():
                    local = clients.enter_context(client(folder, sb, protocol, ports))
                    active[label] = (local, pid)
                for n in range(options.rounds):
                    order = labels[n % len(labels):] + labels[:n % len(labels)]
                    if (n // len(labels)) % 2:
                        order.reverse()
                    for label in order:
                        local, pid = active[label]
                        metrics = measure(local, origin, pid, servers[label][1][protocol + "_port"], options)
                        failures += metrics["failures"] + metrics["warmup_failures"]
                        print(json.dumps(dict(protocol=protocol, server=label, iteration=n + 1,
                                              count=options.count, workers=options.workers,
                                              origin_backlog=origin_backlog(options.workers),
                                              **metrics)), flush=True)
    return failures


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--samples", action="store_true",
                        help="include per-request monotonic timestamps in nanoseconds and failure types")
    parser.add_argument("--count", type=int, default=40)
    parser.add_argument("--rounds", type=int, default=6)
    parser.add_argument("--workers", type=int, default=2)
    parser.add_argument("--protocol", action="append", choices=PROTOCOLS)
    parser.add_argument("--server", action="append", choices=["baseline", "candidate", "sing-box"])
    parser.add_argument("--managed-baseline", action="store_true",
                        help="use --vpn on the baseline too when both binaries support managed listeners")
    options = parser.parse_args()
    if not __debug__ or min(options.count, options.workers, options.rounds) < 1:
        parser.error("keep assertions enabled and pass positive counts")
    if not Path("/proc/self/stat").exists():
        parser.error("Linux /proc is required for per-process CPU and memory")
    if ("https" in (options.protocol or []) and not options.managed_baseline
            and (not options.server or "baseline" in options.server)):
        parser.error("HTTPS requires --managed-baseline or an explicit server list without baseline")
    if options.server and len(set(options.server)) != len(options.server):
        parser.error("each server must be listed once")

    class BenchmarkOrigin(http.server.ThreadingHTTPServer):
        request_queue_size = origin_backlog(options.workers)

    os.umask(0o077)
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-vpn-compare-", dir=ROOT) as tmp:
        with BenchmarkOrigin((HOST, 0), Origin) as server:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                if compare(Path(tmp), server.server_port, options):
                    raise SystemExit("one or more VPN benchmark requests failed")
            finally:
                server.shutdown()


if __name__ == "__main__":
    main()
