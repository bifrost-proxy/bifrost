#!/usr/bin/env python3
"""Native BPF to Bifrost gateway. No sing-box process or OS route changes."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
from test_policy_devices import wait_for_listeners
from test_sing_box_encrypted import HOST, bifrost, free_port


def main():
    binary = str(Path(os.environ["BIFROST_BIN"]).resolve())
    admin = free_port()
    args = ["--vpn", "--vpn-bind", HOST]
    ports = {admin}
    for name in ("https", "wireguard-port", "tuic-port", "hysteria2-port", "ss-port", "trojan-port"):
        port = free_port()
        while port in ports:
            port = free_port()
        ports.add(port)
        args.extend(["--" + name, str(port)])
    with tempfile.TemporaryDirectory(prefix="native-vpn-") as tmp:
        root = Path(tmp)
        env = {k: v for k, v in os.environ.items() if not k.startswith("BIFROST_")}
        env["BIFROST_DISABLE_TRAY"] = "1"

        def run(command, *words, fail=False):
            client = command == "vpn"
            result = subprocess.run(
                [binary, "--port", str(admin), command, *words], cwd=root,
                env=dict(env, BIFROST_DATA_DIR=str(root / ("client" if client else "data"))),
                timeout=25, text=True, capture_output=True)
            assert "private_key" not in result.stdout and "password" not in result.stdout
            assert (result.returncode != 0) == fail, result.stderr[-400:]
            return result.stdout

        def probe():
            return json.loads(run("vpn", "probe", "laptop", "--resolve", "studio"))

        with bifrost(root, binary, admin, *args, BIFROST_WIREGUARD_PRIVATE_NETWORK_ACL='{"rules":[]}'):
            wait_for_listeners(admin)
            run("device", "add", "detour", "--private", "--via-proxy", "--host", HOST, "--export", "detour.bpf")
            run("vpn", "import", "detour.bpf")
            assert json.loads(run("vpn", "probe", "detour"))["private_dns"]
            for protocol in ("tuic","trojan","ss"):
                profile = "native-" + protocol
                run("device", "add", profile, "--protocol", protocol, "--private", "--via-proxy", "--host", HOST, "--export", profile + ".bpf")
                run("vpn", "import", profile + ".bpf")
                assert json.loads(run("vpn", "probe", profile))["private_dns"]
                print("PASS WireGuard through",protocol)
            run("device", "add", "laptop", "--private", "--host", HOST, "--export", "laptop.bpf")
            run("vpn", "check", "laptop.bpf")
            run("vpn", "import", "laptop.bpf")
            run("vpn", "import", "laptop.bpf", fail=True)
            run("vpn", "status", fail=True)
            for name in ("laptop", "native-tuic", "native-trojan", "native-ss"):
                preview = json.loads(run("vpn", "preview", name, "192.0.2.1:443", "--domain", "sample.example"))
                assert preview["rule_sets"] == 15, preview
                print("PASS authenticated policy feeds",name)
            studio = json.loads(run("device", "add", "studio", "--private", "--system-interface"))
            run("device", "export", "studio", "--host", HOST, "--output", "studio.bpf")
            run("vpn", "check", "studio.bpf")
            run("device", "advertise", "studio", "sill:tcp:7455")
            first = probe()
            assert first["private_dns"] and first["state"] == "connected"
            assert not first["services"] and not first["resolved"]
            print("PASS native import, duplicate rejection and HY2 detour, handshake, empty private directory")
            run("device", "allow", "laptop", "studio", "--tcp", "7455")
            linked = probe()
            assert linked["resolved"] == [studio["private_ip"]], linked
            assert linked["peers"] == linked["resolved"] and not linked["services"]
            run("device", "revoke", "laptop", "studio")
            assert not probe()["peers"]
            print("PASS authorized private name, offline service suppression and live ACL revoke")
            run("device", "allow", "studio", "laptop", "--full", "--tcp", "22", fail=True)
            run("device", "allow", "studio", "laptop", "--full")
            assert probe()["resolved"] == [studio["private_ip"]]
            run("device", "revoke", "laptop", "studio", "--tcp", "80", fail=True)
            run("device", "revoke", "laptop", "studio", "--full")
            assert not probe()["resolved"]
            print("PASS bidirectional full grant, conflicting flags and reverse revoke")
            if test_bin := os.environ.get("BIFROST_VPN_TEST_BIN"):
                # The default userspace export rejects unsolicited inbound packets.
                # Keep that file for the denial assertion and export both native peers.
                run("device", "update", "laptop", "--system-interface")
                run("device", "export", "laptop", "--host", HOST, "--output", "laptop-system.bpf")
                subprocess.run(
                    [str(Path(test_bin).resolve()), "--ignored", "--exact",
                     "tests::two_native_clients", "--nocapture"],
                    env=dict(env, BIFROST_DATA_DIR=str(root / "data"), BIFROST_BIN=binary,
                             TEST_ADMIN_PORT=str(admin)), cwd=root, check=True, timeout=45,
                )


if __name__ == "__main__":
    main()
    if os.environ.get("BIFROST_VPN_TEST_BIN"):
        import test_native_vpn_accounting
        test_native_vpn_accounting.main()
