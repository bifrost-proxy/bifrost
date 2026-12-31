"""Native local VPN proxy against independent sing-box TLS servers."""
import base64
import hashlib
import json
import os
import socket
import subprocess
import tempfile
import uuid
from pathlib import Path

from test_sing_box_encrypted import HOST, certificate, free_port, running
from test_vpn_chains import BIN, run
from test_vpn_local_inbounds import session, read, socks


def public_pin(cert):
    key = subprocess.check_output(["openssl", "x509", "-in", str(cert), "-pubkey", "-noout"])
    spki = subprocess.check_output(["openssl", "pkey", "-pubin", "-outform", "DER"], input=key)
    return base64.b64encode(hashlib.sha256(spki).digest()).decode()


def round_trip(port):
    with socket.socket() as target, socket.create_connection((HOST, port), 10) as client:
        target.settimeout(8)
        target.bind((HOST, 0))
        target.listen()
        socks(client, 1, target.getsockname()[1])
        data = os.urandom(70000)
        client.sendall(data)
        with target.accept()[0] as peer:
            peer.settimeout(8)
            assert read(peer, len(data)) == data
            peer.sendall(data)
            assert read(client, len(data)) == data
    with socket.socket(type=socket.SOCK_DGRAM) as udp, socket.create_connection((HOST, port), 8) as client:
        udp.bind((HOST, 0))
        udp.settimeout(8)
        addr = udp.getsockname()[1]
        relay = socks(client, 3, addr)
        prefix = bytes([0, 0, 0, 1, 127, 0, 0, 1]) + addr.to_bytes(2, "big")
        for _ in range(5):
            data = os.urandom(400)
            udp.sendto(prefix + data, (HOST, relay))
            msg, src = udp.recvfrom(1024)
            assert msg == data
            udp.sendto(data, src)
            assert udp.recvfrom(1024) == (prefix + data, (HOST, relay))


def fast_open(port):
    # Read a greeting before writing anything. No application bytes
    # may be required to make the proxy send CONNECT.
    with socket.socket() as target, socket.create_connection((HOST, port), 10) as client:
        target.bind((HOST, 0))
        target.listen()
        target.settimeout(5)
        socks(client, 1, target.getsockname()[1])
        with target.accept()[0] as peer:
            peer.sendall(b"banner")
            assert read(client, 6) == b"banner"
    # A bound, non-listening socket reserves a refused destination.
    with socket.socket() as closed, socket.create_connection((HOST, port), 10) as client:
        closed.bind((HOST, 0))
        socks(client, 1, closed.getsockname()[1])
        try:
            assert client.recv(10) == b"", "second SOCKS reply after early success"
        except ConnectionResetError:
            pass


def test_transports():
    sing = str(Path(os.environ["SING_BOX_BIN"]).resolve())
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp)
        tls, _ = certificate(root)
        cert = root / "cert.pem"
        pin = public_pin(cert)
        invalid = base64.b64encode(bytes(32)).decode()
        server, clients = [], {}
        for name in ("trojan", "trojan-ws", "hysteria2", "tuic"):
            user = dict(password=uuid.uuid4().hex)
            if name == "tuic":
                user["uuid"] = str(uuid.uuid4())
            options = dict(type=name.split("-")[0])
            if name == "trojan-ws":
                options["transport"] = dict(type="ws", path="/relay")
            port = free_port()
            server.append(dict(options, listen=HOST, listen_port=port, users=[user], tls=dict(tls, alpn=["h3"]) if name == "tuic" else tls))
            clients[name] = dict(options, tag="gateway", server=HOST, server_port=port, **user,
                                 tls=dict(enabled=True, server_name=HOST, certificate=cert.read_text(),
                                          certificate_public_key_sha256=[invalid, pin]))
        path = root / "server.json"
        path.write_text(json.dumps(dict(inbounds=server, outbounds=[dict(type="direct")])))
        with running(root, [sing, "run", "-c", str(path)], server[0]["listen_port"]):
            for name, gateway in clients.items():
                directory = root / name
                directory.mkdir()
                port = free_port()
                config = dict(inbounds=[dict(type="socks", listen=HOST, listen_port=port)],
                              outbounds=[gateway], route=dict(final="gateway"))
                with session(directory, config):
                    round_trip(port)
                print("PASS", name, "TCP, UDP, rotating pins", flush=True)
                if name == "hysteria2":
                    early = directory / "fast"
                    early.mkdir()
                    listener = dict(config["inbounds"][0], bifrost_hysteria2_fast_open=True)
                    with session(early, dict(config, inbounds=[listener])):
                        round_trip(port)
                        fast_open(port)
                    print("PASS", name, "fast open, banner, refused target", flush=True)
                failures = [("wrong-key", dict(tls=dict(gateway["tls"], certificate_public_key_sha256=[invalid])))]
                if name == "trojan-ws":
                    failures.append(("wrong-path", dict(transport=dict(type="ws", path="/wrong"))))
                for label, override in failures:
                    src = directory / (label + ".json")
                    src.write_text(json.dumps(dict(config, outbounds=[dict(gateway, **override)])))
                    run(directory, 8888, "vpn", "import", src.name)
                    p = subprocess.run([BIN, "vpn", "preview", label, "192.0.2.1:443"],
                                       cwd=directory, timeout=20, capture_output=True, text=True,
                                       env=dict(os.environ, BIFROST_DATA_DIR=str(directory / "data")))
                    assert p.returncode and "preflight" in p.stderr.lower(), (name, label, p.stderr[-160:])
                    print("PASS", name, label, "rejected", flush=True)


if __name__ == "__main__":
    test_transports()
