"""ECH acceptance and rejection against an independent TLS implementation."""
import json
import os
import subprocess
import tempfile
import uuid
from pathlib import Path

from test_sing_box_encrypted import HOST, certificate, free_port, running
from test_vpn_chains import BIN, run
from test_vpn_local_inbounds import session
from test_vpn_tls_transport import round_trip


def keys(sing):
    text = subprocess.check_output([sing, "generate", "ech-keypair", "public.test"], text=True)
    config, _, key = text.partition("-----BEGIN ECH KEYS-----")
    return config.strip(), "-----BEGIN ECH KEYS-----" + key


def test_ech():
    sing = str(Path(os.environ["SING_BOX_BIN"]).resolve())
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp)
        tls, _ = certificate(root, names="DNS:private.test,DNS:public.test")
        config, key = keys(sing)
        other, _ = keys(sing)
        server, clients = [], []
        for name in ("trojan", "hysteria2", "tuic"):
            user = dict(password=uuid.uuid4().hex)
            if name == "tuic":
                user["uuid"] = str(uuid.uuid4())
            port = free_port()
            accept = dict(tls, ech=dict(enabled=True, key=key))
            if name == "tuic":
                accept["alpn"] = ["h3"]
            server.append(dict(type=name, listen=HOST, listen_port=port, users=[user], tls=accept))
            clients.append(dict(type=name, tag="gateway", server=HOST, server_port=port, **user,
                                tls=dict(enabled=True, server_name="private.test",
                                         certificate=(root / "cert.pem").read_text())))
        path = root / "server.json"
        path.write_text(json.dumps(dict(inbounds=server, outbounds=[dict(type="direct")])))
        with running(root, [sing, "run", "-c", str(path)], server[0]["listen_port"]):
            for node in clients:
                directory = root / node["type"]
                directory.mkdir()
                port = free_port()
                profile = dict(inbounds=[dict(type="socks", listen=HOST, listen_port=port)],
                               outbounds=[node], route=dict(final="gateway"))
                node["tls"]["ech"] = dict(enabled=True, config=config.splitlines())
                with session(directory, profile):
                    round_trip(port)
                print("PASS", node["type"], "ECH TCP and UDP", flush=True)
                if os.environ.get("BIFROST_TEST_ECH_DNS") == "1":
                    from vpn_ech_dns import https_resolver
                    node["tls"]["ech"] = dict(enabled=True)
                    fresh = directory / "dns"
                    fresh.mkdir()
                    with https_resolver(config), session(fresh, profile):
                        round_trip(port)
                    print("PASS", node["type"], "ECH discovery via HTTPS RR", flush=True)
                node["tls"]["ech"]["config"] = other
                src = directory / "wrong.json"
                src.write_text(json.dumps(profile))
                run(directory, 8888, "vpn", "import", src.name)
                p = subprocess.run([BIN, "vpn", "preview", "wrong", "192.0.2.1:443"],
                                   cwd=directory, timeout=25, capture_output=True, text=True,
                                   env=dict(os.environ, BIFROST_DATA_DIR=str(directory / "data")))
                assert p.returncode and "preflight" in p.stderr.lower(), (node["type"], p.stderr[-180:])
                print("PASS", node["type"], "wrong ECH config rejected", flush=True)


if __name__ == "__main__":
    test_ech()
