"""Three independent Bifrost nodes. Only loopback, temporary accounts and local echo targets."""
import hashlib
import json
import os
from pathlib import Path
import secrets
import select
import sqlite3
import ssl
import subprocess
import tempfile
import time
from contextlib import ExitStack
from urllib.request import build_opener, ProxyHandler, Request

from test_sing_box_encrypted import HOST, ROOT, bifrost, free_port, probe

BIN = Path(os.environ.get("BIFROST_BIN", ROOT / "target/debug/bifrost")).resolve()


class Node:
    def __init__(self, stack, root, label, user, upstream=None, *, pool=None):
        self.dir = root / label
        self.dir.mkdir()
        self.api_port = free_port()
        self.port = free_port()
        self.user = user
        self.secret = secrets.token_hex(24)
        args = ["--super-performance-mode"]
        env = {}
        if user:
            env.update(BIFROST_TROJAN_LISTEN=f"{HOST}:{self.port}", BIFROST_TROJAN_NAME=HOST,
                       BIFROST_TROJAN_USERS=json.dumps({user: self.secret}))
        for name, node in (pool or {}).items():
            prefix = f"BIFROST_PROXY_{name.upper()}_"
            der = ssl.PEM_cert_to_DER_cert((node.dir / "data/trojan/ca.crt").read_text())
            env[prefix + "ENDPOINT"] = f"trojan://{HOST}:{node.port}"
            env[prefix + "PASSWORD"] = node.secret
            env[prefix + "PIN"] = "ca-sha256=" + hashlib.sha256(der).hexdigest()
        if upstream:
            rules = self.dir / "rules.txt"
            template = ROOT / "e2e-tests/rules/forwarding/encrypted_upstream.txt"
            rules.write_text(template.read_text().replace("__PROTOCOL__", "trojan")
                             .replace("__UPSTREAM_PORT__", str(upstream.port)))
            der = ssl.PEM_cert_to_DER_cert((upstream.dir / "data/trojan/ca.crt").read_text())
            env.update(BIFROST_PROXY_DEMO_ENDPOINT=f"trojan://{HOST}:{upstream.port}",
                       BIFROST_PROXY_DEMO_PASSWORD=upstream.secret,
                       BIFROST_PROXY_DEMO_PIN="ca-sha256=" + hashlib.sha256(der).hexdigest())
            args.extend(["--rules-file", str(rules)])
        stack.enter_context(bifrost(self.dir, BIN, self.api_port, *args, **env))
        self.api("proxy/address")
        if user:
            path = self.dir / "policy.json"
            binding = dict(protocol="trojan", user=user, device=label + "-phone", target="auto")
            path.write_text(json.dumps(dict(nodes=[], sets=[], groups=[], routes=[], bindings=[binding])))
            subprocess.run([BIN, "-p", str(self.api_port), "policy", "publish", path, "--revision", "0"],
                           check=True, capture_output=True, timeout=15,
                           env=dict(os.environ, BIFROST_DATA_DIR=str(self.dir / "data")))

    def api(self, path, payload=None):
        request = Request(f"http://{HOST}:{self.api_port}/_bifrost/api/{path}",
                          data=json.dumps(payload).encode() if payload is not None else None,
                          headers={"Content-Type": "application/json"})
        with build_opener(ProxyHandler({})).open(request, timeout=5) as response:
            return json.load(response)

    def rows(self):
        return [r for r in self.api("traffic?limit=100")["records"] if r.get("vpn")]

    def wait(self, count, up, down, active=0):
        deadline = time.monotonic() + 6
        while True:
            rows = self.rows()
            summary = (len(rows), sum(r["up"] for r in rows), sum(r["down"] for r in rows),
                       sum(r["ss"]["is_open"] for r in rows))
            if summary == (count, up, down, active):
                return rows
            assert time.monotonic() < deadline, (self.user, summary, count, up, down, active)
            time.sleep(.08)

    def verify(self, rows):
        for row in rows:
            assert row["m"] == "TROJAN" and row["cip"] == HOST and row["acct"] == self.user
            assert row["lp"] == self.port and row["vpn"]["device_name"] == self.dir.name + "-phone", row
            detail = self.api("traffic/" + row["id"])
            assert detail["vpn"] == row["vpn"] and detail["is_tunnel"]
            assert detail["socket_status"]["is_open"] == row["ss"]["is_open"]
            assert detail["upload_bytes"] == row["up"] and detail["download_bytes"] == row["down"]
            assert not any(detail.get(k) for k in ("request_body_ref", "response_body_ref",
                                                   "request_headers", "response_headers"))
            assert self.secret not in json.dumps(detail)
        stats = self.api("metrics/usage")["total"]
        assert stats["requests"] == 0 and stats["flows"] == len(rows), stats
        assert stats["upload_bytes"] == sum(r["up"] for r in rows)
        assert stats["download_bytes"] == sum(r["down"] for r in rows)
        query = dict(protocol="udp", account_name=self.user, client_ip=HOST,
                     device_name=self.dir.name + "-phone", device_name_match="equals",
                     upload_bytes_min=40, download_bytes_max=40, host_contains=HOST)
        found = self.api("traffic/query", query)
        assert found["total"] == len(found["records"]) == 1
        assert not self.api("traffic/query", dict(query, device_name="wrong"))["records"]
        assert not self.api("traffic/query", dict(query, upload_bytes_min=41))["records"]
        assert len(self.api("traffic?device_name=phone&upload_bytes_min=40")["records"]) == 2
        dbs = list(self.dir.rglob("traffic.db"))
        assert dbs
        for db in dbs:
            with sqlite3.connect(db.as_uri() + "?mode=ro", uri=True) as conn:
                for name in ("traffic_records", "traffic_record_details"):
                    assert conn.execute("SELECT count(*) FROM " + name).fetchone()[0] == 0
        print("PASS", self.dir.name, [(r["proto"], r["h"], r["up"], r["down"]) for r in rows],
              "identity, directional filters, exact aggregate, no disk", flush=True)


def main():
    with tempfile.TemporaryDirectory(dir=ROOT, prefix=".bifrost-e2e-opaque-") as folder, ExitStack() as stack:
        root = Path(folder)
        exit_node = Node(stack, root, "exit", "relay")
        gateway = Node(stack, root, "gateway", "alice", exit_node)
        local = Node(stack, root, "local", None, gateway)
        browser = os.getenv("BIFROST_VPN_EDGE")
        if browser:
            edge = subprocess.Popen(["node", "tests/ui/vpn-network-flow.mjs", str(gateway.api_port)],
                                    cwd=ROOT / "web", stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
            stack.callback(lambda: edge.poll() is None and edge.kill())
            assert select.select([edge.stdout], [], [], 30)[0], "Edge startup timed out"
            assert edge.stdout.readline().strip() == "ready"
        probe(local.api_port, False, False, "domain", True)
        probe(local.api_port, True, False, "IPv4", True)
        for node in (gateway, exit_node):
            rows = node.wait(2, 80, 80, active=1)
            assert {(r["proto"], r["h"]) for r in rows} == {("TCP", "localhost"), ("UDP", HOST)}, rows
            node.verify(rows)
        if browser:
            assert edge.wait(timeout=60) == 0
            print("PASS real browser live rows and filters", flush=True)


if __name__ == "__main__":
    main()
