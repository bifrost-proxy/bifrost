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
    def active(*adapters, conflict=False, rules=None, dns=None, direct=None, mode="profile"):
        tag = secrets.token_hex(6)
        outbound = dict(type="shadowsocks", tag="gate", server=wan, server_port=port,
                        method="aes-256-gcm", password=secret)
        path = root / "case.json"
        profile = dict(inbounds=adapters, outbounds=[outbound])
        if rules:
            profile["outbounds"].append(dict(type="direct", tag="local"))
            profile["route"] = dict(rules=rules, final="local")
        if direct is not None:
            profile["outbounds"] = direct
        if dns:
            profile["dns"] = dns
        path.write_text(json.dumps(profile))
        client("import", path, "--name", tag)
        proc = subprocess.Popen([*ns, binary, "vpn", "connect", tag, "--mode", mode],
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
                state = json.loads(client("state"))
                assert state["foreground"] and state["running"] and not state["manager_online"]
                assert state["selection"] is None and state["status"]["interface"]
                assert not (root / "client/vpn/manager.json").exists()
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

    def route_cases():
        # Each hit has to reach the controlled gateway; a miss must arrive from the WAN.
        def check(port, matched, udp=False, payload=None, actual=None, pause=.02):
            token = payload or secrets.token_bytes(64)
            kind = socket.SOCK_DGRAM if udp else socket.SOCK_STREAM
            target = targets[0]
            with socket.socket(type=kind) as listener:
                listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
                listener.settimeout(5)
                listener.bind((target, actual or port))
                if not udp:
                    listener.listen()
                cut = min(len(token), 9)
                code = (f"import socket,time;s=socket.socket(type={int(kind)});s.settimeout(5);"
                        f"s.connect({(target, port)!r});")
                if udp:
                    code += f"s.sendall({token!r});"
                else:
                    code += f"s.sendall({token[:cut]!r});time.sleep({pause});s.sendall({token[cut:]!r});"
                read = "s.recv(4096)" if udp else f"s.makefile('rb').read({len(token)})"
                code += f"assert {read}=={token!r}"
                with subprocess.Popen([*ns, sys.executable, "-c", code]) as process:
                    if udp:
                        data, peer = listener.recvfrom(1024)
                        listener.sendto(data, peer)
                    else:
                        conn, peer = listener.accept()
                        with conn:
                            conn.settimeout(4)
                            with conn.makefile("rb") as stream:
                                data = stream.read(len(token))
                            conn.sendall(data)
                    assert data == token, (port, len(data), len(token))
                    assert (peer[0] != "192.0.2.2") == matched, (peer, port, matched)
                    assert process.wait(timeout=6) == 0

        rules = [
            dict(action="route-options", port=4777, override_port=8080),
            dict(port=8080, outbound="gate"),
            dict(ip_version=4, source_ip_cidr="172.19.1.1/32", port_range=["4400:4410", "4420:4421"], outbound="gate"),
            dict(port=4480, domain_keyword="examPle", outbound="gate"),
            dict(port=4481, domain_regex=r"^api[0-9]+[.]test$", outbound="gate"),
            dict(port=4482, protocol="http", outbound="gate"),
            dict(port=4483, protocol="tls", outbound="gate"),
            dict(port=4484, source_ip_cidr="172.19.1.2/32", outbound="gate"),
            dict(port=4485, ip_version=6, outbound="gate"),
        ]
        with active(a, rules=rules):
            for udp in (False, True):
                for port in [4399, 4400, 4410, 4411, 4420, 4484, 4485]:
                    check(port, port in (4400, 4410, 4420), udp)
                check(4777, True, udp, actual=8080)
            print("PASS source, IP version, inclusive port ranges, nonterminal port override TCP and UDP")
            for port, host, matched in [(4480, "a.EXAMPLE.org", True), (4480, "examples.org", True),
                                        (4480, "examp1e.org", False), (4481, "api5.test", True),
                                        (4481, "api5.test.org", False), (4482, "test.org", True),
                                        (4483, "test.org", False)]:
                check(port, matched, payload=f"GET / HTTP/1.1\r\nHost: {host}\r\n\r\n".encode())
            import ssl
            bio = ssl.MemoryBIO()
            session = ssl.create_default_context().wrap_bio(ssl.MemoryBIO(), bio, server_hostname="example.org")
            try:
                session.do_handshake()
            except ssl.SSLWantReadError:
                pass
            hello = bio.read()
            assert hello[0] == 22
            check(4483, True, payload=hello)
            check(4483, False, payload=hello, pause=.7)
            print("PASS keyword, regex, fragmented HTTP and TLS, timeout preserves all bytes")

        # The destination is in 203.0.113/24. Only the answer supplied by
        # the named resolver can select the proxy via the 192.0.2/24 rule.
        names = dict(type="hosts", tag="route-dns", predefined={"hit.test":"192.0.2.42","miss.test":"198.51.100.42"})
        other = dict(type="hosts", tag="fallback", predefined={"hit.test":"198.51.100.1","miss.test":"192.0.2.1"})
        rules = [dict(action="resolve",server="route-dns"), dict(ip_cidr="192.0.2.0/24", outbound="gate")]
        with active(a, rules=rules, dns=dict(servers=[other,names], final="fallback")):
            for name,matched in (("hit.test",True),("miss.test",False)):
                check(4490,matched,payload=f"GET / HTTP/1.1\r\nHost: {name}\r\n\r\n".encode())
            print("PASS named resolve selects subsequent CIDR and preserves original TCP destination")

    def dns_cases():
        import ssl
        import struct

        cert, key = root / "test.crt", root / "test.key"
        ca, ca_key, csr = root / "ca.pem", root / "ca.key", root / "leaf.csr"
        ext = root / "leaf.ext"
        ext.write_text("basicConstraints=CA:FALSE\nsubjectAltName=DNS:resolver.test\nextendedKeyUsage=serverAuth\n")
        for args in [
            ["req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "1", "-subj", "/CN=Lab CA",
             "-addext", "basicConstraints=critical,CA:TRUE", "-keyout", ca_key, "-out", ca],
            ["req", "-new", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=resolver.test",
             "-keyout", key, "-out", csr],
            ["x509", "-req", "-in", csr, "-CA", ca, "-CAkey", ca_key, "-CAcreateserial", "-days", "1",
             "-extfile", ext, "-out", cert],
        ]:
            subprocess.run(["openssl", *args], check=True, capture_output=True)
        context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        context.load_cert_chain(cert, key)
        names = []
        context.set_servername_callback(lambda sock, name, ctx: names.append(name))

        def ask(name, timeout=3):
            wire = b"".join(bytes([len(label)]) + label.encode() for label in name.split("."))
            packet = secrets.token_bytes(2) + bytes.fromhex("01000001000000000000") + wire + bytes.fromhex("0000010001")
            code = (f"import socket;s=socket.socket(type=socket.SOCK_DGRAM);s.settimeout({timeout});"
                    f"s.connect(('{targets[0]}',53));s.send({packet!r});"
                    "exec('try: print(s.recv(4096).hex())\\nexcept socket.timeout: print(0)')")
            return packet, subprocess.Popen([*ns, sys.executable, "-c", code], stdout=subprocess.PIPE)

        def collect(proc, packet, refused=False):
            stdout, _ = proc.communicate(timeout=6)
            assert proc.returncode == 0 and stdout.strip() != b"0"
            reply = bytes.fromhex(stdout.decode())
            assert reply[:2] == packet[:2] and reply[2] & 128
            assert reply[3] & 15 == (5 if refused else 0)
            assert reply[6:8] == (b"\x00\x00" if refused else b"\x00\x01")
            return reply[-4:]

        hosts = dict(type="hosts", tag="hosts", predefined={"one.test": ["192.0.2.42", "2001:db8::1"]})
        fake = dict(type="fakeip", tag="fake", inet4_range="198.19.0.0/16", inet6_range="2001:2::/48")
        rules = [dict(domain="deny.test", action="reject"), dict(server="hosts"),
                 dict(domain="fake.test", server="fake")]
        for kind in ["udp", "tcp", "tls", "https", "bad-ca"]:
            udp = kind == "udp"
            with socket.socket(type=socket.SOCK_DGRAM if udp else socket.SOCK_STREAM) as srv:
                srv.bind((wan, 0))
                srv.settimeout(4)
                if not udp:
                    srv.listen()
                provider = dict(type="tls" if kind == "bad-ca" else kind, tag="r", server=wan,
                                server_port=srv.getsockname()[1])
                if kind in ("tls", "https", "bad-ca"):
                    provider["tls"] = dict(enabled=True, server_name="resolver.test")
                    if kind != "bad-ca":
                        provider["tls"]["certificate"] = ca.read_text()
                if kind == "https":
                    provider.update(server="resolver.test", domain_resolver="system", path="/alt?q=42")
                dns = dict(servers=[hosts, fake, provider, dict(type="local", tag="system")], final="r", rules=rules)
                with active(a, dns=dns):
                    if udp:
                        q, proc = ask("one.test")
                        assert collect(proc, q) == socket.inet_aton("192.0.2.42")
                        q, proc = ask("deny.test")
                        collect(proc, q, True)
                        q, proc = ask("fake.test")
                        assert collect(proc, q)[:2] == bytes([198, 19])
                    packet, proc = ask("answer.test", 1 if kind == "bad-ca" else 4)
                    answer = (packet[:2] + bytes.fromhex("81800001000100000000") + packet[12:] +
                              bytes.fromhex("c00c000100010000002a0004") + socket.inet_aton("203.0.113.73"))
                    if udp:
                        data, peer = srv.recvfrom(4096)
                        assert data == packet and peer[0] == "192.0.2.2"
                        srv.sendto(answer, peer)
                    else:
                        conn, peer = srv.accept()
                        assert peer[0] == "192.0.2.2"
                        conn.settimeout(4)
                        if kind != "tcp":
                            try:
                                conn = context.wrap_socket(conn, server_side=True)
                            except ssl.SSLError:
                                assert kind == "bad-ca" and proc.communicate(timeout=5)[0].strip() == b"0"
                                print("PASS DNS untrusted certificate refused")
                                continue
                            assert kind != "bad-ca" and names[-1] == "resolver.test"
                        with conn, conn.makefile("rb") as reader:
                            if kind == "https":
                                assert reader.readline() == b"POST /alt?q=42 HTTP/1.1\r\n"
                                headers = {}
                                while True:
                                    line = reader.readline()
                                    if line == b"\r\n":
                                        break
                                    k, value = line.split(b":", 1)
                                    headers[k.lower()] = value.strip()
                                assert headers[b"host"] == b"resolver.test"
                                assert reader.read(int(headers[b"content-length"])) == packet
                                conn.sendall(b"HTTP/1.1 200 OK\r\nContent-Type: application/dns-message\r\n"
                                             b"Content-Length: %d\r\nConnection: close\r\n\r\n" % len(answer) + answer)
                            else:
                                assert reader.read(struct.unpack("!H", reader.read(2))[0]) == packet
                                conn.sendall(struct.pack("!H", len(answer)) + answer)
                    assert collect(proc, packet) == socket.inet_aton("203.0.113.73")
                    print("PASS DNS", kind)
        print("PASS hosts fallthrough, refused, FakeIP /16, TLS and DoH bootstrap, SNI, path")
        resolver_bin = os.environ.get("BIFROST_VPN_TEST_BIN")
        if not resolver_bin:
            print("SKIP DoQ and HTTP/3 fixtures require BIFROST_VPN_TEST_BIN")
            return
        for kind in ("quic", "h3"):
            for mode, peer in (("profile", "192.0.2.2"), ("global", wan)):
                ready = root / f"{kind}-{mode}.json"
                resolver_env = dict(os.environ, QUIC_KIND=kind, QUIC_PEER=peer, QUIC_READY=str(ready))
                with subprocess.Popen([resolver_bin, "isolated_quic_resolver", "--ignored", "--nocapture"],
                                      env=resolver_env) as resolver:
                    try:
                        for _ in range(100):
                            if ready.exists() or resolver.poll() is not None:
                                break
                            time.sleep(.05)
                        server = json.loads(ready.read_text())
                        provider = dict(type=kind, tag="r", server=wan, server_port=server["port"],
                                        tls=dict(enabled=True, server_name="resolver.test", certificate=server["ca"]))
                        if kind == "h3":
                            provider["path"] = "/alt"
                        with active(a, dns=dict(servers=[provider]), mode=mode):
                            packet, proc = ask("server.test", 5)
                            assert collect(proc, packet) == socket.inet_aton("203.0.113.73")
                            assert resolver.wait(timeout=5) == 0
                            print("PASS DNS", kind, mode, "peer", peer)
                    finally:
                        if resolver.poll() is None:
                            resolver.kill()


    with bifrost(root, binary, free_port(), BIFROST_SS_LISTEN=f"{wan}:{port}",
                 BIFROST_SS_PASSWORD=secret, BIFROST_SS_METHOD="aes-256-gcm"):
        for out in ([], [dict(type="direct", tag="direct")]):
            with active(a, direct=out):
                echo(targets[0], True, direct=True)
                echo(targets[0], False, direct=True)
        print("PASS explicit direct and empty outbound profiles, TCP and UDP")
        for exe, direct in [(Path(sys.executable).resolve().name, False), ("other-process", True)]:
            with active(a, rules=[dict(process_name=exe, outbound="gate")]):
                for datagram in (False, True):
                    echo(targets[0], datagram, direct=direct)
        print("PASS TUN process_name TCP and UDP owner hit via gateway and miss via WAN")
        route_cases()
        dns_cases()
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
        subprocess.run(["unshare", "-n", "--mount", "--propagation", "private", sys.executable, __file__, "--isolated"], check=True)
    elif sys.argv[1:] == ["--isolated"]:
        with tempfile.TemporaryDirectory() as tmp, subprocess.Popen(["unshare", "-n", "sleep", "90"]) as child:
            try:
                for _ in range(100):
                    if os.readlink("/proc/self/ns/net") != os.readlink(f"/proc/{child.pid}/ns/net"):
                        break
                    time.sleep(.02)
                else:
                    raise RuntimeError("Client namespace missing")
                if os.readlink("/proc/self/ns/mnt") == os.readlink("/proc/1/ns/mnt"):
                    raise RuntimeError("Private mount namespace required")
                hosts = Path(tmp) / "hosts"
                hosts.write_text("127.0.0.1 localhost\n192.0.2.1 resolver.test\n")
                output("mount", "--bind", str(hosts), "/etc/hosts")
                run(child, Path(tmp))
            finally:
                child.terminate()
