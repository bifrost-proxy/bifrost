#!/usr/bin/env python3
"""Opt-in loopback interop with the official sing-box binary or a second Bifrost.

Set BIFROST_BIN and SING_BOX_BIN or use the local target directory.
Run with --matrix for all single-user methods, or --multi-user for
Shadowsocks 2022 AES and Trojan with two accounts per listener. Use --role pair
to run two independent Bifrost processes without sing-box.
"""

import argparse
import base64
import errno
import hashlib
import json
import os
import secrets
import select
import socket
import ssl
import subprocess
import tempfile
import time
from contextlib import ExitStack, contextmanager
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
HOST = "127.0.0.1"
METHODS = (
    "aes-256-gcm", "2022-blake3-aes-128-gcm", "2022-blake3-aes-256-gcm",
    "2022-blake3-chacha20-poly1305", "aes-128-gcm",
    "chacha20-ietf-poly1305", "xchacha20-ietf-poly1305",
)
MULTI_METHODS = tuple(method for method in METHODS if method.startswith("2022-blake3-aes-"))


def password(method):
    if method.startswith("2022-"):
        size = 16 if "aes-128" in method else 32
        return base64.b64encode(secrets.token_bytes(size)).decode()
    return secrets.token_hex(16)


def free_port():
    # An ephemeral TCP port may already belong to a UDP association.
    for _ in range(20):
        with socket.socket() as tcp, socket.socket(type=socket.SOCK_DGRAM) as udp:
            tcp.bind((HOST, 0))
            try:
                udp.bind(tcp.getsockname())
            except OSError as exc:
                if exc.errno != errno.EADDRINUSE:
                    raise
                continue
            return tcp.getsockname()[1]
    raise OSError("could not allocate a loopback port free for both TCP and UDP")


@contextmanager
def running(directory, command, port, **variables):
    env = {k: v for k, v in os.environ.items() if not k.startswith("BIFROST_")}
    env.update(variables)
    with tempfile.TemporaryFile() as log:
        proc = subprocess.Popen(command, cwd=directory, env=env, stdout=log, stderr=log)
        try:
            for _ in range(200):
                if proc.poll() is not None:
                    log.seek(0)
                    raise RuntimeError(log.read().decode(errors="replace")[-1000:])
                try:
                    socket.create_connection((HOST, port), timeout=0.2).close()
                    break
                except OSError:
                    time.sleep(0.05)
            else:
                raise TimeoutError(f"{command[0]} did not listen on {port}")
            yield log
            if proc.poll() is not None:
                raise RuntimeError(f"{command[0]} exited during the test")
        finally:
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    proc.kill()
                    proc.wait()


@contextmanager
def running_profile(directory, command, port, protocol):
    """A single fresh-process recovery for the pinned SS 2022 client race.

    sing-box 1.14.11 uses sing-shadowsocks2 5a07ac6276e6:
    shadowaead_2022/method.go assigns requestSalt after Conn.Write, while
    concurrent Read may already check the authenticated response. Retain
    the first-attempt symptom in CI logs and require an actual successful
    second startup. On recovery only, run the pinned client with one Go
    scheduler P to reduce concurrent access during profile bootstrap. This
    does not serialize Bifrost or change any credentials or probes. Never
    retry ordinary startup failures or data probes.
    """
    with ExitStack() as stack:
        for attempt in range(2):
            try:
                recovery = {"GOMAXPROCS": "1"} if attempt else {}
                log = stack.enter_context(running(directory, command, port, **recovery))
            except RuntimeError as exc:
                if protocol != "ss" or attempt != 0 or "bad request salt" not in str(exc):
                    raise
                print("WARN sing-box SS2022 first profile startup: bad request salt; retrying once with a fresh client process (GOMAXPROCS=1)", flush=True)
                continue
            break
        yield log


def bifrost(directory, binary, port, *args, log_level="info", **env):
    command = [
        binary, "--log-level", log_level, "--log-output", "console,file", "start", "--port", str(port), "--host", HOST, "--access-mode", "local_only",
        "--no-system-proxy", "--no-intercept", "--skip-cert-check", *args,
    ]
    return running(
        directory, command, port, BIFROST_DATA_DIR=str(directory / "data"),
        BIFROST_DISABLE_TRAY="1", BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT="1",
        BIFROST_SYSTEM_PROXY_DISABLE_LAUNCHD_INSTALL="1",
        BIFROST_SYSTEM_PROXY_DISABLE_LIFECYCLE_HELPER="1", **env,
    )


def sing_box(directory, binary, inbound, outbound):
    config = directory / "sing-box.json"
    # Avoid external DNS. Return both families to exercise domain reply frames.
    config.write_text(json.dumps({
        "inbounds": [inbound],
        "outbounds": [outbound],
        "dns": {"servers": [{"type": "hosts", "tag": "local",
                             "predefined": {"localhost": [HOST, "::1"]}}]},
        "route": {"default_domain_resolver": "local"},
    }))
    return running(directory, [binary, "run", "-c", config], inbound["listen_port"])


def read_exact(stream, count):
    data = bytearray()
    while len(data) < count:
        chunk = stream.recv(count - len(data))
        if not chunk:
            raise ConnectionError("unexpected EOF")
        data.extend(chunk)
    return bytes(data)


def probe(port, udp, reject, destination, server, *, server_first=False, ipv4_target=HOST, payload_size=32):
    # Both clients accept local SOCKS5. Check the target itself because a client
    # can acknowledge CONNECT before the encrypted peer validates credentials.
    kind = socket.SOCK_DGRAM if udp else socket.SOCK_STREAM
    with ExitStack() as stack:
        targets = []
        target_port = 0
        addresses = {
            "IPv4": b"\x01" + socket.inet_aton(ipv4_target),
            "IPv6": b"\x04" + socket.inet_pton(socket.AF_INET6, "::1"),
            "domain": b"\x03\x09localhost",
        }
        for name, family, host in [("IPv4", socket.AF_INET, HOST), ("IPv6", socket.AF_INET6, "::1")]:
            if destination not in ("domain", name):
                continue
            target = stack.enter_context(socket.socket(family, kind))
            target.bind((host, target_port))
            target_port = target.getsockname()[1]
            target.settimeout(5)
            if not udp:
                target.listen()
            targets.append(target)
        control = stack.enter_context(socket.create_connection((HOST, port), 5))
        address = addresses[destination] + target_port.to_bytes(2, "big")
        control.sendall(b"\x05\x01\x00")
        assert read_exact(control, 2) == b"\x05\x00", "SOCKS5 negotiation failed"
        payload = b"interop-" + secrets.token_bytes(payload_size)
        with socket.socket(type=socket.SOCK_DGRAM) as client:
            client.settimeout(5)
            try:
                control.sendall(b"\x05\x03\x00\x01" + bytes(6) if udp else b"\x05\x01\x00" + address)
                reply = read_exact(control, 4)
                if reply[1] != 0:
                    raise ConnectionError(f"SOCKS5 reply {reply[1]}")
                assert reply == b"\x05\x00\x00\x01", "expected an IPv4 SOCKS5 reply"
                bound = read_exact(control, 6)
                if udp:
                    client.sendto(b"\x00\x00\x00" + address + payload, (HOST, int.from_bytes(bound[4:], "big")))
                elif not server_first:
                    control.sendall(payload)
            except (ConnectionError, socket.timeout):
                if not reject or udp:
                    raise
            ready = select.select(targets, [], [], 1 if reject else 5)[0]
            if reject:
                assert not ready, "invalid password reached target"
                return
            assert ready, "no traffic at the target"
            target = ready[0]
            if udp:
                data, peer = target.recvfrom(4096)
                assert data == payload, "UDP target payload mismatch"
                target.sendto(data, peer)
                # sing-box restores the original hostname, while the Bifrost
                # server returns the IP that replied. Both are valid SOCKS5.
                source = address
                if server and destination == "domain":
                    family = "IPv4" if target.family == socket.AF_INET else "IPv6"
                    source = addresses[family] + target_port.to_bytes(2, "big")
                assert client.recv(4096) == bytes(3) + source + payload, "UDP reply mismatch"
            else:
                peer, _ = target.accept()
                with peer:
                    peer.settimeout(5)
                    if server_first:
                        # A server greeting must arrive before any application write.
                        greeting = b"220 ready\r\n"
                        peer.sendall(greeting)
                        assert read_exact(control, len(greeting)) == greeting, "TCP greeting mismatch"
                        control.sendall(payload)
                    assert read_exact(peer, len(payload)) == payload, "TCP target payload mismatch"
                    peer.sendall(payload)
                    assert read_exact(control, len(payload)) == payload, "TCP reply mismatch"


def certificate(directory, names="IP:127.0.0.1"):
    # Use a config file since macOS LibreSSL lacks req -addext.
    config = directory / "cert.cnf"
    config.write_text(
        "[req]\nprompt=no\ndistinguished_name=dn\nx509_extensions=ext\n"
        f"[dn]\nCN=127.0.0.1\n[ext]\nsubjectAltName={names}\n"
    )
    cert, key = directory / "cert.pem", directory / "key.pem"
    subprocess.run([
        "openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1",
        "-config", config, "-keyout", key, "-out", cert,
    ], check=True, capture_output=True)
    digest = hashlib.sha256(ssl.PEM_cert_to_DER_cert(cert.read_text())).hexdigest()
    return {"enabled": True, "certificate_path": str(cert), "key_path": str(key)}, digest


def credentials(method, secret, users):
    if not users:
        yield "echo", secret, False
        yield "wrong password", password(method), True
        return
    prefix = secret + ":" if method else ""
    for name, key in users.items():
        yield f"{name} echo", prefix + key, False
    yield "unregistered user", prefix + password(method), True
    if method:
        # Change only the server key so that the user key is still valid.
        yield "wrong server PSK", password(method) + ":" + users["alice"], True


def run_case(directory, bf, sb, method, role, destinations, multi_user=False):
    server = role != "client"
    protocol = "shadowsocks" if method else "trojan"
    main, remote, local = free_port(), free_port(), free_port()
    endpoint = f"{HOST}:{remote}"
    secret = password(method)
    users = {name: password(method) for name in ("alice", "bob")} if multi_user else {}
    options = {"type": protocol}
    if method:
        options["method"] = method
    if server:
        if method:
            env = dict(BIFROST_SS_LISTEN=endpoint, BIFROST_SS_METHOD=method, BIFROST_SS_PASSWORD=secret)
            if users:
                env["BIFROST_SS_USERS"] = json.dumps(users)
        else:
            env = dict(BIFROST_TROJAN_LISTEN=endpoint, BIFROST_TROJAN_NAME=HOST)
            if users:
                env["BIFROST_TROJAN_USERS"] = json.dumps(users)
            else:
                env["BIFROST_TROJAN_PASSWORD"] = secret
        upstream = bifrost(directory, bf, main, **env)
    else:
        if users:
            options["users"] = [{"name": name, "password": key} for name, key in users.items()]
        if method:
            options["password"] = secret
        else:
            if not users:
                options["users"] = [{"password": secret}]
            options["tls"], digest = certificate(directory)
        upstream = sing_box(directory, sb, dict(options, listen=HOST, listen_port=remote), {"type": "direct"})
    with upstream:
        client_dir = directory / "client"
        client_dir.mkdir()
        ca = directory / "data" / "trojan" / "ca.crt"
        if role != "server":
            profile = {"BIFROST_PROXY_DEMO_ENDPOINT": f"{protocol}://{endpoint}"}
            if method:
                profile["BIFROST_PROXY_DEMO_METHOD"] = method
            elif server:
                der = ssl.PEM_cert_to_DER_cert(ca.read_text())
                profile["BIFROST_PROXY_DEMO_PIN"] = "ca-sha256=" + hashlib.sha256(der).hexdigest()
            else:
                profile["BIFROST_PROXY_DEMO_PIN"] = "pin-sha256=" + digest
            rules = client_dir / "rules.txt"
            template = ROOT / "e2e-tests/rules/forwarding/encrypted_upstream.txt"
            rules.write_text(template.read_text().replace("__PROTOCOL__", protocol)
                             .replace("__UPSTREAM_PORT__", str(remote)))
        for label, credential, reject in credentials(method, secret, users):
            if role == "server":
                outbound = dict(options, server=HOST, server_port=remote, password=credential)
                if not method:
                    outbound["tls"] = dict(enabled=True, server_name=HOST, certificate_path=str(ca))
                downstream = sing_box(client_dir, sb, dict(type="socks", listen=HOST, listen_port=local), outbound)
            else:
                downstream = bifrost(client_dir, bf, local, "--rules-file", str(rules),
                                     BIFROST_PROXY_DEMO_PASSWORD=credential, **profile)
            with downstream:
                for udp in (False, True):
                    for destination in destinations:
                        probe(local, udp, reject, destination, server,
                              server_first=role != "server" and not (udp or reject))
                        print("PASS", method or protocol, "Bifrost", role,
                              destination, "UDP" if udp else "TCP",
                              label, flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--protocol", choices=["all", "shadowsocks", "trojan"], default="all")
    parser.add_argument("--role", choices=["both", "server", "client", "pair"], default="both",
                        help="Bifrost role against sing-box, or pair for a Bifrost client and server")
    parser.add_argument("--dual-stack", action="store_true",
                        help="include IPv6 and localhost domain targets on dual-stack hosts")
    parser.add_argument("--multi-user", action="store_true",
                        help="test two users per listener, unknown users and incorrect server PSKs")
    if not __debug__:
        parser.error("run without -O so payload and credential checks are enabled")
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--method", action="append", choices=METHODS)
    group.add_argument("--matrix", action="store_true")
    args = parser.parse_args()
    bf = Path(os.environ.get("BIFROST_BIN", ROOT / "target/debug/bifrost")).resolve()
    sb = os.environ.get("SING_BOX_BIN") or next((ROOT / "target/interop").glob("sing-box-*/sing-box"), None)
    if not bf.is_file() or (args.role != "pair" and (not sb or not Path(sb).is_file())):
        parser.error("set BIFROST_BIN and SING_BOX_BIN to existing executable paths")
    if args.multi_user:
        if args.method and not set(args.method).issubset(MULTI_METHODS):
            parser.error("multi-user Shadowsocks requires 2022 AES-128-GCM or AES-256-GCM")
        methods = list(args.method or MULTI_METHODS)
    else:
        methods = list(METHODS if args.matrix else args.method or METHODS[:2])
    if args.protocol == "trojan":
        methods = []
    if args.protocol != "shadowsocks":
        methods.append("")
    destinations = ["IPv4", "domain", "IPv6"] if args.dual_stack else ["IPv4"]
    for role in (("server", "client") if args.role == "both" else (args.role,)):
        for method in methods:
            with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-", dir=ROOT) as tmp:
                run_case(Path(tmp), bf, Path(sb).resolve() if sb else None, method, role, destinations, args.multi_user)


if __name__ == "__main__":
    main()
