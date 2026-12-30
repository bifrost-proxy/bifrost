"""Run as root under unshare --net on Linux. No host routes or persistent keys."""
import json
import os
from pathlib import Path
import select
import socket
import subprocess as sp
import sys
import tempfile
import time

CLIENT = "10.88.0.3"
PEER = sys.argv[2] if len(sys.argv) == 3 else "10.77.0.212"
EXTRA = "10.78.0.212"
WIDE = "192.0.2.212"
DNS = "10.77.0.1"


def run(*args, **kwargs):
    return sp.check_output(args, timeout=10, text=True, **kwargs).strip()


def receive(conn, length):
    data = bytearray()
    while len(data) < length:
        chunk = conn.recv(length - len(data))
        assert chunk, "short TCP payload"
        data.extend(chunk)
    return data


def peer():
    print("ready", flush=True)
    assert sys.stdin.readline().strip() == "start"
    run("ip", "addr", "add", DNS + "/24", "dev", "wgtest")
    run("ip", "addr", "add", PEER + "/32", "dev", "wgtest")
    if PEER != EXTRA:
        run("ip", "addr", "add", WIDE + "/32", "dev", "wgtest")
    run("ip", "link", "set", "wgtest", "up")
    run("ip", "route", "add", CLIENT + "/32", "dev", "wgtest", "src", PEER)
    with socket.socket() as tcp, socket.socket(type=socket.SOCK_DGRAM) as udp, socket.socket(type=socket.SOCK_DGRAM) as dns:
        tcp.bind((PEER, 7455))
        tcp.listen()
        udp.bind((PEER, 7455))
        dns.bind((DNS, 53))
        print("listening", flush=True)
        while True:
            for source in select.select([tcp, udp, dns, sys.stdin], [], [], 30)[0]:
                if source is sys.stdin:
                    if not sys.stdin.readline():
                        return
                    with socket.create_connection((CLIENT, 8080), 5) as reverse:
                        reverse.sendall(b"reverse")
                        assert receive(reverse, 3) == b"ack"
                        print("returned", flush=True)
                elif source is tcp:
                    conn, addr = tcp.accept()
                    with conn:
                        assert addr[0] == CLIENT
                        conn.settimeout(5)
                        conn.sendall(receive(conn, 5))
                else:
                    data, addr = source.recvfrom(4096)
                    assert addr[0] == CLIENT
                    if source is dns:
                        # Authoritative NXDOMAIN, preserving the echoed question.
                        end = data.index(b"\0", 12) + 5
                        data = data[:2] + b"\x84\x03\0\1" + bytes(6) + data[12:end]
                    source.sendto(data, addr)


def exercise(root, server, second):
    binary = Path(os.environ["BIFROST_BIN"]).resolve()
    wg = Path(os.environ.get("WG_BIN", "/usr/bin/wg")).resolve()
    env = dict(os.environ, BIFROST_DATA_DIR=str(root / "data"), BIFROST_DISABLE_TRAY="1")
    vpn = [binary, "vpn"]
    local, remote = run(wg, "genkey"), run(wg, "genkey")
    key = root / "server.key"
    key.write_text(remote)
    run("ip", "link", "add", "wgtest", "type", "wireguard")
    run(wg, "set", "wgtest", "private-key", key, "listen-port", "51820",
        "peer", run(wg, "pubkey", input=local), "allowed-ips", CLIENT + "/32")
    run("ip", "link", "set", "wgtest", "netns", str(server.pid))
    print("start", file=server.stdin, flush=True)
    assert server.stdout.readline().strip() == "listening"
    endpoint = dict(type="wireguard", tag="private", address=[CLIENT + "/32"],
                    private_key=local, peers=[dict(address="127.0.0.1", port=51820,
                    public_key=run(wg, "pubkey", input=remote), allowed_ips=["10.77.0.0/24"])])
    # A second kernel peer has a different key and network namespace.
    other = run(wg, "genkey")
    key.write_text(other)
    run("ip", "link", "add", "wgtest", "type", "wireguard")
    run(wg, "set", "wgtest", "private-key", key, "listen-port", "51821",
        "peer", run(wg, "pubkey", input=local), "allowed-ips", CLIENT + "/32")
    run("ip", "link", "set", "wgtest", "netns", str(second.pid))
    print("start", file=second.stdin, flush=True)
    assert second.stdout.readline().strip() == "listening"
    before = run("ip", "route")
    primary = endpoint["peers"][0]
    for attempt in ("private", "private", "multi", "wide"):
        endpoint["peers"] = [primary]
        if attempt == "multi":
            endpoint["peers"].append(dict(address="127.0.0.1", port=51821,
                                          public_key=run(wg, "pubkey", input=other),
                                          allowed_ips=["10.78.0.0/24"]))
        if attempt == "wide":
            endpoint["peers"] = [dict(primary, allowed_ips=["0.0.0.0/0"])]
        profile = root / (attempt + ".json")
        if not profile.exists():
            profile.write_text(json.dumps(dict(endpoints=[endpoint])))
            run(*vpn, "import", profile, env=env)
        mode = "global" if attempt == "wide" else "private"
        if attempt == "wide":
            denied = sp.run([*vpn, "connect", attempt, "--mode", "private"],
                            timeout=5, env=env, capture_output=True, text=True)
            assert denied.returncode and "requires explicit global mode" in denied.stderr
            assert run("ip", "route") == before
        proc = sp.Popen([*vpn, "connect", attempt, "--mode", mode,
                         "--listen-tcp", "8080"], env=env)
        try:
            for _ in range(100):
                assert proc.poll() is None
                time.sleep(0.1)
                if (root / "data/vpn/session.json").exists():
                    state = json.loads(run(*vpn, "status", env=env))
                    if state["private_dns"]:
                        break
            else:
                raise AssertionError("no private DNS response")
            assert state["state"] == "connected" and state["ip"] == CLIENT
            assert f"src {CLIENT}" in run("ip", "route", "get", PEER)
            assert "10.88.0.0/24" not in run("ip", "route")
            if attempt == "multi":
                run("ping", "-c", "1", "-W", "4", EXTRA)
                with socket.create_connection((EXTRA, 7455), 5) as additional:
                    additional.sendall(b"peer2")
                    assert receive(additional, 5) == b"peer2"
                second.stdin.close()
                assert second.wait(5) == 0
            if attempt == "wide":
                assert "0.0.0.0/1 " in run("ip", "route")
                assert "128.0.0.0/1" in run("ip", "route")
                run("ping", "-c", "1", "-W", "4", WIDE)
            run("ping", "-c", "1", "-W", "4", PEER)
            with socket.create_connection((PEER, 7455), 5) as tcp, socket.socket(type=socket.SOCK_DGRAM) as udp:
                tcp.sendall(b"hello")
                assert receive(tcp, 5) == b"hello"
                udp.settimeout(5)
                udp.sendto(b"data", (PEER, 7455))
                assert udp.recvfrom(16) == (b"data", (PEER, 7455))
            with socket.create_server((CLIENT, 8080)) as listener:
                listener.settimeout(6)
                print("reverse", file=server.stdin, flush=True)
                conn, addr = listener.accept()
                with conn:
                    conn.settimeout(5)
                    assert addr[0] == PEER and receive(conn, 7) == b"reverse"
                    conn.sendall(b"ack")
            assert server.stdout.readline().strip() == "returned"
            run(*vpn, "disconnect", env=env)
            assert proc.wait(10) == 0
            assert run("ip", "route") == before
            print("PASS", attempt, "kernel peer, DNS, ping, TCP both directions, UDP, cleanup")
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()


if __name__ == "__main__":
    if [link["ifname"] for link in json.loads(run("ip", "-j", "link"))] != ["lo"]:
        raise SystemExit("Requires a fresh Linux network namespace")
    if sys.argv[1:2] == ["peer"]:
        peer()
    else:
        run("ip", "link", "set", "lo", "up")
        with tempfile.TemporaryDirectory() as tmp, sp.Popen(
            ["unshare", "--net", sys.executable, __file__, "peer"],
            stdin=sp.PIPE, stdout=sp.PIPE, text=True
        ) as child, sp.Popen(
            ["unshare", "--net", sys.executable, __file__, "peer", EXTRA],
            stdin=sp.PIPE, stdout=sp.PIPE, text=True
        ) as second:
            try:
                assert child.stdout.readline().strip() == "ready"
                assert second.stdout.readline().strip() == "ready"
                exercise(Path(tmp), child, second)
                child.stdin.close()
                assert child.wait(5) == 0
            finally:
                if second.poll() is None:
                    second.kill()
                if child.poll() is None:
                    child.kill()
