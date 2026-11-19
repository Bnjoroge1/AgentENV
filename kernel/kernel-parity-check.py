#!/usr/bin/env python3
"""Guest-kernel module parity check.

Ported from preloop's tools/guest-kernels/kernel-parity-check.py (PR #871,
branch plp-priv/feat/guest-kernel-builtin-modules) to AgentENV-private, whose
guest kernel line is `.github/kernel-baselines.json`'s `guest.expected_uname`
(never hard-code a version here or in a caller). AgentENV supports only the
latest guest kernel, so this port drops the preloop-orchestrator's
per-arch/per-release `guest-kernels/<arch>/<release>/` tree in favor of one
`kernel/known-gaps.txt`, and never ports `GUEST_KERNEL_BUILTINS`: the bake
(kernel/build.sh + the golden bake) already installs modules.builtin(.modinfo)
at /lib/modules/<release>/ and runs depmod, so modprobe -n of a built-in
exits 0 without that extra index.

A GitHub-hosted `ubuntu-24.04` runner ships the module tree for its own
``*-azure`` kernel. AgentENV sandboxes boot a preloop guest kernel instead
of that image's own kernel (see docs/src/deployment/guest-kernel-upgrade.md,
"Why the rootfs's own kernel is never booted"), so a workflow-visible feature
the runner image's kernel provides can be missing from the guest. This check
compares the two, probe by probe, and fails when

* a reference module (or functional probe) is missing from the guest kernel
  and is not recorded in ``kernel/known-gaps.txt``, or
* a recorded gap is now present (stale entry -- delete the line).

Run it as root from the repository root, either live against a booted guest
kernel::

    sudo python3 kernel/kernel-parity-check.py
    sudo python3 kernel/kernel-parity-check.py --write-known-gaps
    sudo python3 kernel/kernel-parity-check.py --all

or against a freshly built but unbooted guest kernel, pointing modprobe at a
scratch index (see .github/workflows/kernel-parity.yml)::

    depmod -a -b "$SCRATCH" "$RELEASE"
    sudo python3 kernel/kernel-parity-check.py --release "$RELEASE" \
        --modprobe-root "$SCRATCH" --skip-probes

``--write-known-gaps`` prints the current gaps for a human to review and
commit; it never writes files.  ``--guest-builtin FILE --reference-dir DIR
--skip-probes`` derive a known-gaps list offline from a vendored
``modules.builtin`` and a copied image module tree.
"""

from __future__ import annotations

import argparse
import glob
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from dataclasses import dataclass, field
from pathlib import Path

# ---------------------------------------------------------------------------
# Reference set
# ---------------------------------------------------------------------------

NAME_RE = re.compile(r"^[A-Za-z0-9_.+-]+$")
PROBE_PREFIX = "probe:"


def glob_to_re(pattern: str) -> re.Pattern[str]:
    """Glob where ``*`` stays inside a path segment and ``**`` crosses it."""
    out: list[str] = []
    i = 0
    while i < len(pattern):
        ch = pattern[i]
        if ch == "*":
            if i + 1 < len(pattern) and pattern[i + 1] == "*":
                out.append(".*")
                i += 2
            else:
                out.append("[^/]*")
                i += 1
        elif ch == "?":
            out.append("[^/]")
            i += 1
        else:
            out.append(re.escape(ch))
            i += 1
    return re.compile("^" + "".join(out) + "$")


@dataclass
class AllowlistEntry:
    pattern: str
    reason: str
    regex: re.Pattern[str]
    negated: bool


def load_allowlist(path: Path) -> list[AllowlistEntry]:
    entries: list[AllowlistEntry] = []
    for lineno, raw in enumerate(path.read_text().splitlines(), 1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        parts = line.split(None, 1)
        if len(parts) != 2:
            raise SystemExit(f"{path}:{lineno}: expected '<glob>  <reason>': {raw!r}")
        pattern, reason = parts
        negated = pattern.startswith("!")
        if negated:
            pattern = pattern[1:]
        entries.append(AllowlistEntry(pattern, reason, glob_to_re(pattern), negated))
    if not entries:
        raise SystemExit(f"{path}: allowlist is empty")
    return entries


def normalize_module_path(path: str, tree_root: Path | None = None) -> str | None:
    """Return the module path relative to the tree root, `.ko` normalized.

    Returns None when the path does not name a kernel module.
    """
    p = path.strip()
    if not p:
        return None
    if tree_root is not None:
        prefix = str(tree_root).rstrip("/") + "/"
        if p.startswith(prefix):
            p = p[len(prefix):]
    if p.startswith("kernel/"):
        p = p[len("kernel/"):]
    for suffix in (".zst", ".xz"):
        if p.endswith(suffix):
            p = p[: -len(suffix)]
    if not p.endswith(".ko"):
        return None
    return p


def module_name(module_path: str) -> str:
    base = module_path.rsplit("/", 1)[-1]
    assert base.endswith(".ko"), base
    return base[: -len(".ko")]


@dataclass
class Reference:
    tree: Path
    name: str  # kernel release, e.g. 6.17.0-1020-azure
    names: dict[str, str] = field(default_factory=dict)  # module name -> path
    allowlist_hits: dict[str, str] = field(default_factory=dict)  # name -> reason


def find_reference_tree(explicit: Path | None) -> Path:
    if explicit is not None:
        if not (explicit / "modules.builtin").is_file():
            raise SystemExit(f"{explicit}: no modules.builtin (not a module tree)")
        return explicit
    candidates = sorted(
        Path(p) for p in glob.glob("/lib/modules/*-azure") if Path(p).is_dir()
    )
    if not candidates:
        raise SystemExit(
            "no /lib/modules/*-azure tree found: this VM does not carry the "
            "GitHub runner image's kernel modules"
        )
    if len(candidates) > 1:
        # Prefer the newest image kernel if several are installed.
        def version_key(p: Path) -> tuple:
            return tuple(
                int(part) if part.isdigit() else part
                for part in re.split(r"([0-9]+)", p.name)
            )

        candidates.sort(key=version_key)
        print(
            f"note: several *-azure trees present, using {candidates[-1].name}",
            file=sys.stderr,
        )
    return candidates[-1]


def build_reference(
    tree: Path, allowlist: list[AllowlistEntry]
) -> Reference:
    ref = Reference(tree=tree, name=tree.name)
    paths: list[str] = []
    builtin_file = tree / "modules.builtin"
    for line in builtin_file.read_text().splitlines():
        found = normalize_module_path(line, tree)
        if found:
            paths.append(found)
    for root, _dirs, files in os.walk(tree):
        for fname in files:
            if fname.endswith((".ko", ".ko.zst", ".ko.xz")):
                paths.append(str(Path(root) / fname)[len(str(tree)) + 1:])
    for path in paths:
        normalized = normalize_module_path(path)
        if normalized is None:
            continue
        matched: AllowlistEntry | None = None
        negated = False
        for entry in allowlist:
            if entry.regex.match(normalized):
                if entry.negated:
                    negated = True
                    break
                matched = matched or entry
        if negated or matched is None:
            continue
        name = module_name(normalized)
        ref.names.setdefault(name, normalized)
        ref.allowlist_hits.setdefault(name, matched.reason)
    return ref


# ---------------------------------------------------------------------------
# Checks
# ---------------------------------------------------------------------------

PRESENT, MISSING, STALE, UNKNOWN, SKIPPED, FAILED = (
    "present",
    "missing-known",
    "stale-known",
    "unknown",
    "skipped",
    "new-missing",
)


def modprobe_resolves(name: str, modprobe_root: Path = Path("/"), release: str = "") -> tuple[bool, str]:
    cmd = ["modprobe", "-n", "-q"]
    if release:
        cmd += ["-S", release]
    if str(modprobe_root) not in ("", "/"):
        cmd += ["-d", str(modprobe_root)]
    cmd.append(name)
    proc = subprocess.run(
        cmd,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        text=True,
        timeout=30,
    )
    return proc.returncode == 0, proc.stderr.strip()


# --- probes ---------------------------------------------------------------


class ProbeError(Exception):
    pass


def run(cmd: list[str], timeout: int = 60) -> subprocess.CompletedProcess:
    return subprocess.run(
        cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=timeout
    )


def probe_vsock() -> str:
    s = socket.socket(socket.AF_VSOCK, socket.SOCK_STREAM)
    try:
        s.bind((socket.VMADDR_CID_ANY, socket.VMADDR_PORT_ANY))
        port = s.getsockname()[1]
        s.listen(1)
        c = socket.socket(socket.AF_VSOCK, socket.SOCK_STREAM)
        try:
            c.connect((1, port))  # VMADDR_CID_LOCAL
            a, _ = s.accept()
            a.close()
        finally:
            c.close()
    finally:
        s.close()
    return f"connected to CID 1 port {port}"


def probe_nftables() -> str:
    proc = run(["nft", "list", "ruleset"])
    if proc.returncode != 0:
        raise ProbeError(proc.stdout.strip() or "nft list ruleset failed")
    return "nft list ruleset"


def probe_iptables() -> str:
    version = run(["iptables", "--version"]).stdout.strip()
    proc = run(["iptables", "-t", "nat", "-L"])
    if proc.returncode != 0:
        raise ProbeError(proc.stdout.strip() or "iptables -t nat -L failed")
    return f"iptables -t nat -L ({version})"


def probe_ipset() -> str:
    proc = run(["ipset", "list"])
    if proc.returncode != 0:
        raise ProbeError(proc.stdout.strip() or "ipset list failed")
    return "ipset list"


def _link_probe(args: list[str], name: str = "plp-probe0") -> str:
    create = ["ip", "link", "add", name] + args
    proc = run(create)
    if proc.returncode != 0:
        raise ProbeError(proc.stdout.strip() or f"{' '.join(create)} failed")
    try:
        return " ".join(create)
    finally:
        run(["ip", "link", "del", name])


def probe_bridge() -> str:
    return _link_probe(["type", "bridge"])


def probe_veth() -> str:
    proc = run(["ip", "link", "add", "plp-veth0", "type", "veth", "peer", "name", "plp-veth1"])
    if proc.returncode != 0:
        raise ProbeError(proc.stdout.strip() or "veth pair failed")
    try:
        return "ip link add preloop-pv0 type veth peer name preloop-pv1"
    finally:
        run(["ip", "link", "del", "plp-veth0"])


def probe_vxlan() -> str:
    return _link_probe(["type", "vxlan", "id", "42", "dstport", "4789"])


def probe_geneve() -> str:
    return _link_probe(
        ["type", "geneve", "id", "42", "dstport", "6081", "remote", "10.0.0.1"]
    )


def _with_dummy_link(kind: str, args: list[str], name: str) -> str:
    """Create `kind` on a scratch dummy device (loopback can't host them)."""
    dummy = "plp-dummy0"
    proc = run(["ip", "link", "add", dummy, "type", "dummy"])
    if proc.returncode != 0:
        raise ProbeError(proc.stdout.strip() or f"could not create {dummy}")
    try:
        run(["ip", "link", "set", "dev", dummy, "up"])
        create = ["ip", "link", "add", name, "link", dummy] + args
        proc = run(create)
        if proc.returncode != 0:
            raise ProbeError(proc.stdout.strip() or f"{' '.join(create)} failed")
        try:
            return f"{' '.join(create)} (on {dummy})"
        finally:
            run(["ip", "link", "del", name])
    finally:
        run(["ip", "link", "del", dummy])


def probe_macvlan() -> str:
    return _with_dummy_link("macvlan", ["type", "macvlan", "mode", "bridge"], "plp-mv0")


def probe_ipvlan() -> str:
    return _with_dummy_link("ipvlan", ["type", "ipvlan", "mode", "l2"], "plp-iv0")


def probe_dummy() -> str:
    return _link_probe(["type", "dummy"])


def probe_tun() -> str:
    if not os.path.exists("/dev/net/tun"):
        os.makedirs("/dev/net", exist_ok=True)
        proc = run(["mknod", "/dev/net/tun", "c", "10", "200"])
        if proc.returncode != 0:
            raise ProbeError(proc.stdout.strip() or "could not create /dev/net/tun")
    name = "plp-tun0"
    proc = run(["ip", "tuntap", "add", "dev", name, "mode", "tap"])
    if proc.returncode != 0:
        raise ProbeError(proc.stdout.strip() or "ip tuntap add failed")
    try:
        return f"ip tuntap add dev {name} mode tap"
    finally:
        run(["ip", "tuntap", "del", "dev", name, "mode", "tap"])


def probe_wireguard() -> str:
    return _link_probe(["type", "wireguard"])


def probe_overlay_mount() -> str:
    with tempfile.TemporaryDirectory(prefix="preloop-parity-overlay-") as tmp:
        base = Path(tmp)
        proc = run(["mount", "-t", "tmpfs", "tmpfs", str(base)])
        if proc.returncode != 0:
            raise ProbeError(proc.stdout.strip() or "could not mount scratch tmpfs")
        try:
            lower, upper, work, merged = (base / d for d in ("l", "u", "w", "m"))
            for d in (lower, upper, work, merged):
                d.mkdir()
            # The upper/work dirs must live on a filesystem overlayfs can use
            # (the guest root itself is sometimes already an overlay).
            proc = run(
                [
                    "mount", "-t", "overlay", "overlay", str(merged),
                    "-o", f"lowerdir={lower},upperdir={upper},workdir={work}",
                ]
            )
            if proc.returncode != 0:
                raise ProbeError(proc.stdout.strip() or "overlay mount failed")
            try:
                if not os.path.ismount(merged):
                    raise ProbeError("overlay mountpoint is not a mount")
                return f"mount -t overlay ... {merged} (upper on tmpfs)"
            finally:
                run(["umount", "-l", str(merged)])
        finally:
            run(["umount", "-l", str(base)])


def probe_fuse_mount() -> str:
    with tempfile.TemporaryDirectory(prefix="preloop-parity-fuse-") as tmp:
        lower, upper, work, merged = (Path(tmp) / d for d in ("l", "u", "w", "m"))
        for d in (lower, upper, work, merged):
            d.mkdir()
        proc = subprocess.Popen(
            [
                "fuse-overlayfs",
                "-o", f"lowerdir={lower},upperdir={upper},workdir={work}",
                str(merged),
            ],
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
        )
        try:
            deadline = time.monotonic() + 15
            while time.monotonic() < deadline:
                if os.path.ismount(merged):
                    return f"fuse-overlayfs {merged}"
                if proc.poll() is not None:
                    raise ProbeError(
                        (proc.stdout.read() if proc.stdout else "").strip()
                        or "fuse-overlayfs exited before mounting"
                    )
                time.sleep(0.2)
            raise ProbeError("fuse-overlayfs did not mount within 15s")
        finally:
            run(["fusermount3", "-u", str(merged)])
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proc.kill()


def probe_loop() -> str:
    created: list[Path] = []

    def ensure_node(path: str, major: int, minor: int) -> None:
        p = Path(path)
        if p.exists():
            return
        proc = run(["mknod", path, "b" if major == 7 else "c", str(major), str(minor)])
        if proc.returncode != 0:
            raise ProbeError(proc.stdout.strip() or f"could not create {path}")
        created.append(p)

    # Guests without udev have the loop driver but no device nodes; create
    # the nodes the same way the kernel device registry expects them.
    ensure_node("/dev/loop-control", 10, 237)
    proc = run(["losetup", "-f"])
    dev = proc.stdout.strip().splitlines()[-1] if proc.returncode == 0 else "/dev/loop0"
    if not re.fullmatch(r"/dev/loop\d+", dev):
        dev = "/dev/loop0"
    ensure_node(dev, 7, int(dev[len("/dev/loop"):]))
    try:
        with tempfile.NamedTemporaryFile(prefix="preloop-parity-loop-", suffix=".img") as img:
            img.write(b"\0" * 4096)
            img.flush()
            proc = run(["losetup", "--show", dev, img.name])
            if proc.returncode != 0:
                raise ProbeError(proc.stdout.strip() or "losetup failed")
            return f"losetup --show {dev}"
    finally:
        run(["losetup", "-d", dev])
        for p in created:
            try:
                p.unlink()
            except OSError:
                pass


def probe_kvm() -> str:
    import fcntl

    KVM_GET_API_VERSION = 0xAE00
    if not os.path.exists("/dev/kvm"):
        raise ProbeError("/dev/kvm does not exist")
    with open("/dev/kvm", "rb") as fh:
        version = fcntl.ioctl(fh.fileno(), KVM_GET_API_VERSION, 0)
    if version != 12:
        raise ProbeError(f"KVM_GET_API_VERSION returned {version}, expected 12")
    return f"/dev/kvm KVM_GET_API_VERSION={version}"


@dataclass
class Probe:
    id: str
    description: str
    modules: list[str]
    func: object  # Callable[[], str]
    tool: str | None = None


PROBES: list[Probe] = [
    Probe("vsock-loopback", "AF_VSOCK connect over the loopback transport",
          ["vsock", "vsock_loopback"], probe_vsock),
    Probe("nftables", "nft list ruleset", ["nf_tables", "nfnetlink", "x_tables"],
          probe_nftables, tool="nft"),
    Probe("iptables", "iptables -t nat -L", ["x_tables", "ip_tables", "iptable_nat", "nf_nat"],
          probe_iptables, tool="iptables"),
    Probe("ipset", "ipset list", ["ip_set"], probe_ipset, tool="ipset"),
    Probe("link-bridge", "ip link add type bridge", ["bridge"], probe_bridge, tool="ip"),
    Probe("link-veth", "ip link add type veth", ["veth"], probe_veth, tool="ip"),
    Probe("link-vxlan", "ip link add type vxlan", ["vxlan", "udp_tunnel"], probe_vxlan, tool="ip"),
    Probe("link-geneve", "ip link add type geneve", ["geneve", "udp_tunnel"], probe_geneve, tool="ip"),
    Probe("link-macvlan", "ip link add type macvlan on a dummy link", ["macvlan", "dummy"],
          probe_macvlan, tool="ip"),
    Probe("link-ipvlan", "ip link add type ipvlan on a dummy link", ["ipvlan", "dummy"],
          probe_ipvlan, tool="ip"),
    Probe("link-dummy", "ip link add type dummy", ["dummy"], probe_dummy, tool="ip"),
    Probe("link-tun", "create a tap device", ["tun"], probe_tun, tool="ip"),
    Probe("link-wireguard", "ip link add type wireguard", ["wireguard"], probe_wireguard, tool="ip"),
    Probe("overlay-mount", "mount a real overlayfs", ["overlay"], probe_overlay_mount, tool="mount"),
    Probe("fuse-mount", "mount a real FUSE filesystem (fuse-overlayfs)", ["fuse"],
          probe_fuse_mount, tool="fuse-overlayfs"),
    Probe("loop", "attach a loop device", ["loop"], probe_loop, tool="losetup"),
    Probe("kvm", "/dev/kvm + KVM_GET_API_VERSION", ["kvm"], probe_kvm),
]


# ---------------------------------------------------------------------------
# Known gaps
# ---------------------------------------------------------------------------

@dataclass
class KnownGap:
    item: str
    reason: str
    lineno: int


def load_known_gaps(path: Path) -> dict[str, KnownGap]:
    if not path.exists():
        raise SystemExit(
            f"no known-gaps file for this kernel: {path}\n"
            "Every guest kernel must be reviewed before its gaps are accepted. "
            "Run with --write-known-gaps to print the current gaps, review "
            "them, and commit kernel/known-gaps.txt."
        )
    gaps: dict[str, KnownGap] = {}
    for lineno, raw in enumerate(path.read_text().splitlines(), 1):
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        item, _, reason = line.partition("#")
        item = item.strip()
        reason = reason.strip()
        if not item:
            continue
        if item.startswith(PROBE_PREFIX):
            probe_id = item[len(PROBE_PREFIX):]
            if probe_id not in {p.id for p in PROBES}:
                print(f"warning: {path}:{lineno}: unknown probe {item!r}", file=sys.stderr)
        elif not NAME_RE.match(item):
            raise SystemExit(f"{path}:{lineno}: not a module name or probe: {item!r}")
        if item in gaps:
            raise SystemExit(f"{path}:{lineno}: duplicate entry {item!r}")
        gaps[item] = KnownGap(item, reason, lineno)
    return gaps


# ---------------------------------------------------------------------------
# Main
# ---------------------------------------------------------------------------

@dataclass
class Result:
    status: str
    kind: str
    item: str
    detail: str = ""


def main() -> int:
    # kernel/kernel-parity-check.py -> repo root is one parent up.
    default_root = Path(__file__).resolve().parent.parent
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--allowlist", type=Path,
                        default=default_root / "kernel/kernel-parity-allowlist.txt")
    parser.add_argument("--known-gaps", type=Path, default=None,
                        help="override the known-gaps path "
                             "(default: <repo>/kernel/known-gaps.txt)")
    parser.add_argument("--reference-dir", type=Path, default=None,
                        help="module tree to use as reference (default: /lib/modules/*-azure)")
    parser.add_argument("--modprobe-root", type=Path, default=Path("/"),
                        help="root directory modprobe resolves modules from (default: /; "
                             "use a scratch root when the guest kernel index is not installed)")
    parser.add_argument("--guest-builtin", type=Path, default=None,
                        help="offline mode: treat this modules.builtin as the guest kernel index")
    parser.add_argument("--arch", default=None, help="override uname -m (offline derivation)")
    parser.add_argument("--release", default=None, help="override uname -r (offline derivation)")
    parser.add_argument("--skip-probes", action="store_true",
                        help="do not run functional probes (offline derivation)")
    parser.add_argument("--write-known-gaps", action="store_true",
                        help="print the current gaps for review instead of checking")
    parser.add_argument("--all", action="store_true",
                        help="list present modules in the table too")
    args = parser.parse_args()

    arch = args.arch or subprocess.run(
        ["uname", "-m"], capture_output=True, text=True, check=True
    ).stdout.strip()
    release = args.release or subprocess.run(
        ["uname", "-r"], capture_output=True, text=True, check=True
    ).stdout.strip()

    allowlist = load_allowlist(args.allowlist)
    ref = build_reference(find_reference_tree(args.reference_dir), allowlist)
    log = sys.stderr if args.write_known_gaps else sys.stdout
    print(f"kernel:    {arch}/{release}", file=log)
    print(f"reference: {ref.tree} ({ref.name}), {len(ref.names)} modules match the allowlist", file=log)
    print(f"allowlist: {args.allowlist}", file=log)

    if args.guest_builtin is not None:
        guest_names: set[str] | None = {
            module_name(p)
            for line in args.guest_builtin.read_text().splitlines()
            if (p := normalize_module_path(line)) is not None
        }
        offline = True
    else:
        guest_names = None
        offline = False

    if not offline and os.geteuid() != 0 and not args.write_known_gaps:
        print(
            "error: functional probes need root; re-run with sudo "
            "(or pass --skip-probes)",
            file=sys.stderr,
        )
        return 2

    # --- module checks -----------------------------------------------------
    results: list[Result] = []
    module_status: dict[str, str] = {}  # name -> present/missing
    for name in sorted(ref.names):
        if offline:
            present = name in guest_names
        else:
            present, _ = modprobe_resolves(name, args.modprobe_root, release)
        module_status[name] = PRESENT if present else MISSING
    missing_modules = {n for n, s in module_status.items() if s == MISSING}
    if not offline and not args.write_known_gaps:
        index = Path(f"/lib/modules/{release}/modules.builtin")
        if args.modprobe_root == Path("/") and not index.exists():
            print(
                f"warning: {index} is missing -- the bake has not installed this "
                "guest kernel's modules.builtin(.modinfo) and run depmod, so "
                "every built-in module will look missing. Re-run the bake's "
                "module-index step or pass --modprobe-root.",
                file=sys.stderr,
            )

    # --- known gaps --------------------------------------------------------
    # AgentENV supports only the latest guest kernel (see
    # .github/kernel-baselines.json), so there is one known-gaps file, not a
    # per-arch/per-release tree.
    if not args.known_gaps:
        args.known_gaps = default_root / "kernel/known-gaps.txt"
    if args.write_known_gaps:
        known: dict[str, KnownGap] = {}
    else:
        known = load_known_gaps(args.known_gaps)
        print(f"known gaps: {args.known_gaps} ({len(known)} entries)")

    # --- probe checks ------------------------------------------------------
    probe_results: dict[str, tuple[str, str]] = {}  # id -> (status, detail)
    if args.skip_probes or offline:
        for probe in PROBES:
            probe_results[probe.id] = (SKIPPED, "probes not run")
    else:
        for probe in PROBES:
            if probe.tool and shutil.which(probe.tool) is None:
                probe_results[probe.id] = (SKIPPED, f"{probe.tool} not installed")
                continue
            if any(module_status.get(m) == MISSING for m in probe.modules):
                probe_results[probe.id] = (
                    SKIPPED,
                    "implied by missing module(s): "
                    + ", ".join(m for m in probe.modules if module_status.get(m) == MISSING),
                )
                continue
            try:
                detail = probe.func()  # type: ignore[operator]
                probe_results[probe.id] = (PRESENT, detail)
            except ProbeError as exc:
                probe_results[probe.id] = (FAILED, str(exc))
            except Exception as exc:  # noqa: BLE001 - report, do not crash mid-probe
                probe_results[probe.id] = (FAILED, f"{type(exc).__name__}: {exc}")

    # --- classify ----------------------------------------------------------
    def gap_reason(item: str) -> str:
        return ref.allowlist_hits.get(item, "listed in the known-gaps file")

    new_missing: list[Result] = []
    missing_known: list[Result] = []
    stale: list[Result] = []
    unknown: list[Result] = []
    for name in sorted(ref.names):
        status = module_status[name]
        if status == PRESENT:
            if name in known:
                stale.append(Result(STALE, "module", name, gap_reason(name)))
            else:
                results.append(Result(PRESENT, "module", name))
        else:
            if name in known:
                missing_known.append(Result(MISSING, "module", name, known[name].reason))
            else:
                new_missing.append(Result(FAILED, "module", name, gap_reason(name)))
    probe_new: list[Result] = []
    probe_known_missing: list[Result] = []
    for probe in PROBES:
        status, detail = probe_results[probe.id]
        key = PROBE_PREFIX + probe.id
        if status == PRESENT:
            if key in known:
                stale.append(Result(STALE, "probe", key, f"now passes: {detail}"))
            else:
                results.append(Result(PRESENT, "probe", key, detail))
        elif status == FAILED:
            if key in known:
                probe_known_missing.append(Result(MISSING, "probe", key, known[key].reason))
            elif any(module_status.get(m) == MISSING for m in probe.modules):
                results.append(Result(SKIPPED, "probe", key, "implied by missing module(s)"))
            else:
                probe_new.append(Result(FAILED, "probe", key, detail))
        elif status == SKIPPED:
            if key in known:
                results.append(Result(SKIPPED, "probe", key, f"cannot verify: {detail}"))
            else:
                results.append(Result(SKIPPED, "probe", key, detail))
    for item, gap in sorted(known.items()):
        if item.startswith(PROBE_PREFIX):
            continue
        if item not in ref.names:
            unknown.append(Result(UNKNOWN, "module", item, gap.reason))

    # --- output ------------------------------------------------------------
    if args.write_known_gaps:
        header = (
            f"# Known gaps for kernel {release} ({arch}), relative to the module\n"
            f"# tree in the GitHub runner image ({ref.name}).\n"
            "# Generated with --write-known-gaps; review every line before committing.\n"
        )
        print(header)
        for name in sorted(missing_modules):
            print(f"{name}  # {gap_reason(name)}")
        for probe in PROBES:
            key = PROBE_PREFIX + probe.id
            status, detail = probe_results[probe.id]
            if status == FAILED and not any(
                module_status.get(m) == MISSING for m in probe.modules
            ):
                print(f"{key}  # {probe.description}: {detail}")
        return 0

    counts = {
        PRESENT: sum(1 for r in results if r.status == PRESENT and r.kind == "module"),
        MISSING: len(missing_known) + len(probe_known_missing),
        FAILED: len(new_missing) + len(probe_new),
        STALE: len(stale),
        UNKNOWN: len(unknown),
        SKIPPED: sum(1 for r in results if r.status == SKIPPED),
    }
    print()
    print("status          count")
    print("--------------  -----")
    for label in (PRESENT, MISSING, FAILED, STALE, UNKNOWN, SKIPPED):
        print(f"{label:<14}  {counts[label]:>5}")
    print()

    rows: list[Result] = []
    rows += new_missing + probe_new
    rows += missing_known + probe_known_missing
    rows += stale
    rows += unknown
    rows += [r for r in results if r.status == SKIPPED]
    if args.all:
        rows += [r for r in results if r.status != SKIPPED]
    seen_rows: set[tuple[str, str]] = set()
    deduped: list[Result] = []
    for r in rows:
        key = (r.kind, r.item)
        if key in seen_rows:
            continue
        seen_rows.add(key)
        deduped.append(r)
    rows = deduped
    width = max((len(r.item) for r in rows), default=0) + 2
    if rows:
        print(f"{'status':<14}  {'kind':<7}  {'item':<{width}}  detail")
        print(f"{'-'*14}  {'-'*7}  {'-'*width}  ------")
        for r in sorted(rows, key=lambda r: (r.status, r.item)):
            print(f"{r.status:<14}  {r.kind:<7}  {r.item:<{width}}  {r.detail}")

    probe_present = sum(1 for r in results if r.status == PRESENT and r.kind == "probe")
    ok = not new_missing and not probe_new and not stale
    print()
    if ok:
        print(
            f"PASS: {counts[PRESENT]} modules and {probe_present} probes present; "
            f"{counts[MISSING]} recorded gaps; {counts[SKIPPED]} skipped"
        )
        return 0
    if new_missing or probe_new:
        print(f"FAIL: {len(new_missing) + len(probe_new)} item(s) missing and not in {args.known_gaps}")
        if not offline:
            print("      If the gap is accepted, add a line '<item>  # reason' to that file.")
        else:
            print("      Offline derivation: re-run with --write-known-gaps to refresh the file.")
    if stale:
        print(f"FAIL: {len(stale)} stale known-gap entr(y/ies) now present -- delete those lines from {args.known_gaps}")
    if unknown:
        print(f"note: {len(unknown)} known-gap entr(y/ies) are not reference modules (image changes?)")
    return 1


if __name__ == "__main__":
    sys.exit(main())
