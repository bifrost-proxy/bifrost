"""Separate source and sink processes for load.py. No external destinations."""

import asyncio as aio
import json
import math
import socket
import struct
import sys
import time

BLOCK = bytes(range(256)) * 256
HEADER = struct.Struct("!QQ")
now = time.monotonic


async def write(w, size):
    while size:
        n = min(size, len(BLOCK))
        w.write(BLOCK[:n])
        await w.drain()
        size -= n


async def read(r, size):
    while size:
        n = min(size, len(BLOCK))
        if await r.readexactly(n) != BLOCK[:n]:
            raise ValueError("payload mismatch")
        size -= n


async def handle(r, w):
    try:
        up, down = HEADER.unpack(await r.readexactly(HEADER.size))
        await aio.gather(read(r, up), write(w, down))
        w.write(b"OK")
        await w.drain()
    except (EOFError, OSError):
        pass
    finally:
        w.close()


class Echo(aio.DatagramProtocol):
    def connection_made(self, transport):
        self.transport = transport

    def datagram_received(self, data, addr):
        self.transport.sendto(data, addr)


async def serve(host):
    await aio.get_running_loop().create_datagram_endpoint(
        Echo, local_addr=(host, 47805)
    )
    server = await aio.start_server(handle, host, 47801, backlog=4096)
    async with server:
        await server.serve_forever()


def pct(values, p):
    return (
        round(sorted(values)[math.ceil(len(values) * p) - 1] * 1000, 2)
        if values
        else None
    )


async def run(host, count, size, direction, limit):
    up = size if direction != "down" else 0
    down = size if direction != "up" else 0
    times = []
    probes = []
    sent = 0
    errors = {}

    async def transfer():
        t = now()
        r, w = await aio.open_connection(host, 47801)
        try:
            w.write(HEADER.pack(up, down))
            await aio.gather(write(w, up), read(r, down))
            if await r.readexactly(2) != b"OK":
                raise ValueError("invalid ack")
            times.append(now() - t)
        finally:
            w.close()

    async def probe():
        nonlocal sent
        loop = aio.get_running_loop()
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
            sock.setblocking(False)
            sock.connect((host, 47805))
            while True:
                sent += 1
                start = now()
                data = struct.pack("!Q", sent) + BLOCK[:56]
                try:
                    await loop.sock_sendall(sock, data)
                    async with aio.timeout(0.8):
                        while await loop.sock_recv(sock, 256) != data:
                            pass
                    probes.append(now() - start)
                except (TimeoutError, OSError):
                    pass
                await aio.sleep(0.02)

    task = aio.create_task(probe())
    start = now()
    results = await aio.gather(
        *(aio.wait_for(transfer(), limit) for _ in range(count)), return_exceptions=True
    )
    elapsed = now() - start
    for result in results:
        if result is not None:
            key = type(result).__name__
            errors[key] = errors.get(key, 0) + 1
    await aio.sleep(0.1)
    task.cancel()
    await aio.gather(task, return_exceptions=True)
    print(
        json.dumps(
            dict(
                ok=len(times),
                errors=errors,
                seconds=round(elapsed, 3),
                mbps=round(len(times) * (up + down) * 8 / elapsed / 1e6, 2),
                p50=pct(times, 0.5),
                p99=pct(times, 0.99),
                max_ms=pct(times, 1),
                udp_sent=sent,
                udp_ok=len(probes),
                udp_p99=pct(probes, 0.99),
            )
        )
    )


if __name__ == "__main__":
    _, op, host, *args = sys.argv
    if op == "serve":
        aio.run(serve(host))
    else:
        aio.run(run(host, int(args[0]), int(args[1]), args[2], int(args[3])))
