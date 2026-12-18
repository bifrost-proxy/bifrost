"""Check Trojan ingress routing with a real sing-box client and two Bifrost servers."""
import hashlib
import os
import secrets
import ssl
import tempfile
from pathlib import Path

from test_sing_box_encrypted import HOST, ROOT, bifrost, free_port, probe, sing_box


def run(directory, bf, sb):
    exit_port = free_port()
    secret = secrets.token_hex(24)
    with bifrost(directory, bf, free_port(), BIFROST_TROJAN_LISTEN=f"{HOST}:{exit_port}",
                 BIFROST_TROJAN_NAME=HOST, BIFROST_TROJAN_PASSWORD=secret):
        ca = directory / "data/trojan/ca.crt"
        digest = hashlib.sha256(ssl.PEM_cert_to_DER_cert(ca.read_text())).hexdigest()
        endpoint = f"trojan://{HOST}:{exit_port}"
        for reject in (True, False):
            entry = directory / ("wrong" if reject else "valid")
            entry.mkdir()
            rules = entry / "rules.txt"
            rules.write_text(f"localhost {endpoint}?env=EXIT\n")
            port = free_port()
            password = secrets.token_hex(24)
            with bifrost(entry, bf, free_port(), "--rules-file", str(rules),
                         BIFROST_TROJAN_LISTEN=f"{HOST}:{port}", BIFROST_TROJAN_NAME=HOST,
                         BIFROST_TROJAN_PASSWORD=password, BIFROST_PROXY_EXIT_ENDPOINT=endpoint,
                         BIFROST_PROXY_EXIT_PIN="ca-sha256=" + digest,
                         BIFROST_PROXY_EXIT_PASSWORD=secrets.token_hex(24) if reject else secret):
                local = free_port()
                tls = dict(enabled=True, server_name=HOST, certificate_path=str(entry / "data/trojan/ca.crt"))
                with sing_box(entry, sb, dict(type="socks", listen=HOST, listen_port=local),
                              dict(type="trojan", server=HOST, server_port=port, password=password, tls=tls)):
                    for udp in (False, True):
                        # A bad second hop must never reach the target by direct fallback.
                        probe(local, udp, reject, "domain", True)
                        probe(local, udp, False, "IPv4", True)
                        print("PASS Trojan routing", "UDP" if udp else "TCP",
                              "bad exit" if reject else "valid exit", "and direct IP", flush=True)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-", dir=ROOT) as tmp:
        run(Path(tmp), Path(os.environ["BIFROST_BIN"]).resolve(), Path(os.environ["SING_BOX_BIN"]).resolve())
