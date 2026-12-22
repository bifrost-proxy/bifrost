#!/usr/bin/env python3
"""Local CLI + real, verified HTTPS. Requires OpenSSL and a UI-enabled Bifrost.
Optional --browser <Chromium> --evidence <directory> uses Playwright + Linux NSS.
Neither server nor client uses system trust changes or a persistent profile.
"""
import argparse
import base64
import gzip
import http.client
import ipaddress
import json
import os
from pathlib import Path
import secrets
import socket
import ssl
import subprocess
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from test_sing_box_encrypted import HOST, ROOT, bifrost, free_port

BIN = Path(os.environ.get("BIFROST_BIN", ROOT / "target/release/bifrost")).resolve()
PREFIX = "/_bifrost"
API = PREFIX + "/api"
PAGE = PREFIX + "/"
CONFIG = API + "/config/performance"
STATUS = API + "/auth/status"
LOGIN = API + "/auth/login"
SAFE = dict(BIFROST_DISABLE_TRAY="1", BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT="1",
            BIFROST_SYSTEM_PROXY_DISABLE_LAUNCHD_INSTALL="1",
            BIFROST_SYSTEM_PROXY_DISABLE_LIFECYCLE_HELPER="1")


def credentials(folder):
    def openssl(*args):
        subprocess.run(["openssl", *args], cwd=folder, check=True, capture_output=True)

    for name in ("issuer", "unrelated"):
        openssl("req", "-newkey", "rsa:2048", "-nodes", "-x509", "-days", "2",
                "-subj", f"/CN={name}", "-addext", "basicConstraints=critical,CA:TRUE",
                "-addext", "keyUsage=critical,keyCertSign,cRLSign", "-addext", "subjectKeyIdentifier=hash",
                "-keyout", name + ".key", "-out", name + ".crt")
    openssl("req", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=Intermediate",
            "-keyout", "intermediate.key", "-out", "intermediate.csr")
    (folder / "ca-ext").write_text(
        "basicConstraints=critical,CA:TRUE,pathlen:0\nkeyUsage=critical,keyCertSign,cRLSign\n"
        "subjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid:always\n")
    openssl("x509", "-req", "-in", "intermediate.csr", "-CA", "issuer.crt", "-CAkey",
            "issuer.key", "-CAcreateserial", "-days", "1", "-extfile", "ca-ext",
            "-out", "intermediate.crt")
    openssl("req", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=Test server",
            "-keyout", "leaf.key", "-out", "server.csr")
    (folder / "extensions").write_text(
        "basicConstraints=critical,CA:FALSE\nsubjectAltName=IP:127.0.0.1,IP:::1,DNS:localhost\n"
        "extendedKeyUsage=serverAuth\nkeyUsage=critical,digitalSignature,keyEncipherment\n"
        "subjectKeyIdentifier=hash\nauthorityKeyIdentifier=keyid:always\n")
    openssl("x509", "-req", "-in", "server.csr", "-CA", "intermediate.crt", "-CAkey",
            "intermediate.key", "-CAcreateserial", "-days", "1", "-extfile", "extensions",
            "-out", "leaf.crt")
    (folder / "chain.pem").write_bytes(
        (folder / "leaf.crt").read_bytes() + (folder / "intermediate.crt").read_bytes())
    (folder / "leaf.key").chmod(0o600)


def environment(folder):
    clean = {k: v for k, v in os.environ.items() if not k.startswith("BIFROST_")}
    return dict(clean, **SAFE, BIFROST_DATA_DIR=str(folder / "data"), HOME=str(folder))


def admin(folder, *args, password=None):
    return subprocess.run([BIN, "admin", *args], env=environment(folder), cwd=folder,
                   input=password, capture_output=True, text=True, check=True, timeout=30).stdout


def request(conn, path, status=200, headers=None, body=None, method=None, stream=False):
    try:
        conn.request(method or ("POST" if body else "GET"), path, body, headers or {})
        response = conn.getresponse()
        assert response.status == status, (path, response.status, status)
        return response.headers, b"" if stream else response.read()
    finally:
        conn.close()


def strict_context(ca):
    ctx = ssl.create_default_context(cafile=str(ca))
    ctx.verify_flags |= ssl.VERIFY_X509_STRICT
    return ctx


def verified(folder, port, name=HOST, ca="issuer.crt", source=None):
    return http.client.HTTPSConnection(name, port, timeout=15, context=strict_context(folder / ca),
                                      source_address=(source, 0) if source else None)


def tls_checks(folder, port):
    for version in (ssl.TLSVersion.TLSv1_2, ssl.TLSVersion.TLSv1_3):
        ctx = strict_context(folder / "issuer.crt")
        ctx.minimum_version = ctx.maximum_version = version
        with socket.create_connection((HOST, port), timeout=5) as raw:
            with ctx.wrap_socket(raw, server_hostname=HOST) as tls:
                assert tls.version() == ("TLSv1.2" if version == ssl.TLSVersion.TLSv1_2 else "TLSv1.3")
    for ca, host in (("unrelated.crt", HOST), ("issuer.crt", "wrong.test")):
        ctx = strict_context(folder / ca)
        with socket.create_connection((HOST, port), timeout=5) as raw:
            try:
                with ctx.wrap_socket(raw, server_hostname=host):
                    raise AssertionError("untrusted TLS connection")
            except ssl.SSLCertVerificationError as exc:
                assert exc.verify_code in ((19, 20, 21) if host == HOST else (62,))
    print("PASS verified TLS 1.2/1.3, wrong CA and SAN rejected")


def session(folder, port, name, password, source=None):
    def get(*args, **kwargs):
        return request(verified(folder, port, name, source=source), *args, **kwargs)

    auth = json.loads(get(STATUS)[1])
    assert auth["auth_required"] and auth["remote_access_enabled"] and auth["has_password"]
    page_headers, data = get(PAGE, headers={"Accept-Encoding": "gzip"})
    assert page_headers["Content-Encoding"] == "gzip" and b"<html" in gzip.decompress(data).lower()
    get(CONFIG, 401, headers={"Forwarded": "for=127.0.0.1", "X-Forwarded-Host": "localhost",
                              "X-Real-IP": HOST, "X-Bifrost-Peer-IP": HOST})
    authority = f"[{name}]:{port}" if ":" in name else f"{name}:{port}"
    origin = f"https://{authority}"
    get(STATUS, 403, headers={"Host": f"other.test:{port}"})
    get(STATUS, 403, headers={"Origin": f"http://{authority}"})
    get(STATUS, 403, headers={"Origin": "https://other.test"})
    get(PREFIX + "/public/cert", 403)
    get("/", 403)
    get(f"http://{HOST}:{port}{PAGE}", 403)
    get(f"{HOST}:{port}", 403, method="CONNECT")
    headers = {"Origin": origin, "Content-Type": "application/json"}
    body = json.dumps(dict(username="admin", password=password))
    get(LOGIN, 403, headers=headers, body=body)
    headers["X-Bifrost-CSRF"] = json.loads(get(API + "/security/csrf")[1])["csrf_token"]
    fields, payload = get(LOGIN, headers=headers, body=body)
    audit = json.loads(admin(folder, "audit", "--json"))["items"]
    assert audit[0]["ip"] == (source or ("::1" if name == "::1" else HOST))
    cookie = fields["Set-Cookie"]
    assert all(x in cookie for x in ("; Secure", "HttpOnly", "SameSite=Strict"))
    get(CONFIG, headers={"Authorization": "Bearer " + json.loads(payload)["token"]})
    session_header = {"Cookie": cookie.split(";")[0], "Origin": origin}
    get(CONFIG, headers=session_header)
    get(API + "/policy/devices", 401)
    devices_headers, devices_body = get(API + "/policy/devices", headers=session_header)
    assert devices_headers["Cache-Control"] == "no-store"
    assert "Access-Control-Allow-Origin" not in devices_headers
    assert isinstance(json.loads(devices_body)["rows"], list)
    get(API + "/policy/devices", 403, headers=dict(session_header, **{"Sec-Fetch-Site": "cross-site"}))
    get(API + "/mobile-devices", 403, headers=session_header)
    get(API + "/cert/install", 403, headers=session_header)
    proxy_certs = json.loads(get(API + "/cert/proxy", headers=session_header)[1])
    assert [item["protocol"] for item in proxy_certs] == (["https"] if name == HOST else [])
    fields, events = get(API + "/search/stream", headers={**headers, **session_header},
                         body=json.dumps({"keyword": "hello", "limit": 5}))
    assert fields["Content-Type"].startswith("text/event-stream")
    assert b"event: done\ndata: " in events and b"event: error" not in events
    for path in ("/whitelist/pending/stream", "/config/ip-tls/pending/stream"):
        fields, _ = get(API + path, headers=session_header, stream=True)
        assert fields["Content-Type"].startswith("text/event-stream")
    ws = {"Upgrade": "websocket", "Connection": "Upgrade", "Sec-WebSocket-Version": "13",
          "Sec-WebSocket-Key": base64.b64encode(secrets.token_bytes(16)).decode()}
    get(API + "/push", 401, headers=ws)
    ws.update(session_header)
    get(API + "/push", 403, headers=dict(ws, Origin="https://other.test"))
    get(API + "/push", 101, headers=ws, stream=True)
    print(f"PASS {name} HTML, remote status, Host/Origin, proxy rejection, CSRF, JWT, cookie, SSE headers + done event and WSS")
    return session_header


def proxy_compat(folder, main, proxy, proxy_user):
    class Echo(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_GET(self):
            self.send_response(200)
            self.send_header("Content-Length", "4")
            self.end_headers()
            self.wfile.write(b"echo")

    with ThreadingHTTPServer((HOST, 0), Echo) as echo:
        threading.Thread(target=echo.serve_forever, daemon=True).start()
        try:
            url = f"http://{HOST}:{echo.server_port}/hello"
            request(verified(folder, proxy, HOST, "data/https-proxy/ca.crt"), url, 407)
            headers = {"Proxy-Authorization": "Basic " + base64.b64encode(proxy_user.encode()).decode()}
            for conn in (http.client.HTTPConnection(HOST, main, timeout=5),
                         verified(folder, proxy, HOST, "data/https-proxy/ca.crt")):
                assert request(conn, url, headers=headers)[1] == b"echo"
        finally:
            echo.shutdown()
    print("PASS ordinary HTTP proxy and separate TLS proxy forward to local origin")


def rejected(folder, main, settings):
    args = [BIN, "--log-level", "warn", "start", "--port", str(main), "--host", HOST,
            "--access-mode", "local_only", "--no-system-proxy", "--no-intercept", "--skip-cert-check"]
    result = subprocess.run(args, env={**environment(folder), **settings}, cwd=folder,
                            text=True, capture_output=True, timeout=20)
    assert result.returncode != 0
    text = result.stdout + result.stderr
    assert "PRIVATE KEY" not in text
    assert any(s in text.lower() for s in ("admin https", "address already in use", "already listening on this port", "addrinuse")), text[-300:]


def browser_flow(folder, port, password, executable, evidence):
    from playwright.sync_api import Error, sync_playwright
    from urllib.parse import urlsplit
    origin = f"https://{HOST}:{port}"
    if evidence:
        evidence.mkdir(parents=True, exist_ok=True)
    with sync_playwright() as pw:
        for trusted in (False, True):
            home = folder / ("trusted" if trusted else "empty")
            db = home / ".pki/nssdb"
            db.mkdir(parents=True)
            env = dict(environment(folder), HOME=str(home), XDG_CONFIG_HOME=str(home / ".config"),
                       XDG_CACHE_HOME=str(home / ".cache"), TMPDIR=str(home))
            if trusted:
                for args in (["-N", "--empty-password"],
                             ["-A", "-n", "Temporary test CA", "-t", "C,,", "-i", folder / "issuer.crt"]):
                    subprocess.run(["certutil", "-d", "sql:" + str(db), *args], env=env,
                                   check=True, capture_output=True)
            browser = pw.chromium.launch(
                executable_path=str(executable), env=env, headless=True,
                args=["--disable-sync", "--disable-background-networking", "--disable-gpu",
                      "--no-first-run", "--disable-default-apps"])
            try:
                context = browser.new_context(service_workers="block", viewport=dict(width=1280, height=800))
                context.route("**/*", lambda r: r.continue_() if r.request.url.startswith(origin + "/") else r.abort())
                page = context.new_page()
                page.set_default_timeout(20000)
                if not trusted:
                    try:
                        page.goto(origin + PAGE)
                    except Error as exc:
                        assert "ERR_CERT_AUTHORITY_INVALID" in str(exc), str(exc)
                        print("PASS browser with no CA rejects untrusted origin")
                        continue
                    raise AssertionError("unexpected trust without dedicated CA")
                frames = []
                def observe(ws):
                    if urlsplit(ws.url).scheme == "wss" and urlsplit(ws.url).path == API + "/push":
                        ws.on("framereceived", lambda _: frames.append(True))
                page.on("websocket", observe)
                resp = page.goto(origin + PAGE)
                assert resp.status == 200 and page.evaluate("isSecureContext")
                field = page.locator('input[autocomplete="current-password"]')
                field.wait_for()
                if evidence:
                    page.screenshot(path=evidence / "login.png", animations="disabled")
                page.locator('input[autocomplete="username"]').fill("admin")
                field.fill(password)
                with page.expect_response(lambda r: r.url == origin + LOGIN) as login:
                    page.locator('button[type="submit"]').click()
                assert login.value.status == 200
                page.wait_for_url("**/_bifrost/activity**")
                frames.clear()
                assert page.goto(origin + PAGE + "traffic").status == 200
                page.wait_for_url("**/_bifrost/traffic**")
                assert any(c["secure"] and c["httpOnly"] and c["name"] == "bifrost_admin_session"
                           for c in context.cookies())
                assert page.evaluate("async url => (await fetch(url)).status", CONFIG) == 200
                for _ in range(60):
                    if frames:
                        break
                    page.wait_for_timeout(200)
                assert frames, "expected a real WSS message"
                page.wait_for_timeout(500)
                if evidence:
                    page.screenshot(path=evidence / "traffic.png", animations="disabled")
                print("PASS Chromium", browser.version, "verified HTTPS browser login, API and WSS frame")
            finally:
                browser.close()


def private_peer_source(value):
    if value == "auto":
        # GitHub's Linux runner owns these interface addresses. Only the
        # client source changes: all listening sockets remain on loopback.
        candidates = subprocess.check_output(["hostname", "-I"], text=True).split()
    else:
        candidates = [value]
    for candidate in candidates:
        addr = ipaddress.ip_address(candidate)
        if addr.version == 4 and addr.is_private and not (addr.is_loopback or addr.is_unspecified):
            with socket.socket() as probe:
                probe.bind((str(addr), 0))
            return str(addr)
    raise RuntimeError("a local private non-loopback IPv4 source is required")


def run(folder, args):
    (folder / "data").mkdir()
    (folder / "data/config.toml").write_text("[sync]\nenabled = false\nauto_sync = false\n")
    credentials(folder)
    ports = set()
    while len(ports) < 3:
        ports.add(free_port())
    main, port, proxy = ports
    settings = dict(BIFROST_ADMIN_HTTPS_LISTEN=f"{HOST}:{port}", BIFROST_ADMIN_HTTPS_NAME=HOST,
                    BIFROST_ADMIN_HTTPS_CERT=str(folder / "chain.pem"),
                    BIFROST_ADMIN_HTTPS_KEY=str(folder / "leaf.key"))

    def start(*opts, **extra):
        return bifrost(folder, BIN, main, *opts, HOME=str(folder), log_level="warn", **extra)

    def local(path):
        return request(http.client.HTTPConnection(HOST, main, timeout=5), path)[1]

    with start():
        assert not json.loads(local(STATUS))["auth_required"]
        with socket.socket() as probe:
            probe.bind((HOST, port))
        print("PASS default off and existing local management")
    rejected(folder, main, dict(BIFROST_ADMIN_HTTPS_NAME=HOST))
    for change in (dict(BIFROST_ADMIN_HTTPS_NAME="wrong.test"),
                   dict(BIFROST_ADMIN_HTTPS_KEY=str(folder / "unrelated.key")),
                   dict(BIFROST_ADMIN_HTTPS_CERT=str(folder / "extensions")),
                   dict(BIFROST_ADMIN_HTTPS_LISTEN=f"{HOST}:{main}")):
        rejected(folder, main, {**settings, **change})
    (folder / "leaf.key").chmod(0o644)
    rejected(folder, main, settings)
    (folder / "leaf.key").chmod(0o600)
    print("PASS startup rejects partial settings, wrong SAN/key, invalid PEM, port conflict and loose key permissions")
    with start(**settings):
        request(verified(folder, port), PAGE, 403)
        assert not json.loads(local(STATUS))["has_password"]
        tls_checks(folder, port)
        print("PASS no password and remote disabled")
    password = secrets.token_urlsafe(24) + "aA3!"
    admin(folder, "passwd", "--password-stdin", password=password)
    proxy_user = "fixture:" + secrets.token_hex(16)
    with start("--proxy-user", proxy_user, **settings, BIFROST_HTTPS_LISTEN=f"{HOST}:{proxy}", BIFROST_HTTPS_NAME=HOST):
        request(verified(folder, port), STATUS, 403)
        admin(folder, "remote", "enable", "--https-only")
        assert "HTTPS only" in admin(folder, "remote", "status")
        assert not json.loads(local(STATUS))["auth_required"]
        headers = session(folder, port, HOST, password)
        if args.peer_source:
            # An assigned local source on a second interface. Targets stay on
            # loopback, so the test never opens a remotely reachable socket.
            source = private_peer_source(args.peer_source)
            session(folder, port, HOST, password, source=source)
            conn = http.client.HTTPConnection(HOST, main, timeout=5, source_address=(str(source), 0))
            try:
                request(conn, STATUS, 403)
            except (ConnectionResetError, http.client.RemoteDisconnected):
                pass  # local_only can close this connection before HTTP dispatch.
            print("PASS non-loopback TCP peer, audited login and HTTP isolation")
        else:
            print("SKIP non-loopback peer (provide --peer-source with a local private IPv4 address)")
        proxy_compat(folder, main, proxy, proxy_user)
        if args.browser:
            browser_flow(folder, port, password, args.browser.resolve(), args.evidence)
        admin(folder, "remote", "disable")
        request(verified(folder, port), CONFIG, 403, headers=headers)
        print("PASS remote disable denied next authenticated request")
    admin(folder, "remote", "enable")
    assert "HTTPS only" in admin(folder, "remote", "status")
    with start():
        assert "HTTPS only" in admin(folder, "remote", "status")
        assert not json.loads(local(STATUS))["auth_required"]
        with socket.socket() as probe:
            # The previous listener's closed connections can still be in
            # TIME_WAIT. Require that a new exclusive listener can start.
            probe.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
            probe.bind((HOST, port))
            probe.listen()
        print("PASS persisted HTTPS-only selection with listener absent")
    with start(**dict(settings, BIFROST_ADMIN_HTTPS_NAME="localhost")):
        session(folder, port, "localhost", password)
    print("PASS DNS after restart")
    if socket.has_ipv6:
        with socket.socket(socket.AF_INET6) as probe:
            probe.bind(("::1", 0))
            v6_port = probe.getsockname()[1]
        with start(**dict(settings, BIFROST_ADMIN_HTTPS_LISTEN=f"[::1]:{v6_port}",
                          BIFROST_ADMIN_HTTPS_NAME="::1")):
            session(folder, v6_port, "::1", password)
        print("PASS real IPv6 HTTPS, audit and streams")
    else:
        print("SKIP no IPv6 socket support")
    admin(folder, "remote", "enable", "--http")
    assert "HTTPS only" not in admin(folder, "remote", "status")
    with start(**settings):
        request(verified(folder, port), STATUS, 403)
        assert not json.loads(local(STATUS))["auth_required"]
    admin(folder, "remote", "disable")
    print("PASS explicit legacy mode keeps dedicated endpoint closed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--peer-source", help="assigned local private IPv4 source, or auto on Linux")
    parser.add_argument("--browser", type=Path)
    parser.add_argument("--evidence", type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-admin-https-") as tmp:
        run(Path(tmp), args)
