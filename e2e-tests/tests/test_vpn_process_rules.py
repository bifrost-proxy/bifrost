"""Compare two real executable owners against one destination using the same proxy."""
import os
import shutil
import socket
import subprocess
import tempfile
from pathlib import Path
from threading import Thread
from http.server import ThreadingHTTPServer

from test_vpn_local_inbounds import Echo, HOST, free_port, session


class Origin(Echo):
    protocol_version = "HTTP/1.1"


def test_process_rules():
    curl = shutil.which("curl")
    assert curl, "curl is required"
    port = free_port()
    name = Path(curl).resolve().name
    with tempfile.TemporaryDirectory() as tmp, ThreadingHTTPServer((HOST, 0), Origin) as server:
        Thread(target=server.serve_forever, daemon=True).start()
        dest = f"{HOST}:{server.server_port}"
        for invert in (False, True):
            root = Path(tmp) / str(invert)
            root.mkdir()
            config = dict(inbounds=[dict(type="http", listen=HOST, listen_port=port)],
                          outbounds=[dict(type="direct", tag="direct")],
                          route=dict(rules=[dict(action="reject", type="logical", mode="and",
                                                rules=[dict(process_name=[name], invert=invert),
                                                       dict(port=server.server_port)])]))
            with session(root, config):
                for _ in range(2):
                    with socket.create_connection((HOST, port), 5) as s:
                        s.sendall((f"POST http://{dest}/ HTTP/1.1\r\nHost: {dest}\r\n"
                                   "Connection: close\r\nContent-Length: 3\r\n\r\none").encode())
                        response = s.makefile("rb").read()
                        assert (response.startswith(b"HTTP/1.1 502") if invert else
                                response.startswith(b"HTTP/1.1 200") and response.endswith(b"one"))
                    result = subprocess.run([curl, "-q", "--silent", "--show-error", "--noproxy", "",
                                             "--proxy", f"http://{HOST}:{port}", "-d", "two",
                                             "--write-out", "%{http_code}", f"http://{dest}/"],
                                            timeout=8, capture_output=True, check=True,
                                            env={k: v for k, v in os.environ.items()
                                                 if not k.lower().endswith("_proxy")})
                    assert result.stdout == (b"two200" if invert else b"502"), result.stdout
        server.shutdown()


if __name__ == "__main__":
    test_process_rules()
