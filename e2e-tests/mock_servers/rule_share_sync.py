"""Exercise the CLI against a strict, loopback-only rule service after share confirmation."""
import json
import os
import re
import subprocess
import sys
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from urllib.parse import urlsplit

RULES = {}
POSTS = []
UNEXPECTED = []
REJECTION = "Validation error: Validation not on name failed"


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, data, status=200, code=0, message="ok"):
        body = json.dumps(dict(code=code, message=message, data=data)).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def unexpected(self):
        UNEXPECTED.append((self.command, self.path))
        self.reply(None, 404, 404, "not found")

    do_PATCH = do_DELETE = unexpected

    def do_GET(self):
        path = urlsplit(self.path).path
        if path == "/v4/sso/check":
            self.reply({})
        elif path == "/v4/sso/info":
            self.reply({"user_id": "fixture"})
        elif path == "/v4/env":
            self.reply({"list": list(RULES.values())})
        else:
            self.unexpected()

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        if self.path == "/v4/config/sync":
            return self.reply({})
        if self.path != "/v4/env" or body["user_id"] != "fixture":
            return self.unexpected()
        name = body["name"]
        POSTS.append(name)
        if not 1 <= len(name) <= 40 or re.search(r"""^/|/$|//|[\s@"'`{}()\[\]]""", name):
            return self.reply(None, 404, -10002, REJECTION)
        self.reply(RULES.setdefault(name.casefold(), dict(body, id=str(len(RULES) + 1))))


def main():
    root = Path(os.environ["BIFROST_DATA_DIR"])
    if not root.name.startswith("bifrost-rule-share.") or not (root / "share.headers").is_file():
        raise ValueError("expected a temporary directory from test_rule_share_query.sh")
    with HTTPServer(("127.0.0.1", 0), Handler) as server:
        (root / "config.toml").write_text(
            '[sync]\nenabled = true\nauto_sync = false\n'
            f'remote_base_url = "http://127.0.0.1:{server.server_port}"\n'
        )
        (root / "sync-state.json").write_text(json.dumps({"token": "fixture", "deleted_rules": {}, "basic_configs": {}}))
        threading.Thread(target=server.serve_forever, daemon=True).start()
        for _ in range(2):
            result = subprocess.run([sys.argv[1], "rule", "sync"], capture_output=True,
                                    text=True, timeout=20, check=True)
            assert "Sync completed successfully" in result.stdout, (POSTS, result.stdout)
            assert sorted(POSTS) == ["share/rsq-e2e", "share/rsq-e2e-2"], POSTS
            assert RULES["share/rsq-e2e"]["rule"] == "share.test bp://127.0.0.1:3000"
            assert RULES["share/rsq-e2e-2"]["rule"] == "other.test host://127.0.0.1:3000"
            assert not UNEXPECTED, UNEXPECTED
        server.shutdown()
    print("PASS: confirmed shares synced once each with distinct names and unchanged bodies")


if __name__ == "__main__":
    main()
