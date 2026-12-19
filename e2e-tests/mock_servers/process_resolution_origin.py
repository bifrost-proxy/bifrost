"""Loopback HTTP origin for the concurrent process-attribution tests."""
import http.client
import json
import os
import sys
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


def settled_diagnostics(port):
    """Wait for admitted work, including jobs still queued on the OS worker pool."""
    deadline = time.monotonic() + 6
    while True:
        conn = http.client.HTTPConnection("127.0.0.1", int(port), timeout=2)
        try:
            conn.request("GET", "/_bifrost/api/diagnostics/process-resolver")
            response = conn.getresponse()
            if response.status != 200:
                raise RuntimeError(f"resolver diagnostics returned {response.status}")
            counts = json.loads(response.read())
        finally:
            conn.close()
        completed = counts["background_resolved_total"] + counts["background_unknown_total"]
        if counts["background_started_total"] == completed:
            return counts
        if time.monotonic() >= deadline:
            raise TimeoutError(f"process resolution did not settle: {counts}")
        time.sleep(0.05)


class Origin(ThreadingHTTPServer):
    # A whole burst can reach accept() together after a shared process scan.
    request_queue_size = 128


class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/_bifrost/api/proxy/address" and "BIFROST_E2E_ATTRIBUTION_PORT" in os.environ:
            settled_diagnostics(os.environ["BIFROST_E2E_ATTRIBUTION_PORT"])
        if self.path.split("?", 1)[0] != "/":
            self.send_error(404)
            return
        body = b"loopback origin"
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


if __name__ == "__main__":
    if sys.argv[1] == "--diagnostics":
        print(json.dumps(settled_diagnostics(sys.argv[2])))
        sys.exit(0)
    with Origin(("127.0.0.1", int(sys.argv[1])), Handler) as server:
        server.serve_forever()
