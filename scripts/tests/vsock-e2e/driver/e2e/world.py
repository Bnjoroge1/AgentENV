"""Shared test-world state and helpers used by every scenario."""
import os
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from .core import log, sh, sha256_file, stream_hash, wait_until
from .infra import (Api, ApiError, Aenv, BASE_IMAGE, Server, Variant, STATE, fc_procs, vsock_files, work_dir_of,
                    fc_pid_of)


class World:
    def __init__(self, registry):
        self.registry = registry
        self.api = Api()
        self.aenv = Aenv()
        self.server = None
        self.variant = None
        self.templates = {}          # 'old' / 'new' -> snapshot id
        self.sandboxes = set()
        self.lock = threading.Lock()
        (STATE / "tmp").mkdir(parents=True, exist_ok=True)

    # ---- server lifecycle
    def use(self, variant):
        """Make `variant` the running server configuration (restart only if different)."""
        if self.server and self.server.alive() and self.variant.name == variant.name:
            return self.server
        self.stop_server()
        self.variant = variant
        self.server = Server(variant)
        self.server.start()
        return self.server

    def stop_server(self):
        if self.server and self.server.alive():
            self.kill_all()
            self.server.stop()
        self.server = None

    # ---- sandboxes
    def create(self, template, timeout=3600):
        sid = self.api.create(template, timeout)
        with self.lock:
            self.sandboxes.add(sid)
        return sid

    def fork(self, sid, count=1):
        """Fork a running sandbox in place; returns the ids of the children."""
        results = self.api.fork(sid, count)
        failed = [r["error"] for r in results if r.get("error")]
        if failed:
            raise RuntimeError("fork of %s failed: %s" % (sid, failed))
        kids = [r["sandbox"]["sandboxID"] for r in results]
        with self.lock:
            self.sandboxes.update(kids)
        return kids

    def forget(self, sid):
        with self.lock:
            self.sandboxes.discard(sid)

    def delete(self, sid):
        try:
            self.api.delete(sid)
        finally:
            self.forget(sid)

    def kill_all(self):
        for sid in list(self.sandboxes):
            try:
                self.api.delete(sid)
            except Exception as e:
                log("cleanup delete %s failed: %s" % (sid, e))
            self.forget(sid)
        # sandboxes created by an earlier scenario that this process lost track of
        try:
            for s in self.api.list():
                try:
                    self.api.delete(s["sandboxID"])
                except Exception:
                    pass
        except Exception:
            pass

    def ready(self, sid, timeout=90):
        """Block until `aenv exec echo` works against the sandbox."""
        def probe():
            r = self.aenv.exec(sid, "echo", "ready", timeout=15)
            return r.ok and "ready" in r.out
        return bool(wait_until(probe, timeout, 0.5))

    def fresh(self, template, timeout=3600):
        sid = self.create(template, timeout)
        if not self.ready(sid):
            raise RuntimeError("sandbox %s never answered exec" % sid)
        return sid

    def many(self, template, n, workers=4):
        with ThreadPoolExecutor(workers) as ex:
            return list(ex.map(lambda _: self.fresh(template), range(n)))

    # ---- templates
    def build_template(self, label, mem=512, cpus=2, disk=None):
        """Cold-boot from the seeded ubuntu image, snapshot it, delete the source sandbox."""
        t0 = time.monotonic()
        sid = self.api.create_cold(mem=mem, cpus=cpus, disk=disk)
        with self.lock:
            self.sandboxes.add(sid)
        t_cold = time.monotonic() - t0
        if not self.ready(sid, 180):
            raise RuntimeError("cold sandbox for template %s never became ready" % label)
        t1 = time.monotonic()
        snap = self.api.snapshot(sid, label)
        t_snap = time.monotonic() - t1
        self.delete(sid)
        log("template %s = %s (cold boot %.1fs, snapshot %.1fs)" % (label, snap, t_cold, t_snap))
        return snap, t_cold, t_snap


def exec_latencies(aenv, sid, n, argv=("echo", "x"), timeout=30, stop=None):
    """Sequential `aenv exec`; returns (latencies_ms of successes, failure_count)."""
    ok, bad = [], 0
    for _ in range(n):
        if stop is not None and stop.is_set():
            break
        r = aenv.exec(sid, *argv, timeout=timeout)
        if r.ok:
            ok.append(r.secs * 1000)
        else:
            bad += 1
    return ok, bad


def make_random_file(path, size_mb):
    path = Path(path)
    with open(path, "wb") as f:
        for _ in range(size_mb):
            f.write(os.urandom(1 << 20))
    return path


def bulk_roundtrip(aenv, sid, size_mb, tag):
    """Upload then download a random `size_mb` file; return dict with MiB/s and integrity verdict."""
    src = STATE / "tmp" / ("bulk-%s-up.bin" % tag)
    dst = STATE / "tmp" / ("bulk-%s-down.bin" % tag)
    make_random_file(src, size_mb)
    want = sha256_file(src)
    out = {"size_mb": size_mb}
    r = aenv.upload(sid, src, "/root/bulk.bin", timeout=900)
    out["upload_ok"] = r.ok
    out["upload_s"] = r.secs
    out["upload_mibs"] = size_mb / r.secs if r.ok else 0
    g = aenv.sh(sid, "sha256sum /root/bulk.bin | cut -d' ' -f1", timeout=300)
    out["guest_sha_matches_upload"] = g.ok and g.out.strip() == want
    r = aenv.download(sid, "/root/bulk.bin", dst, timeout=900)
    out["download_ok"] = r.ok
    out["download_s"] = r.secs
    out["download_mibs"] = size_mb / r.secs if r.ok else 0
    out["roundtrip_sha_matches"] = r.ok and dst.exists() and sha256_file(dst) == want
    for p in (src, dst):
        try:
            p.unlink()
        except OSError:
            pass
    aenv.sh(sid, "rm -f /root/bulk.bin", timeout=60)
    return out


# ------------------------------------------------------------------ variants
V_OFF = Variant("off")
V_VS_I = Variant("vsock_instr", vsock=True, proxy_envd=True, tools_v2=True, instr=True,
                 extra_vsock={"host_services_idle_timeout_secs": 10})
V_LOWNODE_I = Variant("vsock_lownode_instr", vsock=True, proxy_envd=True, tools_v2=True, instr=True,
                      extra_vsock={"max_node_guest_connections": 200})
V_TCP_S = Variant("devtcp_stock", vsock=True, proxy_envd=False, tools_v2=True)
V_VS_S = Variant("vsock_stock", vsock=True, proxy_envd=True, tools_v2=True)
# Stock server plus the product forwarder (PR 3/4). The targets are host Unix
# sockets inside the container; the scenario starts the git one and creates a
# regular file at the cache path to prove non-socket targets are refused.
V_FWD = Variant("vsock_forward", vsock=True, proxy_envd=True, tools_v2=True,
                forward={"git": "/state/hostsvc/git.sock", "cache": "/state/hostsvc/cache.bin"})
# Greenfield required mode: the host gate must accept a snapshot captured with
# the relay and the supported kernel, and the positive S1 arm must still pass.
V_VS_REQ = Variant("vsock_required", vsock=True, proxy_envd=True, tools_v2=True, instr=True,
                   extra_vsock={"required": True, "host_services_idle_timeout_secs": 10})


def ensure_old(w):
    """Template built while the flag is off, with the default tools drive (the 'old snapshot')."""
    if "old" in w.templates:
        return w.templates["old"]
    prev = w.variant
    w.use(V_OFF)
    snap, _, _ = w.build_template("e2e-old-%d" % int(time.time()))
    w.templates["old"] = snap
    if prev is not None and prev.name != V_OFF.name:
        w.use(prev)
    return snap


def ensure_new(w):
    """Template cold-booted with the device (any server variant with vsock.enabled=true)."""
    if "new" in w.templates:
        return w.templates["new"]
    if not w.variant.vsock:
        prev = w.variant
        w.use(V_VS_I)
    else:
        prev = None
    snap, _, _ = w.build_template("e2e-new-%d" % int(time.time()))
    w.templates["new"] = snap
    if prev is not None:
        w.use(prev)
    return snap
