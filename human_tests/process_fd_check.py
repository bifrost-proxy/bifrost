#!/usr/bin/env python3
"""Run from the Bifrost checkout with the absolute path to the CLI as the first argument."""
import ctypes
import http.client
import json
import os
import socket
import struct
import subprocess
import sys
import time
from contextlib import ExitStack, contextmanager
from pathlib import Path

sys.path.insert(0, str(Path.cwd() / "human_tests"))
from process_attribution_abba import destination, isolated, api, V4


def shared_flag(fd):
    # Same PROC_PIDFDSOCKETINFO layout consumed by the macOS resolver.
    lib = ctypes.CDLL("/usr/lib/libproc.dylib", use_errno=True)
    proc_pidfdinfo = lib.proc_pidfdinfo
    proc_pidfdinfo.argtypes = [ctypes.c_int] * 3 + [ctypes.c_void_p, ctypes.c_int]
    proc_pidfdinfo.restype = ctypes.c_int
    info = ctypes.create_string_buffer(792)
    n = proc_pidfdinfo(os.getpid(), fd, 3, info, len(info))
    assert n == len(info), (n, ctypes.get_errno())
    return bool(struct.unpack_from("=I", info.raw, 4)[0] & 1)


@contextmanager
def shared(sock, kind):
    if kind == "dup":
        with sock.dup():
            yield
        return
    with subprocess.Popen([sys.executable, "-B", "-c",
                           "import sys; print('ready', flush=True); sys.stdin.readline()"],
                          pass_fds=(sock.fileno(),), stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, text=True) as child:
        try:
            assert child.stdout.readline().strip() == "ready"
            yield
        finally:
            child.stdin.close()
            assert child.wait(timeout=5) == 0


def exercise(binary, kind):
    with isolated(binary, V4) as (_, addr), destination("HTTP") as target, ExitStack() as stack:
        def connect():
            c = http.client.HTTPConnection("localhost", addr[1], timeout=5)
            c.sock = socket.create_connection(addr, timeout=5)
            stack.callback(c.close)
            return c

        def send(c, name):
            c.request("GET", f"http://{V4}:{target}/{name}", headers={"Host": f"{V4}:{target}"})
            response = c.getresponse()
            assert response.status == 200 and response.read() == b"pong"

        def snapshot(count):
            deadline = time.monotonic() + 5
            while True:
                diag = api(addr, "diagnostics/process-resolver")
                pending = (diag["background_started_total"] - diag["background_resolved_total"]
                           - diag["background_unknown_total"])
                rows = api(addr, "traffic?limit=10")["records"]
                if len(rows) == count and not pending:
                    break
                assert time.monotonic() < deadline, (len(rows), count, pending)
                time.sleep(.02)
            # A completed resolver may still have a queued writer update.
            while True:
                details = [api(addr, "traffic/" + row["id"]) for row in rows]
                owners = {row["url"].rsplit("/", 1)[-1]: row.get("client_pid") for row in details}
                if count < 3 or owners.get("fresh") or time.monotonic() >= deadline:
                    break
                time.sleep(.02)
            assert not any(diag[key] for key in ("foreground_wait_us_total", "policy_waits_total", "script_waits_total"))
            print(json.dumps(dict(kind=kind, owners=owners, pending=pending,
                                  lookups=diag["lookup_requests_total"], actual_pid=os.getpid())), flush=True)
            return owners, diag

        c = connect()
        sock = c.sock
        if sys.platform == "darwin":
            assert not shared_flag(sock.fileno())
        with shared(sock, kind):
            if sys.platform == "darwin":
                assert shared_flag(sock.fileno())
            send(c, "shared")
            owners, diag = snapshot(1)
            assert diag["background_unknown_total"] == 1 and owners == {"shared": None}
        assert c.sock is sock
        if sys.platform == "darwin":
            assert not shared_flag(sock.fileno())
        send(c, "later")
        owners, _ = snapshot(2)
        assert owners == {"shared": None, "later": None}
        assert c.sock is sock
        send(connect(), "fresh")
        owners, _ = snapshot(3)
        assert owners == {"shared": None, "later": None, "fresh": os.getpid()}, owners


if __name__ == "__main__":
    if sys.platform != "darwin":
        print("SKIP requires Darwin TCP_PEER_PID and libproc")
    else:
        for mode in ("dup", "inherited"):
            exercise(Path(sys.argv[1]).resolve(strict=True), mode)
