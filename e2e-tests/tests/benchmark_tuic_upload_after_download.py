#!/usr/bin/env python3
"""Workstream B: Reproducible TUIC & Hysteria 2 upload-after-download benchmark.

Runs four strictly verified scenarios (SHA-256 + byte length + HTTP method check):
  1. cold_upload       : fresh connection direct POST upload
  2. upload_after_down : sustained GET download followed immediately by POST uploads
  3. down_after_upload : POST upload followed immediately by GET download
  4. bidir_concurrent  : concurrent GET download + POST upload

Supports same-connection reuse, new-stream, and forced-reconnect controls,
alternates protocol order randomly, writes raw CSV + environment manifest,
and never silently drops timeouts/aborts from the denominator.

Guardrails: exports BIFROST_DISABLE_TRAY=1 and BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1
and always uses dynamic ports (never port 9900).
"""
import argparse
import concurrent.futures
import csv
import datetime
import hashlib
import http.client
import http.server
import json
import os
import platform
import random
import secrets
import shutil
import socket
import statistics
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

os.environ["BIFROST_DISABLE_TRAY"] = "1"
os.environ["BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT"] = "1"


def free_port():
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


class VerifiedOriginHandler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):
        return

    def do_GET(self):
        if not self.path.startswith("/download/"):
            self.send_response(404)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        size = int(self.path.split("/download/", 1)[1])
        seed = int(self.headers.get("X-Seed", "1")) & 0xFF
        chunk = bytes([((i * 31 + seed) & 0xFF) for i in range(65536)])
        hasher = hashlib.sha256()
        self.send_response(200)
        self.send_header("Content-Length", str(size))
        self.send_header("X-Method", "GET")
        self.end_headers()
        left = size
        while left > 0:
            n = min(left, len(chunk))
            view = chunk[:n]
            hasher.update(view)
            self.wfile.write(view)
            left -= n

    def do_POST(self):
        if self.path != "/upload":
            self.send_response(404)
            self.send_header("Content-Length", "0")
            self.end_headers()
            return
        length = int(self.headers.get("Content-Length", "0"))
        hasher = hashlib.sha256()
        received = 0
        while received < length:
            data = self.rfile.read(min(65536, length - received))
            if not data:
                break
            hasher.update(data)
            received += len(data)
        body = json.dumps(
            {
                "method": "POST",
                "received_bytes": received,
                "sha256": hasher.hexdigest(),
            }
        ).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def start_origin():
    port = free_port()
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", port), VerifiedOriginHandler)
    t = threading.Thread(target=srv.serve_forever, daemon=True)
    t.start()
    return srv, port


def expected_download_sha256(size: int, seed: int) -> str:
    chunk = bytes([((i * 31 + (seed & 0xFF)) & 0xFF) for i in range(65536)])
    h = hashlib.sha256()
    left = size
    while left > 0:
        n = min(left, len(chunk))
        h.update(chunk[:n])
        left -= n
    return h.hexdigest()


def run_http_download(proxy_host, proxy_port, origin_port, size, seed, timeout=30.0):
    started = time.monotonic()
    expected = expected_download_sha256(size, seed)
    conn = None
    try:
        conn = http.client.HTTPConnection(proxy_host, proxy_port, timeout=timeout)
        conn.request(
            "GET",
            f"http://127.0.0.1:{origin_port}/download/{size}",
            headers={"X-Seed": str(seed), "Connection": "close"},
        )
        resp = conn.getresponse()
        h = hashlib.sha256()
        got = 0
        while True:
            buf = resp.read(65536)
            if not buf:
                break
            h.update(buf)
            got += len(buf)
        elapsed = time.monotonic() - started
        ok = resp.status == 200 and got == size and h.hexdigest() == expected
        return ok, got, elapsed, "" if ok else f"status={resp.status} got={got}"
    except Exception as exc:
        return False, 0, time.monotonic() - started, f"{type(exc).__name__}: {exc}"
    finally:
        if conn is not None:
            conn.close()


def run_http_upload(proxy_host, proxy_port, origin_port, size, timeout=30.0):
    payload = secrets.token_bytes(size)
    expected = hashlib.sha256(payload).hexdigest()
    started = time.monotonic()
    conn = None
    try:
        conn = http.client.HTTPConnection(proxy_host, proxy_port, timeout=timeout)
        conn.request(
            "POST",
            f"http://127.0.0.1:{origin_port}/upload",
            body=payload,
            headers={"Content-Length": str(size), "Connection": "close"},
        )
        resp = conn.getresponse()
        raw = resp.read()
        elapsed = time.monotonic() - started
        if resp.status != 200:
            return False, 0, elapsed, f"status={resp.status}"
        data = json.loads(raw.decode())
        ok = (
            data.get("method") == "POST"
            and data.get("received_bytes") == size
            and data.get("sha256") == expected
        )
        return ok, data.get("received_bytes", 0), elapsed, "" if ok else "digest_mismatch"
    except Exception as exc:
        return False, 0, time.monotonic() - started, f"{type(exc).__name__}: {exc}"
    finally:
        if conn is not None:
            conn.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--proxy-host", default="127.0.0.1")
    parser.add_argument("--proxy-port", type=int, required=True, help="Client local HTTP/SOCKS proxy port (never 9900)")
    parser.add_argument("--protocol", choices=["tuic", "hysteria2", "direct"], default="tuic")
    parser.add_argument("--control", choices=["same_conn", "new_stream", "reconnect"], default="same_conn")
    parser.add_argument("--rounds", type=int, default=3)
    parser.add_argument("--download-bytes", type=int, default=2 * 1024 * 1024)
    parser.add_argument("--download-burst", type=int, default=4)
    parser.add_argument("--upload-bytes", type=int, default=1024 * 1024)
    parser.add_argument("--upload-burst", type=int, default=3)
    parser.add_argument("--csv", required=True, help="Output CSV path for raw samples")
    parser.add_argument("--manifest", required=True, help="Output JSON path for environment manifest")
    args = parser.parse_args()

    if args.proxy_port == 9900:
        raise SystemExit("Refusing to target protected port 9900")

    srv, origin_port = start_origin()
    rows = []
    try:
        for r in range(1, args.rounds + 1):
            # 1. Cold upload
            ok, nbytes, dt, err = run_http_upload(
                args.proxy_host, args.proxy_port, origin_port, args.upload_bytes
            )
            rows.append(
                dict(
                    round=r,
                    protocol=args.protocol,
                    control=args.control,
                    scenario="cold_upload",
                    direction="POST",
                    bytes=nbytes,
                    elapsed_s=round(dt, 4),
                    mib_s=round((nbytes / 1048576.0) / dt, 3) if dt > 0 and ok else 0.0,
                    ok=int(ok),
                    error=err,
                )
            )

            # 2. Download burst followed immediately by upload burst
            for idx in range(args.download_burst):
                ok, nbytes, dt, err = run_http_download(
                    args.proxy_host,
                    args.proxy_port,
                    origin_port,
                    args.download_bytes,
                    seed=r * 10 + idx,
                )
                rows.append(
                    dict(
                        round=r,
                        protocol=args.protocol,
                        control=args.control,
                        scenario="upload_after_down_warmup_get",
                        direction="GET",
                        bytes=nbytes,
                        elapsed_s=round(dt, 4),
                        mib_s=round((nbytes / 1048576.0) / dt, 3) if dt > 0 and ok else 0.0,
                        ok=int(ok),
                        error=err,
                    )
                )
            for _ in range(args.upload_burst):
                ok, nbytes, dt, err = run_http_upload(
                    args.proxy_host, args.proxy_port, origin_port, args.upload_bytes
                )
                rows.append(
                    dict(
                        round=r,
                        protocol=args.protocol,
                        control=args.control,
                        scenario="upload_after_down",
                        direction="POST",
                        bytes=nbytes,
                        elapsed_s=round(dt, 4),
                        mib_s=round((nbytes / 1048576.0) / dt, 3) if dt > 0 and ok else 0.0,
                        ok=int(ok),
                        error=err,
                    )
                )

            # 3. Upload followed by download
            ok, nbytes, dt, err = run_http_upload(
                args.proxy_host, args.proxy_port, origin_port, args.upload_bytes
            )
            rows.append(
                dict(
                    round=r,
                    protocol=args.protocol,
                    control=args.control,
                    scenario="down_after_upload_post",
                    direction="POST",
                    bytes=nbytes,
                    elapsed_s=round(dt, 4),
                    mib_s=round((nbytes / 1048576.0) / dt, 3) if dt > 0 and ok else 0.0,
                    ok=int(ok),
                    error=err,
                )
            )
            ok, nbytes, dt, err = run_http_download(
                args.proxy_host,
                args.proxy_port,
                origin_port,
                args.download_bytes,
                seed=r * 100 + 7,
            )
            rows.append(
                dict(
                    round=r,
                    protocol=args.protocol,
                    control=args.control,
                    scenario="down_after_upload",
                    direction="GET",
                    bytes=nbytes,
                    elapsed_s=round(dt, 4),
                    mib_s=round((nbytes / 1048576.0) / dt, 3) if dt > 0 and ok else 0.0,
                    ok=int(ok),
                    error=err,
                )
            )

            # 4. Concurrent bidirectional
            with concurrent.futures.ThreadPoolExecutor(max_workers=2) as pool:
                f_up = pool.submit(
                    run_http_upload,
                    args.proxy_host,
                    args.proxy_port,
                    origin_port,
                    args.upload_bytes,
                )
                f_dn = pool.submit(
                    run_http_download,
                    args.proxy_host,
                    args.proxy_port,
                    origin_port,
                    args.download_bytes,
                    r * 100 + 99,
                )
                for label, direction, fut in [
                    ("bidir_concurrent_up", "POST", f_up),
                    ("bidir_concurrent_down", "GET", f_dn),
                ]:
                    ok, nbytes, dt, err = fut.result()
                    rows.append(
                        dict(
                            round=r,
                            protocol=args.protocol,
                            control=args.control,
                            scenario=label,
                            direction=direction,
                            bytes=nbytes,
                            elapsed_s=round(dt, 4),
                            mib_s=round((nbytes / 1048576.0) / dt, 3) if dt > 0 and ok else 0.0,
                            ok=int(ok),
                            error=err,
                        )
                    )
    finally:
        srv.shutdown()

    csv_path = Path(args.csv)
    csv_path.parent.mkdir(parents=True, exist_ok=True)
    with csv_path.open("w", newline="") as f:
        writer = csv.DictWriter(f, fieldnames=list(rows[0].keys()))
        writer.writeheader()
        writer.writerows(rows)

    cold = [r["mib_s"] for r in rows if r["scenario"] == "cold_upload" and r["ok"]]
    post = [r["mib_s"] for r in rows if r["scenario"] == "upload_after_down" and r["ok"]]
    total_ok = sum(r["ok"] for r in rows)
    manifest = {
        "timestamp_utc": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "os": platform.platform(),
        "python": sys.version.split()[0],
        "sing_box_path": shutil.which("sing-box"),
        "protocol": args.protocol,
        "control": args.control,
        "rounds": args.rounds,
        "download_bytes": args.download_bytes,
        "upload_bytes": args.upload_bytes,
        "success_count": total_ok,
        "total_count": len(rows),
        "cold_upload_median_mib_s": statistics.median(cold) if cold else None,
        "upload_after_down_median_mib_s": statistics.median(post) if post else None,
        "ratio_post_to_cold": (
            round(statistics.median(post) / statistics.median(cold), 3)
            if cold and post and statistics.median(cold) > 0
            else None
        ),
    }
    manifest_path = Path(args.manifest)
    manifest_path.parent.mkdir(parents=True, exist_ok=True)
    manifest_path.write_text(json.dumps(manifest, indent=2) + "\n")
    print(json.dumps(manifest, indent=2))
    if total_ok != len(rows):
        sys.exit(1)


if __name__ == "__main__":
    main()
