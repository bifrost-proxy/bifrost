#!/usr/bin/env python3
"""Loopback-only CLI, exported BPF, private receiver and live ACL integration."""
from contextlib import ExitStack
import gzip
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

from test_policy_devices import api, listeners, verify_file, wait_for_listeners
from test_private_cross_protocol import make_echo, private_probe, write_config, check_config
from test_sing_box_encrypted import ROOT, HOST, bifrost, free_port, running


def main():
    binary = Path(os.environ.get("BIFROST_BIN", ROOT / "target/debug/bifrost")).resolve()
    sb = os.environ.get("SING_BOX_BIN") or shutil.which("sing-box")
    assert binary.exists() and sb
    env = listeners(sb)
    env["BIFROST_WIREGUARD_PRIVATE_NETWORK_ACL"] = '{"rules":[]}'
    admin = free_port()
    with tempfile.TemporaryDirectory() as tmp, ExitStack() as sockets:
        folder = Path(tmp)
        echo = make_echo(sockets)
        denied = make_echo(sockets)
        port = str(echo[0])

        def cli(*args, fails=False):
            variables = {k: v for k, v in os.environ.items() if not k.startswith("BIFROST_")}
            variables.update(BIFROST_DATA_DIR=str(folder / "data"), BIFROST_DISABLE_TRAY="1")
            result = subprocess.run([binary, "--port", str(admin), "device", *args],
                                    cwd=folder, env=variables, capture_output=True, timeout=20)
            if fails:
                assert result.returncode != 0
                return
            assert result.returncode == 0, result.stderr.decode()[-500:]
            assert b"private_key" not in result.stdout and b"password" not in result.stdout
            return json.loads(result.stdout)

        def start_profile(stack, name):
            raw = (folder / f"{name}.bpf").read_bytes()
            data = gzip.decompress(raw[2:])
            cfg = json.loads(data[data.index(b"{"):])
            path = folder / f"{name}.json"
            write_config(path, cfg)
            check_config(sb, path)
            # Only replace OS TUN with an isolated SOCKS input for unprivileged CI.
            socks = free_port()
            cfg["inbounds"] = [dict(type="socks", listen=HOST, listen_port=socks)]
            cfg["route"]["auto_detect_interface"] = False
            del cfg["experimental"]
            write_config(path, cfg)
            stack.enter_context(running(folder, [sb, "run", "-c", path], socks))
            return socks

        with bifrost(folder, binary, admin, **env):
            wait_for_listeners(admin)
            cli("add", "phone", "--private", "--via-proxy", "--host", HOST, "--export", "phone.bpf")
            mac = cli("add", "mac", "--protocol", "tuic", "--private", "--ip", "10.77.0.9",
                      "--listen-tcp", port, "--listen-udp", port)
            assert mac["private_ip"] == "10.77.0.9"
            assert len(cli("list")) == 2
            cli("add", "collision", "--private", "--ip", mac["private_ip"], fails=True)
            cli("update", "mac", "--name", "studio")
            cli("export", "studio", "--host", HOST, "-o", "studio.bpf")
            cli("export", "phone", "--host", HOST, "-o", "studio.bpf", fails=True)
            before = api(admin, "export", id=mac["id"], revision=api(admin)["revision"], host=HOST)
            verify_file(before)
            assert (folder / "studio.bpf").stat().st_mode & 0o077 == 0
            cli("allow", "phone", "studio", "--tcp", f"{port},{denied[0]}", "--udp", port)
            print("PASS create, update, export, collision and file protection", flush=True)
            with ExitStack() as profiles:
                start_profile(profiles, "studio")
                source = start_profile(profiles, "phone")
                ip = mac["private_ip"]
                private_probe(source, ip, echo, resolved_ip=ip)
                private_probe(source, ip, echo, udp=True, resolved_ip=ip)
                private_probe(source, ip, denied, reject=True, resolved_ip=ip)
                cli("revoke", "phone", "studio", "--tcp", port)
                private_probe(source, ip, echo, reject=True, resolved_ip=ip)
                private_probe(source, ip, echo, udp=True, resolved_ip=ip)
                cli("revoke", "phone", "studio")
                assert not cli("acl", "list")["rules"]
            print("PASS real HY2 and TUIC profiles, TCP/UDP, receiver deny and hot revoke", flush=True)
            cli("disable", "studio")
            cli("export", "studio", "--host", HOST, "-o", "disabled.bpf", fails=True)
            cli("enable", "studio")
            cli("rotate", "studio")
            after = api(admin, "export", id=mac["id"], revision=api(admin)["revision"], host=HOST)
            assert before["config"]["endpoints"] != after["config"]["endpoints"]
            cli("allow", "phone", "studio", "--tcp", port)
        with bifrost(folder, binary, admin, **env):
            wait_for_listeners(admin)
            assert cli("show", "studio")["id"] == mac["id"]
            assert len(cli("acl", "list")["rules"]) == 1
            cli("delete", "studio")
            assert not cli("acl", "list")["rules"]
            assert len(cli("list")) == 1
            print("PASS disable, enable, rotate, restart, delete and ACL cleanup")


if __name__ == "__main__":
    main()
