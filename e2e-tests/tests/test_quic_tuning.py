#!/usr/bin/env python3
"""Exercise live QUIC changes with real Hysteria 2 and TUIC clients on loopback."""
import http.server
import os
import tempfile
import threading
from pathlib import Path

from benchmark_vpn_compare import HOST, PROTOCOLS, ROOT, Origin, api, client, download, free_port, proxy

PATH = "/config/vpn/quic"


def check(folder, sb, origin):
    ports = {p + "_port": free_port() for p in PROTOCOLS}
    admin = free_port()
    protocols = ("hysteria2", "tuic")
    with proxy(folder, "candidate", sb, origin, ports, admin=admin):
        previous = api(admin, PATH)
        for proto, cc in zip(protocols, ("cubic", "newreno")):
            patch = dict(protocol=proto, expected=previous[proto])
            for bad in ({"packet_threshold": 2}, {"time_threshold_permille": 999},
                        {"send_window_bytes": 0}, {"unknown": True}, {}):
                api(admin, PATH, dict(**patch, changes=bad), 400)
            assert previous == api(admin, PATH)
            change = dict(congestion_control=cc, packet_threshold=5,
                          time_threshold_permille=1250, send_window_bytes=262144)
            with client(folder, sb, proto, ports) as local:
                download(local, origin, "off", None)
                updated = api(admin, PATH, dict(**patch, changes=change))
                assert updated == {**previous, proto: {**previous[proto], **change}}
                api(admin, PATH, dict(**patch, changes=change), 409)
                download(local, origin, "off", None)
            with client(folder, sb, proto, ports) as local:
                download(local, origin, "off", None)
            print("PASS", proto, "live change, invalid/stale rejection and reconnect", flush=True)
            previous = updated
        moved = dict(ports, tuic_port=free_port(), hysteria2_port=free_port())
        api(admin, "/config/vpn", dict(expected=ports, ports=moved))
        assert api(admin, PATH) == previous
        for proto in protocols:
            with client(folder, sb, proto, moved) as local:
                download(local, origin, "off", None)
    with proxy(folder, "candidate", sb, origin, moved, admin=admin):
        assert api(admin, PATH) == previous
        for proto in protocols:
            with client(folder, sb, proto, moved) as local:
                download(local, origin, "off", None)
        print("PASS both QUIC policies survive live port changes and restart", flush=True)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("keep assertions enabled")
    os.umask(0o077)
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-quic-", dir=ROOT) as tmp:
        with http.server.ThreadingHTTPServer((HOST, 0), Origin) as server:
            threading.Thread(target=server.serve_forever, daemon=True).start()
            try:
                check(Path(tmp), Path(os.environ["SING_BOX_BIN"]).resolve(), server.server_port)
            finally:
                server.shutdown()
