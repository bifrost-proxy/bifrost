"""Privileged, disposable VMs only. Pass --strict only in an isolated guest."""
import concurrent.futures
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
import uuid

from test_sing_box_encrypted import HOST, certificate, free_port, running
from test_vpn_chains import BIN, run
from test_vpn_local_inbounds import read

TARGET = "198.18.235.19"


def echo(i):
    data = os.urandom(70000 + i)
    with socket.socket() as listener:
        listener.settimeout(8)
        listener.bind((HOST, 0))
        listener.listen()
        with socket.create_connection((TARGET, listener.getsockname()[1]), 8) as client:
            client.sendall(data)
            with listener.accept()[0] as server:
                server.settimeout(8)
                assert read(server, len(data)) == data
                server.sendall(data)
                assert read(client, len(data)) == data


def exercise(strict):
    sing = str(Path(os.environ["SING_BOX_BIN"]).resolve())
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        tls, _ = certificate(root, names="DNS:private.test,DNS:public.test")
        user = dict(password=uuid.uuid4().hex)
        port = free_port()
        server = dict(type="trojan", listen=HOST, listen_port=port, users=[user], tls=tls)
        rules = [dict(ip_cidr=TARGET + "/32", action="route", outbound="direct", override_address=HOST)]
        rules.append(dict(action="reject"))
        path = root / "server.json"
        path.write_text(json.dumps(dict(inbounds=[server], route=dict(rules=rules),
                                        outbounds=[dict(type="direct", tag="direct")])))
        gateway = dict(type="trojan", tag="gateway", server=HOST, server_port=port, **user,
                       tls=dict(enabled=True, server_name="private.test",
                                certificate=(root / "cert.pem").read_text()))
        adapter = dict(type="tun", stack="system", address=["172.29.241.1/30"], auto_route=True,
                       strict_route=strict, route_address=[TARGET + "/32"])
        profile = root / "test.json"
        profile.write_text(json.dumps(dict(inbounds=[adapter], outbounds=[gateway], route=dict(final="gateway"))))
        run(root, 8888, "vpn", "import", str(profile))
        env = dict(os.environ, BIFROST_DATA_DIR=str(root / "data"), BIFROST_DISABLE_TRAY="1")
        with running(root, [sing, "run", "-c", str(path)], port):
            proc = subprocess.Popen([BIN, "vpn", "connect", "test", "--mode", "profile"], cwd=root, env=env)
            try:
                for _ in range(200):
                    assert proc.poll() is None
                    if (root / "data/vpn/session.json").exists():
                        break
                    time.sleep(0.05)
                else:
                    raise AssertionError("missing session")
                if strict and sys.platform == "linux":
                    assert "tun" in subprocess.check_output(["ip", "-6", "route", "get", "2001:db8::1"], text=True)
                if strict and sys.platform == "darwin":
                    interface = json.loads(run(root, 8888, "vpn", "status"))["interface"]
                    assert interface.startswith("utun"), interface
                    for dst in ("2001:db8::1", "9000::1"):
                        route = subprocess.check_output(["/sbin/route", "-n", "get", "-inet6", dst], text=True)
                        assert any(
                            line.strip() == f"interface: {interface}" for line in route.splitlines()
                        ), route
                        print("PASS IPv6", dst, interface, flush=True)
                with concurrent.futures.ThreadPoolExecutor(4) as pool:
                    list(pool.map(echo, range(12)))
                print("PASS system 12 concurrent TCP transfers", flush=True)
                with socket.socket(type=socket.SOCK_DGRAM) as server, socket.socket(type=socket.SOCK_DGRAM) as client:
                    server.settimeout(5)
                    client.settimeout(5)
                    server.bind((HOST, 0))
                    dst = (TARGET, server.getsockname()[1])
                    for _ in range(10):
                        data = os.urandom(400)
                        client.sendto(data, dst)
                        msg, addr = server.recvfrom(500)
                        assert msg == data
                        server.sendto(data, addr)
                        assert client.recvfrom(500) == (data, dst)
                print("PASS UDP x10", flush=True)
            finally:
                if proc.poll() is None:
                    try:
                        run(root, 8888, "vpn", "disconnect")
                        assert proc.wait(10) == 0
                    finally:
                        if proc.poll() is None:
                            proc.kill()
                            proc.wait()


if __name__ == "__main__":
    exercise("--strict" in sys.argv)
