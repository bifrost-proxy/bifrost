"""Run only in a fresh Linux net + private mount namespace with loopback DNS."""
import base64
from contextlib import contextmanager
import socket
import struct
import threading


@contextmanager
def https_resolver(config):
    wire = base64.b64decode("".join(config.splitlines()[1:-1]))
    rdata = struct.pack("!HBHH", 1, 0, 5, len(wire)) + wire
    stop = threading.Event()
    seen = []
    with socket.socket(type=socket.SOCK_DGRAM) as sock:
        sock.bind(("127.0.0.1", 53))
        sock.settimeout(0.2)

        def serve():
            while not stop.is_set():
                try:
                    query, addr = sock.recvfrom(2048)
                except socket.timeout:
                    continue
                question = query[12:query.index(0, 12) + 5]
                found = question == b"\x07private\x04test\0\0A\0\1"
                answer = b""
                if found:
                    seen.append(True)
                    answer = struct.pack("!HHHIH", 0xc00c, 65, 1, 60, len(rdata)) + rdata
                sock.sendto(query[:2] + struct.pack("!HHHHH", 0x8180, 1, int(found), 0, 0)
                            + question + answer, addr)

        server = threading.Thread(target=serve)
        server.start()
        try:
            yield
            assert seen
        finally:
            stop.set()
            server.join(2)
