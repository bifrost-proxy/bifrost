"""Local routing acceptance with isolated real listeners, sockets, and CLI policy changes."""
from contextlib import ExitStack
import json
from pathlib import Path
import socket
import tempfile
import time

from test_network_policy import chain, connect
from test_vpn_chains import run
from test_vpn_network_flows import Node
from test_sing_box_encrypted import HOST, ROOT, probe, read_exact


def translated_udp():
    for protocol in ("trojan", "shadowsocks"):
        with chain(protocol, f"203.0.113.40 host://{HOST}\n") as proxy:
            for udp in (False, True):
                for _ in range(40):
                    # The SOCKS reply must carry the original destination, not the echo socket.
                    probe(proxy, udp, False, "IPv4", True, ipv4_target="203.0.113.40")
                print("PASS translated", protocol, "UDP" if udp else "TCP", 40, flush=True)


def publish(node, revision, target, pool=None, mode="weighted", weights=None):
    binding = dict(protocol="trojan", user=node.user, target=target)
    doc = dict(bindings=[binding])
    if pool:
        doc["nodes"] = [
            dict(id=name, endpoint=f"trojan://{HOST}:{exit_node.port}", credential=name.upper())
            for name, exit_node in pool.items()
        ]
        doc["groups"] = [dict(id="exits", default="east", options=list(pool), mode=mode,
                              weights=weights or {"east": 3, "west": 2})]
    path = node.dir / "change.json"
    path.write_text(json.dumps(doc))
    result = run(node.dir, node.api_port, "policy", "publish", path, "--revision", str(revision))
    assert json.loads(result)["revision"] == revision + 1


def three_hops():
    with tempfile.TemporaryDirectory(dir=ROOT, prefix=".bifrost-e2e-hops-") as d, ExitStack() as stack:
        root = Path(d)
        last = Node(stack, root, "last", "last-user")
        middle = Node(stack, root, "middle", "middle-user", last)
        entry = Node(stack, root, "entry", "caller", middle)
        local = Node(stack, root, "local", None, entry)
        for udp in (False, True):
            probe(local.api_port, udp, False, "IPv4", True)
        for hop in (entry, middle, last):
            rows = hop.wait(2, 80, 80, active=1)
            assert {r["acct"] for r in rows} == {hop.user}
            assert {r["proto"] for r in rows} == {"TCP", "UDP"}
        publish(middle, 1, "deny")
        for udp in (False, True):
            probe(local.api_port, udp, True, "IPv4", True)
        assert len(last.rows()) == 2
        result = run(middle.dir, middle.api_port, "policy", "rollback", "--revision", "2", "1")
        assert json.loads(result)["revision"] == 3
        for udp in (False, True):
            probe(local.api_port, udp, False, "IPv4", True)
        last.wait(4, 160, 160, active=2)
        print("PASS three hops, middle denial and rollback", flush=True)


def pool_lifecycle():
    with tempfile.TemporaryDirectory(dir=ROOT, prefix=".bifrost-e2e-drain-") as d, ExitStack() as stack:
        root = Path(d)
        pool = {name: Node(stack, root, name, "relay") for name in ("east", "west")}
        entry = Node(stack, root, "entry", "caller", pool=pool)
        local = Node(stack, root, "local", None, entry)
        publish(entry, 1, "exits", pool)
        for udp in (False, True):
            proto = "UDP" if udp else "TCP"
            for _ in range(100):
                probe(local.api_port, udp, False, "IPv4", True)
            deadline = time.monotonic() + 5
            while True:
                counts = [sum(r["proto"] == proto and r["up"] == r["down"] == 40 for r in node.rows())
                          for node in pool.values()]
                if counts == [60, 40]:
                    break
                assert time.monotonic() < deadline, (proto, counts)
                time.sleep(.05)
            print("PASS weighted", proto, counts, flush=True)

        publish(entry, 2, "exits", pool, "least", {"east": 1, "west": 1})
        with socket.socket() as echo:
            echo.bind((HOST, 0))
            echo.listen()
            echo.settimeout(4)
            before = [{r["id"] for r in node.rows()} for node in pool.values()]
            with connect(local.api_port, HOST, echo.getsockname()[1]) as client:
                client.sendall(b"open")
                with echo.accept()[0] as peer:
                    peer.settimeout(4)
                    assert read_exact(peer, 4) == b"open"
                    deadline = time.monotonic() + 4
                    while True:
                        busy = [any(r["id"] not in seen for r in node.rows())
                                for node, seen in zip(pool.values(), before)]
                        if sum(busy) == 1:
                            break
                        assert time.monotonic() < deadline, busy
                        time.sleep(.05)
                    for _ in range(5):
                        probe(local.api_port, False, False, "IPv4", True)
                    assert sum(r["id"] not in before[busy.index(True)]
                               for r in list(pool.values())[busy.index(True)].rows()) == 1
                    publish(entry, 3, "exits", pool, weights=dict(zip(pool, [int(not b) for b in busy])))
                    probe(local.api_port, False, False, "IPv4", True)
                    client.sendall(b"keep")
                    assert read_exact(peer, 4) == b"keep"
                    publish(entry, 4, "deny")
                    try:
                        assert peer.recv(1) == b"", "traffic after revocation"
                    except ConnectionResetError:
                        pass
                    probe(local.api_port, False, True, "IPv4", True)
        print("PASS least, drain, active TCP revocation", flush=True)
        publish(entry, 5, "exits", pool, weights={"east": 0, "west": 0})
        for udp in (False, True):
            probe(local.api_port, udp, True, "IPv4", True)
        print("PASS fully drained pool", flush=True)


if __name__ == "__main__":
    translated_udp()
    three_hops()
    pool_lifecycle()
