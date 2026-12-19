"""Live CLI, hot rule reload and persistent HTTP checks on an isolated listener."""
import argparse
import http.client
import json
import os
import subprocess
import sys
import tempfile
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from test_network_policy import BIN, HOST, ROOT, admin, echo, free_port, serve, wait_for
from test_sing_box_encrypted import running

KEY = "traffic.process-attribution"
FULL, POLICY = "full", "policy-only"
LOOKUPS = "lookup_requests_total"


def start(root, port, *args, env=None, app=""):
    command = [BIN, "--log-level", "warn", "start", "--port", str(port), "--host", HOST,
               "--access-mode", "local_only", "--no-system-proxy", "--skip-cert-check",
               "--app-intercept-include", "", "--app-intercept-exclude", app]
    if sys.platform != "linux":
        command.append("--no-tray")
    options = {"BIFROST_PROCESS_ATTRIBUTION": env or ""}
    return running(root, [*command, *args], port, BIFROST_DATA_DIR=str(root / "data"),
                   BIFROST_DISABLE_TRAY="1", BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT="1",
                   BIFROST_SYSTEM_PROXY_DISABLE_LAUNCHD_INSTALL="1",
                   BIFROST_SYSTEM_PROXY_DISABLE_LIFECYCLE_HELPER="1", **options)


def cli(root, port, *args, valid=True):
    proc = subprocess.run([BIN, "--port", str(port), "config", *args], cwd=root,
                          env=dict(os.environ, BIFROST_DATA_DIR=str(root / "data")),
                          capture_output=True, text=True, timeout=12)
    assert (proc.returncode == 0) == valid, (args, proc.returncode, proc.stderr[:200])
    return proc.stdout


def settings(port):
    traffic = admin(port, "config/performance")["traffic"]
    return tuple(traffic["process_attribution" + suffix] for suffix in ("", "_effective", "_source"))


def expect(port, default, effective, source):
    want = (default, effective, source)
    wait_for(lambda: settings(port) == want, " / ".join(want), 6)


def write_rule(port, text):
    path = "rules/process_override"
    if text is None:
        admin(port, path, method="DELETE")
    else:
        admin(port, "rules", {"name": "process_override", "enabled": True, "content": text})


def lookups(port):
    return admin(port, "diagnostics/process-resolver")[LOOKUPS]


def settled_lookups(port):
    # A previous full-mode request may still be retrying a missing owner
    # (up to 20 retries, 50 ms apart). Sample only after those retries stop.
    deadline = time.monotonic() + 5
    previous = lookups(port)
    while time.monotonic() < deadline:
        time.sleep(0.25)
        current = lookups(port)
        if current == previous:
            return current
        previous = current
    raise AssertionError("process resolver did not settle before the next request")


def check_tunnels(port, enabled, *, admin_port=None):
    diagnostics = admin_port or port
    before = settled_lookups(diagnostics)
    for kind in ("connect", "socks"):
        echo(port, HOST, kind)
    time.sleep(0.35)
    delta = lookups(diagnostics) - before
    assert (delta >= 2 if enabled else delta == 0), (enabled, delta)
    print("PASS CONNECT + SOCKS", delta, "lookups", flush=True)


class Origin(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def do_GET(self):
        data = self.path.encode()
        self.send_response(200)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def log_message(self, *args):
        pass


def exercise(root, port):
    with serve(ThreadingHTTPServer((HOST, 0), Origin)) as dest:
        conn = http.client.HTTPConnection(HOST, port, timeout=5)
        conn.connect()
        initial = conn.sock

        def get(label, enabled):
            url = f"http://{HOST}:{dest}/{label}"
            conn.request("GET", url)
            response = conn.getresponse()
            assert response.status == 200 and response.read() == ("/" + label).encode()
            assert conn.sock is initial, "expected HTTP keep-alive"
            time.sleep(0.15)
            record = next(row for row in admin(port, "traffic?limit=100")["records"]
                          if label in row["p"])
            detail = admin(port, "traffic/" + record["id"])
            pid = detail.get("client_pid")
            if sys.platform == "darwin" and enabled:
                assert pid == os.getpid(), (label, pid)
            elif not enabled:
                assert not pid and not detail.get("client_app"), (label, pid)
            print("PASS keep-alive", label, "owner" if pid else "no owner", flush=True)

        for default, reverse, on, label in [(POLICY, FULL, "enable", "on"), (FULL, POLICY, "disable", "off")]:
            cli(root, port, "set", KEY, default)
            assert default in cli(root, port, "get", KEY)
            expect(port, default, default, "settings")
            get(label + "-initial", default == FULL)
            check_tunnels(port, default == FULL)
            write_rule(port, f"{on}://processInfo")
            expect(port, default, reverse, "rule")
            shown = json.loads(cli(root, port, "show", "--section", "traffic", "--json"))["traffic"]
            assert shown["process_attribution"] == default
            assert shown["process_attribution_effective"] == reverse
            assert shown["process_attribution_source"] == "rule"
            status = cli(root, port, "show", "--section", "traffic")
            assert f"{default} (effective {reverse} via rule)" in status
            get(label + "-rule", reverse == FULL)
            check_tunnels(port, reverse == FULL)
            saved = cli(root, port, "set", KEY, reverse)
            assert f"{reverse} (effective {reverse} via rule)" in saved
            expect(port, reverse, reverse, "rule")
            write_rule(port, None)
            expect(port, reverse, reverse, "settings")
            get(label + "-restored", reverse == FULL)
            check_tunnels(port, reverse == FULL)
        conn.close()

    cli(root, port, "set", KEY, "invalid", valid=False)
    assert settings(port) == (POLICY, POLICY, "settings")
    for bad in ["enable://", "disable://", "disable://bogus", "* enable://processInfo",
                "site.test disable://processInfo", "host://localhost", "enable://processInfo,"]:
        assert admin(port, "rules/validate", {"content": bad})["errors"], bad
    print("PASS invalid declarations and ordinary rule validation")
    write_rule(port, "disable://processInfo\nenable://sniff|processInfo")
    expect(port, POLICY, FULL, "rule")
    write_rule(port, None)
    expect(port, POLICY, POLICY, "settings")
    write_rule(port, "enable://processInfo\ndisable://processInfo")
    expect(port, POLICY, POLICY, "rule")
    write_rule(port, None)
    expect(port, POLICY, POLICY, "settings")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--edge", type=Path, help="Also test Microsoft Edge with a new profile and save screenshots here")
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-process-settings-") as tmp:
        root = Path(tmp)
        port = free_port()
        with start(root, port):
            expect(port, FULL, FULL, "settings")
            exercise(root, port)
        with start(root, port):
            expect(port, POLICY, POLICY, "settings")
            cfg = json.loads(cli(root, port, "show", "--section", "traffic", "--json"))
            assert cfg["traffic"]["process_attribution"] == POLICY
            reset = cli(root, port, "reset", KEY, "--yes")
            assert "full (effective full via settings)" in reset
            expect(port, FULL, FULL, "settings")
        with start(root, port, env=POLICY):
            expect(port, FULL, POLICY, "environment")
            write_rule(port, "enable://processInfo")
            expect(port, FULL, FULL, "rule")
            write_rule(port, None)
            expect(port, FULL, POLICY, "environment")
        with start(root, port, "--process-attribution", FULL, env=POLICY):
            expect(port, FULL, FULL, "startup")
            write_rule(port, "disable://processInfo")
            expect(port, FULL, POLICY, "rule")
            check_tunnels(port, False)
            write_rule(port, None)
            expect(port, FULL, FULL, "startup")
        with start(root, port, "--process-attribution", POLICY, app="NeverMatches*"):
            expect(port, FULL, POLICY, "startup")
            before = lookups(port)
            echo(port, HOST, "connect")
            assert lookups(port) > before
            print("PASS required TLS policy query")
        rules_file = root / "startup.rules"
        rules_file.write_text("disable://processInfo\n")
        with start(root, port, "--rules", "enable://processInfo", "--rules-file", str(rules_file)):
            expect(port, FULL, POLICY, "rule")
            write_rule(port, "enable://processInfo")
            expect(port, FULL, FULL, "rule")
            write_rule(port, None)
            expect(port, FULL, POLICY, "rule")
            print("PASS startup rule, rules file, live rule and removal order")
        with start(root, port):
            off, on = "process_off", "process_on"
            for name, text in [(off, "disable://processInfo,sniff"), (on, "enable://processInfo")]:
                admin(port, "rules", {"name": name, "content": text, "enabled": True})
            for order, effective in [([off, on], FULL), ([on, off], POLICY), ([off, on], FULL)]:
                admin(port, "rules/reorder", {"order": order}, "PUT")
                expect(port, FULL, effective, "rule")
                check_tunnels(port, effective == FULL)
            admin(port, "rules/" + on, {"enabled": False}, "PUT")
            expect(port, FULL, POLICY, "rule")
        with start(root, port):
            expect(port, FULL, POLICY, "rule")
            admin(port, "rules/" + on, {"enabled": True}, "PUT")
            expect(port, FULL, FULL, "rule")
            admin(port, "rules/" + on, method="DELETE")
            expect(port, FULL, POLICY, "rule")
            admin(port, "rules/" + off, method="DELETE")
            expect(port, FULL, FULL, "settings")
            print("PASS cross-file priority, reorder, disable, restart, re-enable and delete")
        if args.edge:
            with start(root, port):
                expect(port, FULL, FULL, "settings")
                subprocess.run(["node", str(Path(__file__).with_suffix(".cjs")), str(port),
                                str(args.edge.resolve())], cwd=ROOT, check=True, timeout=180)
                expect(port, POLICY, POLICY, "settings")
                assert POLICY in cli(root, port, "get", KEY)
            with start(root, port):
                expect(port, POLICY, POLICY, "settings")
                print("PASS WebUI default survives restart and is visible from CLI")


if __name__ == "__main__":
    main()
