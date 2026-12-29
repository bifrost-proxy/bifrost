"""Send many independent HY2 associations while a live UDP socket keeps its peer."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import json
import os
from pathlib import Path
import secrets
import socket
import tempfile

from test_sing_box_encrypted import HOST, ROOT, bifrost, free_port, read_exact, sing_box
from test_vpn_network_flows import Node


@contextmanager
def association(port):
    with socket.socket(type=socket.SOCK_DGRAM) as echo, socket.socket(type=socket.SOCK_DGRAM) as client, \
            socket.create_connection((HOST, port), 4) as control:
        echo.bind((HOST, 0))
        echo.settimeout(4)
        client.settimeout(4)
        control.sendall(bytes([5, 1, 0]))
        assert read_exact(control, 2) == bytes([5, 0])
        control.sendall(bytes([5, 3, 0, 1]) + bytes(6))
        response = read_exact(control, 10)
        assert response[:4] == bytes([5, 0, 0, 1])
        dest = (HOST, int.from_bytes(response[-2:], 'big'))
        header = bytes([0, 0, 0, 1]) + socket.inet_aton(HOST) + echo.getsockname()[1].to_bytes(2, 'big')

        def exchange():
            body = secrets.token_bytes(40)
            client.sendto(header + body, dest)
            packet, peer = echo.recvfrom(1024)
            assert packet == body
            echo.sendto(packet, peer)
            assert client.recv(1024) == header + body
            return peer

        yield exchange


def check(count):
    with tempfile.TemporaryDirectory(dir=ROOT, prefix=".bifrost-e2e-hy-capacity-") as name:
        root = Path(name)
        admin, hy, port = free_port(), free_port(), free_port()
        key = secrets.token_hex(20)
        env = dict(BIFROST_HYSTERIA2_LISTEN=f"{HOST}:{hy}", BIFROST_HYSTERIA2_NAME=HOST,
                   BIFROST_HYSTERIA2_USERS=json.dumps({"test": key}))
        with bifrost(root, os.environ["BIFROST_BIN"], admin, "--super-performance-mode", **env):
            ca = (root / "data/hysteria2/ca.crt").read_text()
            config = dict(type="hysteria2", server=HOST, server_port=hy, password=key,
                          tls=dict(enabled=True, server_name=HOST, certificate=ca, alpn=["h3"]))
            inbound = dict(type="socks", listen=HOST, listen_port=port)

            def short(_):
                with association(port) as send:
                    send()
                return 1

            with sing_box(root, os.environ["SING_BOX_BIN"], inbound, config), \
                    ThreadPoolExecutor(8) as workers, association(port) as persistent:
                first = persistent()
                assert persistent() == first
                done = 0
                for start in range(0, count, 100):
                    done += sum(workers.map(short, range(start, min(start + 100, count))))
                    assert persistent() == first
                assert done == count
                print("PASS HY2", done, "independent sessions and stable peer", flush=True)
                node = object.__new__(Node)
                node.api_port = admin
                items = node.api("config/vpn/quic/connections")["items"]
                assert len(items) == 1
                stats = items[0]
                assert stats["udp_reclaims"] >= count + 1 - 128, stats
                assert stats["udp_capacity_drops"] == stats["udp_queue_overflows"] == 0
                print("PASS reclaims", stats["udp_reclaims"], "active", stats["active_udp_flows"])


if __name__ == "__main__":
    check(1200)
    check(10000)
