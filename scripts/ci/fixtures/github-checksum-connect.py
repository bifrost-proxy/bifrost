"""Minimal local HTTPS CONNECT transport for the CLI acceptance test only."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import select
import socket
import sys

_ALLOWED = {
    "github.com:443",
    "objects.githubusercontent.com:443",
    "release-assets.githubusercontent.com:443",
}


class ConnectHandler(BaseHTTPRequestHandler):
    def do_CONNECT(self):
        if self.path not in _ALLOWED:
            self.send_error(403)
            return
        print(f"CONNECT {self.path}", flush=True)
        try:
            upstream = socket.create_connection((self.path.rsplit(":", 1)[0], 443), timeout=10)
        except OSError:
            self.send_error(502)
            return

        with upstream:
            self.send_response(200)
            self.end_headers()
            self.wfile.flush()
            peers = (self.connection, upstream)
            while True:
                readable, _, _ = select.select(peers, (), (), 30)
                if not readable:
                    return
                for source in readable:
                    data = source.recv(65536)
                    if not data:
                        return
                    other = upstream if source is self.connection else self.connection
                    other.sendall(data)


if __name__ == "__main__":
    with ThreadingHTTPServer(("127.0.0.1", 0), ConnectHandler) as server:
        Path(sys.argv[1]).write_text(str(server.server_port))
        server.serve_forever()
