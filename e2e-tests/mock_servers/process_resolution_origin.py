"""Loopback HTTP origin for the concurrent process-attribution tests."""
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class Origin(ThreadingHTTPServer):
    # A whole burst can reach accept() together after a shared process scan.
    request_queue_size = 128


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path.split("?", 1)[0] != "/":
            self.send_error(404)
            return
        body = b"loopback origin"
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


if __name__ == "__main__":
    with Origin(("127.0.0.1", int(sys.argv[1])), Handler) as server:
        server.serve_forever()
