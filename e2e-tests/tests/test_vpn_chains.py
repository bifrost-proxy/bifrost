"""Two independent loopback gateways, dedicated identities, no host adapter changes."""
import copy
import gzip
import json
import os
import subprocess
import tempfile
import time
from contextlib import ExitStack
from pathlib import Path

from test_policy_devices import wait_for_listeners
from test_sing_box_encrypted import HOST, ROOT, bifrost, free_port, probe
from test_vpn_network_flows import Node

BIN = Path(os.environ.get("BIFROST_BIN", ROOT / "target/debug/bifrost")).resolve()
PROTOCOLS = ("hysteria2", "tuic", "trojan", "ss")


def run(directory, port, command, *args):
    env = {k: v for k, v in os.environ.items() if not k.startswith("BIFROST_")}
    env.update(BIFROST_DATA_DIR=str(directory / "data"), BIFROST_DISABLE_TRAY="1")
    result = subprocess.run([BIN, "-p", str(port), command, *args], cwd=directory,
                            capture_output=True, text=True, env=env, timeout=45)
    if result.returncode:
        raise RuntimeError(f"{command} {args[0]} failed: {result.stderr[-180:]}")
    return result.stdout


def node(stack, directory):
    directory.mkdir()
    port = free_port()
    ports = {port}
    args = ["--vpn", "--vpn-bind", HOST]
    for name in ("https", "wireguard-port", "tuic-port", "hysteria2-port", "ss-port", "trojan-port"):
        n = free_port()
        while n in ports:
            n = free_port()
        args.extend(["--" + name, str(n)])
        ports.add(n)
    stack.enter_context(bifrost(directory, BIN, port, *args,
                                BIFROST_WIREGUARD_PRIVATE_NETWORK_ACL='{"rules":[]}'))
    wait_for_listeners(port)
    profiles = {}
    for protocol in PROTOCOLS:
        dest = directory / (protocol + ".bpf")
        run(directory, port, "device", "add", "test-" + protocol, "--protocol", protocol,
            "--host", HOST, "--private", "--via-proxy", "--export", dest)
        body = gzip.decompress(dest.read_bytes()[2:])
        profiles[protocol] = json.loads(body[body.index(b"{"):])
    return profiles


def gateway(cfg):
    return next(o for o in cfg["outbounds"] if o["tag"] == "gateway")


def refresh(root):
    test_bin = Path(os.environ["BIFROST_VPN_TEST_BIN"]).resolve()
    env = dict(os.environ, BIFROST_DATA_DIR=str(root / "data"))
    session = root / "data" / "vpn" / "session.json"
    proc = subprocess.Popen([test_bin, "--ignored", "--exact", "tests::chain_refresh_fixture"],
                            cwd=root, env=env)
    try:
        for _ in range(200):
            if session.exists() or proc.poll() is not None:
                break
            time.sleep(0.1)
        assert session.exists(), "Missing live policy session"

        def rules(*args):
            return json.loads(run(root, 8888, "vpn", "rules", *args))

        def settled(reason, version, failed=False):
            for _ in range(100):
                state = rules("status")
                r = state["refresh"]
                if not r["pending"] and not r["loading"]:
                    assert (r["reason"], r["applied"], r["failed"]) == (reason, version, failed), r
                    print("PASS refresh", reason, version, "retained" if failed else "applied", flush=True)
                    return state
                time.sleep(0.1)
            raise AssertionError("Refresh did not settle")

        state = settled("startup", 1)
        assert state["sets"] == 15 and "password" not in json.dumps(state)
        rules("refresh")
        settled("manual", 2)
        rule = next(r for r in state["rules"] if not r["locked"])
        for on, revision in (("false", 3), ("true", 4)):
            rules("rule", str(rule["index"]), on)
            result = settled("rule", revision)
            assert result["rules"][rule["index"]]["enabled"] == (on == "true")
        entry = next(o for o in state["outbounds"] if o["tag"] == "entry")
        rules("node", str(entry["index"]), "false")
        settled("protocol", 4, True)
        rules("node", str(entry["index"]), "true")
        settled("protocol", 5)
        if os.getenv("BIFROST_VPN_WEB_TEST") == "1":
            port = free_port()
            with bifrost(root, BIN, port):
                subprocess.run(
                    ["node", Path(__file__).resolve().with_name("vpn_foreground.cjs"),
                     str(port), str(rule["index"])], check=True, timeout=60,
                )
                result = settled("rule", 8)
                assert result["rules"][rule["index"]]["enabled"]
                assert not (session.parent / "manager.json").exists()
        run(root, 8888, "vpn", "disconnect")
        assert proc.wait(timeout=15) == 0
    finally:
        if proc.poll() is None:
            proc.terminate()
            proc.wait(timeout=10)


def server_distribution():
    with tempfile.TemporaryDirectory(dir=ROOT, prefix=".bifrost-e2e-pool-") as folder, ExitStack() as stack:
        root = Path(folder)
        pool = {key: Node(stack, root, key, "relay") for key in ("east", "west")}
        entry = Node(stack, root, "entrance", "caller", pool=pool)
        local = Node(stack, root, "local", None, upstream=entry)
        policy = entry.dir / "pool.json"
        nodes = [dict(id=k, endpoint=f"trojan://{HOST}:{v.port}", credential=k.upper())
                 for k, v in pool.items()]
        group = dict(id="exits", options=list(pool), default="east",
                     mode="weighted", weights={"east": 3, "west": 2})
        binding = dict(protocol="trojan", user="caller", target="exits")
        policy.write_text(json.dumps(dict(nodes=nodes, groups=[group], bindings=[binding])))
        run(entry.dir, entry.api_port, "policy", "publish", policy, "--revision", "1")
        for udp in [False, True]:
            for _ in range(5):
                probe(local.api_port, udp, False, "IPv4", True)
        for key, count in (("east", 3), ("west", 2)):
            rows = pool[key].wait(count * 2, count * 80, count * 80, active=count)
            assert sum(row["proto"] == "TCP" for row in rows) == count
            assert sum(row["proto"] == "UDP" for row in rows) == count
            print("PASS", key, count, "TCP and", count, "UDP sessions", flush=True)


def main():
    server_distribution()
    with tempfile.TemporaryDirectory(dir=ROOT, prefix=".bifrost-e2e-chain-") as folder, ExitStack() as stack:
        root = Path(folder)
        entries = node(stack, root / "entry")
        exits = node(stack, root / "exit")
        failures = []
        for a in PROTOCOLS:
            for b in PROTOCOLS:
                name = f"{a}-{b}"
                cfg = copy.deepcopy(exits[b])
                gateway(cfg)["detour"] = "entry"
                cfg["outbounds"].append(dict(gateway(entries[a]), tag="entry"))
                if b == "tuic":
                    gateway(cfg)["congestion_control"] = "bbr"
                if a == "tuic":
                    cfg["outbounds"][-1]["congestion_control"] = "cubic"
                (root / (name + ".json")).write_text(json.dumps(cfg))
                run(root, 8888, "vpn", "import", name + ".json")
                for test, args, field, expected in (
                    ("preview", ("192.0.2.1:443",), "rule_sets", 15),
                    ("probe", (), "private_dns", True),
                ):
                    try:
                        result = json.loads(run(root, 8888, "vpn", test, name, *args))
                        assert result[field] == expected
                        print("PASS", name, test, flush=True)
                    except (AssertionError, RuntimeError, subprocess.TimeoutExpired) as error:
                        print("FAIL", name, test, str(error)[:200], flush=True)
                        failures.append((name, test))
        assert not failures, failures
        refresh(root)


if __name__ == "__main__":
    main()
