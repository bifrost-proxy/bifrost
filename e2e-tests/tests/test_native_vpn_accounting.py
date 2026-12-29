"""Compare the native VPN client and gateway against known application payloads."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time
from urllib.request import build_opener, ProxyHandler

from test_policy_devices import wait_for_listeners
from test_sing_box_encrypted import HOST, bifrost, free_port


def api(port, path):
    url = f"http://{HOST}:{port}/_bifrost/api/{path}"
    with build_opener(ProxyHandler({})).open(url, timeout=5) as response:
        return json.load(response)


def verify(port, side, protocol, tcp, udp):
    expected = {("TCP", tcp): (3073, 8193), ("UDP", udp): (74, 182)}
    deadline = time.monotonic() + 8
    while True:
        rows = [r for r in api(port, "traffic?limit=100")["records"] if r.get("vpn")
                and r["vpn"]["target_port"] in (tcp, udp)]
        actual = {(r["proto"], r["vpn"]["target_port"]): (r["up"], r["down"]) for r in rows}
        closed = side != "client" or all(not row["ss"]["is_open"] for row in rows)
        if closed and actual == expected and len(rows) == 2:
            break
        assert time.monotonic() < deadline, (side, protocol, expected, actual, len(rows))
        time.sleep(.1)
    methods = {"ss", "shadowsocks"} if protocol == "shadowsocks" else {protocol}
    for row in rows:
        assert row["m"].lower() in methods, row["m"]
        detail = api(port, "traffic/" + row["id"])
        assert (detail["upload_bytes"], detail["download_bytes"]) == (row["up"], row["down"])
        assert not detail.get("request_body_ref") and not detail.get("response_body_ref")
    hosts = api(port, "metrics/hosts?include_summary=true")["items"]
    host, = [item for item in hosts if item["host"] == HOST]
    summary = (host["requests"], host["bytes_sent"], host["bytes_received"], host[protocol + "_requests"])
    assert summary == (2, 3147, 8375, 2), (side, protocol, summary)
    usage = api(port, "metrics/usage")["total"]
    totals = (usage["flows"], usage["upload_bytes"], usage["download_bytes"])
    assert totals == (2, 3147, 8375), (side, protocol, totals)
    print("PASS", side, protocol, actual, summary, flush=True)


def check(binary, test_bin, protocol):
    with tempfile.TemporaryDirectory(prefix="vpn-accounting-") as tmp:
        root = Path(tmp)
        client = root / "client"
        client.mkdir()
        gateway, collector = free_port(), free_port()
        while collector == gateway:
            collector = free_port()
        args = ["--vpn", "--vpn-bind", HOST, "--super-performance-mode"]
        ports = {gateway, collector}
        for name in ("https", "wireguard-port", "tuic-port", "hysteria2-port", "ss-port", "trojan-port"):
            port = free_port()
            while port in ports:
                port = free_port()
            ports.add(port)
            args.extend(["--" + name, str(port)])
        with bifrost(root, binary, gateway, *args), bifrost(client, binary, collector):
            wait_for_listeners(gateway)
            env = {k: v for k, v in os.environ.items() if not k.startswith("BIFROST_")}
            env.update(BIFROST_DATA_DIR=str(root / "data"), BIFROST_DISABLE_TRAY="1")
            name = "ss" if protocol == "shadowsocks" else protocol
            subprocess.run([binary, "-p", str(gateway), "device", "add", "meter",
                            "--protocol", name, "--host", HOST, "--export", "flow.bpf"],
                           cwd=client, env=env, timeout=20, check=True, stdout=subprocess.DEVNULL)
            proc = subprocess.Popen([test_bin, "--ignored", "--exact",
                                     "internet::dispatch::tests::encrypted_flow_accounting", "--nocapture"],
                                    cwd=client, env=dict(env, BIFROST_DATA_DIR=str(client / "data")))
            try:
                deadline = time.monotonic() + 40
                while not (client / "ports").exists():
                    assert proc.poll() is None and time.monotonic() < deadline, protocol
                    time.sleep(.05)
                tcp, udp = map(int, (client / "ports").read_text().split())
                verify(collector, "client", protocol, tcp, udp)
                verify(gateway, "gateway", protocol, tcp, udp)
                (client / "verified").touch()
                assert proc.wait(timeout=10) == 0
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait()


def main():
    binary = str(Path(os.environ["BIFROST_BIN"]).resolve())
    test_bin = str(Path(os.environ["BIFROST_VPN_TEST_BIN"]).resolve())
    for protocol in ("hysteria2", "tuic", "trojan", "shadowsocks"):
        check(binary, test_bin, protocol)


if __name__ == "__main__":
    main()
