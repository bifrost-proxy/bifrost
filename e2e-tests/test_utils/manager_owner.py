"""Run a debug Bifrost against a temporary iLink inbox, never a real account."""
import http.server
import json
import os
from pathlib import Path
import queue
import signal
import socket
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request

inbound = queue.Queue()
outcomes = []
owner = "synthetic@im.wechat"
provider = "test-inbox"
bot = "test@im.bot"


class Inbox(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        response = {"ret": 0}
        if self.path.endswith("/getupdates"):
            try:
                messages = [inbound.get(timeout=0.25)]
            except queue.Empty:
                messages = []
            response.update(msgs=messages, get_updates_buf=str(time.time_ns()))
        if self.path.endswith("/sendmessage"):
            msg = data["msg"]
            outcomes.append((msg["to_user_id"], msg["item_list"][0]["text_item"]["text"]))
        encoded = json.dumps(response).encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(encoded)))
        self.end_headers()
        self.wfile.write(encoded)


def until(check):
    for _ in range(125):
        if value := check():
            return value
        time.sleep(0.12)
    raise AssertionError("isolated inbox timed out")


def exercise(base, endpoint, root):
    http = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    prefix = base + "/_bifrost/api/"
    csrf = json.load(http.open(prefix + "security/csrf", timeout=5))["csrf_token"]

    def request(route, body=None, method=None):
        req = urllib.request.Request(
            prefix + "im-gateway/" + route,
            data=None if body is None else json.dumps(body).encode(),
            headers={"Content-Type": "application/json", "X-Bifrost-Csrf": csrf},
            method=method,
        )
        with http.open(req, timeout=20) as response:
            return json.loads(response.read() or b"{}")

    def snapshot():
        return request("manager/security?providerId=" + provider)

    def change(state, op, **args):
        return request("manager/security", dict(op=op, providerId=provider,
                       version=state["version"], **args))

    def send(text, sender=owner):
        time.sleep(0.01)
        ident = str(time.time_ns())
        inbound.put(dict(message_id=ident, from_user_id=sender, to_user_id=bot,
                         message_type=1, create_time_ms=int(time.time()*1000),
                         context_token="synthetic", item_list=[dict(type=1, text_item=dict(text=text))]))

    request("agent", dict(enabled=True, runner="codex", work_dir=root), "PATCH")
    request("providers", dict(id=provider, provider_type="weixin", display_name="Local test",
            enabled=True, app_id=bot, app_secret="synthetic", base_url=endpoint,
            owner_open_id=owner, event_connection_enabled=False,
            agent_config=dict(runner="codex", work_dir=root, mode="manager")))
    route = "providers/" + provider
    assert request(route)["base_url"] == endpoint, "debug loopback support required"
    request(route, {"event_connection_enabled": True}, "PATCH")
    assert request(route)["base_url"] == endpoint
    request(route + "/connect", {})
    current = snapshot()
    assert current["channel"] == "weixin" and not current["effective"]
    change(current, "configure", mode="management", ttlSeconds=180)
    send("绑定管理", "another@im.wechat")
    send("绑定管理")
    pending = until(lambda: snapshot()["pairing"])
    assert not snapshot()["verified"]
    active = change(snapshot(), "bind", id=pending["id"])
    assert active["verified"] and active["effective"] and not active["pending"]
    print("Loopback provider, private session and trusted console pairing OK", flush=True)
    # Only the temporary service can receive this command. No user data exists.
    cmd = '执行管理 ["traffic","clear","--yes"]'
    send(cmd, "another@im.wechat")
    send(cmd)
    def succeeded():
        return any(a["action"] == "traffic.clear" and a["outcome"] == "success"
                   for a in snapshot()["audit"])
    until(succeeded)
    until(lambda: any("traffic.clear" in t and "L4" in t for _, t in outcomes))
    assert all(who == owner for who, _ in outcomes)
    active = snapshot()
    assert not active["pending"] and owner not in str(active)
    assert sum(a["action"] == "traffic.clear" and a["outcome"] == "success"
               for a in active["audit"]) == 1
    revoked = change(active, "revoke")
    assert not revoked["effective"]
    count = len(outcomes)
    send(cmd)
    until(lambda: len(outcomes) > count)
    assert "traffic.clear" not in outcomes[-1][1]
    assert snapshot()["mode"] == "application"
    print("Exactly one L4 success, no per-operation approval, other account and revoked session denied")


def main():
    binary = Path(sys.argv[1]).resolve(strict=True)
    if not __debug__ or binary.name != "bifrost" or "release" in binary.parts:
        raise RuntimeError("use a debug CLI with assertions enabled")
    with tempfile.TemporaryDirectory(prefix="bifrost-inbox-") as root, \
            http.server.ThreadingHTTPServer(("127.0.0.1", 0), Inbox) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        env = dict(HOME=root, PATH="/bin:/usr/bin", TMPDIR=root, BIFROST_DISABLE_TRAY="1",
                   BIFROST_DATA_DIR=root, BIFROST_E2E_ALLOW_WEIXIN_LOOPBACK_BASE_URL="1",
                   BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT="1")
        proc = subprocess.Popen(
            [binary, "start", "--host", "127.0.0.1", "-p", str(port), "--access-mode",
             "local_only", "--no-system-proxy", "--no-intercept", "--skip-cert-check"],
            cwd=root, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            def ready():
                assert proc.poll() is None
                with socket.socket() as check:
                    return check.connect_ex(("127.0.0.1", port)) == 0
            until(ready)
            exercise(f"http://127.0.0.1:{port}", f"http://127.0.0.1:{server.server_port}", root)
        finally:
            server.shutdown()
            if proc.poll() is None:
                proc.send_signal(signal.SIGINT)
                try:
                    proc.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()


if __name__ == "__main__":
    main()
