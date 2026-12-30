"""Verify actual HY2 port changes on a live tunnel and TUIC compatibility."""
import json
import os
import secrets
import select
import socket
import subprocess
import tempfile
import threading
import time
import uuid
from contextlib import ExitStack, contextmanager
from pathlib import Path

from test_sing_box_encrypted import HOST, certificate, free_port, running
from test_vpn_chains import BIN, run
from test_vpn_local_inbounds import read, session, socks
from test_vpn_tls_transport import round_trip


@contextmanager
def aliases(upstream):
    # Model two public UDP ports forwarded to one listener. The sing-box
    # server sees one stable peer, and each reply uses the most recent alias.
    with ExitStack() as stack:
        def udp():
            s = stack.enter_context(socket.socket(type=socket.SOCK_DGRAM))
            s.bind((HOST, 0))
            return s

        front = [udp(), udp()]
        back = udp()
        back.connect((HOST, upstream))
        seen = []
        stop = threading.Event()

        def forward():
            current = peer = None
            while not stop.is_set():
                for sock in select.select([*front, back], [], [], 0.1)[0]:
                    if sock is back:
                        current.sendto(back.recv(65535), peer)
                    else:
                        packet, peer = sock.recvfrom(65535)
                        current = sock
                        if not seen or seen[-1] != sock.getsockname()[1]:
                            seen.append(sock.getsockname()[1])
                        back.send(packet)

        worker = threading.Thread(target=forward, daemon=True)
        worker.start()
        try:
            yield [s.getsockname()[1] for s in front], seen
        finally:
            stop.set()
            worker.join(2)
            assert not worker.is_alive()


def across_hop(port, aliases_used):
    with socket.socket() as listener, socket.create_connection((HOST, port), 8) as client:
        listener.settimeout(8)
        listener.bind((HOST, 0))
        listener.listen()
        socks(client, 1, listener.getsockname()[1])
        client.sendall(b"start")
        with listener.accept()[0] as peer:
            peer.settimeout(8)
            assert read(peer, 5) == b"start"
            bound = time.monotonic() + 15
            while len(aliases_used) < 3 and time.monotonic() < bound:
                time.sleep(0.15)
                token = os.urandom(256)
                client.sendall(token)
                assert read(peer, len(token)) == token
                peer.sendall(token)
                assert read(client, len(token)) == token
            assert len(aliases_used) >= 3, aliases_used


def test_datagram_options():
    sing = str(Path(os.environ["SING_BOX_BIN"]).resolve())
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        tls, _ = certificate(root)
        cert = root / "cert.pem"
        client_tls = dict(enabled=True, server_name=HOST, certificate=cert.read_text())
        ports = [free_port() for _ in range(4)]
        users = [dict(password=secrets.token_hex(16)) for _ in ports]
        users[-1]["uuid"] = str(uuid.uuid4())
        obfs = dict(type="salamander", password=secrets.token_hex(16))
        options = [dict(type="trojan"), dict(type="hysteria2"),
                   dict(type="hysteria2", obfs=obfs), dict(type="tuic", zero_rtt_handshake=True)]
        inbounds = [dict(opt, listen=HOST, listen_port=port, users=[user],
                         tls=dict(tls, alpn=["h3"]) if opt["type"] == "tuic" else tls)
                    for opt, port, user in zip(options, ports, users)]
        cfg = root / "server.json"
        cfg.write_text(json.dumps(dict(inbounds=inbounds, outbounds=[dict(type="direct")])))
        with running(root, [sing, "run", "-c", str(cfg)], ports[0]):
            for name, i, hop in [("hy-obfs", 2, False), ("hy-ports", 1, True),
                                 ("hy-combined", 2, True), ("tuic-zero", 3, False)]:
                directory = root / name
                directory.mkdir()
                with ExitStack() as stack:
                    gateway = dict(options[i], **users[i], tag="gateway", server=HOST, tls=client_tls)
                    if hop:
                        targets, seen = stack.enter_context(aliases(ports[i]))
                        gateway.update(server_ports=[f"{p}:{p}" for p in targets], hop_interval="5s")
                    else:
                        gateway["server_port"] = ports[i]
                    port = free_port()
                    config = dict(inbounds=[dict(type="socks", listen=HOST, listen_port=port)],
                                  outbounds=[gateway], route=dict(final="gateway"))
                    profile = directory / "test.json"
                    profile.write_text(json.dumps(config))
                    subprocess.run([sing, "check", "-c", str(profile)], check=True, timeout=10)
                    with session(directory, config):
                        if hop:
                            across_hop(port, seen)
                            assert set(seen) == set(targets) and seen[0] == seen[2]
                        round_trip(port)
                    if hop:
                        # Reconnect to the same port aliases after releasing all sockets.
                        retry = directory / "reconnect"
                        retry.mkdir()
                        with session(retry, config):
                            round_trip(port)
                    if name == "hy-obfs":
                        wrong = directory / "wrong.json"
                        invalid = dict(gateway, obfs=dict(obfs, password=secrets.token_hex(16)))
                        wrong.write_text(json.dumps(dict(config, outbounds=[invalid])))
                        run(directory, 8888, "vpn", "import", wrong.name)
                        proc = subprocess.run([BIN, "vpn", "preview", "wrong", "192.0.2.1:443"],
                                              env=dict(os.environ, BIFROST_DATA_DIR=str(directory / "data")),
                                              cwd=directory, timeout=20, text=True, capture_output=True)
                        assert proc.returncode and "preflight" in proc.stderr.lower(), proc.stderr[-180:]
                print("PASS", name, "TCP, UDP", "live hop" if hop else "", flush=True)


if __name__ == "__main__":
    test_datagram_options()
