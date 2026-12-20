#!/usr/bin/env python3
"""Real sing-box rule downloads over TUIC without a loopback HTTP listener."""
from email.parser import BytesParser
import json
import os
from pathlib import Path
import secrets
import socket
import struct
import subprocess
import tempfile
import time
import uuid

from test_sing_box_encrypted import HOST, ROOT, bifrost, free_port, running, sing_box

BASE = "http://rules.bifrost.invalid/v1/"
BUCKETS = ["gateway", "local", "tcp", "fakeip", "ipv4"]


def run(folder, binary, sb):
    uid = str(uuid.uuid4())
    password = secrets.token_hex(24)
    tablet = str(uuid.uuid4())
    users = {uid: password, tablet: secrets.token_hex(24)}
    ports = set()
    while len(ports) < 4:
        ports.add(free_port())
    admin, port, socks, tablet_socks = ports
    env = dict(BIFROST_TUIC_LISTEN=f"{HOST}:{port}", BIFROST_TUIC_NAME=HOST,
               BIFROST_TUIC_USERS=json.dumps(users))

    def check_redaction(data):
        if any(secret.encode() in data for secret in users.values()):
            raise AssertionError("TUIC credential present in public output")

    def cli(*args):
        output = subprocess.check_output(
            [binary, "-p", str(admin), "policy", *args], cwd=folder, timeout=10,
            env=dict(os.environ, BIFROST_DATA_DIR=str(folder / "data")))
        check_redaction(output)
        return json.loads(output)

    def publish(rev, host, target="auto"):
        path = folder / "policy.json"
        path.write_text(json.dumps(dict(
            bindings=[dict(protocol="tuic", user=uid, target=target),
                      dict(protocol="tuic", user=tablet, target="auto")],
            groups=[dict(id="egress", mode="fixed", default="direct", options=["direct"])],
            sets=[dict(id="media", entries=[host])],
            routes=[dict(set="media", group="egress", transport="fakeip-tcp")])))
        assert cli("publish", path, "--revision", str(rev))["revision"] == rev + 1

    def fetch(path, status=200, *, proxy=socks, etag=None, tags=None):
        headers = ["-H", "If-None-Match: " + etag] if etag else []
        value = subprocess.check_output([
            "curl", "-q", "--noproxy", "", "--proxy", f"socks5h://{HOST}:{proxy}",
            "-sS", "--max-time", "6", "-i", *headers, "-w", "%{http_code}", BASE + path])
        check_redaction(value)
        assert int(value[-3:]) == status, (path, value[-3:])
        head, body = value[:-3].split(b"\r\n\r\n", 1)
        response = BytesParser().parsebytes(head.split(b"\r\n", 1)[1])
        assert response["Cache-Control"] == "private, no-cache", path
        if status == 200:
            if tags is not None:
                tags[path] = response["ETag"]
                assert tags[path], path
            return json.loads(body)
        if status == 304:
            assert not body, path
        if status == 404:
            assert "ETag" not in response and not body, path

    def device(user, local):
        # No automatic rule downloads on startup, even with a revoked binding.
        directory = folder / user
        directory.mkdir(exist_ok=True)
        return sing_box(directory, sb, dict(type="socks", listen=HOST, listen_port=local),
                        dict(outbound, uuid=user, password=users[user]))

    def check_revoked():
        for path in sources:
            fetch(path, 404, etag=phone_tags[path])
            fetch(path, 404)
            fetch(path, 304, proxy=tablet_socks, etag=tablet_tags[path])
        assert fetch("rules?set=media", proxy=tablet_socks)["rules"] == [
            {"domain_suffix": ["first.test"]}]

    with bifrost(folder, binary, admin, **env):
        publish(0, "first.test")
        ca = folder / "data" / "tuic" / "ca.crt"
        outbound = dict(type="tuic", tag="gateway", server=HOST, server_port=port,
                        uuid=uid, password=password, udp_relay_mode="quic",
                        tls=dict(enabled=True, server_name=HOST, alpn=["h3"], certificate_path=str(ca)))
        sources = ["rules?client=sing-box&format=source&rule=" + n for n in BUCKETS] + [
            "rules?client=sing-box&format=source&set=media"]
        sets = [dict(type="remote", tag=f"test{i}", format="source", url=BASE + path,
                     http_client="updates", update_interval="2s") for i, path in enumerate(sources)]
        config = folder / "client.json"
        config.write_text(json.dumps(dict(
            inbounds=[dict(type="socks", listen=HOST, listen_port=socks)],
            outbounds=[outbound], http_clients=[dict(tag="updates", detour="gateway")],
            route=dict(rule_set=sets, final="gateway"), log=dict(level="info"))))
        with running(folder, [sb, "run", "-c", config], socks) as log, device(tablet, tablet_socks):
            for name in BUCKETS:
                projection = fetch("rules?rule=" + name)
                assert projection == fetch("rules?client=sing-box&format=source&rule=" + name)
                rows = [] if name in ("local", "ipv4") else [{"domain_suffix": ["first.test"]}]
                assert projection == {"version": 3, "rules": rows}
            fetch("rules?client=unsupported&set=media", 400)
            fetch("rules?format=binary&set=media", 400)
            fetch("rules?set=unknown", 404)
            publish(1, "second.test")
            assert fetch("rules?set=media")["rules"] == [{"domain_suffix": ["second.test"]}]
            for _ in range(60):
                data = os.pread(log.fileno(), 262144, 0)
                if data.count(b"updated rule-set test5") >= 2:
                    break
                time.sleep(0.1)
            else:
                raise AssertionError("sing-box did not refresh the named set")
            assert cli("rollback", "1", "--revision", "2")["revision"] == 3
            assert fetch("rules?rule=gateway")["rules"] == [{"domain_suffix": ["first.test"]}]
            print("PASS TUIC native projections, named sets, reload and rollback", flush=True)

            phone_tags, tablet_tags = {}, {}
            for path in sources:
                expected = fetch(path, tags=phone_tags)
                assert fetch(path, proxy=tablet_socks, tags=tablet_tags) == expected
                fetch(path, 304, etag=phone_tags[path])
            publish(3, "first.test", "deny")
            fetch("rules?rule=gateway", 404)
            check_revoked()
            print("PASS TUIC per-device revocation with two live clients", flush=True)

    with bifrost(folder, binary, admin, **env), device(uid, socks), device(tablet, tablet_socks):
        assert cli("show")["revision"] == 4
        check_revoked()
        assert cli("rollback", "3", "--revision", "4")["revision"] == 5
        for path in sources:
            fetch(path, 304, etag=phone_tags[path])
            assert fetch(path) == fetch(path, proxy=tablet_socks)
        # The authenticated account selects the feed, never a request argument.
        path = folder / "row.json"
        path.write_text(json.dumps(dict(id="team", rules=[
            dict(pattern="voice.test", target="gateway", dns="global", no_quic=True),
            dict(pattern="mapped.test", dns="fakeip"),
            dict(pattern="192.0.2.0/24", target="reject")])))
        assert cli("put", "plans", path, "--revision", "5")["revision"] == 6
        for rev, user in enumerate([uid, tablet], 6):
            own = [dict(pattern="private.voice.test", target="local", dns="system",
                        no_quic=False, ipv4_only=True)] if user == uid else []
            path.write_text(json.dumps(dict(protocol="tuic", user=user, plan="team", rules=own)))
            assert cli("put", "assignments", path, "--revision", str(rev))["revision"] == rev + 1
        private = "rules?policy=local"
        fetch(private + "&user=" + uid, 400, proxy=tablet_socks)
        fetch("rules?set=team", 404, proxy=tablet_socks)
        assert fetch(private)["rules"] == [dict(domain_suffix=["private.voice.test"])]
        assert fetch("rules?policy=reject")["rules"] == [dict(ip_cidr=["192.0.2.0/24"])]
        assert cli("explain", "--protocol", "tuic", "--user", uid, "--host", "192.0.2.1")["target"] == "deny"
        roles = ["system", "cn", "fakeip", "ipv4", "allow-quic", "tcp", "global", "gateway", "local", "reject"]
        for role in roles:
            resource = "rules?policy=" + role
            own, shared = fetch(resource), fetch(resource, proxy=tablet_socks)
            assert "private.voice.test" not in json.dumps(shared)
            if role in ("global", "gateway", "tcp"):
                assert own["rules"][0]["rules"][1]["invert"]
            if role in ("system", "local", "ipv4", "allow-quic"):
                assert not shared["rules"] and own["rules"]
        # Exercise the shipped DNS and routing actions against non-empty feeds.
        template = ROOT / "crates/bifrost-admin/src/policy/devices/sing-box.json"
        profile = json.loads(template.read_text())
        dns_port = free_port()
        profile.pop("experimental")
        profile["route"].pop("auto_detect_interface")
        profile["outbounds"].append(outbound)
        profile["inbounds"] = [dict(type="direct", listen=HOST, listen_port=dns_port,
                                    override_address="1.1.1.1", override_port=53)]
        for prefix, param, names in [("account", "policy", roles), ("policy", "rule", BUCKETS)]:
            profile["route"]["rule_set"].extend(
                dict(type="remote", tag=f"{prefix}-{name}", format="source",
                     url=BASE + f"rules?{param}={name}", http_client="rules-gateway",
                     update_interval="15m") for name in names)
        config.write_text(json.dumps(profile))
        with running(folder, [sb, "run", "-c", config], dns_port):
            with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
                sock.settimeout(3)
                for name, kind, expected in [("private.voice.test", 28, 0), ("mapped.test", 1, 1)]:
                    labels = b"".join(bytes([len(s)]) + s.encode() for s in name.split("."))
                    raw = struct.pack("!6H", 123, 256, 1, 0, 0, 0) + labels + struct.pack("!BHH", 0, kind, 1)
                    sock.sendto(raw, (HOST, dns_port))
                    answer = sock.recv(2048)
                    assert answer[3] & 15 == 0 and int.from_bytes(answer[6:8], "big") == expected
                    if expected:
                        assert answer[-4:-2] == bytes([198, 18])
        reads = cli("stats")["fetches"]
        for user in users:
            assert reads["tuic/" + user]["policy:system"]["revision"] == 8
        assert cli("rollback", "5", "--revision", "8")["revision"] == 9
        assert fetch(private)["rules"] == []
        print("PASS account overrides, inherited groups, IP decisions, identity isolation and delivery ledger")
        print("PASS TUIC revocation persisted after restart and access restored", flush=True)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("run without -O")
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-tuic-feed-", dir=ROOT) as tmp:
        run(Path(tmp), Path(os.environ["BIFROST_BIN"]).resolve(), Path(os.environ["SING_BOX_BIN"]).resolve())
