# /// script
# requires-python = ">=3.11"
# dependencies = ["websockets>=15,<18"]
# ///
"""Linux loopback load probe for a release bridge. No accounts or external servers."""

import argparse
import asyncio
import json
import os
from pathlib import Path
import struct
import tempfile
import time
from urllib.parse import urlsplit

from websockets.asyncio.client import connect

ROOT = Path(__file__).resolve().parents[2]
HOST = "127.0.0.1"
# A small movement-size upload and a larger world update in return.
MOVE = 32
UPDATE = 2048


async def backend(reader, writer):
    try:
        # The two test login frames have one-byte lengths. Start a play-like
        # stream after Set Compression. Echo the player and sequence in every
        # update so crosstalk or an out-of-order response fails the probe.
        for _ in range(2):
            await reader.readexactly((await reader.readexactly(1))[0])
        writer.write(bytes([2, 3, 1]))
        await writer.drain()
        while True:
            packet = await reader.readexactly(MOVE)
            writer.write(packet * (UPDATE // MOVE))
            await writer.drain()
    except (asyncio.IncompleteReadError, ConnectionError):
        pass
    finally:
        writer.close()


async def join(index, origin, bridge_port, game_port):
    name = f"Guest{index}"
    reader, writer = await asyncio.open_connection(HOST, bridge_port)
    body = f"name={name}"
    writer.write(
        (
            f"POST /login HTTP/1.1\r\nHost: {urlsplit(origin).netloc}\r\nOrigin: {origin}\r\n"
            "Content-Type: application/x-www-form-urlencoded\r\nConnection: close\r\n"
            f"Content-Length: {len(body)}\r\n\r\n{body}"
        ).encode()
    )
    headers = (await reader.readuntil(b"\r\n\r\n")).decode().splitlines()
    writer.close()
    if " 303 " not in headers[0]:
        raise RuntimeError(f"Login failed for {name}: {headers[0]}")
    cookie = next(
        h.split(": ", 1)[1].split(";")[0]
        for h in headers
        if h.lower().startswith("set-cookie:")
    )
    socket = await connect(
        f"ws://{urlsplit(origin).netloc}/socket?host={HOST}&port={game_port}",
        origin=origin,
        additional_headers={"Cookie": cookie},
        host=HOST,
        port=bridge_port,
        compression=None,
        ping_interval=None,
        proxy=None,
    )
    hello = b"\x00\x89\x06\x09" + HOST.encode() + struct.pack(">HB", game_port, 2)
    profile = bytes([0, len(name)]) + name.encode() + bytes(16)
    for frame in [hello, profile]:
        await socket.send(bytes([len(frame)]) + frame)
    if await socket.recv() != bytes([2, 3, 1]):
        raise RuntimeError(f"Expected Set Compression for {name}")
    return socket


async def exchange(socket, index, sequence):
    request = struct.pack(">II", index, sequence).ljust(MOVE, b".")
    await socket.send(request)
    received = await socket.recv()
    while len(received) < UPDATE:
        received += await socket.recv()
    if received != request * (UPDATE // MOVE):
        raise RuntimeError(f"Wrong update for player {index}, sequence {sequence}")


def usage(pid):
    proc = Path(f"/proc/{pid}")
    status = dict(
        line.split(":", 1) for line in (proc / "status").read_text().splitlines()
    )
    cpu = (proc / "stat").read_text().rsplit(")", 1)[1].split()
    return {
        "rss_kib": int(status["VmRSS"].split()[0]),
        "threads": int(status["Threads"]),
        "cpu_s": sum(map(int, cpu[11:13])) / os.sysconf("SC_CLK_TCK"),
    }


async def run(args, scratch, port):
    env = {k: v for k, v in os.environ.items() if not k.startswith("HORIZON_")}
    env.update(HORIZON_BROWSER_PORT="0", HORIZON_BROWSER_LIMIT=str(args.players))
    process = await asyncio.create_subprocess_exec(
        args.binary.resolve(),
        "--guest",
        f"{HOST}:{port}",
        env=env,
        cwd=scratch,
        stdout=asyncio.subprocess.PIPE,
    )
    clients = []
    try:
        ready = (await process.stdout.readline()).decode().split()
        bridge_port = int(ready[3].rsplit(":", 1)[1])
        origin = ready[-1].rstrip("/")
        start = usage(process.pid)
        for offset in range(0, args.players, 32):
            clients.extend(
                await asyncio.gather(
                    *(
                        join(i, origin, bridge_port, port)
                        for i in range(offset, min(offset + 32, args.players))
                    )
                )
            )
        idle = usage(process.pid)
        then = time.monotonic()
        for sequence in range(args.rounds):
            await asyncio.gather(
                *(exchange(ws, i, sequence) for i, ws in enumerate(clients))
            )
        elapsed = time.monotonic() - then
        active = usage(process.pid)
        print(
            json.dumps(
                {
                    "players": len(clients),
                    "exchanges": args.rounds * len(clients),
                    "start_kib": start["rss_kib"],
                    "idle_kib": idle["rss_kib"],
                    "active_kib": active["rss_kib"],
                    "threads": active["threads"],
                    "payload_mib": (MOVE + UPDATE) * args.rounds * len(clients) / 2**20,
                    "relay_cpu_s": round(active["cpu_s"] - idle["cpu_s"], 3),
                    "elapsed_s": round(elapsed, 3),
                }
            )
        )
    finally:
        await asyncio.gather(*(ws.close() for ws in clients))
        process.terminate()
        await process.wait()


async def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--binary",
        type=Path,
        default=ROOT / "web/bridge/target/release/horizon-browser-bridge",
    )
    parser.add_argument("--players", type=int, default=256)
    parser.add_argument("--rounds", type=int, default=64)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory() as scratch:
        async with await asyncio.start_server(backend, HOST, 0, backlog=512) as server:
            async with asyncio.timeout(120):
                await run(args, scratch, server.sockets[0].getsockname()[1])


if __name__ == "__main__":
    asyncio.run(main())
