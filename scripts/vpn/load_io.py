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


async def write(w, size, paced=False):
    deadline = now()
    while size:
        n = min(size, len(BLOCK))
        w.write(BLOCK[:n])
        await w.drain()
        if paced:
            deadline += n / 1048576
            await aio.sleep(max(0, deadline - now()))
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
        paced = bool(up >> 63)
        up &= (1 << 63) - 1
        await aio.gather(read(r, up), write(w, down, paced))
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
    connects = []
    transfers = []
    probes = []
    sent = 0
    errors = {}

    async def transfer(index):
        if direction == "interactive":
            await aio.sleep(index * 0.01)
        t = now()
        local = ("0.0.0.0", 43001) if direction == "reuse" else None
        r, w = await aio.open_connection(host, 47801, local_addr=local)
        connected = now()
        try:
            paced = direction == "paced"
            w.write(HEADER.pack(up | (int(paced) << 63), down))
            await aio.gather(write(w, up, paced), read(r, down))
            if await r.readexactly(2) != b"OK":
                raise ValueError("invalid ack")
            # The sink closes after its acknowledgement. Wait for its FIN
            # before rebinding, so the source does not enter TIME_WAIT.
            if local and await r.read(1):
                raise ValueError("unexpected data after ack")
            done = now()
            times.append(done - t)
            connects.append(connected - t)
            transfers.append(done - connected)
        finally:
            w.close()

    stop = aio.Event()

    async def probe():
        nonlocal sent
        loop = aio.get_running_loop()
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
            sock.setblocking(False)
            sock.connect((host, 47805))
            while not stop.is_set():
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
        *(aio.wait_for(transfer(i), limit) for i in range(count)),
        return_exceptions=True,
    )
    elapsed = now() - start
    for result in results:
        if result is not None:
            key = type(result).__name__
            if isinstance(result, OSError) and result.errno is not None:
                key += f"({result.errno})"
            errors[key] = errors.get(key, 0) + 1
    stop.set()
    await task
    print(
        json.dumps(
            {
                "ok": len(times),
                "errors": errors,
                "seconds": round(elapsed, 3),
                "mbps": round(len(times) * (up + down) * 8 / elapsed / 1e6, 2),
                "p50": pct(times, 0.5),
                "p99": pct(times, 0.99),
                "connect_p99_ms": pct(connects, 0.99),
                "transfer_p99_ms": pct(transfers, 0.99),
                "max_ms": pct(times, 1),
                "udp_sent": sent,
                "udp_ok": len(probes),
                "udp_p99": pct(probes, 0.99),
            }
        )
    )


if __name__ == "__main__":
    _, op, host, *args = sys.argv
    if op == "serve":
        aio.run(serve(host))
    else:
        aio.run(run(host, int(args[0]), int(args[1]), args[2], int(args[3])))
