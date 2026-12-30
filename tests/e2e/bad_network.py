#!/usr/bin/env python3
"""UDP relay that behaves like a bad network, in both directions.

Usage: bad_network.py LISTEN_PORT TARGET_PORT [--loss PCT] [--delay MS] [--jitter MS] [--cut-every S --cut MS]

Jitter also reorders packets. A cut loses everything for its duration, as a link failover does.
"""
from __future__ import annotations

import argparse
import heapq
import random
import select
import socket
import time

# Per-socket UDP receive buffer size (4 MiB) so bursts do not drop at the OS socket layer.
BUFFER_BYTES = 4 * 1024 * 1024
# Loopback interface address; the relay binds and forwards strictly locally.
LOCALHOST = "127.0.0.1"


def main() -> None:
    """Runs the single-client bidirectional UDP impairment loop indefinitely.

    Tracks only the most recent sender address on `listen_port`, so one relay
    instance serves one SRT caller/listener pair at a time. Uses a fixed PRNG
    seed (`1`) for repeatable loss and jitter patterns; jitter adds a uniform
    non-negative delay in `[0, jitter]` ms (asymmetric, never subtracts delay).
    """
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("listen_port", type=int)
    parser.add_argument("target_port", type=int)
    parser.add_argument("--loss", type=float, default=0)
    parser.add_argument("--delay", type=float, default=0)
    parser.add_argument("--jitter", type=float, default=0)
    parser.add_argument("--cut-every", type=float, default=0)
    parser.add_argument("--cut", type=float, default=0)
    args = parser.parse_args()
    chance = random.Random(1)
    near, far = (socket.socket(socket.AF_INET, socket.SOCK_DGRAM) for _ in range(2))
    for sock in (near, far):
        sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, BUFFER_BYTES)
        sock.setblocking(False)
    near.bind((LOCALHOST, args.listen_port))
    far.bind((LOCALHOST, 0))
    client = None
    order = 0
    started = time.monotonic()
    waiting: list[tuple[float, int, socket.socket, tuple[str, int], bytes]] = []

    def is_cut(now: float) -> bool:
        return bool(args.cut_every) and (now - started) % args.cut_every > args.cut_every - args.cut / 1000

    while True:
        pause = max(0.0, waiting[0][0] - time.monotonic()) if waiting else 1.0
        for sock in select.select([near, far], [], [], pause)[0]:
            while True:
                try:
                    data, sender = sock.recvfrom(65536)
                except (BlockingIOError, ConnectionRefusedError):
                    break
                if sock is near:
                    client = sender
                destination = (LOCALHOST, args.target_port) if sock is near else client
                now = time.monotonic()
                if destination is None or is_cut(now) or chance.random() * 100 < args.loss:
                    continue
                order += 1
                due = now + (args.delay + chance.random() * args.jitter) / 1000
                heapq.heappush(waiting, (due, order, far if sock is near else near, destination, data))
        while waiting and waiting[0][0] <= time.monotonic():
            _, _, out, destination, data = heapq.heappop(waiting)
            out.sendto(data, destination)


if __name__ == "__main__":
    main()
