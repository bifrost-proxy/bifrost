#!/usr/bin/env python3
"""Exercise request and response scripts against an isolated, real CLI listener."""
import http.client
import json
import os
import subprocess
import tempfile
from pathlib import Path
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from test_process_attribution import (
    BIN, HOST, FULL, POLICY, admin, expect, free_port, serve, start, wait_for, write_rule,
)


class ScriptOrigin(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_GET(self):
        data = self.headers.get("X-App", "missing").encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *args):
        pass


def run(root, port, dest):
    scripts = root / "data" / "scripts"
    for kind, name, body in [
        ("request", "unrelated", """
            if (false) request.clientApp;
            request.headers["X-App"] = request.method;
        """),
        ("request", "read_app", """
            const {clientApp: app} = request;
            request.headers["X-App"] = String(app || "unknown");
        """),
        ("response", "read_again", """
            response.body += "|" + String(response.request["client" + "App"] || "unknown");
        """),
    ]:
        path = scripts / kind / (name + ".js")
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(body)

    def counters():
        return admin(port, "diagnostics/process-resolver")

    def filtered(app):
        result = subprocess.run(
            [BIN, "--port", str(port), "traffic", "list", "--client-app", app, "--format", "json"],
            cwd=root, env=dict(os.environ, BIFROST_DATA_DIR=str(root / "data")),
            capture_output=True, text=True, check=True, timeout=10,
        )
        return json.dumps(json.loads(result.stdout))

    with start(root, port, "--process-attribution", POLICY):
        conn = http.client.HTTPConnection(HOST, port, timeout=6)
        conn.connect()
        original = conn.sock

        def get(label, action):
            rule = f"http://{HOST}:{dest}/{label} {action}"
            write_rule(port, rule)
            conn.request("GET", f"http://{HOST}:{dest}/{label}")
            result = conn.getresponse()
            assert result.status == 200, result.status
            data = result.read().decode()
            assert conn.sock is original
            write_rule(port, None)
            return data

        before = counters()
        assert get("unrelated", "reqScript://unrelated") == "GET"
        middle = counters()
        for field in ("lookup_requests_total", "policy_waits_total", "script_waits_total",
                      "background_started_total"):
            assert middle[field] == before[field], (field, before, middle)
        print("PASS unrelated matching script and rule do not start a lookup")
        names = get("needed", "reqScript://read_app resScript://read_again").split("|")
        assert len(names) == 2 and names[0] == names[1] and names[0] != "unknown", names
        after = counters()
        assert after["script_waits_total"] == middle["script_waits_total"] + 1, after
        assert after["policy_waits_total"] == before["policy_waits_total"]
        assert after["background_started_total"] == before["background_started_total"]
        print("PASS actual request and response script reads share one owner", names[0])

        write_rule(port, "enable://processInfo")
        expect(port, FULL, FULL, "rule")
        for index in range(20):
            conn.request("GET", f"http://{HOST}:{dest}/visible-{index}")
            response = conn.getresponse()
            assert response.status == 200 and response.read() == b"missing"
            assert conn.sock is original
        write_rule(port, None)
        expect(port, FULL, POLICY, "startup")
        conn.request("GET", f"http://{HOST}:{dest}/hidden")
        assert conn.getresponse().read() == b"missing"

        def rows():
            return admin(port, "traffic?limit=100")["records"]

        wait_for(lambda: len(rows()) >= 23, "all traffic stored", 5)
        records = [admin(port, "traffic/" + row["id"]) for row in rows()]
        visible = [r for r in records if "/visible-" in r["url"]]
        assert len({r["url"] for r in visible}) == 20
        assert all(r.get("client_pid") == os.getpid() and r["client_app"] == names[0]
                   for r in visible), [(r["url"], r.get("client_pid")) for r in visible]
        hidden = [r for r in records if not r["url"].split("/")[-1].startswith("visible-")]
        assert len(hidden) == 3 and all(not r.get("client_pid") for r in hidden)
        match = filtered(names[0])
        assert "visible-19" in match and "/hidden" not in match, match[:300]
        assert "visible-19" not in filtered("does-not-match-any-app")
        assert counters()["lookup_requests_total"] == after["lookup_requests_total"]
        print("PASS 23/23 records, CLI app filter, hot reload and rule removal on same socket")
        conn.close()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-demand-") as tmp:
        with serve(ThreadingHTTPServer((HOST, 0), ScriptOrigin)) as target:
            run(Path(tmp), free_port(), target)
