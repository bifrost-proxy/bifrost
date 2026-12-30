"""Opt-in local Clash HTTP API and CLI sharing the same live selector and counters."""
from contextlib import ExitStack
import http.client
import json
from pathlib import Path
import socket
import tempfile
from threading import Thread
import urllib.parse

from test_vpn_chains import gateway, node, run, ROOT
from test_vpn_local_inbounds import HOST, free_port, session


def test_controller():
    with tempfile.TemporaryDirectory(dir=ROOT, prefix=".bifrost-e2e-ctrl-") as tmp, ExitStack() as stack:
        root = Path(tmp)
        gw = gateway(node(stack, root / "entry")["trojan"])
        port, proxy = free_port(), free_port()
        assert port != proxy
        controller = dict(external_controller=f"{HOST}:{port}", secret="test-token")
        group = dict(type="selector", tag="my group", outbounds=["gateway", "direct"])
        config = dict(inbounds=[dict(type="http", listen=HOST, listen_port=proxy)],
                      outbounds=[gw, dict(type="direct", tag="direct"), group],
                      route=dict(final=group["tag"]), experimental=dict(clash_api=controller))

        def api(path, method="GET", body=None, code=200, **headers):
            client = http.client.HTTPConnection(HOST, port, timeout=6)
            try:
                headers.setdefault("Authorization", "Bearer test-token")
                client.request(method, path, body=json.dumps(body) if body else None, headers=headers)
                response = client.getresponse()
                assert response.status == code, (path, response.status)
                if code == 200:
                    return json.loads(response.readline() if path == "/traffic" else response.read())
            finally:
                client.close()

        with session(root, config):
            api("/version", code=401, Authorization="Bearer invalid")
            api("/connections", code=403, Origin="http://localhost")
            api("/version", code=403, Host="other.invalid")
            assert "Bifrost" in api("/version")["version"]
            group_path = "/proxies/my%20group"
            assert api("/proxies")["proxies"]["my group"]["now"] == "gateway"
            api(group_path, "PUT", {"name": "direct"}, 204)
            status = json.loads(run(root, 8888, "vpn", "rules", "status"))
            assert status["outbounds"][2]["selected"] == 1
            run(root, 8888, "vpn", "rules", "select", "2", "0")
            assert api(group_path)["now"] == "gateway"
            with socket.socket() as target:
                target.bind((HOST, 0))
                target.listen()
                target.settimeout(6)
                dest = f"{HOST}:{target.getsockname()[1]}"
                with socket.create_connection((HOST, proxy), 5) as client:
                    client.sendall(f"CONNECT {dest} HTTP/1.1\r\nHost: {dest}\r\n\r\n".encode())
                    assert b"200" in client.recv(512)
                    client.sendall(b"test")
                    with target.accept()[0] as peer:
                        peer.settimeout(5)
                        assert peer.recv(4, socket.MSG_WAITALL) == b"test"
                        data = api("/connections")
                        assert len(data["connections"]) == 1 and data["uploadTotal"] >= 4
                        stream = http.client.HTTPConnection(HOST, port, timeout=6)
                        stream.request("GET", "/traffic", headers={"Authorization": "Bearer test-token"})
                        try:
                            res = stream.getresponse()
                            peer.sendall(b"reply")
                            assert client.recv(5, socket.MSG_WAITALL) == b"reply"
                            assert json.loads(res.readline())["down"] >= 5
                        finally:
                            stream.close()

                def answer():
                    with target.accept()[0] as peer:
                        peer.settimeout(4)
                        headers = bytearray()
                        while not headers.endswith(b"\r\n\r\n"):
                            block = peer.recv(1024)
                            assert block and len(headers) < 4096
                            headers.extend(block)
                        assert headers.startswith(b"GET /check HTTP/1.1\r\n")
                        peer.sendall(b"HTTP/1.1 204 No Content\r\n\r\n")

                worker = Thread(target=answer, daemon=True)
                worker.start()
                query = urllib.parse.urlencode(dict(url=f"http://{dest}/check", timeout=5000))
                assert api("/proxies/gateway/delay?" + query)["delay"] >= 0
                worker.join(5)
                assert not worker.is_alive()
                assert api("/connections")["downloadTotal"] >= 5
        with socket.socket() as sock:
            assert sock.connect_ex((HOST, port)) != 0


if __name__ == "__main__":
    test_controller()
