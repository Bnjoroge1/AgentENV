"""Infrastructure inside the privileged container: registry, server, API, CLI, PTY, metrics."""
import atexit
import fcntl
import hashlib
import json
import os
import re
import select
import shutil
import signal
import struct
import subprocess
import termios
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

from .core import RAW, Res, log, sh, strip_ansi, wait_until

STATE = Path("/state")
DEPS = Path("/deps")
ASSETS = Path("/assets")
BIN = Path("/bin-e2e")
FCWORK = STATE / "fcwork"
API_PORT = int(os.environ.get("E2E_API_PORT", "18080"))
API_BASE = "http://127.0.0.1:%d" % API_PORT
REGISTRY_PORT = 15000
BASE_IMAGE = "127.0.0.1:%d/library/ubuntu:24.04" % REGISTRY_PORT
API_KEY = "e2e" + os.urandom(24).hex()
# The deps tree tracks the manifest's regctl pin, so do not hardcode its version.
REGCTL = next(iter(sorted((DEPS / "regctl").glob("*/regctl"))), DEPS / "regctl" / "regctl")
REGCTL_CONFIG = STATE / "regctl" / "config.json"
TOOLS_V2 = os.environ.get("E2E_TOOLS_VERSION", "0.1.0-vsock.2")
FC_VERSION = os.environ.get("E2E_FC_VERSION", "1.15.1-patch-v1")
KERNEL = os.environ.get("E2E_KERNEL", "default")
# The 6.1.175 kernels this harness was written against are no longer in the
# node deps tree; the supported guest kernel is 6.18.0-preloop3. The image is
# passed explicitly for both --kernel arms so the tree's manifest pin is never
# used to download anything.
KERNEL_VERSION = os.environ.get("E2E_KERNEL_DIR", "6.18.0-preloop3")
KERNEL_IMAGE = DEPS / "kernel" / KERNEL_VERSION / "vmlinux.bin"
_FC_SHA256 = {}


def firecracker_sha256(path):
    """Digest the executable once per variant: the runtime registry requires it."""
    key = str(path)
    if key not in _FC_SHA256:
        digest = hashlib.sha256()
        with open(key, "rb") as handle:
            for chunk in iter(lambda: handle.read(1 << 20), b""):
                digest.update(chunk)
        _FC_SHA256[key] = digest.hexdigest()
    return _FC_SHA256[key]


# ------------------------------------------------------------------ registry
class Registry:
    def __init__(self):
        self.proc = None

    def start(self):
        d = STATE / "registry"
        (d / "data").mkdir(parents=True, exist_ok=True)
        (STATE / "regctl").mkdir(parents=True, exist_ok=True)
        cfg = d / "config.yml"
        cfg.write_text(
            "version: 0.1\nlog:\n  level: info\nstorage:\n  filesystem:\n    rootdirectory: %s\n"
            "  delete:\n    enabled: true\nhttp:\n  addr: 127.0.0.1:%d\n" % (d / "data", REGISTRY_PORT))
        self.proc = subprocess.Popen([str(ASSETS / "registry"), "serve", str(cfg)],
                                     stdout=open(RAW / "registry.log", "ab"), stderr=subprocess.STDOUT)
        if not wait_until(lambda: sh(["curl", "-fsS", "--max-time", "2", "http://127.0.0.1:%d/v2/" % REGISTRY_PORT]).ok, 30):
            raise RuntimeError("local registry did not come up")
        env = dict(os.environ, REGCTL_CONFIG=str(REGCTL_CONFIG))
        r = sh([str(REGCTL), "registry", "set", "127.0.0.1:%d" % REGISTRY_PORT, "--tls", "disabled", "--skip-check"], env=env)
        if not r.ok:
            raise RuntimeError("regctl registry set failed: " + r.brief())
        seed = STATE / "seed-oci"
        if not seed.exists():
            shutil.copytree(ASSETS / "seed-oci", seed)
        r = sh([str(REGCTL), "image", "copy", "ocidir://%s:ubuntu" % seed, BASE_IMAGE], env=env, timeout=300)
        if not r.ok:
            raise RuntimeError("seeding ubuntu:24.04 failed: " + r.brief())
        log("registry up, seeded %s" % BASE_IMAGE)

    def stop(self):
        if self.proc and self.proc.poll() is None:
            self.proc.terminate()
            try:
                self.proc.wait(10)
            except subprocess.TimeoutExpired:
                self.proc.kill()


# -------------------------------------------------------------------- config
class Variant:
    """One server configuration."""

    def __init__(self, name, vsock=False, proxy_envd=False, tools_v2=False, instr=False, extra_vsock=None,
                 pool=False, fc=None, kernel=None, forward=None):
        self.name, self.vsock, self.proxy_envd, self.tools_v2 = name, vsock, proxy_envd, tools_v2
        self.instr, self.extra_vsock, self.pool = instr, extra_vsock or {}, pool
        self.forward = forward or {}
        self.fc, self.kernel = fc or FC_VERSION, kernel or KERNEL

    def toml(self):
        fc_bin = DEPS / "firecracker" / self.fc / "firecracker"
        t = []
        t.append('home_path = "%s"\nruntime_path = "%s"\ndeps_path = "%s"\nvirtualization_mode = "kvm"\n' % (
            STATE / "home", STATE / "run", DEPS))
        t.append('[firecracker]\nversion = "%s"\nruntime_id = "%s"\nbinary_path = "%s"\nwork_dir = "%s"\n' % (self.fc, self.fc, fc_bin, FCWORK))
        # A custom binary_path now requires an immutable runtime entry carrying
        # the executable digest; without it the server refuses to start.
        t.append('[firecracker.runtimes."%s"]\nbinary_path = "%s"\nsha256 = "%s"\n' % (
            self.fc, fc_bin, firecracker_sha256(fc_bin)))
        # Always pin the kernel explicitly: the harness's default arm used to
        # rely on the tree's deps manifest, which still names 6.1.175.
        t.append('[kernel]\nversion = "%s"\nimage_path = "%s"\n' % (KERNEL_VERSION, KERNEL_IMAGE))
        # Every variant uses the staged drive: the container has no network, so
        # the manifest's ghcr tools release can never be pulled. The vsock drive
        # is also the only one whose envd matches this tree's client.
        t.append('[tools]\nversion = "%s"\ndrive_path = "%s"\n' % (TOOLS_V2, ASSETS / ("tools-%s.ext4" % TOOLS_V2)))
        v = {"enabled": str(self.vsock).lower(), "proxy_envd": str(self.proxy_envd).lower()}
        v.update({k: str(x).lower() if isinstance(x, bool) else x for k, x in self.extra_vsock.items()})
        t.append("[vsock]\n" + "".join("%s = %s\n" % kv for kv in v.items()))
        if self.forward:
            t.append("[vsock.forward]\n" + "".join('%s = "%s"\n' % kv for kv in self.forward.items()))
        t.append('[orchestrator]\ndefault_sandbox_timeout_secs = 3600\nauto_evict_interval_ms = 1000\n')
        t.append('[snapshot]\np2p_enabled = false\n')
        t.append('[observability]\nenabled = false\n')
        t.append('[sandbox_proxy]\ndomains = []\n')
        if self.pool:
            t.append('[pool]\nlow_watermark = 2\nhigh_watermark = 4\n')
        else:
            t.append('[pool]\nlow_watermark = 0\nhigh_watermark = 0\n[pool.network]\nmaintenance_enabled = false\n'
                     '[pool.block]\nenabled = false\nstartup_prewarm = false\n'
                     '[pool.firecracker]\nenabled = false\nstartup_prewarm = false\n')
        t.append('[ublk]\ndaemon_binary_path = "%s"\ndaemon_metrics_listen_addr = ""\n' % (BIN / "uvm-ublk-daemon"))
        return "\n".join(t)


class Metrics:
    _line = re.compile(r'^([a-zA-Z_:][a-zA-Z0-9_:]*)(\{[^}]*\})?\s+([-+0-9.eE]+|NaN|\+Inf)\s*$')

    def __init__(self, text):
        self.text = text
        self.samples = []
        for ln in text.splitlines():
            if ln.startswith("#"):
                continue
            m = self._line.match(ln)
            if not m:
                continue
            labels = dict(re.findall(r'(\w+)="((?:[^"\\]|\\.)*)"', m.group(2) or ""))
            try:
                self.samples.append((m.group(1), labels, float(m.group(3))))
            except ValueError:
                pass

    def sum(self, name, **labels):
        return sum(v for n, l, v in self.samples
                   if n == name and all(l.get(k) == x for k, x in labels.items()))

    def has(self, name):
        return any(n == name for n, _, _ in self.samples)

    def vsock_lines(self):
        return "\n".join(l for l in self.text.splitlines() if "vsock" in l and not l.startswith("#"))


# -------------------------------------------------------------------- server
class Server:
    def __init__(self, variant):
        self.variant = variant
        self.proc = None
        self.log_path = RAW / ("server-%s-%d.log" % (variant.name, int(time.time())))
        self.t_start = None

    @property
    def binary(self):
        return BIN / ("vsock_e2e_server" if self.variant.instr else "server")

    def start(self, timeout=240):
        cfg = STATE / ("config-%s.toml" % self.variant.name)
        cfg.write_text(self.variant.toml())
        shutil.copy(cfg, RAW / cfg.name)
        env = dict(
            os.environ, AENV_CONFIG_PATH=str(cfg), AENV_HOME_PATH=str(STATE / "home"),
            AENV_RUNTIME_PATH=str(STATE / "run"), AENV_DEPS_PATH=str(DEPS), AENV_API_KEY=API_KEY,
            API_ADDR="127.0.0.1:%d" % API_PORT, REGCTL_CONFIG=str(REGCTL_CONFIG),
            RUST_LOG=os.environ.get("E2E_RUST_LOG", "info"), LC_ALL="C", NO_COLOR="1")
        for d in ("home", "run", "fcwork"):
            (STATE / d).mkdir(parents=True, exist_ok=True)
        self.t_start = time.monotonic()
        self.proc = subprocess.Popen([str(self.binary), "--config", str(cfg)], env=env,
                                     stdout=open(self.log_path, "ab"), stderr=subprocess.STDOUT,
                                     start_new_session=True)
        ok = wait_until(lambda: self.proc.poll() is not None or self._healthy(), timeout, 0.5)
        if not ok or self.proc.poll() is not None:
            tail = self.log_path.read_text(errors="replace")[-3000:]
            raise RuntimeError("server %s did not become healthy:\n%s" % (self.variant.name, tail))
        log("server %s up pid=%d in %.1fs (binary %s)" % (self.variant.name, self.proc.pid,
                                                             time.monotonic() - self.t_start, self.binary.name))

    def _healthy(self):
        return sh(["curl", "-fsS", "--max-time", "2", API_BASE + "/health"]).ok

    @property
    def pid(self):
        return self.proc.pid

    def alive(self):
        return self.proc is not None and self.proc.poll() is None

    def stop(self, sig=signal.SIGTERM, timeout=90):
        if not self.proc or self.proc.poll() is not None:
            return
        log("stopping server %s (%s)" % (self.variant.name, signal.Signals(sig).name))
        self.proc.send_signal(sig)
        try:
            self.proc.wait(timeout)
        except subprocess.TimeoutExpired:
            log("server did not exit; SIGKILL")
            self.proc.kill()
            self.proc.wait(30)

    # ---- introspection
    def fd_count(self):
        return len(os.listdir("/proc/%d/fd" % self.pid))

    def thread_count(self):
        return len(os.listdir("/proc/%d/task" % self.pid))

    def socket_fd_count(self):
        n = 0
        base = "/proc/%d/fd" % self.pid
        for f in os.listdir(base):
            try:
                if os.readlink(os.path.join(base, f)).startswith("socket:"):
                    n += 1
            except OSError:
                pass
        return n

    def log_text(self, offset=0):
        with open(self.log_path, "rb") as f:
            f.seek(offset)
            return strip_ansi(f.read().decode(errors="replace"))

    def log_size(self):
        return self.log_path.stat().st_size

    def endpoint_binds(self):
        """[(sandbox_id, endpoint_id, uds_path)] for every 'vsock endpoint bound' line."""
        out = []
        for ln in self.log_text().splitlines():
            if "vsock endpoint bound" not in ln:
                continue
            sid = re.search(r"sandbox_id=([0-9a-fA-F-]+)", ln)
            ep = re.search(r"endpoint=(\d+)", ln)
            up = re.search(r"uds_path=(\S+)", ln)
            if sid and up:
                out.append((sid.group(1), int(ep.group(1)) if ep else -1, up.group(1)))
        return out

    def metrics(self):
        req = urllib.request.Request(API_BASE + "/metrics", headers={"X-API-Key": API_KEY})
        try:
            with urllib.request.urlopen(req, timeout=10) as r:
                return Metrics(r.read().decode(errors="replace"))
        except urllib.error.HTTPError as e:
            raise RuntimeError("/metrics -> HTTP %d %s" % (e.code, e.read()[:200]))


# ----------------------------------------------------------------------- API
class ApiError(Exception):
    def __init__(self, code, body):
        super().__init__("HTTP %s: %s" % (code, str(body)[:500]))
        self.code, self.body = code, body


class Api:
    def __init__(self, base=API_BASE, key=API_KEY):
        self.base, self.key = base, key

    def req(self, method, path, body=None, timeout=300, ok=(200, 201, 202, 204)):
        data = json.dumps(body).encode() if body is not None else None
        r = urllib.request.Request(self.base + path, data=data, method=method,
                                   headers={"X-API-Key": self.key, "Content-Type": "application/json"})
        try:
            with urllib.request.urlopen(r, timeout=timeout) as resp:
                raw = resp.read()
                code = resp.status
        except urllib.error.HTTPError as e:
            raw, code = e.read(), e.code
        try:
            parsed = json.loads(raw) if raw else None
        except ValueError:
            parsed = raw.decode(errors="replace")
        if code not in ok:
            raise ApiError(code, parsed)
        return code, parsed

    def create_cold(self, image=BASE_IMAGE, mem=512, cpus=2, timeout=3600, disk=None):
        body = {"image": image, "timeout": timeout, "secure": True, "cpuCount": cpus, "memoryMB": mem}
        if disk:
            body["diskSizeMB"] = disk
        _, b = self.req("POST", "/sandboxes-cold", body, timeout=600)
        return b["sandboxID"]

    def create(self, template, timeout=3600):
        _, b = self.req("POST", "/sandboxes", {"templateID": template, "timeout": timeout, "secure": True}, timeout=300)
        return b["sandboxID"]

    def get(self, sid):
        try:
            return self.req("GET", "/sandboxes/%s" % sid)[1]
        except ApiError as e:
            if e.code == 404:
                return None
            raise

    def state(self, sid):
        d = self.get(sid)
        return d and d.get("state")

    def snapshot(self, sid, name=None):
        _, b = self.req("POST", "/sandboxes/%s/snapshots" % sid, {"name": name} if name else {}, timeout=600)
        return self.wait_snapshot_ready(b["snapshotID"])

    def snapshot_status(self, snap):
        return self.req("GET", "/snapshots/%s" % snap)[1] or {}

    def wait_snapshot_ready(self, snap, timeout=600):
        """Publication is asynchronous: poll until the snapshot is launchable."""
        deadline = time.monotonic() + timeout
        while True:
            info = self.snapshot_status(snap)
            status = info.get("status")
            if status == "ready":
                return snap
            if status == "failed":
                raise ApiError(500, "snapshot %s failed to publish: %s" % (snap, info.get("error")))
            if time.monotonic() >= deadline:
                raise ApiError(500, "snapshot %s still %r after %ss" % (snap, status, timeout))
            time.sleep(0.5)

    def fork(self, sid, count=1, timeout=3600):
        _, b = self.req("POST", "/sandboxes/%s/fork" % sid, {"count": count, "timeout": timeout}, timeout=600)
        return b

    def pause(self, sid):
        return self.req("POST", "/sandboxes/%s/pause" % sid, timeout=300)

    def resume(self, sid, timeout=3600):
        return self.req("POST", "/sandboxes/%s/connect" % sid, {"timeout": timeout}, timeout=300)

    def delete(self, sid):
        try:
            self.req("DELETE", "/sandboxes/%s" % sid, timeout=120)
        except ApiError as e:
            if e.code != 404:
                raise

    def list(self):
        return self.req("GET", "/v2/sandboxes")[1] or []

    def delete_snapshot(self, tid):
        try:
            self.req("DELETE", "/templates/%s" % tid)
        except ApiError:
            pass


# ----------------------------------------------------------------------- CLI
class Aenv:
    def __init__(self, base=API_BASE, key=API_KEY):
        self.home = STATE / "cli-home"
        cfgdir = self.home / "xdg" / "aenv"
        cfgdir.mkdir(parents=True, exist_ok=True)
        (cfgdir / "credentials").write_text('url = "%s"\napi_key = "%s"\n' % (base, key))
        os.chmod(cfgdir / "credentials", 0o600)
        self.env = dict(os.environ, HOME=str(self.home), XDG_CONFIG_HOME=str(self.home / "xdg"), NO_COLOR="1",
                        TERM="xterm")
        self.bin = str(BIN / "aenv")

    def exec_argv(self, sid, argv):
        return [self.bin, "exec", sid, "--"] + list(argv)

    def exec(self, sid, *argv, timeout=60):
        return sh(self.exec_argv(sid, argv), timeout=timeout, env=self.env)

    def sh(self, sid, script, timeout=60):
        return self.exec(sid, "sh", "-c", script, timeout=timeout)

    def popen_exec(self, sid, *argv, stdout=subprocess.PIPE, stderr=subprocess.PIPE):
        return subprocess.Popen(self.exec_argv(sid, argv), env=self.env, stdin=subprocess.DEVNULL,
                                stdout=stdout, stderr=stderr, start_new_session=True)

    def upload(self, sid, local, remote, timeout=600):
        return sh([self.bin, "upload", sid, str(local), remote], timeout=timeout, env=self.env)

    def download(self, sid, remote, local, timeout=600):
        return sh([self.bin, "download", "--force", sid, remote, str(local)], timeout=timeout, env=self.env)

    def pause(self, sid):
        return sh([self.bin, "pause", sid], env=self.env, timeout=120)

    def resume(self, sid):
        return sh([self.bin, "resume", sid], env=self.env, timeout=180)

    def connect(self, sid, rows=24, cols=80):
        return PtySession([self.bin, "connect", sid], self.env, rows, cols)


class PtySession:
    """Drives an interactive program through a real pseudo-terminal."""

    def __init__(self, argv, env, rows=24, cols=80):
        master, slave = os.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, cols, 0, 0))

        def child():
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)

        self.master = master
        self.p = subprocess.Popen(argv, stdin=slave, stdout=slave, stderr=slave, env=env,
                                  start_new_session=True, preexec_fn=child, close_fds=True)
        os.close(slave)
        self.buf = ""
        self.cursor = 0
        self.cv = threading.Condition()
        self.closed = False
        self.t0 = time.monotonic()
        self.t = threading.Thread(target=self._reader, daemon=True)
        self.t.start()

    def _reader(self):
        while True:
            try:
                r, _, _ = select.select([self.master], [], [], 0.5)
                if not r:
                    if self.p.poll() is not None:
                        break
                    continue
                d = os.read(self.master, 65536)
                if not d:
                    break
            except OSError:
                break
            with self.cv:
                self.buf += d.decode(errors="replace")
                self.cv.notify_all()
        with self.cv:
            self.closed = True
            self.cv.notify_all()

    def alive(self):
        return self.p.poll() is None

    def send(self, s):
        os.write(self.master, s.encode())

    def expect(self, pattern, timeout=15):
        rx = re.compile(pattern)
        end = time.monotonic() + timeout
        with self.cv:
            while True:
                m = rx.search(self.buf, self.cursor)
                if m:
                    self.cursor = m.end()
                    return m
                left = end - time.monotonic()
                if left <= 0 or self.closed:
                    return None
                self.cv.wait(min(left, 0.5))

    def run(self, cmd, marker, timeout=15):
        """Send `cmd`, then wait for the unique, computed `marker` regex to show up in the output."""
        self.send(cmd + "\n")
        return self.expect(marker, timeout)

    def tail(self, n=800):
        return strip_ansi(self.buf[-n:])

    def close(self):
        try:
            if self.alive():
                self.send("exit\n")
                try:
                    self.p.wait(5)
                except subprocess.TimeoutExpired:
                    pass
            if self.alive():
                os.killpg(self.p.pid, signal.SIGTERM)
                try:
                    self.p.wait(5)
                except subprocess.TimeoutExpired:
                    os.killpg(self.p.pid, signal.SIGKILL)
        except (ProcessLookupError, OSError):
            pass
        try:
            os.close(self.master)
        except OSError:
            pass


# ------------------------------------------------------------ host introspection
def fc_procs():
    """[(pid, cwd)] of Firecracker processes in this container."""
    out = []
    for p in os.listdir("/proc"):
        if not p.isdigit():
            continue
        try:
            cmd = open("/proc/%s/cmdline" % p, "rb").read().split(b"\0")[0].decode(errors="replace")
            if os.path.basename(cmd) != "firecracker":
                continue
            out.append((int(p), os.readlink("/proc/%s/cwd" % p)))
        except OSError:
            pass
    return out


def vsock_files():
    """Every vsock.sock* path under the Firecracker work root: [(path, inode, mode)]."""
    out = []
    if not FCWORK.exists():
        return out
    for d in FCWORK.iterdir():
        try:
            for f in d.iterdir():
                if f.name.startswith("vsock.sock"):
                    st = f.lstat()
                    out.append((str(f), st.st_ino, oct(st.st_mode)))
        except OSError:
            pass
    return sorted(out)


def netns_mounts():
    return [l.split()[1] for l in open("/proc/mounts") if "/netns/" in l.split()[1]] if os.path.exists("/proc/mounts") else []


def veth_count():
    r = sh("ip -o link | grep -c 'veth-' || true", timeout=10)
    return int(r.out.strip() or 0)


def disk_free_gb():
    st = os.statvfs("/state")
    return st.f_bavail * st.f_frsize / 2**30


_rules = []  # [(pid, table, chain, spec)]


def drop_tcp(pid, port):
    """Insert a DROP rule for host->guest TCP <port> in the sandbox netns of firecracker pid."""
    spec = ["-p", "tcp", "--dport", str(port), "-m", "comment", "--comment", "vsock-e2e", "-j", "DROP"]
    r = sh(["nsenter", "-t", str(pid), "-n", "iptables", "-t", "raw", "-I", "PREROUTING", "1"] + spec, timeout=20)
    table, chain = "raw", "PREROUTING"
    if not r.ok:
        r = sh(["nsenter", "-t", str(pid), "-n", "iptables", "-t", "filter", "-I", "FORWARD", "1"] + spec, timeout=20)
        table, chain = "filter", "FORWARD"
    if not r.ok:
        raise RuntimeError("could not install DROP rule: " + r.brief())
    _rules.append((pid, table, chain, spec))
    return (pid, table, chain, spec)


def rule_packets(rule):
    pid, table, chain, spec = rule
    r = sh(["nsenter", "-t", str(pid), "-n", "iptables", "-t", table, "-L", chain, "-v", "-n", "-x"], timeout=20)
    for ln in r.out.splitlines():
        if "vsock-e2e" in ln:
            return int(ln.split()[0]), ln
    return None, r.out


def undrop(rule):
    pid, table, chain, spec = rule
    # The namespace disappears with its sandbox; a failed delete after that is fine.
    sh(["nsenter", "-t", str(pid), "-n", "iptables", "-t", table, "-D", chain] + spec, timeout=20)
    if rule in _rules:
        _rules.remove(rule)


def cleanup_rules():
    for rule in list(_rules):
        try:
            undrop(rule)
        except Exception:
            pass


atexit.register(cleanup_rules)


def work_dir_of(server, sid):
    """Firecracker work dir of sandbox `sid` (from the broker's bind log), newest bind wins."""
    best = None
    for s, ep, up in server.endpoint_binds():
        if s == sid:
            best = os.path.dirname(up)
    return best


def fc_pid_of(workdir):
    for pid, cwd in fc_procs():
        if cwd == workdir:
            return pid
    return None


def helper_install(aenv, sid):
    r = aenv.upload(sid, ASSETS / "vsockhelper", "/tmp/vsockhelper")
    if not r.ok:
        raise RuntimeError("upload helper: " + r.brief())
    r = aenv.sh(sid, "chmod +x /tmp/vsockhelper && /tmp/vsockhelper ports >/dev/null 2>&1; echo installed")
    if "installed" not in r.out:
        raise RuntimeError("helper not runnable: " + r.brief())


def helper_json(aenv, sid, args, timeout=120):
    r = aenv.sh(sid, "/tmp/vsockhelper " + args, timeout=timeout)
    line = [l for l in r.out.splitlines() if l.startswith("{")]
    if not line:
        return {"error": r.brief(500)}
    try:
        return json.loads(line[-1])
    except ValueError:
        return {"error": "bad json: " + line[-1][:300]}
