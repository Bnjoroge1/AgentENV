#!/usr/bin/env bash
# Runtime coexistence E2E on a Linux/KVM host. Two real Firecracker executables
# run side by side behind one AgentENV node, driven only through the HTTP API and
# the aenv CLI. For every guest the disk and memory markers are compared, and the
# SHA-256 of the executable each Firecracker process runs is read from
# /proc/<pid>/exe. All state lives under AENV_TEST_STATE_DIR; nothing else is
# touched.
set -Eeuo pipefail
exec python3 - "$@" <<'PY'
import hashlib
import http.client
import json
import os
import platform
import shutil
import signal
import socket
import subprocess
import sys
import tempfile
import time
import tomllib
import urllib.error
import urllib.request
from pathlib import Path

OLD_BUILD = '1.15.1-patch-v1'
NEW_BUILD = 'v1.17.0-preloop.1'
OLD_SHA256 = os.environ.get(
    'AENV_TEST_FIRECRACKER_OLD_SHA256',
    '280fda256adc3093d9e14d8291b77eb3b8bab33f734a7fb96f0ab048a8aa6f51')
NEW_SHA256 = os.environ.get(
    'AENV_TEST_FIRECRACKER_NEW_SHA256',
    '7273833e90ff5a0fead7ad5d6f27d63f92a963c3ef4b422f89772a0a64a36dcf')
RUNTIME_IMAGE = os.environ.get('AENV_TEST_RUNTIME_IMAGE', 'ubuntu:24.04')

CONFIG_TEMPLATE = '''home_path = {home}
runtime_path = {run}
deps_path = {deps}
virtualization_mode = "kvm"

[firecracker]
{default_lines}log_level = "Info"
{legacy_line}
{registry}[drive]
enabled = false

[snapshot]
repository_backend = "posix_fs"
p2p_enabled = false
local_cache_path = {cache}

[snapshot.memory_startup_pack]
enabled = false

[backend.posix_fs]
snapshot_store = {repo}

[orchestrator]
persisted_sandbox_store_path = {paused}

[pool]
low_watermark = 1
high_watermark = 2

[pool.firecracker]
enabled = {flag}
startup_prewarm = {flag}

[pool.block]
enabled = false
startup_prewarm = false

[memory_snapshot.background_download]
enable = false

[observability]
enabled = false

[sandbox_proxy]
domains = []

[ublk]
daemon_binary_path = {daemon}
daemon_metrics_listen_addr = ""
'''


class Failure(Exception):
    """A broken invariant; the message is the diagnosis."""


class GuestFailure(Failure):
    pass


def require(condition, message):
    if not condition:
        raise Failure(message)


def sha256_file(path):
    with open(path, 'rb') as handle:
        return hashlib.file_digest(handle, 'sha256').hexdigest()


def env_path(name, default=None):
    value = os.environ.get(name) or default
    require(value, f'{name} must be set')
    return Path(value)


def q(value):
    """A TOML basic string for a path or key."""
    return json.dumps(str(value))


def marker(label):
    return f'rc-{label}-{os.urandom(6).hex()}'


def ldb(*args):
    completed = subprocess.run(
        ['ldb', '--ignore_unknown_options', *args],
        capture_output=True, text=True, timeout=120)
    require(completed.returncode == 0,
            f'ldb {args[1]} failed: {(completed.stderr or completed.stdout).strip()}')
    return completed.stdout


def ldb_get(db, key):
    text = ldb(f'--db={db}', 'get', key)
    try:
        return json.loads(text)
    except json.JSONDecodeError as error:
        raise Failure(f'ldb returned a non-JSON record for {key}: {text[:200]!r}') from error


def ldb_put(db, key, value):
    ldb(f'--db={db}', 'put', key, json.dumps(value))


# Every input is checked before any server starts.
old_bin = env_path('AENV_TEST_FIRECRACKER_OLD_BINARY').resolve(strict=True)
new_bin = env_path('AENV_TEST_FIRECRACKER_NEW_BINARY').resolve(strict=True)
deps = env_path('AENV_TEST_DEPS_PATH').resolve(strict=True)
build = env_path(
    'AENV_TEST_BUILD_DIR',
    default=str(Path(os.environ.get('CARGO_TARGET_DIR', 'target'))
                / os.environ.get('PROFILE', 'debug')),
).resolve(strict=True)
state_root = env_path(
    'AENV_TEST_STATE_DIR',
    default=str(Path(tempfile.gettempdir()) / 'aenv-runtime-coexistence'),
).resolve()
require(sha256_file(old_bin) == OLD_SHA256,
        f'baseline executable digest {sha256_file(old_bin)} is not the deployed '
        f'{OLD_BUILD} build ({OLD_SHA256})')
require(sha256_file(new_bin) == NEW_SHA256,
        f'upgrade executable digest {sha256_file(new_bin)} is not {NEW_BUILD} ({NEW_SHA256})')
require(OLD_SHA256 != NEW_SHA256, 'the two runtimes must be distinct executables')

# The bundled release is whatever the code under test pins, not a constant: the
# manifest is the under-test source's config/deps_manifest.toml, never the
# trusted base's, because a pull request can change the pin.
manifest_path = env_path('AENV_TEST_DEPS_MANIFEST').resolve(strict=True)
arch = platform.machine()
kvm_release = tomllib.loads(manifest_path.read_text())['firecracker']['kvm']
BUNDLED_BUILD = kvm_release['version']
pins = kvm_release.get('executable_sha256', {})
require(isinstance(pins, dict),
        f'{manifest_path}: [firecracker.kvm].executable_sha256 must be a table keyed by architecture')
BUNDLED_SHA256 = str(pins.get(arch, '')).strip().lower()
require(BUNDLED_SHA256,
        f'{manifest_path} pins no executable_sha256 for {arch}; the managed default cannot run')
if BUNDLED_BUILD == NEW_BUILD:
    require(BUNDLED_SHA256 == NEW_SHA256,
            f'the bundled {NEW_BUILD} pin {BUNDLED_SHA256} differs from NEW_SHA256 {NEW_SHA256}; change them together')
managed_bin = deps / 'firecracker' / BUNDLED_BUILD / 'firecracker'
require(managed_bin.is_file(),
        f'the managed install {managed_bin} is missing; --setup-only must install the bundled release')
require(sha256_file(managed_bin) == BUNDLED_SHA256,
        f'the managed install {managed_bin} does not match its pin {BUNDLED_SHA256}')

for name in ('server', 'aenv', 'uvm-ublk-daemon'):
    require(os.access(build / name, os.X_OK), f'missing build artifact {build / name}')
require(os.path.exists('/dev/kvm') and os.path.exists('/dev/ublk-control'),
        'Linux KVM and /dev/ublk-control are required')
require(shutil.which('ldb') is not None,
        'ldb (rocksdb-tools) is required to edit isolated paused-record metadata')

state_root.mkdir(parents=True, exist_ok=True)
state = Path(tempfile.mkdtemp(prefix='rc-', dir=state_root)).resolve()
home = state / 'home'
run = state / 'run'
repo = state / 'repository'
paused_store = state / 'paused'
cli_config = state / 'cli'
cli_home = state / 'cli-home'
for directory in (home, run, paused_store, cli_config / 'aenv',
                  cli_home / '.config' / 'aenv'):
    directory.mkdir(parents=True, exist_ok=True)

api_key = 'rc-' + os.urandom(16).hex()
with socket.socket() as probe:
    probe.bind(('127.0.0.1', 0))
    api_port = probe.getsockname()[1]
base_url = f'http://127.0.0.1:{api_port}'
for directory in (cli_config / 'aenv', cli_home / '.config' / 'aenv'):
    credentials = directory / 'credentials'
    credentials.write_text(f'url = "{base_url}"\napi_key = "{api_key}"\n')
    os.chmod(credentials, 0o600)

child_env = dict(os.environ)
for name in ('AENV_CONFIG_PATH', 'AENV_VIRTUALIZATION_MODE'):
    child_env.pop(name, None)
child_env.update({
    'AENV_HOME_PATH': str(home),
    'AENV_RUNTIME_PATH': str(run),
    'AENV_DEPS_PATH': str(deps),
    'AENV_API_KEY': api_key,
    'AENV_UBLK_DAEMON_BINARY_PATH': str(build / 'uvm-ublk-daemon'),
    'API_ADDR': f'127.0.0.1:{api_port}',
    'XDG_CONFIG_HOME': str(cli_config),
    'HOME': str(cli_home),
    'RUST_LOG': 'info,agentenv=debug',
})


def process_state(pid):
    try:
        return (Path('/proc') / str(pid) / 'stat').read_text().rsplit(')', 1)[1].split()[0]
    except (OSError, IndexError):
        return None


def run_owned(pid):
    """Only this run's Firecracker work directories and environment are reaped."""
    proc = Path('/proc') / str(pid)
    try:
        if (proc / 'cwd').resolve(strict=True).is_relative_to(home / 'firecracker-work'):
            return True
    except OSError:
        pass
    try:
        return f'AENV_HOME_PATH={home}'.encode() in (proc / 'environ').read_bytes().split(b'\0')
    except OSError:
        return False


def reap_run_processes():
    pids = []
    for entry in Path('/proc').iterdir():
        if entry.name.isdigit() and int(entry.name) != os.getpid() and run_owned(int(entry.name)):
            pids.append(int(entry.name))
    for pid in pids:
        try:
            os.kill(pid, signal.SIGKILL)
        except OSError:
            pass
    deadline = time.monotonic() + 60
    while pids and time.monotonic() < deadline:
        pids = [pid for pid in pids if process_state(pid) not in (None, 'Z')]
        if pids:
            time.sleep(0.2)


class UnixHTTP(http.client.HTTPConnection):
    def __init__(self, socket_path):
        super().__init__('localhost', timeout=5)
        self.socket_path = socket_path

    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(5)
        self.sock.connect(self.socket_path)


def firecracker_processes():
    """pid -> {'sandbox': MMDS instance id or None, 'sha256': executable digest}."""
    found = {}
    for entry in Path('/proc').iterdir():
        if not entry.name.isdigit():
            continue
        try:
            cwd = (entry / 'cwd').resolve(strict=True)
            if not cwd.is_relative_to(home / 'firecracker-work'):
                continue
            argv = (entry / 'cmdline').read_bytes().split(b'\0')
            if b'--api-sock' not in argv:
                continue
            raw = os.fsdecode(argv[argv.index(b'--api-sock') + 1])
            api_sock = Path(raw) if os.path.isabs(raw) else cwd / raw
            client = UnixHTTP(str(api_sock))
            try:
                client.request('GET', '/mmds')
                response = client.getresponse()
                status, body = response.status, response.read()
            finally:
                client.close()
            metadata = json.loads(body) if status == 200 and body else {}
            if not isinstance(metadata, dict):
                metadata = {}
            found[int(entry.name)] = {
                'sandbox': metadata.get('instanceID'),
                'sha256': sha256_file(entry / 'exe'),
            }
        except (OSError, ValueError, IndexError, http.client.HTTPException):
            continue
    return found


class Node:
    """One AgentENV server at a time, driven only through its public API."""

    def __init__(self):
        self.server = None
        self.log_path = None
        self.generation = 0
        self.live = set()
        self.events = []

    def log_text(self):
        return self.log_path.read_text(errors='replace') if self.log_path else ''

    def log_tail(self):
        return self.log_text()[-8192:].replace(api_key, '<redacted>')

    def adoptions(self):
        return self.log_text().count('using warm firecracker from pool')

    def adopted_since(self, before):
        return self.adoptions() - before

    def start(self, default, *, pool, old_path=old_bin, old_sha=OLD_SHA256,
              new_path=new_bin, new_sha=NEW_SHA256, legacy=None, managed=False):
        """Start a server. `managed` omits binary_path and runtime_id, and omits
        the registry entry for the bundled build, so the default is the managed
        install pinned by the code under test's manifest."""
        self.stop()
        selected = old_bin if default == OLD_BUILD else new_bin
        default_lines = '' if managed else (
            f'binary_path = {q(selected)}\nruntime_id = {q(default)}\n')
        entries = []
        if not managed or OLD_BUILD != BUNDLED_BUILD:
            entries.append((OLD_BUILD, old_path, old_sha))
        if not managed or NEW_BUILD != BUNDLED_BUILD:
            entries.append((NEW_BUILD, new_path, new_sha))
        registry = ''.join(
            f'[firecracker.runtimes.{q(build_id)}]\nbinary_path = {q(path)}\n'
            f'sha256 = {q(sha)}\n\n'
            for build_id, path, sha in entries)
        legacy_line = f'legacy_runtime_id = {q(legacy)}\n' if legacy else ''
        self.generation += 1
        config_path = state / f'config-{self.generation}.toml'
        config_path.write_text(CONFIG_TEMPLATE.format(
            home=q(home), run=q(run), deps=q(deps),
            default_lines=default_lines, legacy_line=legacy_line, registry=registry,
            cache=q(state / 'snapshot-cache'), repo=q(repo), paused=q(paused_store),
            flag='true' if pool else 'false',
            daemon=q(build / 'uvm-ublk-daemon'),
        ))
        os.chmod(config_path, 0o600)
        self.log_path = state / f'server-{self.generation}.log'
        with open(self.log_path, 'wb') as log:
            self.server = subprocess.Popen(
                [str(build / 'server'), '--config', str(config_path)],
                env=child_env, stdout=log, stderr=subprocess.STDOUT,
                start_new_session=True)
        self.wait_healthy()

    def wait_healthy(self, timeout=300):
        deadline = time.monotonic() + timeout
        while True:
            if self.server.poll() is not None:
                raise Failure(f'server exited with status {self.server.returncode}; '
                              f'log tail:\n{self.log_tail()}')
            try:
                with urllib.request.urlopen(base_url + '/health', timeout=3):
                    return
            except OSError:
                pass
            if time.monotonic() > deadline:
                raise Failure(f'server did not become healthy; log tail:\n{self.log_tail()}')
            time.sleep(0.5)

    def stop(self):
        if self.server is not None:
            if self.server.poll() is None:
                self.server.send_signal(signal.SIGTERM)
                try:
                    self.server.wait(timeout=240)
                except subprocess.TimeoutExpired:
                    self.server.kill()
                    self.server.wait(timeout=30)
            self.server = None
        reap_run_processes()

    def request(self, method, path, body=None):
        data = None if body is None else json.dumps(body).encode()
        headers = {'X-API-Key': api_key, 'Accept': 'application/json'}
        if data is not None:
            headers['Content-Type'] = 'application/json'
        req = urllib.request.Request(base_url + path, data=data, method=method,
                                     headers=headers)
        try:
            with urllib.request.urlopen(req, timeout=900) as response:
                return response.status, response.read()
        except urllib.error.HTTPError as error:
            return error.code, error.read()
        except urllib.error.URLError as error:
            raise Failure(f'{method} {path} did not complete: {error}') from error

    def api(self, method, path, body=None, expected=(200,), record=True):
        status, payload = self.request(method, path, body)
        if record:
            self.events.append({'method': method, 'path': path, 'status': status})
        require(status in expected,
                f'{method} {path} returned HTTP {status}, expected {expected}: '
                f'{payload[:300].decode(errors="replace")}')
        return json.loads(payload) if payload else None

    def refused(self, method, path, body, needles, build_id=None):
        """The request must fail for the stated cause, from this request only.

        A generic 4xx/5xx is not enough: the new log text or the response body
        must name each needle and the build key, and must not show a panic."""
        before = len(self.log_text())
        status, payload = self.request(method, path, body)
        self.events.append({'method': method, 'path': path, 'status': status,
                            'refused': True})
        require(400 <= status < 600, f'{method} {path} must be refused but returned HTTP {status}')
        deadline = time.monotonic() + 30
        while True:
            fresh = self.log_text()[before:] + payload.decode(errors='replace')
            require('panicked' not in fresh,
                    f'{method} {path} crashed the node: {fresh[-500:]}')
            missing = [needle for needle in needles if needle not in fresh]
            if build_id is not None and build_id not in fresh:
                missing.append(build_id)
            if not missing:
                return
            if time.monotonic() > deadline:
                raise Failure(f'refusal of {method} {path} is not actionable; missing {missing}')
            time.sleep(0.5)

    def guest(self, sandbox, script, record=True):
        completed = subprocess.run(
            [str(build / 'aenv'), 'exec', sandbox, '--', 'sh', '-ec', script],
            env=child_env, capture_output=True, text=True, timeout=300)
        if completed.returncode != 0:
            raise GuestFailure(f'{sandbox}: guest command exited {completed.returncode}: '
                               f'{completed.stderr.strip()[-500:]}')
        output = completed.stdout.strip()
        if record:
            self.events.append({'sandbox': sandbox, 'guest': script, 'stdout': output})
        return output

    def ready(self, sandbox, timeout=420):
        deadline = time.monotonic() + timeout
        last = 'never attempted'
        while time.monotonic() < deadline:
            try:
                self.guest(sandbox, 'true', record=False)
                return
            except (GuestFailure, subprocess.TimeoutExpired) as error:
                last = str(error)
                time.sleep(1)
        raise Failure(f'{sandbox} never became ready: {last}')

    def create_cold(self):
        body = {'image': RUNTIME_IMAGE, 'timeout': 1800, 'secure': True, 'autoPause': False}
        sandbox = self.api('POST', '/sandboxes-cold', body, expected=(201,))['sandboxID']
        self.live.add(sandbox)
        self.ready(sandbox)
        return sandbox

    def create_from(self, snapshot):
        body = {'templateID': snapshot, 'timeout': 1800, 'secure': True, 'autoPause': False}
        sandbox = self.api('POST', '/sandboxes', body, expected=(201,))['sandboxID']
        self.live.add(sandbox)
        self.ready(sandbox)
        return sandbox

    def publish(self, sandbox):
        body = {'name': 'rc-' + os.urandom(6).hex()}
        return self.api('POST', f'/sandboxes/{sandbox}/snapshots', body,
                        expected=(201,))['snapshotID']

    def state_of(self, sandbox):
        return self.api('GET', f'/sandboxes/{sandbox}', record=False)['state']

    def wait_state(self, sandbox, wanted, timeout=240):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if self.state_of(sandbox) == wanted:
                return
            time.sleep(0.5)
        raise Failure(f'{sandbox} did not reach state {wanted}')

    def pause(self, sandbox):
        self.api('POST', f'/sandboxes/{sandbox}/pause', {}, expected=(204,))
        self.wait_state(sandbox, 'paused')

    def resume(self, sandbox):
        self.api('POST', f'/sandboxes/{sandbox}/resume', {}, expected=(201,))
        self.ready(sandbox)

    def delete(self, sandbox):
        self.api('DELETE', f'/sandboxes/{sandbox}', expected=(204, 404))
        self.live.discard(sandbox)

    def write_markers(self, sandbox, value):
        self.guest(sandbox,
                   'grep -qs " /dev/shm " /proc/mounts || mount -t tmpfs tmpfs /dev/shm; '
                   f'printf %s {value} > /runtime-coexistence-data; '
                   f'printf %s {value} > /dev/shm/runtime-coexistence-memory; sync')

    def markers(self, sandbox):
        disk = self.guest(sandbox, 'cat /runtime-coexistence-data', record=False)
        memory = self.guest(sandbox, 'cat /dev/shm/runtime-coexistence-memory', record=False)
        return disk, memory

    def runtime_pid(self, sandbox, sha):
        found = [(pid, info) for pid, info in firecracker_processes().items()
                 if info['sandbox'] == sandbox]
        require(len(found) == 1,
                f'{sandbox}: expected exactly one Firecracker process, found {found}')
        pid, info = found[0]
        require(info['sha256'] == sha,
                f'{sandbox}: Firecracker pid {pid} runs executable {info["sha256"]}, expected {sha}')
        self.events.append({'sandbox': sandbox, 'firecrackerPid': pid, 'executableSha256': sha})
        return pid

    def verify(self, sandbox, value, sha):
        pid = self.runtime_pid(sandbox, sha)
        disk, memory = self.markers(sandbox)
        require(disk == value, f'{sandbox}: disk marker is {disk!r}, expected {value!r}')
        require(memory == value, f'{sandbox}: memory marker is {memory!r}, expected {value!r}')
        return pid

    def fork(self, parent, value, sha):
        body = {'count': 1, 'timeout': 600}
        children = self.api('POST', f'/sandboxes/{parent}/fork', body, expected=(201,))
        child = children[0]['sandbox']['sandboxID']
        self.live.add(child)
        self.ready(child)
        self.verify(child, value, sha)
        self.guest(child, 'printf child-only > /runtime-coexistence-data; sync')
        require(self.markers(parent)[0] == value,
                'a fork child write leaked into its parent disk')
        self.delete(child)

    def warm_pids(self, sha, timeout=240):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            pids = {pid for pid, info in firecracker_processes().items()
                    if info['sandbox'] is None and info['sha256'] == sha}
            if pids:
                return pids
            time.sleep(0.5)
        raise Failure(f'no warm Firecracker process running executable {sha} appeared')

    def running_with(self, sha):
        return any(info['sha256'] == sha for info in firecracker_processes().values())

    def strip_pre_identity(self, paused, snapshot):
        """Remove only the optional runtime provenance from real records."""
        require(self.server is None,
                'pre-identity metadata is edited only while the node is stopped')
        manifest_path = (
            repo / 'repository' / 'snapshots' / snapshot / 'firecracker-manifest.json')
        manifest = json.loads(manifest_path.read_text())
        identity = manifest.pop('firecrackerRuntime', None)
        require(identity == {'buildId': OLD_BUILD, 'sha256': OLD_SHA256},
                f'published manifest carries runtime identity {identity}')
        manifest_path.write_text(json.dumps(manifest))
        db = paused_store / 'records.db'
        record = ldb_get(db, paused)
        common = record['state']['common']
        identity = common.pop('firecracker_runtime', None)
        require(identity == {'buildId': OLD_BUILD, 'sha256': OLD_SHA256},
                f'paused record carries runtime identity {identity}')
        # Old records also carried a launch path; only the registry may choose one.
        common['firecracker_binary'] = '/untrusted-legacy-metadata/firecracker'
        ldb_put(db, paused, record)
        require(ldb_get(db, paused) == record,
                'ldb did not round-trip the paused record exactly')
        return Path(record['state']['vm_state_path'])

    def cleanup(self):
        if self.server is not None and self.server.poll() is None:
            for sandbox in sorted(self.live):
                try:
                    self.api('DELETE', f'/sandboxes/{sandbox}', expected=(204, 404),
                             record=False)
                except Failure:
                    pass
        self.stop()


def scenario(node):
    # M. Managed default: the bundled release of the code under test, pinned by
    # its own manifest. No binary_path, no runtime_id, and no registry entry for
    # the bundled build, so resolution uses only the managed install and its pin.
    node.start(BUNDLED_BUILD, pool=False, managed=True)
    managed = node.create_cold()
    node.runtime_pid(managed, BUNDLED_SHA256)
    node.delete(managed)

    # A. Old runtime: capture, fork and pause with the pool disabled.
    node.start(OLD_BUILD, pool=False)
    old = node.create_cold()
    old_value = marker('old')
    node.write_markers(old, old_value)
    old_snapshot = node.publish(old)
    node.fork(old, old_value, OLD_SHA256)
    node.pause(old)

    # B. Upgrade with a warm new-runtime pool. Old paused state and old published
    # snapshots must never consume a new-runtime process.
    node.start(NEW_BUILD, pool=True)
    node.warm_pids(NEW_SHA256)
    before = node.adoptions()
    node.resume(old)
    node.verify(old, old_value, OLD_SHA256)
    require(node.adopted_since(before) == 0,
            'resuming an old paused sandbox consumed a warm new-runtime process')
    node.pause(old)

    before = node.adoptions()
    launched_old = node.create_from(old_snapshot)
    node.verify(launched_old, old_value, OLD_SHA256)
    require(node.adopted_since(before) == 0,
            'an old published snapshot consumed a warm new-runtime process')
    node.fork(launched_old, old_value, OLD_SHA256)
    node.delete(launched_old)

    # The warm pool serves snapshot resumes, not fresh boots. A cold launch must
    # not consume a pooled process; its exact runtime is checked below.
    node.warm_pids(NEW_SHA256)
    before = node.adoptions()
    source_new = node.create_cold()
    require(node.adopted_since(before) == 0,
            'a fresh cold launch consumed a warm resume process')
    new_value = marker('new')
    node.write_markers(source_new, new_value)
    node.verify(source_new, new_value, NEW_SHA256)
    new_snapshot = node.publish(source_new)
    node.fork(source_new, new_value, NEW_SHA256)
    node.pause(source_new)

    node.warm_pids(NEW_SHA256)
    before = node.adoptions()
    launched_new = node.create_from(new_snapshot)
    node.verify(launched_new, new_value, NEW_SHA256)
    require(node.adopted_since(before) == 1,
            'a matching published snapshot did not use the warm pool')
    node.delete(launched_new)

    # C. Rollback: the old build is the default. New-runtime state must bypass
    # the old pool; old state must still adopt its matching warm process.
    node.start(OLD_BUILD, pool=True)
    node.warm_pids(OLD_SHA256)
    before = node.adoptions()
    node.resume(source_new)
    node.verify(source_new, new_value, NEW_SHA256)
    require(node.adopted_since(before) == 0,
            'resuming a new paused sandbox consumed a warm old-runtime process')
    node.pause(source_new)

    node.warm_pids(OLD_SHA256)
    before = node.adoptions()
    launched = node.create_from(new_snapshot)
    node.verify(launched, new_value, NEW_SHA256)
    require(node.adopted_since(before) == 0,
            'a new published snapshot consumed a warm old-runtime process after rollback')
    node.delete(launched)

    node.warm_pids(OLD_SHA256)
    before = node.adoptions()
    launched = node.create_from(old_snapshot)
    node.verify(launched, old_value, OLD_SHA256)
    require(node.adopted_since(before) == 1,
            'an old published snapshot did not use the warm old-runtime pool after rollback')
    node.delete(launched)

    # D. A registered old build that is missing or wrong must fail before any VM
    # state loads, even while the new default pool is healthy.
    failures = [
        ('missing registered executable', state / 'not-installed' / 'firecracker',
         OLD_SHA256, 'unavailable at'),
        ('registered path holding a different executable', new_bin,
         OLD_SHA256, 'SHA-256 mismatch'),
    ]
    for label, bad_path, bad_sha, needle in failures:
        node.start(NEW_BUILD, pool=True, old_path=bad_path, old_sha=bad_sha)
        node.warm_pids(NEW_SHA256)
        body = {'templateID': old_snapshot, 'timeout': 600, 'secure': True, 'autoPause': False}
        node.refused('POST', '/sandboxes', body, [needle], build_id=OLD_BUILD)
        node.refused('POST', f'/sandboxes/{old}/resume', {}, [needle], build_id=OLD_BUILD)
        require(node.state_of(old) == 'paused', f'{label}: the paused sandbox left paused state')
        require(not node.running_with(OLD_SHA256),
                f'{label}: an old-runtime Firecracker process was started')

    # Restore the exact runtimes: nothing was converted or lost while refused.
    node.start(NEW_BUILD, pool=False)
    node.resume(old)
    node.verify(old, old_value, OLD_SHA256)
    node.pause(old)
    node.resume(source_new)
    node.verify(source_new, new_value, NEW_SHA256)
    node.pause(source_new)

    # E. Pre-identity schema. Remove only the optional provenance from the real
    # paused and published records while the node is stopped. Every refusal must
    # come before load and name its cause; exact legacy provenance then restores
    # the same guest data.
    node.stop()
    vm_state = node.strip_pre_identity(old, old_snapshot)
    vm_digest = sha256_file(vm_state)
    body = {'templateID': old_snapshot, 'timeout': 600, 'secure': True, 'autoPause': False}
    pre_identity = ['predates Firecracker runtime provenance', 'legacy_runtime_id']

    # E1: no legacy_runtime_id configured.
    node.start(NEW_BUILD, pool=True)
    node.warm_pids(NEW_SHA256)
    node.refused('POST', '/sandboxes', body, pre_identity)
    node.refused('POST', f'/sandboxes/{old}/resume', {}, pre_identity)

    # E2: legacy_runtime_id names a build with no registry entry.
    node.start(NEW_BUILD, pool=True, legacy='unregistered-build')
    node.warm_pids(NEW_SHA256)
    node.refused('POST', f'/sandboxes/{old}/resume', {}, ['is not configured'],
                 build_id='unregistered-build')
    node.refused('POST', '/sandboxes', body, ['is not configured'],
                 build_id='unregistered-build')

    # E3: the registry entry for the legacy build has the wrong executable digest.
    node.start(NEW_BUILD, pool=True, legacy=OLD_BUILD, old_path=old_bin, old_sha=NEW_SHA256)
    node.warm_pids(NEW_SHA256)
    node.refused('POST', f'/sandboxes/{old}/resume', {}, ['SHA-256 mismatch'],
                 build_id=OLD_BUILD)
    node.refused('POST', '/sandboxes', body, ['SHA-256 mismatch'], build_id=OLD_BUILD)

    require(node.state_of(old) == 'paused', 'a refused pre-identity resume left paused state')
    require(sha256_file(vm_state) == vm_digest,
            'a refused pre-identity resume rewrote the paused VM state')
    require(not node.running_with(OLD_SHA256),
            'a refused pre-identity resume started an old-runtime process')

    # E4: exact legacy provenance restores the same guest data.
    node.start(NEW_BUILD, pool=False, legacy=OLD_BUILD)
    node.resume(old)
    node.verify(old, old_value, OLD_SHA256)
    launched = node.create_from(old_snapshot)
    node.verify(launched, old_value, OLD_SHA256)
    node.delete(launched)


def main():
    node = Node()
    passed = False
    try:
        scenario(node)
        passed = True
        print(f'PASS: runtime coexistence; evidence retained at {state}', flush=True)
    finally:
        try:
            node.cleanup()
        finally:
            (state / 'evidence.json').write_text(json.dumps({
                'passed': passed,
                'bundledBuild': BUNDLED_BUILD,
                'bundledExecutableSha256': BUNDLED_SHA256,
                'oldExecutableSha256': OLD_SHA256,
                'newExecutableSha256': NEW_SHA256,
                'events': node.events,
            }, indent=2))


if __name__ == '__main__':
    try:
        main()
    except Failure as error:
        print(f'FAIL: {error}', file=sys.stderr, flush=True)
        sys.exit(1)
PY
