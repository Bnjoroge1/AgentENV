#!/usr/bin/env python3
"""Real-Firecracker connection-flood experiment for broker shed policies.

A hostile guest floods a host service over raw AF_VSOCK (port 7000) for 8 s,
holding every fd until the end. The host service applies one of two policies
while the driver issues host-initiated CONNECTs to a guest echo listener
(port 5102) every 50 ms and records success rate and latency.

Policies:
  close  - accept-then-close above cap N (broker accept loop sheds)
  refuse - at cap, close+unlink the listener (cool-down 2.5 s, reopen only
           below cap/2) so Firecracker's dial fails and inserts no connection

Run after `./run.sh --setup-only`:
  RELAY_SRC=... python3 flood.py

The flood-window filter can be checked without a VM:
  python3 flood.py --self-test
"""
import os
import socket
import sys
import threading
import time

import bench

CAP = int(os.environ.get("FLOOD_CAP", "64"))
FLOOD_MS = int(os.environ.get("FLOOD_MS", "8000"))
PROBE_INTERVAL = 0.05
COOLDOWN = 2.5
DRAIN_LIMIT = 10.0


class Policy:
    def __init__(self, path, cap, mode):
        self.path = path
        self.cap = cap
        self.mode = mode
        self.live = 0
        self.peak = 0
        self.total = 0
        self.trips = 0
        self.lock = threading.Lock()
        self.sockets = []
        self.listener = None

    def _open(self):
        listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        listener.bind(self.path)
        listener.listen(512)
        listener.settimeout(0.05)
        self.listener = listener

    def _hold(self, connection):
        try:
            while connection.recv(65536):
                pass
        except OSError:
            pass
        finally:
            connection.close()
            with self.lock:
                self.live -= 1

    def run(self, stop):
        self._open()
        while not stop.is_set():
            with self.lock:
                saturated = self.live >= self.cap
            if self.mode == "refuse" and saturated and self.listener is not None:
                self.listener.close()
                self.listener = None
                try:
                    os.unlink(self.path)
                except FileNotFoundError:
                    pass
                with self.lock:
                    self.trips += 1
                time.sleep(COOLDOWN)
                with self.lock:
                    reopen = self.live <= self.cap // 2
                if reopen and not stop.is_set():
                    self._open()
                continue
            if self.listener is None:
                with self.lock:
                    reopen = self.live <= self.cap // 2
                if reopen:
                    self._open()
                else:
                    time.sleep(0.1)
                continue
            try:
                connection, _ = self.listener.accept()
            except socket.timeout:
                continue
            except OSError:
                self.listener = None
                continue
            with self.lock:
                self.total += 1
                over = self.live >= self.cap
                if not over:
                    self.live += 1
                    self.peak = max(self.peak, self.live)
            if over:
                connection.close()
            else:
                thread = threading.Thread(target=self._hold, args=(connection,), daemon=True)
                thread.start()
        if self.listener is not None:
            self.listener.close()
            self.listener = None


def probe(uds, stop, samples):
    while not stop.is_set():
        started = time.perf_counter_ns()
        ok = False
        try:
            stream = bench.fc_connect(uds, 5102, timeout=2)
            stream.sendall(b"p")
            ok = stream.recv(1) == b"p"
            stream.close()
        except Exception:
            ok = False
        samples.append((started, time.perf_counter_ns() - started, ok))
        time.sleep(PROBE_INTERVAL)


def percentile(values, fraction):
    if not values:
        return 0
    index = min(len(values) - 1, int(len(values) * fraction))
    return values[index]


def window_summary(samples, start_ns, end_ns):
    """Latency and success counts for probes started inside the flood window.

    Invariant: only samples with a probe timestamp in [start_ns, end_ns] count
    toward latency or the success rate. Recovery probes after the flood,
    including the drain period, must not be able to make a shedding policy look
    healthy; filtering on probe duration instead of probe time (the old bug)
    both admitted recovery probes and dropped slow in-flood ones.
    """
    window = [
        (latency, ok)
        for timestamp, latency, ok in samples
        if start_ns <= timestamp <= end_ns
    ]
    latencies = sorted(latency for latency, ok in window if ok)
    success = sum(1 for _, ok in window if ok)
    return latencies, success, len(window)


def self_test():
    """Deterministic check of the flood-window filter; no VM required."""
    samples = [
        (10, 1_000, True),    # before the flood
        (20, 90_000, True),   # in-window; longer than every recovery probe
        (30, 2_000, False),   # in-window failure
        (40, 1_500, True),    # after the flood (recovery)
    ]
    latencies, success, total = window_summary(samples, 20, 30)
    assert latencies == [90_000], latencies
    assert (success, total) == (1, 2), (success, total)
    print("flood.py self-test ok")


def run_policy(uds, mode):
    path = uds + "_7000"
    try:
        os.unlink(path)
    except FileNotFoundError:
        pass
    policy = Policy(path, CAP, mode)
    stop = threading.Event()
    policy_thread = threading.Thread(target=policy.run, args=(stop,), daemon=True)
    samples = []
    probe_thread = threading.Thread(target=probe, args=(uds, stop, samples), daemon=True)
    policy_thread.start()
    probe_thread.start()
    time.sleep(0.3)

    # Record the flood window on the same monotonic clock the probes use.
    # Everything outside [flood_start_ns, flood_end_ns] is drain/recovery and
    # must not enter the success rate or latency percentiles.
    flood_start_ns = time.perf_counter_ns()
    flood_line = bench.guest_command(uds, f"flood 7000 {FLOOD_MS}", timeout=120)
    flood_end_ns = time.perf_counter_ns()
    stats = dict(item.split("=") for item in flood_line.split()[1:])
    opened = int(stats["opened"])
    failed = int(stats["failed"])

    drain_started = time.time()
    while time.time() - drain_started < DRAIN_LIMIT:
        with policy.lock:
            if policy.live == 0:
                break
        time.sleep(0.05)
    with policy.lock:
        drained = policy.live == 0
        peak_live = policy.peak
        accepted = policy.total
        trips = policy.trips
    drain_seconds = None if not drained else time.time() - drain_started
    time.sleep(0.5)
    stop.set()
    policy_thread.join(timeout=5)
    probe_thread.join(timeout=5)

    during, success, total = window_summary(samples, flood_start_ns, flood_end_ns)
    row = {
        "policy": mode,
        "cap": CAP,
        "duration_s": round((flood_end_ns - flood_start_ns) / 1e9, 2),
        "guest_connects_opened": opened,
        "guest_connects_failed": failed,
        "host_accepted": accepted,
        "host_peak_live": peak_live,
        "host_trips": trips,
        "probe_ok": success,
        "probe_total": total,
        "probe_success_pct": round(100.0 * success / max(total, 1), 1),
        "probe_p50_us": round(percentile(during, 0.50) / 1000.0, 1),
        "probe_p99_us": round(percentile(during, 0.99) / 1000.0, 1),
        "probe_max_us": round((during[-1] / 1000.0) if during else 0, 1),
        "drain_s": None if drain_seconds is None else round(drain_seconds, 2),
        "drained": drained,
    }
    return row


def main():
    work = os.path.join(bench.HERE, "flood-run")
    import shutil

    shutil.rmtree(work, ignore_errors=True)
    os.makedirs(work)
    firecracker, api_sock, serial_stream, serial = bench.boot(work, "serial.log")
    try:
        serial.wait_for("AGENT_READY", timeout=60)
        uds = os.path.join(work, "vsock.sock")
        time.sleep(0.5)
        rows = []
        for mode in ("close", "refuse"):
            rows.append(run_policy(uds, mode))
            time.sleep(0.5)
        for row in rows:
            print(row, flush=True)
    finally:
        bench.stop_firecracker(firecracker)
        serial_stream.close()


if __name__ == "__main__":
    if "--self-test" in sys.argv:
        self_test()
    else:
        main()
