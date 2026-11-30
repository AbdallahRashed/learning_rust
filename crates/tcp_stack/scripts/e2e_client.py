#!/usr/bin/env python3
"""End-to-end checks for tcp_echo, using the *kernel's* TCP as the client.

Run via scripts/e2e.sh, which sets up the namespace and starts the server.
Every check talks to 10.0.0.2:9000 through tun0, so the bytes on the wire
are produced by Linux's TCP and consumed by ours (and vice versa).
"""

import os
import socket
import sys
import threading
import time

ADDR = ("10.0.0.2", 9000)
results = []


def check(name, ok, detail=""):
    results.append(ok)
    print(f"{'PASS' if ok else 'FAIL'}  {name}{('  ' + detail) if detail else ''}", flush=True)


def recv_exactly(sock, n):
    buf = bytearray()
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            break
        buf += chunk
    return bytes(buf)


def recv_until_eof(sock):
    buf = bytearray()
    while chunk := sock.recv(65536):
        buf += chunk
    return bytes(buf)


def small_echo():
    with socket.create_connection(ADDR, timeout=30) as s:
        s.sendall(b"hello tcp\n")
        check("small echo", recv_exactly(s, 10) == b"hello tcp\n")


def half_close():
    # shutdown(SHUT_WR) sends FIN; the server must still deliver everything,
    # then close its side, so we see EOF.
    with socket.create_connection(ADDR, timeout=30) as s:
        s.sendall(b"last words")
        s.shutdown(socket.SHUT_WR)
        check("half-close then EOF", recv_until_eof(s) == b"last words")


def bulk(size):
    payload = os.urandom(size)
    received = bytearray()
    with socket.create_connection(ADDR, timeout=60) as s:
        # Read concurrently: echo means the server can't accept more than it
        # can send back, so a client that only writes would stall (by design).
        reader = threading.Thread(target=lambda: received.extend(recv_until_eof(s)))
        reader.start()
        start = time.monotonic()
        s.sendall(payload)
        s.shutdown(socket.SHUT_WR)
        reader.join()
        secs = time.monotonic() - start
    mib = size / (1 << 20)
    check(f"{mib:g} MiB round trip", bytes(received) == payload, f"{secs:.2f} s, {mib / secs:.2f} MiB/s")


def concurrent(n):
    oks = []

    def one(i):
        with socket.create_connection(ADDR, timeout=30) as s:
            msg = f"client {i} says hi\n".encode() * 50
            s.sendall(msg)
            oks.append(recv_exactly(s, len(msg)) == msg)

    threads = [threading.Thread(target=one, args=(i,)) for i in range(n)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    check(f"{n} concurrent connections", len(oks) == n and all(oks))


def refused():
    try:
        socket.create_connection(("10.0.0.2", 9001), timeout=30).close()
        check("closed port refused", False, "connected?!")
    except ConnectionRefusedError:
        check("closed port refused", True)


for test in (small_echo, half_close, lambda: bulk(1 << 20), lambda: concurrent(5), refused):
    try:
        test()
    except Exception as e:  # a hang or reset counts as a failure, keep going
        check(getattr(test, "__name__", "test"), False, repr(e))

sys.exit(0 if all(results) else 1)
