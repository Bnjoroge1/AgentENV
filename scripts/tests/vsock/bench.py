#!/usr/bin/env python3
"""Real-Firecracker end-to-end tests and benchmarks for the vsock relay.

Boots a minimal guest (scripts/tests/vsock/init.c) with the real
aenv-vsock-relay binary, then drives the host side of Firecracker's vsock UDS
protocol directly. No mocked transports: every number comes from a running VM.

Covered:
  * --serve round trip (host -> Firecracker vsock -> relay -> guest TCP)
  * --publish round trip (guest UDS -> relay -> host vsock listener)
  * half-close in both directions
  * >=500 concurrent host-initiated connections
  * --max-conns shedding
  * --idle-timeout
  * snapshot -> kill -> restore into a NEW work dir (relative uds_path rebind:
    old streams reset, guest listeners survive, new connections work)
  * throughput vs raw vsock and control latency under bulk
  * idle relay RSS/CPU

Requires no network configuration (no tap, no iptables): the VM talks only
over the single Firecracker vsock device, and the guest brings up lo itself.
"""

import argparse
import json
import os
import re
import select
import shutil
import socket
import subprocess
import sys
import threading
import time
import traceback

HERE = os.path.dirname(os.path.abspath(__file__))
FC = os.environ.get("FC", "/home/bnjoroge/vsock-bench/firecracker")
KERNEL = os.environ.get("KERNEL", "/home/bnjoroge/aenv-bake-kernel/vmlinux.bin")
ROOTFS = os.environ.get("ROOTFS", os.path.join(HERE, "rootfs.ext4"))
HOSTSVC = os.path.join(HERE, "hostsvc")

BULK_BYTES = int(os.environ.get("BULK_BYTES", str(128 << 20)))
RESTORE_BYTES = int(os.environ.get("RESTORE_BYTES", str(8 << 20)))
CONNECTIONS = int(os.environ.get("CONNECTIONS", "500"))
LATENCY_SAMPLES = int(os.environ.get("LATENCY_SAMPLES", "2000"))
VCPUS = int(os.environ.get("VCPUS", "4"))
MEM_MIB = int(os.environ.get("MEM_MIB", "1024"))

GIT_SOCKET = "/run/aenv/host/git.sock"
SHED_SOCKET = "/run/aenv/host/shed.sock"
IDLE_SOCKET = "/run/aenv/host/idle.sock"
SLOT_SOCKET = "/run/aenv/host/slot.sock"

CHECKS = []


def check(name, ok, detail=""):
    CHECKS.append({"name": name, "ok": bool(ok), "detail": detail})
    status = "PASS" if ok else "FAIL"
    print(f"[{status}] {name}{(': ' + detail) if detail else ''}", flush=True)
    return ok


def api(sock_path, method, path, body=None):
    command = [
        "curl", "-sS", "--unix-socket", sock_path, "-X", method,
        "http://localhost" + path,
    ]
    if body is not None:
        command += ["-H", "Content-Type: application/json", "-d", json.dumps(body)]
    result = subprocess.run(command, capture_output=True, text=True)
    if result.returncode != 0:
        raise RuntimeError(f"api {method} {path}: {result.stderr.strip()}")
    return result.stdout


def wait_path(path, timeout=20.0):
    deadline = time.time() + timeout
    while time.time() < deadline:
        if os.path.exists(path):
            return
        time.sleep(0.02)
    raise TimeoutError(f"timed out waiting for {path}")


class Serial:
    def __init__(self, path):
        self.path = path
        self.offset = 0

    def read_new(self):
        try:
            with open(self.path, "rb") as stream:
                stream.seek(self.offset)
                data = stream.read()
                self.offset += len(data)
                return data.decode("utf-8", "replace")
        except FileNotFoundError:
            return ""

    def wait_for(self, needle, timeout=30.0):
        deadline = time.time() + timeout
        buffer = ""
        while time.time() < deadline:
            buffer += self.read_new()
            if needle in buffer:
                return buffer
            time.sleep(0.02)
        raise TimeoutError(f"timed out waiting for serial line {needle!r}; saw:\n{buffer[-4000:]}")


class HostService:
    def __init__(self, arguments):
        self.arguments = arguments
        self.process = subprocess.Popen(
            [HOSTSVC] + arguments,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            start_new_session=True,
        )

    def readline(self, timeout=30.0):
        ready, _, _ = select.select([self.process.stdout], [], [], timeout)
        if not ready:
            raise TimeoutError(f"hostsvc {self.arguments[0]} produced no output")
        line = self.process.stdout.readline()
        if not line:
            raise RuntimeError(
                f"hostsvc {self.arguments[0]} exited ({self.process.poll()}): "
                + self.process.stdout.read()
            )
        return line.strip()

    def wait_for(self, prefix, timeout=180.0):
        deadline = time.time() + timeout
        while time.time() < deadline:
            try:
                line = self.readline(timeout=min(5.0, max(0.1, deadline - time.time())))
            except TimeoutError:
                continue
            if line.startswith(prefix):
                return line
        raise TimeoutError(f"hostsvc {self.arguments[0]} never printed {prefix!r}")

    def stop(self):
        if self.process.poll() is None:
            self.process.terminate()
        try:
            self.process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()


def fc_connect(uds, guest_port, timeout=30.0):
    """Host-initiated vsock connection, reading the ack one byte at a time."""
    stream = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    stream.settimeout(timeout)
    stream.connect(uds)
    stream.sendall(f"CONNECT {guest_port}\n".encode())
    ack = bytearray()
    while True:
        byte = stream.recv(1)
        if not byte:
            raise RuntimeError("Firecracker closed the connection before the ack")
        ack += byte
        if byte == b"\n":
            break
        if len(ack) > 64:
            raise RuntimeError(f"oversized ack {bytes(ack)!r}")
    if not bytes(ack).startswith(b"OK "):
        raise RuntimeError(f"bad ack {bytes(ack)!r}")
    return stream


def read_line(stream):
    line = bytearray()
    while True:
        byte = stream.recv(1)
        if not byte:
            return bytes(line)
        if byte == b"\n":
            return bytes(line)
        line += byte


def guest_command(uds, command, timeout=240.0):
    stream = fc_connect(uds, 5004, timeout=timeout)
    try:
        stream.sendall(command.encode() + b"\n")
        return read_line(stream).decode()
    finally:
        stream.close()


def guest_command_async(uds, command, timeout=300.0):
    result = {}

    def run():
        try:
            result["line"] = guest_command(uds, command, timeout=timeout)
        except Exception as error:  # propagated to the caller
            result["error"] = error

    thread = threading.Thread(target=run)
    thread.start()
    return thread, result


def throughput(byte_count, elapsed_ns):
    if not elapsed_ns:
        return 0.0
    return byte_count / (elapsed_ns / 1e9)


TAP_HOST_IP = "192.168.7.1"
TAP_GUEST_IP = "192.168.7.2"
TAP_SUBNET = "192.168.7.0/24"
TAP_TCP_PORT = "15000"


def sudo(command):
    result = subprocess.run(["sudo", "-n"] + command, capture_output=True, text=True)
    return result.returncode == 0, (result.stderr or result.stdout).strip()


def setup_tap():
    """Creates a uniquely named tap for the optional TCP comparison."""
    name = None
    for attempt in range(5):
        candidate = f"avs{os.getpid() % 1000000}x{attempt}"[:15]
        ok, detail = sudo(
            ["ip", "tuntap", "add", "dev", candidate, "mode", "tap",
             "user", str(os.getuid())])
        if ok:
            # Ownership only after the kernel confirms our creation; a losing
            # race (EEXIST) must never delete another creator's interface.
            name = candidate
            break
        if "File exists" in detail or "EEXIST" in detail:
            continue
        raise RuntimeError(f"tap setup failed (ip tuntap add {candidate}): {detail}")
    if name is None:
        raise RuntimeError("could not create a uniquely named tap")
    try:
        for command in (
            ["ip", "addr", "add", f"{TAP_HOST_IP}/24", "dev", name],
            ["ip", "link", "set", name, "up"],
        ):
            ok, detail = sudo(command)
            if not ok:
                raise RuntimeError(f"tap setup failed ({' '.join(command)}): {detail}")
        ok, detail = sudo(
            ["iptables", "-I", "INPUT", "1", "-i", name, "-s", TAP_SUBNET, "-j", "ACCEPT"])
        if not ok:
            raise RuntimeError(f"iptables setup failed: {detail}")
    except BaseException:
        sudo(["ip", "link", "del", name])
        raise
    return name


def teardown_tap(name):
    if not name:
        return
    sudo(["iptables", "-D", "INPUT", "-i", name, "-s", TAP_SUBNET, "-j", "ACCEPT"])
    sudo(["ip", "link", "del", name])


def boot(workdir, serial_log, tap=None):
    os.makedirs(workdir, exist_ok=True)
    api_sock = os.path.join(workdir, "fc.sock")
    serial_path = os.path.join(workdir, serial_log)
    serial_stream = open(serial_path, "wb")
    process = subprocess.Popen(
        [FC, "--api-sock", api_sock],
        cwd=workdir,
        stdout=serial_stream,
        stderr=subprocess.STDOUT,
        start_new_session=True,
    )
    # The child is owned from this point on: any failure below (including the
    # API socket never appearing or a KeyboardInterrupt) must reap it.
    try:
        wait_path(api_sock)
        api(api_sock, "PUT", "/boot-source", {
            "kernel_image_path": KERNEL,
            "boot_args": "console=ttyS0 root=/dev/vda rw init=/init panic=1",
        })
        api(api_sock, "PUT", "/drives/rootfs", {
            "drive_id": "rootfs",
            "path_on_host": ROOTFS,
            "is_root_device": True,
            "is_read_only": False,
        })
        # Relative on purpose: the same literal is stored in the snapshot and is
        # rebound against each process's own cwd on restore. This is the isolation
        # property the design depends on.
        api(api_sock, "PUT", "/vsock", {"guest_cid": 3, "uds_path": "vsock.sock"})
        if tap:
            api(api_sock, "PUT", "/network-interfaces/eth0", {
                "iface_id": "eth0",
                "host_dev_name": tap,
            })
        api(api_sock, "PUT", "/machine-config", {
            "vcpu_count": VCPUS,
            "mem_size_mib": MEM_MIB,
            "smt": False,
            "track_dirty_pages": False,
        })
        api(api_sock, "PUT", "/actions", {"action_type": "InstanceStart"})
    except BaseException:
        # BaseException includes KeyboardInterrupt/SystemExit: never orphan FC.
        stop_firecracker(process)
        serial_stream.close()
        raise
    return process, api_sock, serial_stream, Serial(serial_path)


def stop_firecracker(process):
    if process.poll() is None:
        process.terminate()
    try:
        process.wait(timeout=10)
    except subprocess.TimeoutExpired:
        process.kill()
        process.wait()


def kill_service(service):
    if service is not None:
        service.stop()


def relay_latency(uds, samples, warmup=100):
    service = HostService(["latency", uds, "5004", str(samples), str(warmup)])
    try:
        line = service.wait_for("LAT ")
    finally:
        service.stop()
    values = dict(re.findall(r"(\w+)=(\d+)", line))
    return {key: int(value) for key, value in values.items()}


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--workdir", default=os.path.join(HERE, "run"))
    parser.add_argument("--keep", action="store_true", help="keep the work directories")
    parser.add_argument("--tcp", action="store_true",
                        help="also measure plain TCP baselines (creates a tap and an "
                             "iptables rule; requires passwordless sudo for ip/iptables)")
    arguments = parser.parse_args()

    for binary in (FC, KERNEL, ROOTFS, HOSTSVC):
        if not os.path.exists(binary):
            print(f"missing required file: {binary}", file=sys.stderr)
            return 2

    stamp = time.strftime("%Y%m%d-%H%M%S")
    base = os.path.abspath(os.path.join(arguments.workdir, stamp))
    work1 = os.path.join(base, "w1")
    work2 = os.path.join(base, "w2")
    os.makedirs(work1)
    os.makedirs(work2)
    shutil.rmtree(os.path.join(base, "unused"), ignore_errors=True)

    summary = {}
    firecracker = None
    services = []
    tap = None
    try:
        if arguments.tcp:
            tap = setup_tap()
        firecracker, api_sock, serial_stream, serial = boot(work1, "serial.log", tap)
        serial.wait_for("AGENT_READY", timeout=60)
        uds1 = os.path.join(work1, "vsock.sock")
        wait_path(uds1)
        check("boot: guest agent ready", True)

        time.sleep(0.5)
        stats_start = guest_command(uds1, "relay-stats")
        summary["relay_stats_start"] = stats_start
        print("relay idle stats at start:", stats_start, flush=True)

        # --- control round trip through the relay -------------------------
        line = guest_command(uds1, "ping")
        check("relay serve: ping", line == "pong", line)

        # --- half-close over the relayed serve path -----------------------
        # Firecracker 1.15 delivers a host UDS shutdown to the guest as a full
        # teardown (the guest sees EOF but cannot reply), so the authoritative
        # signal that the relay propagated the half-close is the guest-side
        # EOF, printed to the serial console. The relay itself received the
        # vsock EOF and called CloseWrite on its guest TCP connection.
        stream = fc_connect(uds1, 5004)
        stream.sendall(b"half\nabcd")
        stream.shutdown(socket.SHUT_WR)
        try:
            serial.wait_for("HALF_EOF bytes=4", timeout=15)
            relay_half_ok = True
        except TimeoutError:
            relay_half_ok = False
        stream.close()
        check("relay serve: host half-close reaches the guest as EOF", relay_half_ok)

        # Same property without the relay, on a raw AF_VSOCK listener. The
        # guest records EOF, then its reply is dropped by the device.
        raw_half = fc_connect(uds1, 5101)
        raw_half.sendall(b"abcd")
        raw_half.shutdown(socket.SHUT_WR)
        try:
            serial.wait_for("RAW_EOF bytes=4", timeout=15)
            raw_half_ok = True
        except TimeoutError:
            raw_half_ok = False
        raw_half.close()
        check("raw vsock: host half-close reaches the guest as EOF", raw_half_ok)

        # --- guest -> host throughput through --publish -------------------
        sink = HostService(["sink", uds1 + "_5000", str(BULK_BYTES)])
        services.append(sink)
        sink.wait_for("READY")
        line = guest_command(uds1, f"bulk-send {GIT_SOCKET} {BULK_BYTES}")
        sink_line = sink.wait_for("SINK ")
        sink.stop()
        services.remove(sink)
        relay_g2h = dict(re.findall(r"(\w+)=(\d+)", sink_line))
        relay_g2h_bytes = int(relay_g2h["bytes"])
        relay_g2h_ns = int(relay_g2h["elapsed_ns"])
        relay_g2h_bps = throughput(relay_g2h_bytes, relay_g2h_ns)
        summary["relay_guest_to_host"] = {"line": sink_line, "guest": line,
                                          "bytes_per_s": relay_g2h_bps}
        check("relay publish: guest->host bulk", f"resp=3" in line and relay_g2h_bytes == BULK_BYTES,
              f"{line} {sink_line}")

        # --- guest -> host raw baseline -----------------------------------
        raw_sink = HostService(["sink", uds1 + "_5199", str(BULK_BYTES)])
        services.append(raw_sink)
        raw_sink.wait_for("READY")
        line = guest_command(uds1, f"raw-send 5199 {BULK_BYTES}")
        raw_line = raw_sink.wait_for("SINK ")
        raw_sink.stop()
        services.remove(raw_sink)
        raw_values = dict(re.findall(r"(\w+)=(\d+)", raw_line))
        raw_g2h_bps = throughput(int(raw_values["bytes"]), int(raw_values["elapsed_ns"]))
        summary["raw_guest_to_host"] = {"line": raw_line, "guest": line,
                                        "bytes_per_s": raw_g2h_bps}

        # --- host -> guest throughput through the relay -------------------
        ingress = HostService([
            "ingress", uds1, "5004", str(BULK_BYTES), f"sink {BULK_BYTES}\n", "1",
        ])
        services.append(ingress)
        line = ingress.wait_for("INGRESS ")
        ingress.stop()
        services.remove(ingress)
        ingress_values = dict(re.findall(r"(\w+)=(\d+)", line))
        relay_h2g_bps = throughput(int(ingress_values["bytes"]),
                                   int(ingress_values["elapsed_ns"]))
        summary["relay_host_to_guest"] = {"line": line, "bytes_per_s": relay_h2g_bps}
        check("relay serve: host->guest bulk",
              int(ingress_values["bytes"]) == BULK_BYTES and int(ingress_values["resp"]) > 0,
              line)

        # --- host -> guest raw baseline -----------------------------------
        raw_ingress = HostService(["ingress", uds1, "5100", str(BULK_BYTES)])
        services.append(raw_ingress)
        line = raw_ingress.wait_for("INGRESS ")
        raw_ingress.stop()
        services.remove(raw_ingress)
        raw_ingress_values = dict(re.findall(r"(\w+)=(\d+)", line))
        raw_h2g_bps = throughput(int(raw_ingress_values["bytes"]),
                                 int(raw_ingress_values["elapsed_ns"]))
        summary["raw_host_to_guest"] = {"line": line, "bytes_per_s": raw_h2g_bps}

        # --- optional TCP baselines (no relay, requires --tcp) -------------
        if tap:
            tcp_sink = HostService([
                "tcp-sink", TAP_HOST_IP, TAP_TCP_PORT, str(BULK_BYTES)])
            services.append(tcp_sink)
            tcp_sink.wait_for("READY")
            guest_line = guest_command(
                uds1, f"tcp-send {TAP_HOST_IP} {TAP_TCP_PORT} {BULK_BYTES}", timeout=300)
            tcp_sink_line = tcp_sink.wait_for("SINK ", timeout=300)
            tcp_sink.stop()
            services.remove(tcp_sink)
            values = dict(re.findall(r"(\w+)=(\d+)", tcp_sink_line))
            tcp_g2h_bps = throughput(int(values["bytes"]), int(values["elapsed_ns"]))

            tcp_ingress = HostService([
                "tcp-ingress", TAP_GUEST_IP, "22", str(BULK_BYTES),
                f"sink {BULK_BYTES}\n", "1",
            ])
            services.append(tcp_ingress)
            tcp_ingress_line = tcp_ingress.wait_for("INGRESS ", timeout=300)
            tcp_ingress.stop()
            services.remove(tcp_ingress)
            values = dict(re.findall(r"(\w+)=(\d+)", tcp_ingress_line))
            tcp_h2g_bps = throughput(int(values["bytes"]), int(values["elapsed_ns"]))

            summary["tcp_guest_to_host"] = {
                "line": tcp_sink_line, "guest": guest_line, "bytes_per_s": tcp_g2h_bps}
            summary["tcp_host_to_guest"] = {
                "line": tcp_ingress_line, "bytes_per_s": tcp_h2g_bps}
            print(f"TCP baseline (no relay): guest->host={tcp_g2h_bps/1e9:.2f} GiB/s "
                  f"host->guest={tcp_h2g_bps/1e9:.2f} GiB/s", flush=True)
            check("tcp baseline: guest->host delivered",
                  int(dict(re.findall(r"(\w+)=(\d+)", tcp_sink_line))["bytes"]) == BULK_BYTES,
                  tcp_sink_line)

        check("perf: relay guest->host >= 70% of raw",
              relay_g2h_bps >= 0.70 * raw_g2h_bps,
              f"relay={relay_g2h_bps/1e9:.2f} GiB/s raw={raw_g2h_bps/1e9:.2f} GiB/s")
        check("perf: relay host->guest >= 70% of raw",
              relay_h2g_bps >= 0.70 * raw_h2g_bps,
              f"relay={relay_h2g_bps/1e9:.2f} GiB/s raw={raw_h2g_bps/1e9:.2f} GiB/s")

        # --- control latency, idle and under bulk -------------------------
        idle_latency = relay_latency(uds1, LATENCY_SAMPLES)
        summary["latency_idle"] = idle_latency
        print("latency idle:", idle_latency, flush=True)

        latency_service = HostService(
            ["latency", uds1, "5004", str(LATENCY_SAMPLES), "100"])
        services.append(latency_service)
        sink = HostService(["sink", uds1 + "_5000", str(BULK_BYTES)])
        services.append(sink)
        sink.wait_for("READY")
        thread, result = guest_command_async(uds1, f"bulk-send {GIT_SOCKET} {BULK_BYTES}")
        under_g2h_line = latency_service.wait_for("LAT ", timeout=300)
        sink.wait_for("SINK ", timeout=300)
        thread.join(timeout=300)
        sink.stop()
        latency_service.stop()
        services.remove(sink)
        services.remove(latency_service)
        under_g2h = {key: int(value) for key, value in
                     dict(re.findall(r"(\w+)=(\d+)", under_g2h_line)).items()}
        summary["latency_under_guest_to_host_bulk"] = under_g2h
        print("latency under guest->host bulk:", under_g2h, flush=True)

        latency_service = HostService(
            ["latency", uds1, "5004", str(LATENCY_SAMPLES), "100"])
        services.append(latency_service)
        ingress = HostService([
            "ingress", uds1, "5004", str(BULK_BYTES), f"sink {BULK_BYTES}\n", "1",
        ])
        services.append(ingress)
        under_h2g_line = latency_service.wait_for("LAT ", timeout=300)
        ingress.wait_for("INGRESS ", timeout=300)
        latency_service.stop()
        ingress.stop()
        services.remove(latency_service)
        services.remove(ingress)
        under_h2g = {key: int(value) for key, value in
                     dict(re.findall(r"(\w+)=(\d+)", under_h2g_line)).items()}
        summary["latency_under_host_to_guest_bulk"] = under_h2g
        print("latency under host->guest bulk:", under_h2g, flush=True)

        # --- concurrency ---------------------------------------------------
        conncheck = HostService(["conncheck", uds1, "5004", str(CONNECTIONS)])
        services.append(conncheck)
        line = conncheck.wait_for("CONNCHECK ok=", timeout=300)
        conncheck.stop()
        services.remove(conncheck)
        values = dict(re.findall(r"(\w+)=(\d+)", line))
        summary["concurrency"] = line
        check(f"relay serve: {CONNECTIONS} concurrent connections",
              int(values["ok"]) == CONNECTIONS
              and int(values.get("peak", 0)) == CONNECTIONS, line)

        # --- max-conns shedding -------------------------------------------
        # The oracle accepts any number of connections (echoing one byte each)
        # and reports how many arrived, so a broken cap shows up as a ninth
        # accept instead of being hidden by a listener that stops at eight.
        echo = HostService(["shed-accept", uds1 + "_5003", "8", "2000"])
        services.append(echo)
        echo.wait_for("READY")
        line = guest_command(uds1, f"connect-many {SHED_SOCKET} 9")
        echo_line = echo.wait_for("SHED_ACCEPTED", timeout=30)
        echo.stop()
        services.remove(echo)
        values = dict(re.findall(r"(\w+)=(\d+)", line))
        accepted_by_host = int(dict(re.findall(r"(\w+)=(\d+)", echo_line))["n"])
        summary["shedding"] = {"guest": line, "host": echo_line}
        check("relay publish: max-conns sheds the 9th connection",
              int(values.get("ok", 0)) == 8 and int(values.get("shed", 0)) == 1
              and accepted_by_host == 8,
              f"{line} / {echo_line}")

        # --- idle timeout --------------------------------------------------
        idle_echo = HostService(["echo", uds1 + "_5002", "1"])
        services.append(idle_echo)
        idle_echo.wait_for("READY")
        line = guest_command(uds1, f"idle-check {IDLE_SOCKET}", timeout=30)
        # The guest observes the EOF; the host acceptor may keep blocking
        # because Firecracker does not forward a guest-side close, so it is
        # stopped rather than awaited.
        idle_echo.stop()
        services.remove(idle_echo)
        elapsed_ms = int(re.search(r"ms=(\d+)", line).group(1))
        summary["idle_timeout"] = {"line": line, "ms": elapsed_ms}
        check("relay publish: idle timeout closes after ~2s",
              1500 <= elapsed_ms <= 6000, line)

        # --- slot accounting: --serve with well-behaved closes -------------
        # Relay D has --max-conns 2. Three full request/reply/close cycles plus
        # a fourth connection must all be admitted: this is the normal envd path
        # where the guest honors EOF and closes.
        serve_cycles = 0
        serve_errors = []
        for _ in range(3):
            try:
                stream = fc_connect(uds1, 5006)
                stream.sendall(b"ping\n")
                if read_line(stream) == b"pong":
                    serve_cycles += 1
                stream.close()
            except Exception as error:
                serve_errors.append(repr(error))
            time.sleep(0.05)
        final_reply = b""
        try:
            stream = fc_connect(uds1, 5006)
            stream.sendall(b"ping\n")
            final_reply = read_line(stream)
            stream.close()
        except Exception as error:
            serve_errors.append(repr(error))
        summary["slot_serve"] = {
            "cycles": serve_cycles,
            "final": final_reply.decode(errors="replace"),
            "errors": serve_errors,
        }
        check("relay serve: max-conns slots freed after well-behaved closes",
              serve_cycles == 3 and final_reply == b"pong", str(summary["slot_serve"]))

        # --- slot accounting: --publish with keepalive host peers ----------
        # The host peers never observe the guest's close (Firecracker does not
        # forward it). Each guest client still frees its slot on first EOF.
        holder = HostService(["hold", uds1 + "_5005", "3"])
        services.append(holder)
        holder.wait_for("READY")
        line = guest_command(uds1, f"slot-case {SLOT_SOCKET} 3", timeout=60)
        hold_line = holder.wait_for("HOLD ", timeout=60)
        holder.stop()
        services.remove(holder)
        values = dict(re.findall(r"(\w+)=(\d+)", line))
        summary["slot_publish"] = {"guest": line, "host": hold_line}
        check("relay publish: max-conns slots freed with keepalive host peers",
              int(values.get("ok", 0)) == 3 and int(values.get("fail", 0)) == 0,
              f"{line} / {hold_line}")

        # --- snapshot / restore into a new work dir ------------------------
        old_connection = fc_connect(uds1, 5004)
        old_connection.sendall(b"ping\n")
        check("pre-snapshot relayed connection", old_connection.recv(5) == b"pong\n")

        # Firecracker 1.15 refuses snapshot/create unless the VM is paused.
        api(api_sock, "PATCH", "/vm", {"state": "Paused"})
        api(api_sock, "PUT", "/snapshot/create", {
            "snapshot_type": "Full",
            "snapshot_path": os.path.join(work1, "vm_state.bin"),
            "mem_file_path": os.path.join(work1, "mem.bin"),
        })

        # Observe the reset while the source VM is still alive. Firecracker
        # 1.15 does not propagate the guest-side TRANSPORT_RESET to the host
        # UDS peer, so this is recorded as evidence; a timeout is explicitly
        # NOT proof of a reset.
        old_connection.settimeout(5)
        observed = "timeout (source alive: FC does not propagate reset to host)"
        try:
            leftover = old_connection.recv(1)
            observed = (
                f"clean EOF (recv={leftover!r})" if leftover == b""
                else f"unexpected data {leftover!r}"
            )
        except ConnectionResetError as error:
            observed = f"ECONNRESET ({error})"
        except socket.timeout:
            observed = "timeout (source alive: FC does not propagate reset to host)"
        except OSError as error:
            observed = f"OSError {error}"
        summary["snapshot_reset_while_alive"] = observed
        print("snapshot reset while source alive:", observed, flush=True)

        stop_firecracker(firecracker)
        firecracker = None
        serial_stream.close()

        # Once the source process is gone the host stream must close; this is
        # the hard assertion (a timeout here is a real failure).
        old_connection.settimeout(5)
        closed_properly = False
        try:
            closed_properly = old_connection.recv(1) == b""
        except ConnectionResetError:
            closed_properly = True
        except socket.timeout:
            closed_properly = False
        except OSError:
            closed_properly = False
        old_connection.close()
        check("snapshot: host stream closes once the source VM is stopped",
              closed_properly, observed)

        # Restore in a brand-new work dir. The process cwd makes the relative
        # vsock uds_path bind work2/vsock.sock even though the snapshot stored
        # the literal "vsock.sock".
        api_sock2 = os.path.join(work2, "fc.sock")
        serial_path2 = os.path.join(work2, "restored-serial.log")
        serial_stream = open(serial_path2, "wb")
        firecracker = subprocess.Popen(
            [FC, "--api-sock", api_sock2],
            cwd=work2,
            stdout=serial_stream,
            stderr=subprocess.STDOUT,
            start_new_session=True,
        )
        wait_path(api_sock2)
        api(api_sock2, "PUT", "/snapshot/load", {
            "snapshot_path": os.path.join(work1, "vm_state.bin"),
            "mem_backend": {
                "backend_path": os.path.join(work1, "mem.bin"),
                "backend_type": "File",
            },
            "enable_diff_snapshots": False,
            "resume_vm": True,
        })
        uds2 = os.path.join(work2, "vsock.sock")
        wait_path(uds2, timeout=30)

        restored = False
        deadline = time.time() + 30
        while time.time() < deadline:
            try:
                probe = fc_connect(uds2, 5004, timeout=2)
                probe.sendall(b"ping\n")
                restored = probe.recv(5) == b"pong\n"
                probe.close()
                if restored:
                    break
            except Exception:
                time.sleep(0.2)
        check("snapshot: restored VM's guest listener accepts new connections", restored)
        check("snapshot: the restored process bound work2/vsock.sock",
              os.path.exists(uds2), uds2)

        sink2 = HostService(["sink", uds2 + "_5000", str(RESTORE_BYTES)])
        services.append(sink2)
        sink2.wait_for("READY")
        line = guest_command(uds2, f"bulk-send {GIT_SOCKET} {RESTORE_BYTES}")
        sink2_line = sink2.wait_for("SINK ")
        sink2.stop()
        services.remove(sink2)
        values = dict(re.findall(r"(\w+)=(\d+)", sink2_line))
        check("snapshot: publish path works after restore",
              int(values.get("bytes", 0)) == RESTORE_BYTES, f"{line} {sink2_line}")

        # --- idle relay footprint -----------------------------------------
        time.sleep(2)
        stats_end = guest_command(uds2, "relay-stats")
        summary["relay_stats_end"] = stats_end
        print("relay idle stats at end:", stats_end, flush=True)
        rss_kb = int(re.search(r"rss_kb=(\d+)", stats_end).group(1))
        check("relay: idle RSS stays small", rss_kb < 40 * 1024, f"{rss_kb} KiB")

        summary["checks"] = CHECKS
        summary["ok"] = all(item["ok"] for item in CHECKS)
        print(json.dumps(summary, indent=2), flush=True)
        return 0 if summary["ok"] else 1
    except Exception:
        traceback.print_exc()
        print(json.dumps({"checks": CHECKS, "ok": False}, indent=2), flush=True)
        return 1
    finally:
        for service in services:
            try:
                service.stop()
            except Exception:
                pass
        if firecracker is not None:
            stop_firecracker(firecracker)
        teardown_tap(tap)
        if not arguments.keep:
            shutil.rmtree(base, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
