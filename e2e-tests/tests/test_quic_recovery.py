#!/usr/bin/env python3
"""Exercise the same clients across local path changes, UDP idle and server restart."""
import argparse
import os
import secrets
import select
import socket
import tempfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
from pathlib import Path

from test_network_policy import address, connect
from test_quic_web_health import Fixture, HOST, PROTOCOLS, ROOT
from test_sing_box_encrypted import free_port, read_exact


def bound(stack, udp=False, port=0):
    sock = stack.enter_context(socket.socket(type=socket.SOCK_DGRAM if udp else socket.SOCK_STREAM))
    sock.bind((HOST, port))
    sock.settimeout(4)
    if not udp:
        sock.listen()
    return sock


class PathChange:
    """A local UDP link with two source ports. No interface or routing changes."""
    def __init__(self, stack, port):
        self.front = bound(stack, True)
        self.paths = [bound(stack, True), bound(stack, True)]
        for leg in self.paths:
            leg.connect((HOST, port))
        self.current = 0
        self.pause = False
        self.discarded = 0
        self.done = threading.Event()
        self.error = None
        self.thread = threading.Thread(target=self.forward, daemon=True)
        self.thread.start()
        stack.callback(self.stop)

    def forward(self):
        client = None
        try:
            while not self.done.is_set():
                for sock in select.select([self.front, *self.paths], [], [], .1)[0]:
                    try:
                        data, peer = sock.recvfrom(65535)
                    except ConnectionRefusedError:
                        continue  # UDP ICMP during the controlled restart
                    if self.pause:
                        if sock is self.front:
                            self.discarded += 1
                        continue
                    leg = self.paths[self.current]
                    if sock is self.front:
                        client = peer
                        try:
                            leg.send(data)
                        except ConnectionRefusedError:
                            pass
                    elif client and sock is leg:
                        self.front.sendto(data, client)
        except Exception as error:
            self.error = error

    def stop(self):
        self.done.set()
        self.thread.join(2)
        assert not self.thread.is_alive() and not self.error, self.error


@contextmanager
def association(proxy):
    with socket.create_connection((HOST, proxy), timeout=4) as ctrl, socket.socket(type=socket.SOCK_DGRAM) as udp:
        ctrl.sendall(b"\x05\x01\x00")
        assert read_exact(ctrl, 2) == b"\x05\x00"
        ctrl.sendall(b"\x05\x03\x00\x01" + bytes(6))
        reply = read_exact(ctrl, 4)
        if reply[:3] != b"\x05\x00\x00":
            raise ConnectionError("UDP association refused")
        assert reply[3] in (1, 4)
        end = read_exact(ctrl, 6 if reply[3] == 1 else 18)
        udp.settimeout(4)
        udp.connect((HOST, int.from_bytes(end[-2:], "big")))
        yield udp


def datagram(client, origin):
    body = secrets.token_bytes(24)
    prefix = bytes(3) + address(HOST, origin.getsockname()[1])
    client.send(prefix + body)
    data, peer = origin.recvfrom(512)
    assert data == body
    origin.sendto(body, peer)
    assert client.recv(512) == prefix + body


def exchange(proxy):
    # Every attempt gets a new payload and origin. Never retry a sent request.
    with ExitStack() as stack:
        tcp = bound(stack)
        data = secrets.token_bytes(24)
        with connect(proxy, HOST, tcp.getsockname()[1]) as client:
            client.sendall(data)
            with tcp.accept()[0] as peer:
                peer.settimeout(4)
                assert read_exact(peer, len(data)) == data
                peer.sendall(data)
                assert read_exact(client, len(data)) == data
        with association(proxy) as udp:
            datagram(udp, bound(stack, True))


def recover(clients, stage):
    def attempt(name, port):
        start = time.monotonic()
        failed = 0
        while True:
            try:
                exchange(port)
                break
            except OSError:
                failed += 1
                if time.monotonic() - start > 55:
                    raise
                time.sleep(.2)
        return name, round(1000 * (time.monotonic() - start)), failed

    with ThreadPoolExecutor(max_workers=len(clients)) as pool:
        checks = [pool.submit(attempt, name, port) for name, port in clients.items()]
        for check in checks:
            name, elapsed, failed = check.result()
            print("PASS", name, stage, "TCP/UDP", elapsed, "ms",
                  "failed attempts", failed, "of", failed + 1, flush=True)


def no_fallback(clients, trap):
    port = trap[0].getsockname()[1]
    for local in clients.values():
        for kind in ("socks", "udp"):
            try:
                with connect(local, HOST, port, kind) as client:
                    if kind == "socks":
                        client.sendall(b"forbidden")
                        assert not client.recv(1)
                    else:
                        # Keep the association alive while observing both the
                        # SOCKS client and the direct-origin trap.
                        assert not select.select([client, *trap], [], [], .3)[0], "unexpected UDP reply or direct exit"
            except (ConnectionError, TimeoutError):
                pass
    assert not select.select(trap, [], [], .4)[0], "unavailable exit reached a direct origin"


def run(folder, idle):
    fixture = Fixture(folder)
    with ExitStack() as stack:
        trap_port = free_port()
        trap = [bound(stack, udp, trap_port) for udp in (False, True)]
        rules = folder / "rules.txt"
        rules.write_text((ROOT / "e2e-tests/rules/udp_tunnels/quic_recovery.txt").read_text()
                         .replace("TRAP_PORT", str(trap_port)))
        clients, paths, witnesses = {}, [], []
        with fixture.server("--rules-file", str(rules)):
            for protocol in PROTOCOLS:
                path = PathChange(stack, fixture.ports[protocol])
                paths.append(path)
                clients[protocol] = stack.enter_context(fixture.client(protocol, relay_port=path.front.getsockname()[1]))
            recover(clients, "baseline")
            no_fallback(clients, trap)
            with ExitStack() as flows:
                pairs = [(name, flows.enter_context(association(local)), bound(flows, True))
                         for name, local in clients.items()]
                for _, udp, origin in pairs:
                    datagram(udp, origin)
                time.sleep(idle)
                for name, udp, origin in pairs:
                    start = time.monotonic()
                    datagram(udp, origin)
                    print("PASS", name, "same association after", idle, "s idle",
                          round(1000 * (time.monotonic() - start)), "ms", flush=True)
                for path in paths:
                    path.pause = True
                kept = []
                for _, udp, origin in pairs:
                    udp.send(bytes(3) + address(HOST, origin.getsockname()[1]) + secrets.token_bytes(24))
                    kept.append(origin)
                time.sleep(1)
                for path in paths:
                    assert path.discarded > 0, "did not exercise packet loss"
                    path.current = 1
                    path.pause = False
                recover(clients, "source port changed after interruption")
                assert not select.select(kept, [], [], .5)[0], "lost datagram delivered after resuming"
                print("PASS upstream dropped datagrams were not replayed")
                no_fallback(clients, trap)
            # The upstream consumed a unique write but never acknowledged it at
            # application level. Leave both clients alive and the origins open.
            for local in clients.values():
                origin = bound(stack)
                client = stack.enter_context(connect(local, HOST, origin.getsockname()[1]))
                marker = secrets.token_bytes(32)
                client.sendall(marker)
                peer = stack.enter_context(origin.accept()[0])
                peer.settimeout(4)
                assert read_exact(peer, len(marker)) == marker
                witnesses.append((peer, origin))
        for peer, _ in witnesses:
            try:
                assert peer.recv(1) == b""
            except ConnectionResetError:
                pass
        with fixture.server("--rules-file", str(rules)):
            recover(clients, "listener restart")
            no_fallback(clients, trap)
            assert not select.select([origin for _, origin in witnesses], [], [], .5)[0], "write replayed"
            print("PASS no repeated origin connection, wrong exits 0, original client processes retained")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("run without -O")
    parser = argparse.ArgumentParser()
    parser.add_argument("--idle", type=int, default=92, help="seconds, default exceeds server UDP flow lifetime")
    options = parser.parse_args()
    assert options.idle > 0
    os.umask(0o077)
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-quic-recovery-", dir=ROOT) as tmp:
        run(Path(tmp), options.idle)
