"""Exercise two native TUN interfaces. Run in a disposable Linux VM as root.

The test starts new network namespaces before changing any addresses or routes.
BIFROST_BIN must point to the CLI. No existing VPN session is modified.
"""
from contextlib import contextmanager
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import sys
import tempfile
import time

from test_sing_box_encrypted import bifrost, free_port


def output(*args):
    return subprocess.check_output(args, text=True, timeout=10).strip()


def run(child, root):
    if len(json.loads(output("ip", "-j", "link"))) != 1:
        raise RuntimeError("Expected a fresh network namespace")
    ns = ["nsenter", "-t", str(child.pid), "-n"]
    wan = "192.0.2.1"
    targets = ["203.0.113.40", "10.6.1.2"]
    output("ip", "link", "set", "lo", "up")
    output("ip", "link", "add", "router", "type", "veth", "peer", "name", "wan")
    output("ip", "link", "set", "wan", "netns", str(child.pid))
    output("ip", "addr", "add", wan + "/30", "dev", "router")
    output("ip", "link", "set", "router", "up")
    for addr in targets:
        output("ip", "addr", "add", addr + "/32", "dev", "lo")
    output(*ns, "ip", "link", "set", "lo", "up")
    output(*ns, "ip", "link", "set", "wan", "up")
    output(*ns, "ip", "addr", "add", "192.0.2.2/30", "dev", "wan")
    output(*ns, "ip", "route", "add", "default", "via", wan)
    before = output(*ns, "ip", "route")
    binary = Path(os.environ["BIFROST_BIN"]).resolve()
    env = dict(os.environ, BIFROST_DATA_DIR=str(root / "client"))
    port = free_port()
    secret = secrets.token_hex(24)
    a = dict(type="tun", tag="a", interface_name="bfrA", mtu=1380, auto_route=True,
             address=["172.19.1.1/30", "fd11::1/126"], route_address=["203.0.113.0/24", "2001:db8::/32"],
             route_exclude_address=["203.0.113.50/32", "2001:db8:1::/48"])
    b = dict(type="tun", tag="b", interface_name="bfrB", mtu=1400, auto_route=True,
             address=["172.20.1.1/30"], route_address=["10.6.1.2/32"])

    def client(*args):
        return subprocess.check_output([*ns, binary, "vpn", *args], env=env, timeout=12)

    @contextmanager
    def active(*adapters, conflict=False):
        tag = secrets.token_hex(6)
        outbound = dict(type="shadowsocks", tag="gate", server=wan, server_port=port,
                        method="aes-256-gcm", password=secret)
        path = root / "case.json"
        path.write_text(json.dumps(dict(inbounds=adapters, outbounds=[outbound])))
        client("import", path, "--name", tag)
        proc = subprocess.Popen([*ns, binary, "vpn", "connect", tag, "--mode", "profile"],
                                env=env, stderr=subprocess.PIPE)
        try:
            if conflict:
                _, err = proc.communicate(timeout=10)
                assert proc.returncode and b"TUN interface already exists" in err, err
            else:
                for _ in range(100):
                    if proc.poll() is not None:
                        raise RuntimeError(proc.stderr.read())
                    if (root / "client/vpn/session.json").exists():
                        break
                    time.sleep(.1)
                else:
                    raise TimeoutError("TUN not ready")
            yield
        finally:
            if proc.poll() is None:
                try:
                    client("disconnect")
                    assert proc.wait(timeout=8) == 0
                finally:
                    if proc.poll() is None:
                        proc.kill()
                        proc.wait()
            assert before == output(*ns, "ip", "route")
            assert len(json.loads(output(*ns, "ip", "-j", "link"))) == 2

    def echo(ip, udp, direct=False):
        kind = socket.SOCK_DGRAM if udp else socket.SOCK_STREAM
        token = secrets.token_bytes(48)
        with socket.socket(type=kind) as listener:
            listener.settimeout(5)
            listener.bind((ip, 0))
            if not udp:
                listener.listen()
            code = (f"import socket;s=socket.socket(type={int(kind)});s.settimeout(4);"
                    f"s.connect({listener.getsockname()!r});s.sendall({token!r});"
                    f"assert s.recv(1024)=={token!r}")
            with subprocess.Popen([*ns, sys.executable, "-c", code]) as process:
                if udp:
                    data, peer = listener.recvfrom(1024)
                    listener.sendto(data, peer)
                else:
                    conn, peer = listener.accept()
                    with conn:
                        conn.settimeout(4)
                        data = conn.recv(len(token), socket.MSG_WAITALL)
                        conn.sendall(data)
                assert data == token
                assert (peer[0] == "192.0.2.2") == direct, peer
                assert process.wait(timeout=6) == 0

    with bifrost(root, binary, free_port(), BIFROST_SS_LISTEN=f"{wan}:{port}",
                 BIFROST_SS_PASSWORD=secret, BIFROST_SS_METHOD="aes-256-gcm"):
        with active(a, b):
            for plan, target in zip((a, b), targets):
                name = plan["interface_name"]
                info = json.loads(output(*ns, "ip", "-j", "addr", "show", name))[0]
                assert info["mtu"] == plan["mtu"]
                assert set(plan["address"]) <= {f"{i['local']}/{i['prefixlen']}" for i in info["addr_info"]}
                assert name in output(*ns, "ip", "route", "get", target)
                echo(target, True)
                echo(target, False)
            assert "wan" in output(*ns, "ip", "route", "get", "203.0.113.50")
            assert "bfrA" in output(*ns, "ip", "-6", "route", "get", "2001:db8:2::1")
            assert subprocess.run([*ns, "ip", "-6", "route", "get", "2001:db8:1::1"],
                                  capture_output=True).returncode != 0
        print("PASS named TUNs, MTU, IPv4/IPv6 selection and both TCP/UDP paths")
        with active(dict(a, auto_route=False)):
            echo(targets[0], False, direct=True)
            output(*ns, "ip", "route", "add", targets[0] + "/32", "dev", "bfrA")
            echo(targets[0], True)
        with active(a, dict(b, interface_name="wan"), conflict=True):
            pass
        print("PASS manual routing, rollback and interface cleanup")


if __name__ == "__main__":
    if not __debug__ or sys.platform != "linux" or os.geteuid():
        raise SystemExit("Requires Linux root, iproute2, unshare, nsenter and assertions")
    if len(sys.argv) == 1:
        subprocess.run(["unshare", "-n", sys.executable, __file__, "--isolated"], check=True)
    elif sys.argv[1:] == ["--isolated"]:
        with tempfile.TemporaryDirectory() as tmp, subprocess.Popen(["unshare", "-n", "sleep", "90"]) as child:
            try:
                for _ in range(100):
                    if os.readlink("/proc/self/ns/net") != os.readlink(f"/proc/{child.pid}/ns/net"):
                        break
                    time.sleep(.02)
                else:
                    raise RuntimeError("Client namespace missing")
                run(child, Path(tmp))
            finally:
                child.terminate()
