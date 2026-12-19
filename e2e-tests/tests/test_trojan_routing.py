"""Check encrypted ingress routing with a real sing-box client and two Bifrost servers."""
from contextlib import ExitStack
import hashlib
import os
import secrets
import socket
import ssl
import tempfile
from pathlib import Path

from test_sing_box_encrypted import HOST, ROOT, bifrost, free_port, probe, read_exact, sing_box


def ip_only(local, target):
    # Use an actual TLS ClientHello. Only the hint rule can reach the ephemeral target.
    outgoing = ssl.MemoryBIO()
    client = ssl.create_default_context().wrap_bio(ssl.MemoryBIO(), outgoing, server_hostname="route.example")
    try:
        client.do_handshake()
    except ssl.SSLWantReadError:
        pass
    for port, data in [(443, outgoing.read()), (80, b"GET / HTTP/1.1\r\nHost: route.example\r\n\r\n")]:
        with socket.create_connection((HOST, local), 5) as stream:
            stream.sendall(b"\x05\x01\x00")
            assert read_exact(stream, 2) == b"\x05\x00"
            stream.sendall(b"\x05\x01\x00\x01" + socket.inet_aton("127.0.0.2") + port.to_bytes(2, "big"))
            assert read_exact(stream, 10)[:4] == b"\x05\x00\x00\x01"
            stream.sendall(data[:6])
            stream.sendall(data[6:] + b"tail")
            with target.accept()[0] as peer:
                peer.settimeout(5)
                assert read_exact(peer, len(data) + 4) == data + b"tail"
                peer.sendall(b"ok")
                assert read_exact(stream, 2) == b"ok"
            print("PASS IP-only hint", port, flush=True)


METHOD = "aes-256-gcm"


def listener(protocol, port, password):
    address = f"{HOST}:{port}"
    if protocol == "trojan":
        return dict(BIFROST_TROJAN_LISTEN=address, BIFROST_TROJAN_NAME=HOST, BIFROST_TROJAN_PASSWORD=password)
    return dict(BIFROST_SS_LISTEN=address, BIFROST_SS_METHOD=METHOD, BIFROST_SS_PASSWORD=password)


def run(directory, bf, sb, target, ingress, exit_protocol):
    exit_port = free_port()
    secret = secrets.token_hex(24)
    with bifrost(directory, bf, free_port(), **listener(exit_protocol, exit_port, secret)):
        endpoint = f"{exit_protocol}://{HOST}:{exit_port}"
        profile = dict(BIFROST_PROXY_EXIT_ENDPOINT=endpoint)
        if exit_protocol == "trojan":
            ca = directory / "data/trojan/ca.crt"
            digest = hashlib.sha256(ssl.PEM_cert_to_DER_cert(ca.read_text())).hexdigest()
            profile["BIFROST_PROXY_EXIT_PIN"] = "ca-sha256=" + digest
        else:
            profile["BIFROST_PROXY_EXIT_METHOD"] = METHOD
        for reject in (True, False):
            entry = directory / ("wrong" if reject else "valid")
            entry.mkdir()
            rules = entry / "rules.txt"
            rules.write_text(f"localhost {endpoint}?env=EXIT\nroute.example host://{HOST}:{target.getsockname()[1]}\n")
            port = free_port()
            password = secrets.token_hex(24)
            profile["BIFROST_PROXY_EXIT_PASSWORD"] = secrets.token_hex(24) if reject else secret
            with bifrost(entry, bf, free_port(), "--rules-file", str(rules), log_level="debug", RUST_LOG="warn,bifrost_proxy::proxy::encrypted=trace",
                         **listener(ingress, port, password), **profile) as log:
                local = free_port()
                outbound = dict(type=ingress, server=HOST, server_port=port, password=password)
                if ingress == "trojan":
                    outbound["tls"] = dict(enabled=True, server_name=HOST,
                                           certificate_path=str(entry / "data/trojan/ca.crt"))
                else:
                    outbound["method"] = METHOD
                with sing_box(entry, sb, dict(type="socks", listen=HOST, listen_port=local), outbound):
                    if not reject:
                        ip_only(local, target)
                    for udp in (False, True):
                        # A bad second hop must never reach the target by direct fallback.
                        probe(local, udp, reject, "domain", True)
                        probe(local, udp, False, "IPv4", True)
                        print("PASS", ingress, "via", exit_protocol, "UDP" if udp else "TCP",
                              "bad exit" if reject else "valid exit", "and direct IP", flush=True)
                output = os.pread(log.fileno(), os.fstat(log.fileno()).st_size, 0)
                assert all(key.encode() not in output for key in (password, secret, profile["BIFROST_PROXY_EXIT_PASSWORD"]))
                assert b"encrypted route" in output and b"elapsed_ms" in output, "missing route diagnostics"
                assert b"?env=EXIT" not in output, "rule URL leaked into encrypted logs"
                if not reject:
                    assert b"tls_sni" in output and b"http_host" in output



def simultaneous_exits(root, bf):
    """Four processes. Only the chosen exit can map the reserved hostname."""
    with ExitStack() as stack:
        def instance(name, rules, **env):
            path = root / name
            path.mkdir()
            config = path / "rules.txt"
            config.write_text(rules)
            port = free_port()
            stack.enter_context(bifrost(path, bf, port, "--rules-file", str(config), **env))
            return port

        def hop(name, rules, **env):
            port = free_port()
            password = secrets.token_hex(24)
            instance(name, rules, **listener("trojan", port, password), **env)
            ca = (root / name / "data/trojan/ca.crt").read_text()
            digest = hashlib.sha256(ssl.PEM_cert_to_DER_cert(ca)).hexdigest()
            endpoint = f"trojan://{HOST}:{port}"
            prefix = "BIFROST_PROXY_" + name.upper() + "_"
            return f"{endpoint}?env={name.upper()}", {
                prefix + "ENDPOINT": endpoint, prefix + "PIN": "ca-sha256=" + digest,
                prefix + "PASSWORD": password,
            }

        origins = {}
        profiles = {}
        routes = []
        for name in ("east", "west"):
            origin = stack.enter_context(socket.socket())
            origin.bind((HOST, 0))
            origin.listen()
            origin.settimeout(6)
            origins[name] = origin
            rule, profile = hop(name, f"* host://{HOST}:{origin.getsockname()[1]}\n")
            profiles.update(profile)
            pattern = "**.west.example" if name == "west" else "east.example"
            routes.append(f"{pattern} {rule}\n")
        ingress, profile = hop("entry", "".join(routes), **profiles)
        client = instance("client", f"* {ingress}\n", **profile)
        domains = {"east": b"east.example", "west": b"api.v1.west.example"}
        streams = {}
        for name in origins:
            stream = stack.enter_context(socket.create_connection((HOST, client), 6))
            stream.sendall(b"\x05\x01\x00")
            assert read_exact(stream, 2) == b"\x05\x00"
            domain = domains[name]
            stream.sendall(b"\x05\x01\x00\x03" + bytes([len(domain)]) + domain + b"\x01\xbb")
            assert read_exact(stream, 10)[:4] == b"\x05\x00\x00\x01"
            stream.sendall(domain)
            streams[name] = stream
        for name, origin in reversed(list(origins.items())):
            with origin.accept()[0] as peer:
                peer.settimeout(6)
                domain = domains[name]
                assert read_exact(peer, len(domain)) == domain
                peer.sendall(name.encode())
                assert read_exact(streams[name], len(name)) == name.encode()
            print("PASS four Bifrost processes, simultaneous exit", name, flush=True)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-", dir=ROOT) as tmp:
        simultaneous_exits(Path(tmp), Path(os.environ["BIFROST_BIN"]).resolve())
    for incoming in ("trojan", "shadowsocks"):
        for outgoing in ("trojan", "shadowsocks"):
            with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-", dir=ROOT) as tmp:
                with socket.socket() as server:
                    server.bind((HOST, 0))
                    server.listen()
                    server.settimeout(5)
                    run(Path(tmp), Path(os.environ["BIFROST_BIN"]).resolve(),
                        Path(os.environ["SING_BOX_BIN"]).resolve(), server, incoming, outgoing)
