#!/usr/bin/env python3
"""Focused probe for the relay half-close path."""
import os
import socket
import time

import bench

HERE = os.path.dirname(os.path.abspath(__file__))
work = os.path.join(HERE, "probe2-run")
os.makedirs(work, exist_ok=True)
fc = None
try:
    fc, api_sock, serial_stream, serial = bench.boot(work, "serial.log")
    serial.wait_for("AGENT_READY", 60)
    uds = os.path.join(work, "vsock.sock")
    time.sleep(0.3)

    def timed(label, function, seconds=10):
        started = time.time()
        try:
            result = function()
            print(f"{label}: OK after {time.time()-started:.2f}s: {result!r}")
        except Exception as error:
            print(f"{label}: FAILED after {time.time()-started:.2f}s: {error!r}")
        print("  serial:", repr(serial.read_new()[-300:]))

    def raw_half():
        conn = bench.fc_connect(uds, 5101)
        conn.sendall(b"abcd")
        conn.shutdown(socket.SHUT_WR)
        conn.settimeout(10)
        reply = bench.read_line(conn)
        conn.close()
        return reply

    def relay_sink():
        conn = bench.fc_connect(uds, 5004)
        conn.sendall(b"sink 100\n" + bytes(100))
        conn.settimeout(10)
        reply = bench.read_line(conn)
        conn.close()
        return reply

    def relay_half():
        conn = bench.fc_connect(uds, 5004)
        conn.sendall(b"half\n" + bytes(65536))
        conn.shutdown(socket.SHUT_WR)
        conn.settimeout(10)
        reply = bench.read_line(conn)
        conn.close()
        return reply

    timed("raw 5101 after-EOF reply", raw_half)
    timed("relay sink", relay_sink)
    timed("relay half", relay_half)
finally:
    if fc is not None:
        bench.stop_firecracker(fc)
    serial_stream.close()
