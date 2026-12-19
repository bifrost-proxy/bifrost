"""Isolated policy lifecycle, live identity routing and sing-box profile interop."""
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile
from urllib.error import HTTPError
from urllib.request import ProxyHandler, build_opener

from test_sing_box_encrypted import HOST, ROOT, bifrost, free_port, password, probe, sing_box

BF = Path(os.environ.get("BIFROST_BIN", ROOT / "target/debug/bifrost")).resolve()
SB = Path(os.environ["SING_BOX_BIN"]).resolve()


def check(root):
    port, remote, feed_port = free_port(), free_port(), free_port()
    users = {name: secrets.token_hex(24) for name in ("normal", "fixed", "disabled")}
    method = "2022-blake3-aes-128-gcm"
    identity, ss_port = password(method), free_port()
    ss_users = {name: password(method) for name in ("fixed", "disabled")}
    feeds = root / "feeds.json"
    feeds.write_text("[]")
    env = dict(BIFROST_TROJAN_LISTEN=f"{HOST}:{remote}", BIFROST_TROJAN_NAME=HOST,
               BIFROST_SS_LISTEN=f"{HOST}:{ss_port}", BIFROST_SS_METHOD=method,
               BIFROST_SS_PASSWORD=identity, BIFROST_SS_USERS=json.dumps(ss_users),
               BIFROST_TROJAN_USERS=json.dumps(users), BIFROST_POLICY_LISTEN=f"{HOST}:{feed_port}",
               BIFROST_POLICY_FEEDS=str(feeds))

    def cli(*args, fails=False):
        run = subprocess.run([BF, "-p", str(port), "policy", *args], check=False, timeout=12,
                             capture_output=True, text=True, env=dict(os.environ, BIFROST_DATA_DIR=str(root / "data")))
        assert bool(run.returncode) == fails, run.stderr
        if not fails:
            return json.loads(run.stdout)

    with bifrost(root, BF, port, **env):
        assert cli("show")["revision"] == 0
        source = root / "policy.json"
        doc = dict(nodes=[], sets=[dict(id="media", entries=["example.org"])],
                   groups=[dict(id="video", options=["auto", "direct"], default="direct", mode="select")],
                   routes=[dict(set="media", group="video", transport="fakeip-tcp")],
                   bindings=[dict(protocol="trojan", user=u, device="phone", target=t)
                             for u, t in zip(users, ["auto", "direct", "deny"])])
        # Same user names, opposite choices on SS and Trojan.
        doc["bindings"].extend([dict(protocol="ss", user="disabled", target="direct"),
                                dict(protocol="ss", user="fixed", target="deny")])
        source.write_text(json.dumps(doc))
        assert cli("validate", source)["valid"]
        assert cli("diff", source)["after"] == doc
        assert cli("publish", source, "--revision", "0")["revision"] == 1
        cli("publish", source, "--revision", "0", fails=True)
        assert cli("explain", "--user", "normal", "--host", "a.example.org")["target"] == "direct"
        assert cli("history")["previous"] == [0]
        assert cli("rollback", "0", "--revision", "1")["revision"] == 2
        cli("publish", source, "--revision", "2")
        ca = (root / "data/trojan/ca.crt").read_text()
        accounts = {u: dict(type="trojan", server=HOST, server_port=remote, password=p,
                            tls=dict(enabled=True, server_name=HOST, certificate=[ca])) for u, p in users.items()}
        token = secrets.token_hex(32)
        feeds.write_text(json.dumps([dict(device="phone", token=token, accounts=accounts, base={})]))
        base = f"http://{HOST}:{feed_port}/profiles/"
        client = build_opener(ProxyHandler({}))
        try:
            client.open(base + "x" * 64, timeout=4)
            raise AssertionError("Unknown subscription must not work")
        except HTTPError as e:
            assert e.code == 404
        with client.open(base + token, timeout=4) as res:
            config = res.read()
        assert users["disabled"].encode() not in config and token.encode() not in config
        assert all(password not in json.dumps(cli("show")) for password in users.values())
        subprocess.run([SB, "check", "-c", "stdin"], input=config, check=True, timeout=8)
        for user in ["fixed", "disabled"]:
            local = free_port()
            with sing_box(root, SB, dict(type="socks", listen=HOST, listen_port=local), accounts[user]):
                for udp in (False, True):
                    probe(local, udp, user == "disabled", "IPv4", True)
        for user, key in ss_users.items():
            local = free_port()
            outbound = dict(type="shadowsocks", server=HOST, server_port=ss_port,
                            method=method, password=f"{identity}:{key}")
            with sing_box(root, SB, dict(type="socks", listen=HOST, listen_port=local), outbound):
                for udp in (False, True):
                    probe(local, udp, user == "fixed", "IPv4", True)
        stats = cli("stats")["accounts"]
        assert stats["ss/fixed"]["last_target"] == "deny"
        assert stats["trojan/fixed"]["last_target"] == "direct"
        source.write_text(json.dumps(dict(protocol="trojan", user="fixed", target="deny")))
        assert cli("put", "bindings", source, "--revision", "3")["revision"] == 4
        assert cli("explain", "--user", "fixed", "--host", "example.org")["target"] == "deny"
    with bifrost(root, BF, port, **env):
        assert cli("show")["revision"] == 4
        print("PASS policy publish, conflict, rollback, feed, TCP/UDP isolation and restart")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as folder:
        check(Path(folder))
