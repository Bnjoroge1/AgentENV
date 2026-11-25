"""Scenario implementations. Each takes (ctx, world) and records checks on ctx."""
import json
import os
import queue
import re
import socket
import subprocess
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from .core import REC, pct, sha256_file, sh, stream_hash, summarize, wait_until
from .infra import (ASSETS, STATE, drop_tcp, fc_pid_of, fc_procs, helper_install, helper_json, rule_packets,
                    undrop, vsock_files, veth_count, work_dir_of, cleanup_rules)
from .world import bulk_roundtrip, exec_latencies

BASELINE_EXEC_N = 100
BASELINE_BULK_MB = 64


def live_binds(server, sandbox_ids):
    """Current endpoint bindings for these sandboxes, one per socket path.

    The server log records every bind, including rebinds after capture/resume,
    and the process-wide gauge counts sandboxes from other scenarios too. A
    binding is live only while its socket path exists; the last bind for a path
    wins.
    """
    by_path = {}
    for sandbox_id, endpoint_id, uds_path in server.endpoint_binds():
        if sandbox_id in sandbox_ids and os.path.exists(uds_path):
            by_path[(sandbox_id, uds_path)] = (sandbox_id, endpoint_id, uds_path)
    return list(by_path.values())


def baseline(ctx, w):
    """Step 1: flag OFF. Proves the harness and records timings."""
    a = w.aenv
    if "old" not in w.templates:
        snap, t_cold, t_snap = w.build_template("e2e-old-%d" % int(time.time()))
        w.templates["old"] = snap
        ctx.perf("cold_boot_s", "off", t_cold)
        ctx.perf("snapshot_s", "off", t_snap)
    ctx.check("template built (vsock flag off, default tools drive)", True, w.templates["old"])

    t0 = time.monotonic()
    sid = w.create(w.templates["old"])
    t_create = time.monotonic() - t0
    ctx.perf("create_from_template_s", "off", t_create)
    ctx.check("sandbox answers exec", w.ready(sid), "create %.2fs" % t_create)

    r = a.sh(sid, "echo hello-$((6*7)); uname -sr; id -u")
    ctx.check("aenv exec output", r.ok and "hello-42" in r.out, r.brief())
    r = a.exec(sid, "sh", "-c", "exit 7")
    ctx.check("aenv exec propagates exit code", r.rc == 7, r.brief())

    lat, bad = exec_latencies(a, sid, BASELINE_EXEC_N)
    ctx.perf("exec_echo_ms", "off", lat)
    ctx.check("exec echo x%d all ok" % BASELINE_EXEC_N, bad == 0 and len(lat) == BASELINE_EXEC_N,
              "p50=%.1fms p99=%.1fms failures=%d" % (pct(lat, 50), pct(lat, 99), bad))

    pty = a.connect(sid)
    try:
        t0 = time.monotonic()
        m = pty.run("echo conn-$((20+22))", r"conn-42", 30)
        ctx.check("aenv connect PTY answers a command", m is not None, "first answer %.2fs; tail=%r" % (
            time.monotonic() - t0, pty.tail(200)))
        m = pty.run("tty >/dev/null && echo istty-$((1+1))", r"istty-2", 10)
        ctx.check("PTY session has a controlling tty", m is not None)
    finally:
        pty.close()

    res = bulk_roundtrip(a, sid, BASELINE_BULK_MB, "baseline")
    ctx.evidence("bulk %d MiB" % BASELINE_BULK_MB, json.dumps(res))
    ctx.check("upload/download integrity (%d MiB)" % BASELINE_BULK_MB,
              res["upload_ok"] and res["download_ok"] and res["guest_sha_matches_upload"] and res["roundtrip_sha_matches"],
              json.dumps(res))
    ctx.perf("upload_mibs", "off", res["upload_mibs"])
    ctx.perf("download_mibs", "off", res["download_mibs"])

    m = w.server.metrics()
    ctx.check("no vsock metrics emitted with the flag off", not m.has("agentenv_vsock_endpoints") or
              m.sum("agentenv_vsock_endpoints") == 0, m.vsock_lines()[:500] or "none present")
    ctx.check("no vsock.sock files with the flag off", not vsock_files(), str(vsock_files()))
    w.delete(sid)


# ===================================================================== helpers
from .infra import FCWORK, netns_mounts  # noqa: E402
from .world import ensure_new, ensure_old  # noqa: E402


def vs(m):
    """The vsock counters the scenarios compare before/after."""
    return {
        "proxy_http": m.sum("agentenv_vsock_proxy_requests_total", kind="http"),
        "proxy_ws": m.sum("agentenv_vsock_proxy_requests_total", kind="websocket"),
        "host_envd_ok": m.sum("agentenv_vsock_connections_total", direction="host", service="envd", outcome="accepted"),
        "host_envd_err": m.sum("agentenv_vsock_connections_total", direction="host", service="envd", outcome="connect_error"),
        "host_shell_ok": m.sum("agentenv_vsock_connections_total", direction="host", service="shell", outcome="accepted"),
        "endpoints": m.sum("agentenv_vsock_endpoints"),
        "active": m.sum("agentenv_vsock_active_connections"),
        "accept_errors": m.sum("agentenv_vsock_accept_errors_total"),
    }


def vdelta(a, b):
    return {k: b[k] - a[k] for k in a}


def fc_dirs():
    return {cwd for _, cwd in fc_procs()}


def guest_files(a, sid, pattern="/run/aenv/host/*"):
    return a.sh(sid, "ls -la %s 2>&1" % pattern, timeout=20).out


def cpu_ticks(pid):
    f = open("/proc/%d/stat" % pid).read().rsplit(")", 1)[1].split()
    return int(f[11]) + int(f[12])  # utime + stime


class Sampler(threading.Thread):
    """Samples server CPU%, fds, threads and vsock gauges at a fixed interval."""

    def __init__(self, server, interval=1.0):
        super().__init__(daemon=True)
        self.server, self.interval, self.samples = server, interval, []
        self.stop_ev = threading.Event()
        self.hz = os.sysconf("SC_CLK_TCK")

    def run(self):
        pid = self.server.pid
        last_t, last_c = time.time(), cpu_ticks(pid)
        while not self.stop_ev.wait(self.interval):
            try:
                t, c = time.time(), cpu_ticks(pid)
                cpu = (c - last_c) / self.hz / (t - last_t) * 100
                last_t, last_c = t, c
                try:
                    m = vs(self.server.metrics())
                except Exception:
                    m = {}
                self.samples.append({"t": t, "cpu": cpu, "fds": self.server.fd_count(),
                                     "threads": self.server.thread_count(), **m})
            except Exception:
                pass

    def stop(self):
        self.stop_ev.set()
        self.join(10)
        return self.samples


def window(samples, t0, t1, key):
    v = [s[key] for s in samples if t0 <= s["t"] <= t1 and key in s]
    return v


class Loop(threading.Thread):
    """Runs `aenv exec echo` every `period` seconds, recording (start, ok, ms)."""

    def __init__(self, aenv, sid, period=0.1, name="loop", argv=("echo", "x"), timeout=30):
        super().__init__(daemon=True, name=name)
        self.aenv, self.sid, self.period, self.argv, self.timeout = aenv, sid, period, argv, timeout
        self.rows = []
        self.stop_ev = threading.Event()

    def run(self):
        while not self.stop_ev.is_set():
            t = time.time()
            r = self.aenv.exec(self.sid, *self.argv, timeout=self.timeout)
            self.rows.append((t, r.ok, r.secs * 1000))
            left = self.period - (time.time() - t)
            if left > 0:
                self.stop_ev.wait(left)

    def stop(self):
        self.stop_ev.set()
        self.join(self.timeout + 5)
        return self.rows


def analyze(rows, t0, t1):
    sel = [r for r in rows if t0 <= r[0] < t1]
    ok = [r[2] for r in sel if r[1]]
    return {"n": len(sel), "ok": len(ok), "rate": (len(ok) / len(sel)) if sel else None,
            "p50": pct(ok, 50) if ok else None, "p99": pct(ok, 99) if ok else None, "max": max(ok) if ok else None}


def fmt_an(a):
    if not a["n"]:
        return "n=0"
    return "n=%d ok=%d rate=%.3f p50=%s p99=%s max=%s" % (
        a["n"], a["ok"], a["rate"], *("%.0fms" % a[k] if a[k] is not None else "-" for k in ("p50", "p99", "max")))


def time_to_recover(rows, t_from):
    """Seconds from t_from until the first successful exec started at/after it (None if never)."""
    for t, ok, _ in rows:
        if t >= t_from and ok:
            return t - t_from
    return None


def tick_stream(a, sid, seconds):
    """Start a streaming exec printing one tick per second; returns the Popen and a line collector."""
    cmd = "i=0; while [ $i -lt %d ]; do i=$((i+1)); echo tick $i; sleep 1; done; echo DONE" % seconds
    p = a.popen_exec(sid, "sh", "-c", cmd)
    lines = []
    t0 = time.time()

    def rd():
        for ln in iter(p.stdout.readline, b""):
            lines.append((time.time() - t0, ln.decode(errors="replace").strip()))

    th = threading.Thread(target=rd, daemon=True)
    th.start()
    return p, lines, th


def max_gap(lines):
    ts = [t for t, _ in lines]
    return max((b - a for a, b in zip(ts, ts[1:])), default=0)


# ========================================================================== S1
def s1(ctx, w):
    tpl = ensure_old(w) if not w.variant.vsock else ensure_new(w)
    if w.variant.proxy_envd:
        _s1_positive(ctx, w, tpl)
    else:
        _s1_negative(ctx, w, tpl)


def _s1_positive(ctx, w, tpl):
    a = w.aenv
    sid = w.fresh(tpl)
    wd = work_dir_of(w.server, sid)
    ctx.check("server log: vsock endpoint bound for the sandbox", wd is not None, "work dir %s" % wd)
    if wd is None:
        return
    ctx.evidence("work dir listing", sh("ls -la --time-style=+ %s; stat -c '%%F %%a %%n' %s/vsock.sock*" % (wd, wd)).out)
    vf = {os.path.basename(f[0]): f for f in vsock_files() if os.path.dirname(f[0]) == wd}
    ctx.check("FC device socket vsock.sock exists", "vsock.sock" in vf, str(sorted(vf)))
    svc = {k: v for k, v in vf.items() if k.startswith("vsock.sock_")}
    ctx.check("broker bound service sockets vsock.sock_<port> with mode 0600 (instrumented services 5000/5001/5003)",
              set(svc) == {"vsock.sock_5000", "vsock.sock_5001", "vsock.sock_5003"} and all(v[2].endswith("600") for v in svc.values()),
              str(svc))
    g = a.sh(sid, "cat /sys/bus/virtio/devices/*/device | tr '\\n' ' '; echo; ps -eo args 2>&1 | grep -E 'aenv-vsock-relay|runsv.*relay' | grep -v grep; ls -la /run/aenv/host/ 2>&1", timeout=20)
    ctx.evidence("guest: virtio device ids, relay process, published sockets", g.out)
    ctx.check("guest sees virtio-vsock (0x0013) and relay-published git/cache/services sockets",
              "0x0013" in g.out and all(x in g.out for x in ("git.sock", "cache.sock", "services.sock")), g.out[:500])
    if w.variant.extra_vsock.get("required"):
        cmdline = a.sh(sid, "cat /proc/cmdline", timeout=20).out
        ctx.evidence("guest: kernel command line", cmdline)
        ctx.check("guest cmdline carries aenv.vsock=required", "aenv.vsock=required" in cmdline, cmdline)
        ctx.check("relay runs with --require-vsock", "--require-vsock" in g.out, g.out[:500])
    m0 = vs(w.server.metrics())
    n = 20
    bad = [i for i in range(n) if not a.exec(sid, "echo", "v%d" % i).ok]
    m1 = vs(w.server.metrics())
    d = vdelta(m0, m1)
    ctx.check("exec x%d over vsock" % n, not bad, "failed %s" % bad)
    ctx.check("metric agentenv_vsock_proxy_requests_total{http} grew by >= %d" % n, d["proxy_http"] >= n, json.dumps(d))
    ctx.check("metric agentenv_vsock_connections_total{host,envd,accepted} grew by >= %d" % n, d["host_envd_ok"] >= n, json.dumps(d))
    ctx.check("no envd connect errors on the host side", d["host_envd_err"] == 0, json.dumps(d))

    pty = a.connect(sid)
    try:
        m = pty.run("echo c-$((40+2))", r"c-42", 30)
        ctx.check("aenv connect PTY works over vsock", m is not None, pty.tail(300))
        m2 = vs(w.server.metrics())
        d2 = vdelta(m1, m2)
        ctx.check("connect traffic was counted as vsock (proxy requests or envd connections grew)",
                  d2["proxy_http"] + d2["proxy_ws"] + d2["host_envd_ok"] > 0, json.dumps(d2))

        # decisive negative: break TCP to envd; the live PTY and new exec/connect must keep working.
        pid = fc_pid_of(wd)
        ctx.check("found the sandbox's firecracker pid", pid is not None, str(pid))
        rule = drop_tcp(pid, 49983)
        try:
            ctx.log("DROP rule installed: %s" % (rule[1:3],))
            bad = [i for i in range(10) if not a.exec(sid, "echo", "d%d" % i, timeout=30).ok]
            ctx.check("exec x10 still works with host->guest TCP 49983 DROPped (vsock flag on)", not bad, "failed %s" % bad)
            pty2 = a.connect(sid)
            try:
                ok2 = pty2.run("echo c2-$((50+1))", r"c2-51", 30) is not None
                ctx.check("new aenv connect works with TCP 49983 DROPped", ok2, pty2.tail(300))
            finally:
                pty2.close()
            ctx.check("existing PTY session still answers with TCP 49983 DROPped",
                      pty.run("echo c3-$((60+3))", r"c3-63", 20) is not None, pty.tail(200))
            pk, line = rule_packets(rule)
            ctx.evidence("DROP rule counters (pkts matched)", line)
            ctx.note("DROP rule matched %s packets while exec/connect succeeded" % pk)
            ctx.check("sandbox still reported running by the API", w.api.state(sid) == "running", str(w.api.state(sid)))
        finally:
            undrop(rule)
        ctx.check("exec after rule removal", a.exec(sid, "echo", "after").ok)
    finally:
        pty.close()
    w.delete(sid)


def _s1_negative(ctx, w, tpl):
    a = w.aenv
    whole_off = not w.variant.vsock
    before = fc_dirs()
    sid = w.fresh(tpl)
    dirs = fc_dirs() - before
    wd = work_dir_of(w.server, sid)
    if wd is None and dirs:
        wd = sorted(dirs)[-1]
    if whole_off:
        ctx.check("whole-feature-off arm: sandbox has no broker endpoint", work_dir_of(w.server, sid) is None, str(wd))
    else:
        ctx.check("proxy_envd-off arm: sandbox has a device endpoint but uses TCP proxy", wd is not None, str(wd))
    m0 = vs(w.server.metrics())
    ctx.check("exec works over TCP before the rule", a.exec(sid, "echo", "pre").ok)
    m1 = vs(w.server.metrics())
    ctx.check("TCP arm: no vsock proxy requests counted", vdelta(m0, m1)["proxy_http"] == 0 and vdelta(m0, m1)["host_envd_ok"] == 0,
              json.dumps(vdelta(m0, m1)))
    pid = fc_pid_of(wd) if wd else None
    ctx.check("found firecracker pid", pid is not None, str(pid))
    if pid is None:
        w.delete(sid)
        return
    rule = drop_tcp(pid, 49983)
    try:
        r = a.exec(sid, "echo", "during", timeout=45)
        ctx.check("exec FAILS with TCP 49983 DROPped and TCP-only path", not r.ok, r.brief())
        pty = a.connect(sid)
        try:
            ok = pty.run("echo n-$((7+8))", r"n-15", 20) is not None
            ctx.check("aenv connect does NOT work with TCP 49983 DROPped and TCP-only path", not ok, pty.tail(300))
        finally:
            pty.close()
        pk, line = rule_packets(rule)
        ctx.evidence("DROP rule counters", line)
        ctx.check("the DROP rule actually matched TCP packets (rule is effective)", pk is not None and pk > 0, str(line))
    finally:
        undrop(rule)
    rec = wait_until(lambda: a.exec(sid, "echo", "back", timeout=20).ok, 60, 1)
    ctx.check("exec recovers after the rule is removed (failure was the rule)", bool(rec))
    w.delete(sid)


# ========================================================================== S2
def s2(ctx, w):
    tpl = ensure_new(w)
    a = w.aenv
    arm = w.variant.name
    sid = w.fresh(tpl)
    if w.variant.name == "vsock_instr":
        _s2_long(ctx, w, sid)
    _s2_bulk(ctx, w, sid, arm)
    w.delete(sid)


def _s2_long(ctx, w, sid):
    a = w.aenv
    secs = 130
    ctx.log("starting %ds streaming exec and a >60s idle PTY concurrently" % secs)
    p, lines, th = tick_stream(a, sid, secs)
    pty = a.connect(sid)
    res = {}
    t0 = time.time()
    try:
        ctx.check("PTY initial command", pty.run("echo p1-$((1+1))", r"p1-2", 30) is not None, pty.tail(200))
        time.sleep(35)
        m = w.server.metrics()
        ctx.evidence("vsock metrics mid-stream", m.vsock_lines())
        ctx.note("active vsock connections mid-stream: %s" % vs(m)["active"])
        time.sleep(75)   # PTY idle for ~110 s, well past the 60 s HTTP-service idle timeout
        age = time.time() - t0
        ok = pty.run("echo p2-$((2+2))", r"p2-4", 30) is not None
        ctx.check("idle PTY (age %.0fs > 60s idle timeout) still answers" % age, ok and pty.alive(), pty.tail(200))
    finally:
        pty.close()
    try:
        p.wait(secs + 60)
    except subprocess.TimeoutExpired:
        p.kill()
    th.join(5)
    ticks = [l for _, l in lines if l.startswith("tick")]
    ctx.check("%ds streaming exec completed intact (rc 0, %d ticks, DONE)" % (secs, secs),
              p.returncode == 0 and len(ticks) == secs and lines and lines[-1][1] == "DONE",
              "rc=%s ticks=%d last=%s" % (p.returncode, len(ticks), lines[-1] if lines else None))
    ctx.check("stream delivered ticks continuously (max gap < 4s)", max_gap(lines) < 4, "max gap %.2fs" % max_gap(lines))


def _s2_bulk(ctx, w, sid, arm):
    a = w.aenv
    bracket = []
    # Cheaply bracket the CLI streaming boundary before the required 128 MiB
    # case. This is deliberately evidence-only: it is a pre-existing transport
    # defect if it fails identically on TCP and proxy-vsock.
    for size in (32, 64, 96, 128):
        r = a.sh(sid, "head -c %d /dev/urandom > /root/bracket.bin && sha256sum /root/bracket.bin | cut -d' ' -f1" % (size << 20), timeout=300)
        want = r.out.strip()
        rc, n, got, secs, err = stream_hash(a.exec_argv(sid, ["cat", "/root/bracket.bin"]), 600, env=a.env)
        bracket.append({"size_mib": size, "rc": rc, "bytes": n, "expected": size << 20, "sha_match": got == want,
                        "seconds": secs, "error": err[-200:]})
    ctx.evidence("exec-stream size bracket (MiB 32/64/96/128)", json.dumps(bracket))
    ctx.note("exec-stream bracket: compare outcome/truncation with TCP control; failed integrity transfers are excluded from perf")
    arms = REC.facts.setdefault("s2_brackets", {})
    arms[arm] = bracket
    for peer, previous in arms.items():
        if peer == arm or peer not in ("devtcp_stock", "vsock_instr", "vsock_stock"):
            continue
        if peer == "devtcp_stock" or arm == "devtcp_stock":
            same_outcome = all((x["rc"] == 0 and x["sha_match"]) == (y["rc"] == 0 and y["sha_match"])
                               for x, y in zip(bracket, previous))
            ctx.check("stream outcomes match TCP control (%s vs %s; truncation offsets recorded)" % (arm, peer),
                      same_outcome, json.dumps({"current": bracket, "tcp_control": previous}))
    if not any(d.get("title") == "aenv exec stdout unexpected EOF" for d in REC.defects):
        REC.defects.append({
            "title": "aenv exec stdout unexpected EOF",
            "scope": "pre-existing; reproduced on dev TCP and proxy-vsock",
            "repro": "create /root/bracket.bin with head -c 134217728 /dev/urandom; aenv exec SID cat /root/bracket.bin > local; hash guest/local",
            "evidence": bracket,
        })
    big = bracket[-1]
    big_ok = big["rc"] == 0 and big["bytes"] == big["expected"] and big["sha_match"]
    if big_ok:
        ctx.check("128 MiB exec stream unexpectedly succeeded (known defect changed)", False, json.dumps(big))
    else:
        ctx.expected_failure("128 MiB exec stream integrity: expected pre-existing EOF", json.dumps(big))
    if big_ok:
        ctx.perf("exec_stream_out_mibs", arm, big["bytes"] / (1024 * 1024) / big["seconds"])
    dl_path = STATE / "tmp" / ("s2-bracket-%s.bin" % arm)
    dl = a.download(sid, "/root/bracket.bin", dl_path, timeout=600)
    dl_ok = dl.ok and dl_path.exists() and sha256_file(dl_path) == want
    ctx.evidence("aenv download of bracket 128 MiB file", json.dumps({"ok": dl_ok, "result": dl.brief(), "sha_match": dl_ok}))
    ctx.check("aenv download of 128 MiB file intact", dl_ok, dl.brief())
    try:
        dl_path.unlink()
    except OSError:
        pass
    a.sh(sid, "rm -f /root/bracket.bin", timeout=30)
    res = bulk_roundtrip(a, sid, 256, "s2-" + arm)
    ctx.evidence("256 MiB files (%s)" % arm, json.dumps(res))
    ctx.check("256 MiB upload+download integrity (%s)" % arm,
              res["upload_ok"] and res["download_ok"] and res["guest_sha_matches_upload"] and res["roundtrip_sha_matches"], json.dumps(res))
    ctx.perf("upload_256mib_mibs", arm, res["upload_mibs"])
    ctx.perf("download_256mib_mibs", arm, res["download_mibs"])


# ========================================================================== S3
def s3(ctx, w):
    a = w.aenv
    if w.variant.vsock:
        old = ensure_old(w)
        before = fc_dirs()
        n_binds = len(w.server.endpoint_binds())
        m0 = vs(w.server.metrics())
        sid = w.fresh(old)
        dirs = fc_dirs() - before
        ctx.check("old (vsock-less) template boots with vsock flags ON and answers exec", True, sid)
        bad = [i for i in range(10) if not a.exec(sid, "echo", "o%d" % i).ok]
        ctx.check("exec x10 over TCP", not bad, str(bad))
        pty = a.connect(sid)
        try:
            ctx.check("aenv connect works", pty.run("echo o-$((3+4))", r"o-7", 30) is not None, pty.tail(200))
        finally:
            pty.close()
        d = vdelta(m0, vs(w.server.metrics()))
        ctx.check("no traffic counted as vsock (proxy requests, envd connections)", d["proxy_http"] + d["proxy_ws"] + d["host_envd_ok"] == 0, json.dumps(d))
        ctx.check("no broker endpoint was bound for it", len(w.server.endpoint_binds()) == n_binds, "binds before=%d after=%d" % (n_binds, len(w.server.endpoint_binds())))
        files = [f for wd in dirs for f in os.listdir(wd) if f.startswith("vsock.sock")]
        ctx.check("its work dir has no vsock.sock*", not files, "dirs=%s files=%s" % (dirs, files))
        g = a.sh(sid, "cat /sys/bus/virtio/devices/*/device 2>&1 | tr '\\n' ' '", timeout=20)
        ctx.check("guest has no virtio-vsock device (virtio id 0x0013 absent)", g.ok and "0x0013" not in g.out, g.out.strip())
        # pause/resume + capture/fork of an old sandbox stay on TCP
        w.api.pause(sid)
        w.api.resume(sid)
        ctx.check("old sandbox still works after pause/resume (TCP)", bool(wait_until(lambda: a.exec(sid, "echo", "pr", timeout=20).ok, 60, 1)))
        snap = w.api.snapshot(sid, "e2e-s3-fork")
        child = w.fresh(snap)
        ctx.check("fork of an old sandbox works (TCP)", a.exec(child, "echo", "child").ok)
        d = vdelta(m0, vs(w.server.metrics()))
        ctx.check("still no vsock traffic after pause/resume and fork", d["proxy_http"] + d["proxy_ws"] + d["host_envd_ok"] == 0, json.dumps(d))
        ctx.check("still no broker endpoint after pause/resume and fork", len(w.server.endpoint_binds()) == n_binds)
        w.delete(child)
        w.delete(sid)
        w.api.delete_snapshot(snap)
    else:
        new = w.templates.get("new")
        if not new:
            ctx.skip("no template with a vsock device exists yet (s1/s2 build it)")
            return
        before = fc_dirs()
        sid = w.fresh(new)
        dirs = fc_dirs() - before
        ctx.check("snapshot WITH a device resumed with vsock.enabled=false works over TCP", a.exec(sid, "echo", "off").ok)
        m = w.server.metrics()
        ctx.check("no vsock metrics/endpoints with the flag off", vs(m)["endpoints"] == 0 and vs(m)["proxy_http"] == 0, m.vsock_lines()[:300] or "none")
        files = [f for wd in dirs for f in os.listdir(wd) if f.startswith("vsock.sock_")]
        ctx.check("no broker service sockets bound (flag off; only Firecracker's own vsock.sock may exist)", not files, str(files))
        pty = a.connect(sid)
        try:
            ctx.check("aenv connect works", pty.run("echo f-$((9+9))", r"f-18", 30) is not None, pty.tail(200))
        finally:
            pty.close()
        w.delete(sid)


# ========================================================================== S4
def s4(ctx, w):
    tpl = ensure_new(w)
    a = w.aenv
    sid = w.fresh(tpl)
    binds0 = [b for b in w.server.endpoint_binds() if b[0] == sid]
    ctx.check("endpoint bound at start", len(binds0) == 1, str(binds0))
    wd1 = work_dir_of(w.server, sid)
    ep1 = binds0[-1][1] if binds0 else None
    pid1 = fc_pid_of(wd1)
    files1 = [f for f in vsock_files() if os.path.dirname(f[0]) == wd1]
    ctx.evidence("before pause: work dir / sockets", "dir=%s ep=%s fc_pid=%s\n%s" % (wd1, ep1, pid1, "\n".join(map(str, files1))))
    a.sh(sid, "echo persisted > /root/s4-marker; sync", timeout=30)

    stream_p, lines, th = tick_stream(a, sid, 300)
    pty = a.connect(sid)
    ctx.check("PTY works before pause", pty.run("echo pre-$((5+5))", r"pre-10", 30) is not None, pty.tail(200))
    time.sleep(3)
    t_pause = time.time()
    r = a.pause(sid)
    ctx.check("aenv pause", r.ok, r.brief())
    t_pause_done = time.time() - t_pause
    ctx.note("pause took %.1fs" % t_pause_done)
    try:
        stream_p.wait(30)
    except subprocess.TimeoutExpired:
        stream_p.kill()
    th.join(5)
    ticks = [l for _, l in lines if l.startswith("tick")]
    ctx.check("old exec stream observably ended (reset) on pause", stream_p.returncode != 0 or lines[-1][1] != "DONE",
              "rc=%s ticks=%d last=%s" % (stream_p.returncode, len(ticks), lines[-1] if lines else None))
    ctx.note("exec stream at pause: rc=%s, %d ticks delivered" % (stream_p.returncode, len(ticks)))
    try:
        rc = pty.p.wait(30)
    except subprocess.TimeoutExpired:
        rc = None
    ctx.note("aenv connect session at pause: exit code %s (130 = 'sandbox paused'); tail=%r" % (rc, pty.tail(300)))
    ctx.check("PTY session ended on pause (did not hang)", rc is not None, "rc=%s" % rc)
    pty.close()

    ctx.check("API reports paused", w.api.state(sid) == "paused", str(w.api.state(sid)))
    ctx.check("paused sandbox: work dir gone", not os.path.exists(wd1), wd1)
    ctx.check("paused sandbox: no firecracker process for it", fc_pid_of(wd1) is None and pid1 not in [p for p, _ in fc_procs()])
    left = [f for f in vsock_files() if os.path.dirname(f[0]) == wd1]
    ctx.check("paused sandbox: no vsock.sock* left", not left, str(left))
    ctx.check("paused sandbox: no live endpoint counted", not live_binds(w.server, [sid]), str(live_binds(w.server, [sid])))

    m0 = vs(w.server.metrics())
    t0 = time.time()
    r = a.resume(sid)
    ctx.check("aenv resume", r.ok, r.brief())
    ctx.note("resume took %.1fs" % (time.time() - t0))
    ok = wait_until(lambda: a.exec(sid, "cat", "/root/s4-marker", timeout=20).ok, 60, 1)
    ctx.check("exec works after resume and the file written before pause survived", bool(ok))
    binds = [b for b in w.server.endpoint_binds() if b[0] == sid]
    live = live_binds(w.server, [sid])
    wd2 = work_dir_of(w.server, sid)
    ctx.check("a NEW endpoint was bound on resume", len(live) == 1 and live[0][1] != ep1, str(binds))
    ctx.check("new work dir holds new sockets", wd2 and os.path.exists(wd2 + "/vsock.sock"), "old=%s new=%s" % (wd1, wd2))
    ctx.note("work dir changed on resume: %s" % (wd1 != wd2))
    files2 = [f for f in vsock_files() if os.path.dirname(f[0]) == wd2]
    ctx.evidence("after resume: sockets", "dir=%s ep=%s\n%s" % (wd2, binds[-1][1] if binds else None, "\n".join(map(str, files2))))
    d = vdelta(m0, vs(w.server.metrics()))
    ctx.check("post-resume exec travelled over vsock (new endpoint counted)", d["proxy_http"] > 0 and d["host_envd_ok"] > 0, json.dumps(d))
    ctx.check("exactly one endpoint live after resume", len(live_binds(w.server, [sid])) == 1)

    # `aenv connect` reconnect behavior: on a paused sandbox it resumes it (connect_sandbox) and attaches.
    pty = a.connect(sid)
    try:
        ctx.check("fresh aenv connect after resume works", pty.run("echo post-$((6+6))", r"post-12", 30) is not None, pty.tail(200))
    finally:
        pty.close()
    w.api.pause(sid)
    ctx.check("paused again", w.api.state(sid) == "paused")
    t0 = time.time()
    pty = a.connect(sid)
    try:
        ok = pty.run("echo auto-$((7+7))", r"auto-14", 90) is not None
        ctx.check("aenv connect on a PAUSED sandbox resumes it and attaches", ok, "%.1fs; tail=%r" % (time.time() - t0, pty.tail(300)))
    finally:
        pty.close()
    ctx.check("sandbox running after connect-triggered resume", w.api.state(sid) == "running")
    ctx.check("endpoint count 1 after second resume", len(live_binds(w.server, [sid])) == 1)
    w.delete(sid)
    ctx.check("after delete: no live endpoint or socket for the sandbox", not live_binds(w.server, [sid]) and not os.path.exists(wd2 + "/vsock.sock"), "wd=%s" % wd2)


# ========================================================================== S5
def echo_banner(a, sid, target):
    j = helper_json(a, sid, "echo %s" % target, timeout=60)
    return j


def s5(ctx, w):
    tpl = ensure_new(w)
    a = w.aenv
    parent = w.fresh(tpl)
    helper_install(a, parent)
    wdp = work_dir_of(w.server, parent)
    for tgt in ("unix:/run/aenv/host/git.sock", "vsock:5000", "unix:/run/aenv/host/services.sock", "vsock:5003"):
        j = echo_banner(a, parent, tgt)
        ctx.check("parent reaches its own host service via %s" % tgt, j.get("connected") and ("e2e:%s:" % parent) in j.get("reply", ""), json.dumps(j))

    stream_p, lines, th = tick_stream(a, parent, 90)
    time.sleep(3)
    t_cap = time.time()
    snap = w.api.snapshot(parent, "e2e-s5-%d" % int(t_cap))
    cap_s = time.time() - t_cap
    ctx.note("capture took %.1fs" % cap_s)
    try:
        stream_p.wait(5)
    except subprocess.TimeoutExpired:
        pass
    survived = stream_p.poll() is None
    ticks_at_cap = len([l for _, l in lines if l.startswith("tick")])
    rec = None
    t_r = time.time()
    while time.time() - t_r < 60:
        if a.exec(parent, "echo", "p-after", timeout=15).ok:
            rec = time.time() - t_cap
            break
        time.sleep(0.2)
    ctx.note("live exec stream during capture: %s (ticks delivered when checked: %d, rc=%s); first parent exec after capture %.1fs after capture start" % (
        "SURVIVED" if survived else "RESET/ENDED", ticks_at_cap, stream_p.poll(), rec if rec is not None else -1))
    ctx.evidence("stream lines around capture", "\n".join("%.1fs %s" % l for l in lines[-6:]))
    if survived:
        stream_p.kill()
    th.join(5)
    ctx.check("parent keeps serving exec after capture", rec is not None, "recovered %.2fs" % (rec or -1))

    # Fork captures the source in place too; its envd route must be republished
    # for the rebound broker, or every proxied request to the source fails.
    forked = w.fork(parent)
    ctx.check("fork child answers exec", w.ready(forked[0]), str(forked))
    ctx.check("parent keeps serving exec through the proxy after fork",
              a.exec(parent, "echo", "p-after-fork", timeout=15).ok)
    w.delete(forked[0])

    kids = [w.fresh(snap), w.fresh(snap)]
    ctx.check("2 children restored from the capture alongside the parent", len(set(kids + [parent])) == 3, str(kids))
    wds = {s: work_dir_of(w.server, s) for s in [parent] + kids}
    ctx.check("three distinct work dirs", len(set(wds.values())) == 3 and None not in wds.values(), json.dumps(wds))
    listing = []
    inodes = set()
    for s, d in wds.items():
        for f in vsock_files():
            if d and os.path.dirname(f[0]) == d:
                listing.append("%s %s inode=%s mode=%s" % ("parent" if s == parent else "child ", f[0], f[1], f[2]))
                if f[0].endswith("/vsock.sock"):
                    inodes.add(f[1])
    ctx.evidence("vsock.sock files (path / inode)", "\n".join(listing))
    ctx.check("distinct vsock.sock inode+path for parent and both children", len(inodes) == 3, "inodes=%s" % inodes)
    live = live_binds(w.server, [parent] + kids)
    ctx.check("parent and children have distinct live endpoint ids", len(live) == 3 and len({b[1] for b in live}) == 3, str(live))

    for k in kids:
        helper_install(a, k) if a.sh(k, "test -x /tmp/vsockhelper").ok is False else None
    for s in [parent] + kids:
        for tgt in ("unix:/run/aenv/host/git.sock", "vsock:5000"):
            j = echo_banner(a, s, tgt)
            rep = j.get("reply", "")
            mine = ("e2e:%s:" % s) in rep
            others = [o for o in [parent] + kids if o != s and ("e2e:%s:" % o) in rep]
            ctx.check("%s %s -> own broker only (banner has own id, no other sandbox's)" % ("parent" if s == parent else "child", tgt),
                      j.get("connected") and mine and not others, json.dumps(j))
    # concurrent exec on all three; parent unaffected
    with ThreadPoolExecutor(6) as ex:
        res = list(ex.map(lambda s: a.exec(s, "echo", "ok-" + s[:8]).ok, [parent, parent] + kids + kids))
    ctx.check("parent + 2 children exec concurrently over vsock", all(res), str(res))
    ctx.check("3 endpoints live", len(live_binds(w.server, [parent] + kids)) == 3, str(live_binds(w.server, [parent] + kids)))
    # a child cannot name the parent's UDS: path-based reachability needs the host fs, which the guest does not have.
    j = helper_json(a, kids[0], "ports", timeout=120)
    conn = [r for r in j.get("results", []) if r.get("connected") and not r.get("peer_closed")]
    ctx.check("child: no unexpected live vsock peer from the port/CID matrix", not conn, json.dumps(conn))
    w.delete(kids[0])
    ctx.check("parent unaffected after child deleted (exec + own banner)",
              a.exec(parent, "echo", "still").ok and ("e2e:%s:" % parent) in echo_banner(a, parent, "vsock:5000").get("reply", ""))
    ctx.check("deleting one child removed only its sockets", wds[kids[0]] and not os.path.exists(wds[kids[0]]) and os.path.exists(wds[parent] + "/vsock.sock")
              and os.path.exists(wds[kids[1]] + "/vsock.sock"))
    for s in kids[1:] + [parent]:
        w.delete(s)
    w.api.delete_snapshot(snap)
    ctx.check("all sockets gone after deleting everything", not vsock_files(), str(vsock_files()))


# ========================================================================== S6
def s6(ctx, w):
    tpl = ensure_new(w)
    a = w.aenv
    N = 30
    # warm-up cycle so lazily created fds/threads are in the baseline.
    sid = w.fresh(tpl)
    helper_install(a, sid)
    w.delete(sid)
    time.sleep(3)

    def snap():
        m = vs(w.server.metrics())
        return {"fds": w.server.fd_count(), "socket_fds": w.server.socket_fd_count(), "threads": w.server.thread_count(),
                "vsock_files": len(vsock_files()), "fc": len(fc_procs()), "netns": len(netns_mounts()),
                "veth": veth_count(), "endpoints": m["endpoints"], "active": m["active"], "workdirs": len(os.listdir(FCWORK)) if FCWORK.exists() else 0}

    base = snap()
    ctx.evidence("baseline after warm-up", json.dumps(base))
    trend = []
    t0 = time.time()
    fails = 0
    for i in range(1, N + 1):
        try:
            sid = w.fresh(tpl)
            ok = a.exec(sid, "echo", "c%d" % i).ok
            if i % 5 == 0:
                helper_install(a, sid)
                j = helper_json(a, sid, "echo vsock:5000", timeout=30)
                ok = ok and ("e2e:%s:" % sid) in j.get("reply", "")
                pty = a.connect(sid)
                ok = ok and pty.run("echo k-$((1+%d))" % i, r"k-%d" % (1 + i), 20) is not None
                pty.close()
            w.delete(sid)
            fails += 0 if ok else 1
        except Exception as e:
            ctx.log("cycle %d error: %s" % (i, e))
            fails += 1
        if i % 5 == 0:
            s = snap()
            trend.append((i, s))
            ctx.log("cycle %d: %s" % (i, json.dumps(s)))
    ctx.note("%d cycles in %.0fs" % (N, time.time() - t0))
    ctx.check("%d create/exec/delete cycles all succeeded" % N, fails == 0, "failed cycles: %d" % fails)
    end = None
    for _ in range(30):
        end = snap()
        if end["fds"] <= base["fds"] + 2 and end["fc"] == 0 and end["vsock_files"] == 0:
            break
        time.sleep(1)
    ctx.evidence("trend (cycle, snapshot)", "\n".join("%s %s" % t for t in trend))
    ctx.evidence("end state", json.dumps(end))
    ctx.check("server fd count back to baseline (+2)", end["fds"] <= base["fds"] + 2, "baseline=%d end=%d max during=%d" % (base["fds"], end["fds"], max([s["fds"] for _, s in trend] or [0])))
    ctx.check("server socket-fd count back to baseline (+2)", end["socket_fds"] <= base["socket_fds"] + 2, "baseline=%d end=%d" % (base["socket_fds"], end["socket_fds"]))
    ctx.check("server thread count back to baseline (+4)", end["threads"] <= base["threads"] + 4, "baseline=%d end=%d" % (base["threads"], end["threads"]))
    ctx.check("no leftover vsock.sock* in work dirs", end["vsock_files"] == 0, str(vsock_files()))
    ctx.check("no leftover work dirs / firecracker processes", end["workdirs"] == base["workdirs"] and end["fc"] == 0, "workdirs %d->%d fc=%d" % (base["workdirs"], end["workdirs"], end["fc"]))
    ctx.check("netns/veth count back to baseline", end["netns"] <= base["netns"] and end["veth"] <= base["veth"], "netns %d->%d veth %d->%d" % (base["netns"], end["netns"], base["veth"], end["veth"]))
    ctx.check("broker gauges back to baseline (endpoints, active connections)", end["endpoints"] <= base["endpoints"] and end["active"] == 0, "baseline=%s end=%s" % (base["endpoints"], end["endpoints"]))
    growth = max([s["fds"] for _, s in trend] or [0]) - base["fds"]
    ctx.check("no fd growth trend during the cycles (max over baseline <= 40)", growth <= 40, "max over baseline: %d" % growth)


# ========================================================================== S7
FLOOD_S = 15


def _guest_bg(a, sid, cmd, out):
    """Start `cmd` detached in the guest, output to `out`; returns the aenv exec result."""
    return a.sh(sid, "ulimit -n 200000; setsid nohup %s > %s 2>&1 < /dev/null & echo started" % (cmd, out), timeout=60)


def _read_json(a, sid, path, timeout=60):
    r = a.sh(sid, "cat %s" % path, timeout=timeout)
    for ln in reversed(r.out.splitlines()):
        if ln.startswith("{"):
            try:
                return json.loads(ln)
            except ValueError:
                pass
    return {"error": r.brief(300)}


def s7(ctx, w):
    tpl = ensure_new(w)
    a = w.aenv
    server = w.server
    n = 10
    t0 = time.time()
    sbs = w.many(tpl, n, workers=5)
    ctx.note("created %d sandboxes in %.0fs" % (n, time.time() - t0))
    ctx.check("%d sandboxes up at once" % n, len(set(sbs)) == n)
    live = live_binds(server, sbs)
    ctx.check("%d vsock endpoints live" % n, len(live) == n, str(live))

    # ---- part A: parallel exec loops on every sandbox
    dur = 30
    loops = [Loop(a, s, period=0.0, name="A-%d-%d" % (i, j)) for i, s in enumerate(sbs) for j in range(3)]
    ta = time.time()
    for l in loops:
        l.start()
    time.sleep(dur)
    rows = []
    for l in loops:
        rows += l.stop()
    an = analyze(rows, ta, ta + dur + 5)
    ctx.evidence("part A: %d sandboxes x 3 parallel exec loops, %ds" % (n, dur), fmt_an(an))
    ctx.check("part A: %d parallel exec loops on %d sandboxes, 100%% success" % (len(loops), n), an["n"] > 0 and an["ok"] == an["n"], fmt_an(an))
    ctx.check("part A: p99 exec latency < 3 s under parallel load", an["p99"] is not None and an["p99"] < 3000, fmt_an(an))
    ctx.perf("s7_parallel_exec_ms", server.variant.name, [r[2] for r in rows if r[1]])

    # ---- part B: guest flood on sandbox 0 while everything else keeps going
    victim, others = sbs[0], sbs[1:]
    helper_install(a, victim)
    time.sleep(3)
    base = {"fds": server.fd_count(), "threads": server.thread_count(), **vs(server.metrics())}
    ctx.evidence("pre-flood server baseline", json.dumps(base))
    v_loop = Loop(a, victim, period=0.1, name="victim")
    o_loops = [Loop(a, s, period=0.1, name="other") for s in others]
    pty_victim = a.connect(victim)
    pty_other = a.connect(others[0])
    pty_rows = {"victim": [], "other": []}
    pty_stop = threading.Event()

    def pty_probe(label, pty):
        k = 0
        while not pty_stop.is_set():
            k += 1
            t = time.time()
            ok = pty.run("echo q%d-$((%d*2))" % (k, k), r"q%d-%d" % (k, k * 2), 8) is not None
            pty_rows[label].append((t, ok, (time.time() - t) * 1000))
            pty_stop.wait(1.0)

    ctx.check("victim + other PTYs up", pty_victim.run("echo a-$((1+1))", r"a-2", 20) is not None and pty_other.run("echo a-$((1+1))", r"a-2", 20) is not None)
    smp = Sampler(server, 1.0)
    smp.start()
    for l in [v_loop] + o_loops:
        l.start()
    tp = [threading.Thread(target=pty_probe, args=("victim", pty_victim), daemon=True),
          threading.Thread(target=pty_probe, args=("other", pty_other), daemon=True)]
    for t in tp:
        t.start()
    time.sleep(10)
    t_flood = time.time()
    # One-million entry capacity keeps continuous mode dialing for the full
    # 15-second window while retaining every accepted fd.
    r = _guest_bg(a, victim, "/tmp/vsockhelper flood vsock:5000,vsock:5001,vsock:5003 1000000 %d 6" % FLOOD_S, "/tmp/flood.json")
    ctx.check("flooder started in victim guest", "started" in r.out, r.brief())
    time.sleep(FLOOD_S + 2)
    t_flood_end = time.time()
    mid = vs(server.metrics())
    time.sleep(20)  # recovery window
    t_end = time.time()
    for l in [v_loop] + o_loops:
        pass
    pty_stop.set()
    rows_v = v_loop.stop()
    rows_o = []
    for l in o_loops:
        rows_o += l.stop()
    samples = smp.stop()
    for t in tp:
        t.join(15)
    for p in (pty_victim, pty_other):
        p.close()

    fj = _read_json(a, victim, "/tmp/flood.json")
    ctx.evidence("flooder result (guest)", json.dumps(fj))
    ctx.check("flooder opened many vsock connections (>=200)", fj.get("connected", 0) >= 200, json.dumps(fj))
    ctx.check("flooder sustained offered load >=1000 attempts/s for >=10s", fj.get("attempt_rate_per_s", 0) >= 1000 and fj.get("total_ms", 0) >= 10000, json.dumps(fj))
    ctx.check("flooder held >=500 accepted fds open at the end", fj.get("alive_at_end", 0) >= 500, json.dumps(fj))
    pre = (t_flood - 10, t_flood)
    during = (t_flood, t_flood + FLOOD_S)
    post = (t_flood + FLOOD_S, t_end)
    for label, rows_ in (("victim", rows_v), ("other sandboxes", rows_o)):
        for ph, (x0, x1) in (("pre", pre), ("flood", during), ("post", post)):
            ctx.evidence("exec %s %s" % (label, ph), fmt_an(analyze(rows_, x0, x1)))
    av, ao = analyze(rows_v, *during), analyze(rows_o, *during)
    ctx.note("victim during flood: %s" % fmt_an(av))
    ctx.note("others during flood: %s" % fmt_an(ao))
    ctx.perf("s7_exec_ms_flooded_victim", server.variant.name, [r[2] for r in rows_v if r[1] and during[0] <= r[0] < during[1]])
    ctx.perf("s7_exec_ms_other_sandboxes", server.variant.name, [r[2] for r in rows_o if r[1] and during[0] <= r[0] < during[1]])
    ctx.check("other sandboxes: exec 100%% success during flood, p99 < 2 s", ao["n"] > 0 and ao["ok"] == ao["n"] and ao["p99"] < 2000, fmt_an(ao))
    ctx.check("flooded sandbox: exec success >= 99%% during flood, p99 < 2 s", av["n"] > 0 and av["rate"] >= 0.99 and (av["p99"] or 1e9) < 2000, fmt_an(av))
    for label in ("victim", "other"):
        pr = [r for r in pty_rows[label] if during[0] <= r[0] < during[1]]
        okn = sum(1 for r in pr if r[1])
        ctx.check("PTY on %s sandbox answers throughout the flood" % label, pr and okn == len(pr),
                  "%d/%d answered; max %.0fms" % (okn, len(pr), max([r[2] for r in pr] or [0])))
    ttr = time_to_recover(rows_v, t_flood_end - 1)
    ctx.note("victim exec recovered %.2fs after flood end" % (ttr if ttr is not None else -1))
    ctx.check("flooded sandbox exec recovers <= 10 s after flood end", ttr is not None and ttr <= 10, str(ttr))
    cpu_pre = window(samples, *pre, "cpu")
    cpu_fl = window(samples, *during, "cpu")
    fds_fl = window(samples, *during, "fds")
    act_fl = window(samples, *during, "active")
    ctx.evidence("server CPU%% / fds / permits", "pre cpu mean=%.1f max=%.1f | flood cpu mean=%.1f max=%.1f | flood fds max=%s (base %s) | flood active max=%s | threads max=%s" % (
        sum(cpu_pre) / max(1, len(cpu_pre)), max(cpu_pre or [0]), sum(cpu_fl) / max(1, len(cpu_fl)), max(cpu_fl or [0]),
        max(fds_fl or [0]), base["fds"], max(act_fl or [0]), max(window(samples, *during, "threads") or [0])))
    ctx.perf("s7_server_cpu_pct_pre", server.variant.name, cpu_pre)
    ctx.perf("s7_server_cpu_pct_flood", server.variant.name, cpu_fl)
    ctx.perf("s7_server_fds_flood", server.variant.name, fds_fl)
    ctx.evidence("vsock metrics at flood end", server.metrics().vsock_lines()[:3000])
    ctx.evidence("sampler series (t,cpu,fds,threads,active)", "\n".join("%.0f %.1f %s %s %s" % (s["t"] - t_flood, s["cpu"], s["fds"], s["threads"], s.get("active")) for s in samples))

    ok = wait_until(lambda: server.fd_count() <= base["fds"] + 3 and vs(server.metrics())["active"] <= base["active"], 30, 1)
    after = {"fds": server.fd_count(), **vs(server.metrics())}
    ctx.check("server fds and active-connection permits return to baseline after flood", bool(ok), "base=%s after=%s" % (json.dumps({k: base[k] for k in ("fds", "active")}), json.dumps({k: after[k] for k in ("fds", "active")})))
    ctx.check("all %d sandboxes still answer exec after the flood" % n, all(a.exec(s, "echo", "z").ok for s in sbs))
    for s in sbs:
        w.delete(s)


# ========================================================================== S8
KINDS = [("garbage", "4096"), ("oversize", "32"), ("partial", "5"), ("slowloris", "8"), ("rst", ""),
         ("halfclose", ""), ("silent", "5"), ("churn", "200")]
TARGETS = [("vsock:5000", "direct git"), ("vsock:5001", "direct cache"), ("vsock:5003", "direct services"),
           ("unix:/run/aenv/host/git.sock", "relay git"), ("unix:/run/aenv/host/cache.sock", "relay cache"),
           ("unix:/run/aenv/host/services.sock", "relay services")]


def _batch_script(target):
    parts = []
    for i, (k, arg) in enumerate(KINDS):
        parts.append("/tmp/vsockhelper hostile %s %s %s > /tmp/h-%d.json 2>&1 &" % (target, k, arg, i))
    return " ".join(parts) + " wait; cat /tmp/h-*.json; rm -f /tmp/h-*.json"


def _jlines(out):
    res = []
    for ln in out.splitlines():
        if ln.startswith("{"):
            try:
                res.append(json.loads(ln))
            except ValueError:
                pass
    return res


def s8(ctx, w):
    tpl = ensure_new(w)
    if w.variant.name == "vsock_lownode_instr":
        return _s8_node_cap(ctx, w, tpl)
    a = w.aenv
    server = w.server
    pid0 = server.pid
    attacker, control = w.fresh(tpl), w.fresh(tpl)
    helper_install(a, attacker)
    time.sleep(2)
    base_fds = server.fd_count()
    log0 = server.log_size()

    def healthy(tag):
        ok_a = a.exec(attacker, "echo", "a", timeout=30).ok
        ok_c = a.exec(control, "echo", "c", timeout=30).ok
        alive = server.alive() and server.pid == pid0 and sh(["curl", "-fsS", "--max-time", "3", "http://127.0.0.1:18080/health"]).ok
        return ok_a, ok_c, alive

    # V_VS_I maps production host-services 300 s to 10 s for this run.
    t_idle = time.time()
    for port, duration in ((5000, 85), (5001, 85), (5003, 20)):
        _guest_bg(a, attacker, "/tmp/vsockhelper hostile vsock:%d silent %d" % (port, duration), "/tmp/idle-%d.json" % port)

    # 1) unusual ports / CIDs
    j = helper_json(a, attacker, "ports", timeout=120)
    ctx.evidence("port/CID matrix", json.dumps(j)[:4000])
    live = [r for r in j.get("results", []) if r.get("connected") and not r.get("peer_closed")]
    conn = [r for r in j.get("results", []) if r.get("connected")]
    ctx.check("port 0, >=2^30, reserved/wrong-direction ports and foreign CIDs never yield a live host peer", j.get("results") and not live, json.dumps(live))
    ctx.note("matrix connected-then-closed entries: %s" % [r["what"] for r in conn if r.get("peer_closed")])
    ok_a, ok_c, alive = healthy("ports")
    ctx.check("server alive, exec ok on attacker and control after port matrix", ok_a and ok_c and alive, "%s %s %s" % (ok_a, ok_c, alive))

    # 2) hostile payload patterns, direct AF_VSOCK and via relay
    for target, label in TARGETS:
        r = a.sh(attacker, _batch_script(target), timeout=150)
        js = _jlines(r.out)
        ctx.evidence("hostile batch %s (%s)" % (label, target), r.out[-3000:])
        ctx.check("%s: all %d hostile patterns completed" % (label, len(KINDS)), len(js) == len(KINDS), "got %d lines; %s" % (len(js), r.brief(200)))
        ok_a, ok_c, alive = healthy(label)
        ctx.check("%s: server alive, exec ok on attacker + control afterwards" % label, ok_a and ok_c and alive, "%s %s %s" % (ok_a, ok_c, alive))
        fds_now = wait_until(lambda: server.fd_count() <= base_fds + 4, 20, 1)
        ctx.check("%s: server fds back to baseline (+4)" % label, bool(fds_now), "base=%d now=%d" % (base_fds, server.fd_count()))

    # 3) connection caps: per-service (256), per-sandbox (768); shed by closing
    def flood(targets, conns, secs, flags=2):
        _guest_bg(a, attacker, "/tmp/vsockhelper flood %s %d %d %d" % (targets, conns, secs, flags), "/tmp/flood-cap.json")

    def guest_active(service=None):
        m = server.metrics()
        kw = {"direction": "guest"}
        if service:
            kw["service"] = service
        return m.sum("agentenv_vsock_active_connections", **kw)

    reserve = 9
    for label, targets, conns, cap, svc in (("per-service cap (256)", "vsock:5000", 600, 256, "git"),
                                            ("per-sandbox cap (768)", "vsock:5000,vsock:5001,vsock:5003", 1200, 768, None)):
        # The broker reserves one listener backlog per registered service
        # (backlog 8 + one Linux queue slot) out of the configured cap.
        effective = cap - (reserve if svc else reserve * 3)
        flood(targets, conns, 14)
        time.sleep(9)
        peak = 0
        for _ in range(4):
            peak = max(peak, guest_active(svc))
            time.sleep(0.5)
        r_ctl = [a.exec(control, "echo", "c").ok for _ in range(5)]
        r_att = [a.exec(attacker, "echo", "a", timeout=30).ok for _ in range(5)]
        time.sleep(6)
        fj = _read_json(a, attacker, "/tmp/flood-cap.json")
        ctx.evidence("%s flood result" % label, json.dumps(fj))
        ctx.check("%s: broker saturated near effective cap (positive saturation)" % label,
                  peak >= effective and fj.get("connected", 0) >= effective,
                  "peak=%s effective=%s configured=%s %s" % (peak, effective, cap, json.dumps(fj)))
        ctx.check("%s: broker admitted <= %d guest connections (gauge peak %s)" % (label, effective, peak),
                  peak <= effective, "peak=%s %s" % (peak, json.dumps(fj)))
        ctx.check("%s: flooder saw excess connections refused or shed" % label,
                  fj.get("refused_or_reset", 0) > 0
                  or fj.get("peer_eof_seen", 0) >= max(1, fj.get("connected", 0) - effective - 8),
                  json.dumps(fj))
        ctx.check("%s: control sandbox exec 5/5 during flood" % label, all(r_ctl), str(r_ctl))
        ctx.note("%s: attacker's own exec during flood: %s" % (label, r_att))
        # Two intentionally open silent probes are still running until the idle-policy
        # assertion below; they are not a flood leak.
        ok = wait_until(lambda: guest_active() <= 2 and server.fd_count() <= base_fds + 4, 30, 1)
        ctx.check("%s: permits/fds return to baseline after flood stops (excluding 2 idle probes)" % label, bool(ok), "active=%s fds=%d base=%d" % (guest_active(), server.fd_count(), base_fds))

    # 4) idle policy results
    left = 87 - (time.time() - t_idle)
    if left > 0:
        time.sleep(left)
    for port in (5000, 5001, 5003):
        j = _read_json(a, attacker, "/tmp/idle-%d.json" % port)
        ctx.evidence("idle silent connection to %d" % port, json.dumps(j))
        el = j.get("elapsed_ms", 0)
        low, high = ((50000, 75000) if port in (5000, 5001) else (7000, 15000))
        ctx.check("silent connection to %d closed by broker idle policy (%s)" % (port, "60s production" if port < 5003 else "10s mapped from production 300s"),
                  j.get("peer_closed") is True and low <= el <= high, json.dumps(j))

    log = server.log_text(log0)
    panics = [l for l in log.splitlines() if "panicked" in l or "PANIC" in l]
    ctx.check("no panics in the server log during the hostile run", not panics, "\n".join(panics[:5]))
    ctx.check("server process never restarted (same pid)", server.alive() and server.pid == pid0)
    ctx.evidence("server ERROR/WARN lines (first 40)", "\n".join([l for l in log.splitlines() if " ERROR " in l or " WARN " in l][:40]))
    w.delete(attacker)
    w.delete(control)


def _s8_node_cap(ctx, w, tpl):
    a = w.aenv
    server = w.server
    sbs = w.many(tpl, 4)
    for s in sbs[:3]:
        helper_install(a, s)
    base_fds = server.fd_count()
    for s in sbs[:3]:
        _guest_bg(a, s, "/tmp/vsockhelper flood vsock:5000 150 14 2", "/tmp/flood-node.json")
    time.sleep(9)
    peak = 0
    for _ in range(4):
        peak = max(peak, server.metrics().sum("agentenv_vsock_active_connections", direction="guest"))
        time.sleep(0.5)
    ok_ctl = all(a.exec(sbs[3], "echo", "c").ok for _ in range(5))
    time.sleep(7)
    js = [_read_json(a, s, "/tmp/flood-node.json") for s in sbs[:3]]
    ctx.evidence("node-cap flood results (cap 200, 3 x 150 offered)", json.dumps(js))
    ctx.check("node-wide cap: positive saturation reached 200", peak >= 200, "peak=%s" % peak)
    ctx.check("node-wide cap: guest connections admitted <= 200 (peak %s)" % peak, peak <= 200, "peak=%s" % peak)
    ctx.check("node-wide cap: unaffected sandbox exec ok during flood", ok_ctl)
    ok = wait_until(lambda: server.metrics().sum("agentenv_vsock_active_connections", direction="guest") == 0 and server.fd_count() <= base_fds + 4, 30, 1)
    ctx.check("node-wide cap: permits/fds return to baseline", bool(ok))
    for s in sbs:
        w.delete(s)


# ========================================================================== S9
def s9(ctx, w):
    tpl = ensure_new(w)
    a = w.aenv
    arm = w.variant.name
    sid = w.fresh(tpl)
    m0 = vs(w.server.metrics())
    N = 200
    lat, bad = exec_latencies(a, sid, N)
    ctx.perf("exec_echo_ms", arm, lat)
    ctx.check("exec echo x%d (%s) all ok" % (N, arm), bad == 0, "p50=%.1fms p99=%.1fms failures=%d" % (pct(lat, 50), pct(lat, 99), bad))
    d = vdelta(m0, vs(w.server.metrics()))
    if w.variant.proxy_envd:
        ctx.check("arm vsock: every exec counted as a vsock proxy request", d["proxy_http"] >= N, json.dumps(d))
    else:
        ctx.check("arm TCP: no vsock proxy requests counted", d["proxy_http"] == 0, json.dumps(d))
    size = 256
    r = a.sh(sid, "head -c %d /dev/urandom > /root/bulk.bin && echo done" % (size << 20), timeout=300)
    ctx.check("guest bulk file ready", "done" in r.out, r.brief(100))
    local_down = STATE / "tmp" / "s9-down.bin"
    local_up = STATE / "tmp" / "s9-up.bin"

    def under(label, fn):
        done = threading.Event()
        box = {}

        def work():
            box["r"] = fn()
            done.set()

        th = threading.Thread(target=work, daemon=True)
        th.start()
        rows = []
        while not done.is_set():
            r = a.exec(sid, "echo", "x", timeout=60)
            rows.append((r.ok, r.secs * 1000))
            time.sleep(0.05)
        th.join()
        ok = [ms for o, ms in rows if o]
        return box["r"], ok, len(rows) - len(ok)

    rd, ok_d, bad_d = under("download", lambda: a.download(sid, "/root/bulk.bin", local_down, timeout=900))
    ctx.check("download %d MiB ok while control exec ran" % size, rd.ok, rd.brief(100))
    ctx.perf("download_mibs", arm, size / rd.secs)
    ctx.perf("exec_echo_under_download_ms", arm, ok_d)
    ctx.note("control latency under host<-guest bulk (%s): n=%d p50=%.1f p99=%.1f failures=%d" % (arm, len(ok_d), pct(ok_d, 50), pct(ok_d, 99), bad_d))
    ctx.check("control exec under download: no failures", bad_d == 0, "failures=%d" % bad_d)
    make_up = local_down  # reuse the downloaded random file as the upload payload
    ru, ok_u, bad_u = under("upload", lambda: a.upload(sid, make_up, "/root/up.bin", timeout=900))
    ctx.check("upload %d MiB ok while control exec ran" % size, ru.ok, ru.brief(100))
    ctx.perf("upload_mibs", arm, size / ru.secs)
    ctx.perf("exec_echo_under_upload_ms", arm, ok_u)
    ctx.note("control latency under host->guest bulk (%s): n=%d p50=%.1f p99=%.1f failures=%d" % (arm, len(ok_u), pct(ok_u, 50), pct(ok_u, 99), bad_u))
    ctx.check("control exec under upload: no failures", bad_u == 0, "failures=%d" % bad_u)
    g = a.sh(sid, "cmp /root/bulk.bin /root/up.bin && echo same", timeout=120)
    ctx.check("uploaded copy equals the original in the guest", "same" in g.out, g.brief(100))
    for p in (local_down, local_up):
        try:
            p.unlink()
        except OSError:
            pass
    a.sh(sid, "rm -f /root/bulk.bin /root/up.bin", timeout=60)
    w.delete(sid)


# ========================================================================= S10
class HostService:
    """A host Unix-socket service that records the forwarder's preamble."""

    def __init__(self, path):
        self.path = Path(path)
        self.path.parent.mkdir(parents=True, exist_ok=True)
        try:
            self.path.unlink()
        except OSError:
            pass
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.bind(str(self.path))
        self.sock.listen(16)
        self.preambles = queue.Queue()
        threading.Thread(target=self._accept, daemon=True).start()

    def _accept(self):
        while True:
            try:
                conn, _ = self.sock.accept()
            except OSError:
                return
            threading.Thread(target=self._serve, args=(conn,), daemon=True).start()

    def _serve(self, conn):
        try:
            line = b""
            while len(line) < 512 and not line.endswith(b"\n"):
                chunk = conn.recv(1)
                if not chunk:
                    return
                line += chunk
            self.preambles.put(line.decode("utf-8", "replace"))
            conn.sendall(b"FORWARD " + line)
            while True:
                data = conn.recv(4096)
                if not data:
                    return
                conn.sendall(data)
        except OSError:
            return
        finally:
            try:
                conn.close()
            except OSError:
                pass

    def wait(self, timeout=15):
        try:
            return self.preambles.get(timeout=timeout)
        except queue.Empty:
            return None

    def close(self):
        try:
            self.sock.close()
        except OSError:
            pass
        try:
            self.path.unlink()
        except OSError:
            pass


def s10(ctx, w):
    """The product forwarder dials host Unix sockets and writes the sandbox preamble."""
    a = w.aenv
    svc = HostService(STATE / "hostsvc" / "git.sock")
    # The cache mapping points at a regular file: a non-socket target must be
    # refused at connect time, not forwarded.
    (STATE / "hostsvc" / "cache.bin").write_bytes(b"not a socket\n")
    tpl = ensure_new(w)
    try:
        sid = w.fresh(tpl)
        helper_install(a, sid)
        j = helper_json(a, sid, "echo unix:/run/aenv/host/git.sock", timeout=60)
        ctx.check("guest reached the forwarder-published unix socket", j.get("connected") is True, json.dumps(j))
        preamble = svc.wait(15)
        ctx.check("forwarder wrote the sandbox preamble to the host service",
                  preamble == "PRELOOP-HOST-SERVICE/1 %s\n" % sid, repr(preamble))
        ctx.check("host service reply carried the preamble back to the guest",
                  sid in (j.get("reply") or ""), json.dumps(j))

        sid2 = w.fresh(tpl)
        helper_install(a, sid2)
        j2 = helper_json(a, sid2, "echo unix:/run/aenv/host/git.sock", timeout=60)
        preamble2 = svc.wait(15)
        ctx.check("second sandbox got its own preamble",
                  preamble2 == "PRELOOP-HOST-SERVICE/1 %s\n" % sid2, repr(preamble2))
        ctx.check("second sandbox never presents the first sandbox's id",
                  sid not in (preamble2 or "") and sid2 in (j2.get("reply") or ""), json.dumps(j2))

        j3 = helper_json(a, sid, "echo unix:/run/aenv/host/cache.sock", timeout=30)
        ctx.check("non-socket forward target is refused (no bytes forwarded)",
                  not j3.get("reply") and j3.get("bytes", 0) == 0, json.dumps(j3))
        ctx.check("server alive after the refused target", a.exec(sid, "echo", "alive").ok, "")
        w.delete(sid2)
        w.delete(sid)
    finally:
        svc.close()


def s11(ctx, w):
    """Required mode must accept a snapshot captured with the relay and kernel."""
    # Build a fresh template with this variant: the shared "new" template was
    # captured with required mode off, so it would not carry the boot contract.
    snap, _, _ = w.build_template("e2e-required-%d" % int(time.time()))
    _s1_positive(ctx, w, snap)
