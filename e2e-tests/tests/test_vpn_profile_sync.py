#!/usr/bin/env python3
"""Run ONLY in an isolated Linux guest. Each protocol gets its own network namespace."""
import base64
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request

from test_policy_devices import api, wait_for_listeners, PROTOCOLS
from test_sing_box_encrypted import bifrost, HOST, free_port


def policy(admin, path="", data=None):
    req = urllib.request.Request(
        f"http://{HOST}:{admin}/_bifrost/api/policy{path}",
        None if data is None else json.dumps(data).encode(), {"Content-Type": "application/json"})
    with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(req, timeout=5) as r:
        return json.load(r)


def verify_dns(fake=False):
    # A new DNS rule returns NOERROR, zero answers. No external DNS is available.
    packet = bytes.fromhex("717101000001000000000000") + b"\x04sync\x07example\x00\x00\x01\x00\x01"
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        sock.settimeout(3)
        sock.sendto(packet, ("192.0.2.53", 53))
        reply, addr = sock.recvfrom(1024)
        assert addr == ("192.0.2.53", 53) and reply[:2] == packet[:2]
        assert reply[2] & 128 and reply[3] & 15 == 0 and int.from_bytes(reply[6:8], "big") == int(fake)
        if fake:
            assert reply[-4:-2] == bytes([198, 19])


def test_one(binary, protocol, root):
    private = protocol == "wireguard"
    paired = not private and os.environ.get("BIFROST_PAIRED") == "1"
    label = protocol + ("+wireguard" if paired else "")
    admin = free_port()
    ports = {admin, 9900}
    args = ["--vpn", "--vpn-bind", HOST]
    for name in ("https", "wireguard-port", "tuic-port", "hysteria2-port", "ss-port", "trojan-port"):
        port = free_port()
        while port in ports:
            port = free_port()
        ports.add(port)
        args.extend(["--" + name, str(port)])
    env = dict(os.environ, BIFROST_DATA_DIR=str(root / "client"),
               BIFROST_DISABLE_TRAY="1", BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT="1")

    def change(action, **kw):
        return api(admin, action, revision=api(admin)["revision"], **kw)

    def publish(mode, **template):
        doc = policy(admin)
        setting = dict(mode=mode, interval_seconds=60)
        if template:
            setting["template"] = template
        doc["document"]["profile_sync"] = setting
        if not private:
            assignment = dict(protocol=protocol, user=uid, rules=[])
            if mode == "rules_only":
                assignment["rules"].append(dict(pattern="rule-check.example", dns="fakeip"))
            doc["document"]["assignments"] = [assignment]
        result = policy(admin, data=dict(action="publish", revision=doc["revision"], document=doc["document"]))
        return result["revision"] + api(admin)["revision"]

    def cli(*words):
        return subprocess.run([binary, "vpn", *words], cwd=root, env=env,
                              timeout=8, capture_output=True, text=True)

    def check(want, generation, active, live=False, fake=False):
        proc = subprocess.Popen([binary, "vpn", "connect", "sample", "--mode", "private" if private else "profile",
                                 "--outbound-only"], cwd=root, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        try:
            deadline = time.monotonic() + (85 if paired else 45)
            switched = False
            status = {}
            while time.monotonic() < deadline:
                assert proc.poll() is None, proc.stderr.read()[-360:]
                res = cli("status")
                if res.returncode == 0:
                    info = json.loads(res.stdout)
                    status = info.get("profile_sync") or {}
                    if info["state"] == "connected" and status.get("phase") == want and status["target"] == generation:
                        if (private or paired) and not info["private_dns"]:
                            time.sleep(.2)
                            continue
                        if want in ("applied", "rolled_back", "rejected", "off", "rules_only"):
                            receipt = policy(admin, "/stats")["profile_sync"].get(f"{protocol}/{uid}", {})
                            if receipt.get("target") != generation or receipt.get("outcome") != ("unchanged" if want in ("off","rules_only") else want):
                                time.sleep(.2)
                                continue
                            assert receipt["active"] == active
                        assert status["active"] == active
                        if not private:
                            verify_dns(fake)
                            if want in ("off", "rules_only"):
                                assert cli("rules", "refresh").returncode == 0
                                for _ in range(80):
                                    state = json.loads(cli("rules", "status").stdout)["refresh"]
                                    if not state["pending"] and not state["loading"]:
                                        break
                                    time.sleep(.1)
                                assert not state["pending"] and not state["loading"], state
                                assert state["reason"] == "manual" and not state["failed"], state
                                assert json.loads(cli("status").stdout)["profile_sync"]["active"] == active
                                verify_dns(fake)
                                print(f"PASS {label} manual refresh in {want}", flush=True)
                        print(f"PASS {label} {want} target={generation} active={active} interface={info['interface']}", flush=True)
                        if live and not switched:
                            # No reconnect, manual refresh or CLI call to trigger the update.
                            # Let the confirmation exchange finish before changing the policy.
                            time.sleep(1)
                            generation = publish("full", final_outbound="gateway", keepalive=24,
                                                 dns_rules=[dict(domain=["sync.example"], action="route", server="Domain-IP")])
                            active = generation
                            fake = True
                            switched = True
                            deadline = time.monotonic() + 95
                            continue
                        return generation
                time.sleep(.15)
            raise AssertionError((protocol, want, status))
        finally:
            if proc.poll() is None:
                proc.send_signal(signal.SIGINT)
                proc.wait(timeout=8)

    with bifrost(root, binary, admin, *args, BIFROST_WIREGUARD_PRIVATE_NETWORK_ACL='{"rules":[]}'):
        wait_for_listeners(admin)
        created = (change("create_private_wireguard", name="sample") if private else
                   change("create", protocol=protocol, name="sample", target="auto", **({"network": {"via_proxy": True}} if paired else {})))
        uid = next(r["id"] for r in created["rows"] if r["name"] == "sample" and r["managed"] and r["protocol"] == protocol)
        bundle = change("export_private_wireguard" if private else "export", id=uid, host=HOST)
        data = base64.b64decode(bundle["bpf"])
        (root / "sample.bpf").write_bytes(data)
        imported = cli("import", "sample.bpf")
        assert imported.returncode == 0, imported.stderr[-240:]
        dns = [dict(domain=["sync.example"], action="predefined", rcode="NOERROR")]
        first = publish("full", final_outbound="gateway", dns_rules=dns, keepalive=13)
        check("applied", first, first)
        if not private:
            invalid = publish("full", dns_rules=[dict(domain=["sync.example"], action="route", server="unknown")])
            check("rejected", invalid, first)
            check("rejected", invalid, first)
        bad_port = free_port()
        bad = publish("full", **({"wireguard_port": bad_port} if private else {"gateway_port": bad_port}))
        check("rolled_back", bad, first)
        if paired:
            bad = publish("full", wireguard_port=bad_port)
            check("rolled_back", bad, first)
        off = publish("off")
        check("off", off, first)
        rules = publish("rules_only")
        check("rules_only", rules, first)
        if not private:
            cached = root / "client/vpn/profile-sample.sync.json"
            assert "rule-check.example" in json.dumps(json.loads(cached.read_text())["rules"])
            frozen = publish("off")
            check("off", frozen, first)
            assert "rule-check.example" in json.dumps(json.loads(cached.read_text())["rules"])
        fixed = publish("full", final_outbound="DIRECT", dns_rules=dns, keepalive=21)
        live = os.environ.get("BIFROST_LIVE_UPDATE") == "1"
        last = check("applied", fixed, fixed, live=live)
        if live:
            assert last > fixed
            check("applied", last, last, fake=True)
        assert (root / "client/vpn/profile-sample.bpf").read_bytes() == data
        saved = json.loads((root / "client/vpn/profile-sample.sync.json").read_text())
        assert saved["previous"]["generation"] == (fixed if live else first) and saved["pending"] is None
        assert not any(k in json.dumps(saved) for k in ('"private_key"', '"password"'))
        if private:
            assert saved["active"]["snapshot"]["keepalive"] == (24 if live else 21)
        else:
            assert saved["active"]["snapshot"]["profile"]["route"]["final"] == ("gateway" if live else "DIRECT")
        assert cli("remove", "sample").returncode == 0
        assert not (root / "client/vpn/profile-sample.sync.json").exists()


if __name__ == "__main__":
    binary = str(Path(os.environ["BIFROST_BIN"]).resolve())
    if not sys.platform.startswith("linux") or os.geteuid() != 0 or os.environ.get("BIFROST_ISOLATED_GUEST") != "1":
        sys.exit("Run as root in a disposable Linux VM with BIFROST_ISOLATED_GUEST=1")
    if len(sys.argv) == 1:
        jobs = [subprocess.Popen(["unshare", "-n", sys.executable, __file__, proto]) for proto in PROTOCOLS]
        sys.exit(int(any([job.wait() for job in jobs])))
    assert sys.argv[1] in PROTOCOLS and socket.if_nameindex() == [(1, "lo")]
    subprocess.run(["ip", "link", "set", "lo", "up"], check=True)
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-profile-", dir=Path.cwd()) as tmp:
        test_one(binary, sys.argv[1], Path(tmp))
