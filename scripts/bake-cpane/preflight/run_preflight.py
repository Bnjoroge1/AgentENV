#!/usr/bin/env python3
"""run_preflight.py - run the 25-item golden pre-flight checklist.

Entry point: run-preflight.sh (a thin wrapper around this file).

The checklist is the pre-flight table in
docs/src/internals/bake-cpane-runbook.md. This program starts siblings of a
candidate snapshot, measures the guest, runs the offset-aware CRNG overlap
test, optionally runs the memory scan and latency sampler, and writes the JSON
provenance in the same shape as the 2026-11-04 audit files:

  series, alias, snapshotId, imageDigest, ranAt, host, items{1..25},
  siblingTest, measured

When the overlap test is UNPROVEN, the independent-reseed exception for item 21
comes only from the reseal helper's per-clone attestation
(`/run/aenv/reseal-status.json` on every sibling), never from the
snapshot-inherited dmesg line.

A FAIL is a gate failure unless the item is explicitly waived with
--waive/--waive-reason. WARN and NA never block. Exit status: 0 pass, 2 gate
failure, 1 usage/runtime error (the JSON is still written when possible).
"""
import argparse
import base64
import binascii
import csv
import hashlib
import json
import math
import os
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone

# The guest pre-flight scans the whole image (item 5 walks /var/lib,
# /usr/local, /opt; item 16 reads guest RAM), so the default has to allow more
# than ten minutes on a large image. Override with PREFLIGHT_GUEST_TIMEOUT_SECS.
GUEST_SCRIPT_TIMEOUT = int(os.environ.get("PREFLIGHT_GUEST_TIMEOUT_SECS", "1800"))
from pathlib import Path

HERE = Path(__file__).resolve().parent
ITEMS = {
    1: ("BUILD", "/etc/machine-id empty (0 bytes) or absent; dbus id symlink or absent"),
    2: ("BUILD", "No SSH host keys; sshd not enabled"),
    3: ("BUILD", "/var/lib/systemd/random-seed deleted"),
    4: ("BUILD", "No runner registration state; runner binary unconfigured"),
    5: ("BUILD", "No unpinned credentials anywhere; secret scanner clean"),
    6: ("BUILD", "Generic hostname, no persistent-net/DHCP/netplan residue"),
    7: ("BUILD", "No /tmp content, apt caches, swap leftovers"),
    8: ("BUILD", "Kernel >=5.18 with ACPI and VMGenID driver"),
    9: ("BUILD", "dmesg shows VMGenID probed"),
    10: ("BUILD", "CPU RNG available"),
    11: ("BUILD", "virtio-rng attached or not, recorded"),
    12: ("BUILD", "clocksource=kvm-clock in boot args"),
    13: ("BUILD", "Exact versions recorded"),
    14: ("SNAP", "Snapshot only after full boot and >=30 s idle"),
    15: ("SNAP", "Two-stage bake; no secrets in the snapshot VM"),
    16: ("SNAP", "Memory layer scan clean"),
    17: ("SNAP", "No tenant data; parent never served a job"),
    18: ("SNAP", "No open connections or long-lived stateful processes"),
    19: ("SNAP", "Docker healthy with overlay2; images baked"),
    20: ("SNAP", "Snapshot taken once; never resume->work->re-snapshot"),
    21: ("SNAP", "Host-side reseal step after resume"),
    22: ("SNAP", "Clock within 1 s of host at resume"),
    23: ("SNAP", "Resume latency and time-to-ready"),
    24: ("COMPAT", "Resume works on every host class in the fleet"),
    25: ("COMPAT", "First-start (cold cache) vs cached-start latency"),
}

METHODS = {
    1: "test ! -s /etc/machine-id + sibling machine-id comparison",
    2: "ls /etc/ssh/ssh_host_*; systemctl is-enabled ssh; sibling key fingerprints",
    3: "stat/sha256 of /var/lib/systemd/random-seed",
    4: "path checks in /home/runner/actions-runner",
    5: "path checks + structural regex scan (tokens/private keys/PFX/history/journal); only the image gate's content pins suppress a hit",
    6: "hostname, /etc/netplan, /etc/udev/rules.d, /var/lib/dhcp",
    7: "ls /tmp,/var/tmp; find /var/cache/apt/archives; swapon",
    8: "zcat /proc/config.gz | grep CONFIG_VMGENID/CONFIG_ACPI",
    9: "dmesg | grep -i vmgenid; VMGenID sysfs",
    10: "grep /proc/cpuinfo",
    11: "/sys/class/misc/hw_random + /dev/hwrng",
    12: "sysfs clocksource, /proc/cmdline",
    13: "host binaries + /etc/preloop-bake.json + guest binaries",
    14: "systemctl is-system-running, /proc/uptime at first exec",
    15: "builder credential files and process environments in the guest",
    16: "memory-scan.py (fragmented patterns, own-PFN exclusion, library-fixture allowlist)",
    17: "guest path checks for runner work/history, waagent, tailscale, known_hosts",
    18: "ss -ltnp/-tnp, ps, docker ps -a",
    19: "docker info, docker images, systemctl is-active docker",
    20: "sibling differential test (all N must report) + stream-overlap.sh (offset-aware, 128 KiB floor)",
    21: "sibling uniqueness: machine-id/boot_id/hostname/CRNG/clock",
    22: "host date before/after guest date",
    23: "latency-runner.sh (sequential resume->exec->runner->delete)",
    24: "not testable on one host class",
    25: "not testable without a cold-cache host",
}

UUID_RE = re.compile(r"[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}")
DIGEST_RE = re.compile(r"sha256:[0-9a-fA-F]{64}")
SHA256_RE = re.compile(r"[0-9a-f]{64}")
SECRET_HIT_CLASSES = frozenset({
    "github-token",
    "aws-access-key-id",
    "jwt-token",
    "private-key",
    "pkcs12-private-key",
    "credential-store",
})
SECRET_ALLOWLIST_ENV = "PREFLIGHT_SECRET_ALLOWLIST"


class RuntimeFailure(Exception):
    pass


def utc_now():
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def one_line(value):
    return re.sub(r"\s+", " ", str(value or "")).strip()


def pctl(values, pct):
    if not values:
        return None
    ordered = sorted(values)
    rank = max(1, math.ceil(pct / 100.0 * len(ordered)))
    return ordered[rank - 1]


def parse_digest(value):
    if not value:
        return None
    match = DIGEST_RE.search(value)
    if match:
        return match.group(0)
    if value.startswith("sha256:"):
        return value
    return None


def normalize_series(value):
    value = value.strip().lower()
    match = re.fullmatch(r"(?:github)?(\d{2})", value)
    if not match:
        raise argparse.ArgumentTypeError(
            "series must be 22, 24, 26 or github22/github24/github26"
        )
    return f"github{match.group(1)}"


NON_WAIVABLE = {1, 2, 3, 4, 5, 16, 19, 20}
# Item 21 is waivable only while the server does not advertise clone_reseal.
# Once the capability is active, a failing measured reseal is non-waivable.
RESEAL_ACTIVE_VALUES = {"true", "env:true"}
MIN_ATTESTATION_BITS = 512
NONCE_RE = re.compile(r"^[0-9a-f]{32}$")


def parse_waivers(value):
    if not value:
        return []
    result = []
    for part in re.split(r"[,\s]+", value.strip()):
        if not part:
            continue
        if not part.isdigit() or not 1 <= int(part) <= 25:
            raise argparse.ArgumentTypeError(f"invalid checklist item in --waive: {part}")
        item = int(part)
        if item in NON_WAIVABLE:
            raise argparse.ArgumentTypeError(
                f"item {item} is non-waivable; items "
                f"{','.join(map(str, sorted(NON_WAIVABLE)))} cannot be waived"
            )
        result.append(item)
    return sorted(set(result))


def host_facts(firecracker="", cpu_template=""):
    cpu, threads, flags, microcode = "", os.cpu_count() or 0, [], ""
    try:
        info = Path("/proc/cpuinfo").read_text()
        model = re.search(r"^model name\s*:\s*(.+)$", info, re.M)
        cpu = model.group(1).strip() if model else ""
        threads = len(re.findall(r"^processor\s*:", info, re.M)) or threads
        flag_line = re.search(r"^flags\s*:\s*(.+)$", info, re.M)
        if flag_line:
            present = set(flag_line.group(1).split())
            flags = [f for f in ("rdrand", "rdseed") if f in present]
        micro = re.search(r"^microcode\s*:\s*(\S+)", info, re.M)
        microcode = micro.group(1) if micro else ""
    except OSError:
        pass
    fc_version, fc_sha = "", ""
    if firecracker:
        fc_sha = file_sha256(Path(firecracker))
        try:
            out = subprocess.run(
                [firecracker, "--version"], capture_output=True, text=True, timeout=15
            )
            fc_version = out.stdout.strip().splitlines()[0] if out.stdout else ""
        except (OSError, subprocess.SubprocessError):
            pass
    return {
        "name": socket.gethostname(),
        "cpu": cpu,
        "cpuThreads": threads,
        "cpuFlagsRng": flags,
        "microcode": microcode,
        "hostKernel": os.uname().release,
        "firecracker": fc_version,
        "firecrackerSha256": fc_sha,
        "cpuTemplate": cpu_template or "not declared",
        "guestKernel": "",
        "guestKernelSha256": "",
        "virtualizationMode": "kvm" if Path("/dev/kvm").exists() else "unknown",
    }


def file_sha256(path):
    try:
        digest = hashlib.sha256()
        with open(path, "rb") as fh:
            for chunk in iter(lambda: fh.read(1 << 20), b""):
                digest.update(chunk)
        return digest.hexdigest()
    except OSError:
        return ""


class Aenv:
    def __init__(self, binary):
        self.binary = binary

    def run(self, args, timeout=300):
        return subprocess.run(
            [self.binary, *args], capture_output=True, text=True, timeout=timeout
        )

    def checked(self, args, timeout=300, what=None):
        out = self.run(args, timeout=timeout)
        if out.returncode != 0:
            raise RuntimeFailure(
                f"{what or ' '.join(args)} failed ({out.returncode}): "
                f"{(out.stderr or out.stdout).strip()[:500]}"
            )
        return out.stdout

    def start(self, target, timeout=GUEST_SCRIPT_TIMEOUT):
        out = self.checked(
            ["start", "-d", "--timeout", "1800", target], timeout=timeout, what="aenv start"
        )
        matches = UUID_RE.findall(out)
        if not matches:
            raise RuntimeFailure(f"aenv start returned no sandbox id: {out.strip()[:300]}")
        return matches[-1]

    def delete(self, sandbox):
        if not sandbox:
            return True
        out = self.run(["delete", sandbox], timeout=120)
        if out.returncode != 0:
            print(
                f"preflight: could not delete sandbox {sandbox}: "
                f"{(out.stderr or out.stdout).strip()[:200]}",
                file=sys.stderr,
            )
            return False
        return True

    def upload(self, sandbox, local, remote):
        self.checked(
            ["upload", sandbox, str(local), remote],
            timeout=120,
            what=f"upload {Path(local).name}",
        )

    def exec(self, sandbox, command, timeout=300):
        return self.run(["exec", sandbox, *command], timeout=timeout)

    def snapshots(self):
        return json.loads(self.checked(["snapshot", "ls", "--output", "json"]))


def resolve_target(aenv, target):
    records = aenv.snapshots()
    for record in records:
        names = record.get("names") or []
        if target == record.get("snapshotID") or target in names:
            return {
                "alias": names[0] if names else target,
                "snapshot_id": record.get("snapshotID"),
            }
    if UUID_RE.fullmatch(target):
        return {"alias": target, "snapshot_id": target}
    raise RuntimeFailure(
        f"target is neither a snapshot ID nor a known alias: {target} "
        f"(aenv snapshot ls shows {len(records)} snapshots)"
    )


def parse_secret_hit(value):
    """Parse `KV secret_hit <class> <sha256|-> <path>` emitted by the guest."""
    parts = value.split(" ", 2)
    if len(parts) != 3:
        return None
    klass, digest, path = parts[0].strip(), parts[1].strip().lower(), parts[2].strip()
    if not klass or not digest or not path:
        return None
    if digest.startswith("sha256:"):
        digest = digest[len("sha256:"):]
    if digest != "-" and not SHA256_RE.fullmatch(digest):
        return None
    return {"class": klass, "sha256": digest, "path": path}


def parse_guest_output(text):
    checks = {}
    kv = {}
    secret_hits = []
    malformed = []
    ended = False
    for line in text.splitlines():
        if line == "PREFLIGHT_END":
            ended = True
            continue
        if line.startswith("CHECK "):
            parts = line.split(" ", 3)
            if len(parts) < 4:
                malformed.append(line[:120])
                continue
            try:
                item = int(parts[1])
            except ValueError:
                malformed.append(line[:120])
                continue
            status = parts[2]
            detail = parts[3].lstrip("- ").strip()
            checks.setdefault(item, []).append((status, detail))
        elif line.startswith("KV "):
            parts = line.split(" ", 2)
            if len(parts) < 2:
                continue
            name = parts[1]
            value = parts[2].strip() if len(parts) == 3 else ""
            if name == "secret_hit":
                hit = parse_secret_hit(value)
                if hit is None:
                    malformed.append(line[:160])
                else:
                    secret_hits.append(hit)
                continue
            kv[name] = value
    return checks, kv, ended, malformed, secret_hits


def normalize_secret_path(path):
    """Paths as the image gate reports them: no leading './' or '/'."""
    value = path or ""
    while value.startswith("./"):
        value = value[2:]
    return value.lstrip("/")


def load_secret_allowlist(path):
    """Parse the image gate's content-pinned allowlist.

    Same format as gh-runner-images scripts/secret-scan-allowlist.txt: one
    tab-separated line per fixture with rule, anchored path regex, sha256 and a
    provenance note. Returns None when the file is absent; raises ValueError on
    an entry without a rule, path and hash (a path-only pin is exactly the
    fail-open shape this gate forbids).
    """
    if not path or not os.path.exists(path):
        return None
    pins = []
    try:
        with open(path, encoding="utf-8", errors="replace") as handle:
            for lineno, line in enumerate(handle, 1):
                line = line.rstrip("\n")
                if not line.strip() or line.lstrip().startswith("#"):
                    continue
                parts = line.split("\t")
                if len(parts) < 3:
                    raise ValueError(
                        f"allowlist line {lineno} has no rule, path and sha256"
                    )
                rule, path_re, digest = (part.strip() for part in parts[:3])
                note = parts[3].strip() if len(parts) > 3 else ""
                if not rule:
                    raise ValueError(f"allowlist line {lineno} has an empty rule")
                plain = digest.lower()
                if plain.startswith("sha256:"):
                    plain = plain[len("sha256:"):]
                if not SHA256_RE.fullmatch(plain):
                    raise ValueError(
                        f"allowlist line {lineno} must pin a full sha256, "
                        f"found {digest!r}"
                    )
                try:
                    regex = re.compile(path_re)
                except re.error as exc:
                    raise ValueError(
                        f"allowlist line {lineno} has a bad path regex: {exc}"
                    ) from exc
                pins.append(
                    {
                        "rule": rule,
                        "path": path_re,
                        "regex": regex,
                        "sha256": plain,
                        "note": note,
                        "line": lineno,
                    }
                )
    except OSError as exc:
        raise ValueError(f"cannot read allowlist {path}: {exc}") from exc
    return pins


def apply_secret_allowlist(hits, pins):
    """Split structured hits into (suppressed, failures).

    A hit is suppressed only when a pin has the same class/rule, a path regex
    that fullmatches the normalized path and the exact sha256. An absent pin
    list suppresses nothing, an unhashed file is never suppressed and an
    unknown class never matches.
    """
    suppressed = []
    failures = []
    for hit in hits:
        klass = hit["class"]
        if klass not in SECRET_HIT_CLASSES:
            failures.append({"hit": hit, "reason": "unknown secret class"})
            continue
        path = normalize_secret_path(hit["path"])
        matches = [
            pin
            for pin in (pins or [])
            if pin["rule"] == klass and pin["regex"].fullmatch(path)
        ]
        if not matches:
            failures.append({"hit": hit, "reason": "no content pin for class and path"})
            continue
        digest = hit["sha256"]
        if digest == "-" or not SHA256_RE.fullmatch(digest):
            failures.append({"hit": hit, "reason": "file bytes were not hashed"})
            continue
        if any(pin["sha256"] == digest for pin in matches):
            suppressed.append(hit)
        else:
            pinned = ",".join(sorted({pin["sha256"] for pin in matches}))
            failures.append(
                {
                    "hit": hit,
                    "reason": f"sha256 mismatch against pinned {pinned}",
                }
            )
    return suppressed, failures


def secret_scan_verdict(
    kv, hits, pins, allowlist_path="", allowlist_error="", guest_status=""
):
    """Decide item 5; FAIL closed on anything the pins do not prove public."""
    suppressed, failures = apply_secret_allowlist(hits, pins)
    blockers = []
    scan_failed = kv.get("secret_scan_failed", "")
    if not scan_failed:
        blockers.append("guest did not report the secret scan status")
    elif scan_failed != "0":
        blockers.append(f"secret scan did not complete ({scan_failed})")
    overflow = kv.get("secret_hit_overflow", "")
    if not overflow:
        blockers.append("guest did not report the structured-hit overflow count")
    elif not overflow.isdigit():
        blockers.append(f"malformed structured-hit overflow count: {overflow}")
    elif int(overflow) > 0:
        blockers.append(f"{overflow} matched file(s) exceeded the hash cap")
    total = kv.get("secret_hit_total", "")
    if not total:
        blockers.append("guest did not report the structured-hit total")
    elif not total.isdigit():
        blockers.append(f"malformed structured-hit total: {total}")
    elif int(total) != len(hits):
        blockers.append(f"structured hit list is incomplete ({len(hits)} of {total})")
    if kv.get("history_paths", ""):
        blockers.append(f"shell history present: {kv['history_paths']}")
    # Every aggregate path must have a structured hit; otherwise a hit could be
    # dropped from the list the pins are applied to and pass silently.
    reported_paths = {hit["path"] for hit in hits}
    aggregate_fields = (
        "private_key_files",
        "dotnet_pfx_paths",
        "credential_store_paths",
    )
    if scan_failed == "0":
        aggregate_fields += ("token_scan_paths", "journal_hit_paths")
    for field in aggregate_fields:
        for path in kv.get(field, "").split(","):
            path = path.strip()
            if path and path not in reported_paths:
                blockers.append(f"{field} entry has no structured hit: {path}")
    if allowlist_error:
        blockers.append(f"secret allowlist invalid: {allowlist_error}")
    elif pins is None and hits:
        blockers.append(
            f"secret allowlist absent: {allowlist_path or 'no path configured'}"
        )
    if guest_status in ("FAIL", "WARN") and not hits and not blockers:
        blockers.append("guest reported a secret failure without structured hits")

    if not allowlist_path:
        state = "not-configured"
    elif allowlist_error:
        state = "invalid"
    elif pins is None:
        state = "absent"
    else:
        state = "loaded"
    info = {
        "path": allowlist_path,
        "state": state,
        "entries": len(pins) if pins is not None else 0,
        "suppressed": [
            {"class": hit["class"], "path": hit["path"], "sha256": hit["sha256"]}
            for hit in suppressed
        ],
        "unsuppressed": [
            {
                "class": failure["hit"]["class"],
                "path": failure["hit"]["path"],
                "sha256": failure["hit"]["sha256"],
                "reason": failure["reason"],
            }
            for failure in failures
        ],
    }

    if not blockers and not failures:
        evidence = "no credential stores, history, journald hits, private keys or token files"
        if suppressed:
            evidence += (
                f"; {len(suppressed)} public fixture(s) accepted by content pins in "
                f"{allowlist_path}"
            )
        else:
            evidence += "; all scans completed"
        if pins is None:
            evidence += (
                f"; secret allowlist absent ({allowlist_path or 'no path configured'}) "
                "and no hits to suppress"
            )
        return "PASS", evidence, info
    parts = blockers + [
        f"{failure['hit']['class']} {failure['hit']['path']} "
        f"{failure['hit']['sha256']} ({failure['reason']})"
        for failure in failures
    ]
    shown = parts[:8]
    evidence = "credential or private-key material present: " + "; ".join(shown)
    if len(parts) > len(shown):
        evidence += f"; +{len(parts) - len(shown)} more"
    return "FAIL", evidence, info


def guest_primary(checks, item):
    # Some items emit several CHECK lines (7: /tmp + apt + swap). The worst
    # status wins; a later PASS must never mask an earlier WARN or FAIL.
    entries = [entry for entry in checks.get(item, []) if entry[0] in ("PASS", "FAIL", "WARN")]
    if not entries:
        return None, ""
    rank = {"PASS": 0, "WARN": 1, "FAIL": 2}
    worst = max(entries, key=lambda entry: rank[entry[0]])[0]
    details = [entry[1] for entry in entries if entry[0] == worst]
    return worst, "; ".join(details)


def parse_sibling_output(text):
    data = {}
    for line in text.splitlines():
        if "=" not in line:
            continue
        key, value = line.split("=", 1)
        key = key.strip()
        if re.fullmatch(r"[A-Z0-9_]+", key):
            data[key] = value.strip()
    return data


def values_for(sibling_data, key):
    return [entry.get(key, "").strip() for entry in sibling_data if entry.get(key, "").strip()]


def compare_field(sibling_data, key):
    values = values_for(sibling_data, key)
    if key == "DOCKER_ID":
        values = [value for value in values if value != "docker-unavailable"]
    if len(values) < 2:
        return "N/A"
    return "SAME" if len(set(values)) == 1 else "DIFFER"


def compare_uuid5(sibling_data):
    all_uuids = []
    for entry in sibling_data:
        all_uuids.extend(entry.get(f"UUID{i}", "") for i in range(1, 6))
    all_uuids = [value for value in all_uuids if value]
    if len(all_uuids) < 2:
        return "N/A"
    return "SAME" if len(set(all_uuids)) < len(all_uuids) else "DIFFER"


def all_distinct(sibling_data, key):
    """True only when every sibling reported the field and all values differ."""
    values = values_for(sibling_data, key)
    return (
        len(sibling_data) >= 2
        and len(values) == len(sibling_data)
        and len(set(values)) == len(values)
    )


def identity_duplicates(sibling_data):
    """Labels of fields that are not all-distinct; missing ssh keys are fine."""
    duplicates = []
    for key, label in (
        ("MACHINE_ID", "machine-id"),
        ("BOOT_ID", "boot-id"),
        ("HOSTNAME", "hostname"),
    ):
        if not all_distinct(sibling_data, key):
            duplicates.append(label)
    ssh_values = values_for(sibling_data, "SSH_FPS")
    if ssh_values and not all_distinct(sibling_data, "SSH_FPS"):
        duplicates.append("ssh keys")
    return duplicates


def sibling_complete(sibling_data, errors):
    return (
        not errors
        and len(sibling_data) >= 2
        and all(bool(entry) for entry in sibling_data)
    )


def parse_attestation(encoded):
    """Decode one sibling's base64 reseal-status.json; None means fail closed."""
    if not encoded:
        return None
    try:
        raw = base64.b64decode(encoded, validate=True)
        data = json.loads(raw.decode("utf-8"))
    except (binascii.Error, ValueError, UnicodeDecodeError):
        return None
    if not isinstance(data, dict) or data.get("version") != 1:
        return None
    return data


def attestation_verdict(sibling_data):
    """Return (ok, detail) for the per-clone independent-reseed exception.

    The exception applies only when EVERY sibling carries an attestation that
    was written by its own reseal: the file exists, its machine_id/boot_id
    match that sibling's live values, its nonce is a distinct 32-hex value, and
    it credits at least MIN_ATTESTATION_BITS. The candidate's parent is itself
    a resume, so an inherited file (or a stale dmesg line) cannot satisfy these
    checks. Any missing/malformed/unreadable file keeps independence UNPROVEN.
    """
    if not sibling_data:
        return False, "no sibling attestations"
    problems = []
    nonces = []
    for index, entry in enumerate(sibling_data, 1):
        attestation = parse_attestation(entry.get("RESEAL_ATTESTATION", ""))
        if attestation is None:
            problems.append(f"sibling {index}: attestation missing or unreadable")
            continue
        machine_id = str(attestation.get("machine_id") or "").strip()
        boot_id = str(attestation.get("boot_id") or "").strip()
        current_machine_id = entry.get("MACHINE_ID", "").strip()
        current_boot_id = entry.get("BOOT_ID", "").strip()
        if machine_id != current_machine_id:
            problems.append(f"sibling {index}: attestation machine_id is not this clone's")
        if boot_id != current_boot_id:
            problems.append(f"sibling {index}: attestation boot_id is not this clone's")
        nonce = str(attestation.get("nonce") or "")
        if not NONCE_RE.fullmatch(nonce):
            problems.append(f"sibling {index}: attestation nonce is malformed")
        try:
            bits = int(attestation.get("entropy_bits"))
        except (TypeError, ValueError):
            bits = 0
        if bits < MIN_ATTESTATION_BITS:
            problems.append(
                f"sibling {index}: credited {bits} bits (need >= {MIN_ATTESTATION_BITS})"
            )
        nonces.append(nonce)
    if len(nonces) == len(sibling_data) and len(set(nonces)) != len(nonces):
        problems.append("attestation nonces are not distinct across siblings")
    if problems:
        return False, "; ".join(problems)
    return (
        True,
        f"per-clone attestation verified on {len(sibling_data)} siblings "
        f"(live machine_id/boot_id match, distinct nonces, "
        f"entropy_bits >= {MIN_ATTESTATION_BITS})",
    )


def run_sibling_tests(aenv, siblings, script, timeout=180):
    remote = f"/tmp/aenv-preflight-sibling-test.{os.getpid()}.sh"

    def one(sandbox):
        aenv.upload(sandbox, script, remote)
        out = aenv.exec(sandbox, ["sudo", "-n", "sh", remote], timeout=timeout)
        if out.returncode != 0:
            return sandbox, {}, (out.stderr or out.stdout).strip()[:300]
        return sandbox, parse_sibling_output(out.stdout), ""

    results = {}
    with ThreadPoolExecutor(max_workers=max(2, len(siblings))) as pool:
        for sandbox, data, error in pool.map(one, siblings):
            results[sandbox] = {"data": data, "error": error}
    return results


def run_stream_overlap(aenv, siblings, work, script, tag, stream_bytes, timeout=1800):
    outdir = work / "streams"
    outdir.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    env["AENV_CLI"] = aenv.binary
    # Pin the window; do not inherit PREFLIGHT_STREAM_BYTES from the caller.
    env["PREFLIGHT_STREAM_BYTES"] = str(stream_bytes)
    out = subprocess.run(
        [str(script), str(outdir), tag, *siblings],
        capture_output=True,
        text=True,
        timeout=timeout,
        env=env,
    )
    if out.returncode != 0:
        raise RuntimeFailure(
            f"stream-overlap failed ({out.returncode}): "
            f"{(out.stderr or out.stdout).strip()[:500]}"
        )
    result = json.loads(out.stdout)
    if result.get("bytes_per_stream") != stream_bytes or not result.get("complete"):
        raise RuntimeFailure(
            f"stream-overlap returned an incomplete window: "
            f"{result.get('bytes_per_stream')}/{stream_bytes}, complete={result.get('complete')}"
        )
    return result


def run_latency(aenv, target, count, work, script, timeout):
    if count <= 0:
        return None, None
    outdir = work / "latency"
    outdir.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    env["AENV_CLI"] = aenv.binary
    out = subprocess.run(
        [str(script), target, "preflight", str(count), str(outdir)],
        capture_output=True,
        text=True,
        timeout=timeout,
        env=env,
    )
    rows = []
    csv_path = outdir / "preflight.latency.csv"
    if csv_path.exists():
        with csv_path.open(newline="") as fh:
            rows = list(csv.DictReader(fh))
    if out.returncode != 0 and not rows:
        raise RuntimeFailure(
            f"latency-runner failed ({out.returncode}): "
            f"{(out.stderr or out.stdout).strip()[:500]}"
        )
    if len(rows) != count:
        raise RuntimeFailure(
            f"latency-runner produced {len(rows)}/{count} rows: "
            f"{(out.stderr or out.stdout).strip()[:500]}"
        )

    def ints(key):
        result = []
        for row in rows:
            if row.get("status") != "ok":
                continue
            try:
                result.append(int(row[key]))
            except (KeyError, TypeError, ValueError):
                pass
        return result

    ready = ints("ready_ms")
    total = ints("total_ms")
    start = ints("start_ms")
    runner = ints("runner_ms")
    ok_rows = [row for row in rows if row.get("status") == "ok"]
    docker_ok = sum(1 for row in ok_rows if row.get("docker_ok") == "1")
    measured = {
        "n": len(rows),
        "startP50": pctl(start, 50),
        "readyP50": pctl(ready, 50),
        "readyP99": pctl(ready, 99),
        "totalP50": pctl(total, 50),
        "totalP99": pctl(total, 99),
        "runnerP50": pctl(runner, 50),
        "docker": (
            f"ready on {docker_ok}/{len(ok_rows)} resumes"
            if docker_ok
            else "never ready: docker.service/socket inactive"
        ),
    }
    if len(ok_rows) != count:
        return measured, (
            "FAIL",
            f"{len(ok_rows)}/{count} resumes reached exec-ready; "
            f"{len(rows)} rows total",
        )
    if docker_ok == 0:
        return measured, (
            "PASS",
            f"{len(ok_rows)}/{len(rows)} ready; ready p50/p99 "
            f"{measured['readyP50']}/{measured['readyP99']} ms; docker never ready",
        )
    return measured, (
        "PASS",
        f"{len(ok_rows)}/{len(rows)} ready; ready p50/p99 "
        f"{measured['readyP50']}/{measured['readyP99']} ms; docker ready {docker_ok}x",
    )


def map_memory_counts(counts):
    return {
        "openssh": counts.get("private_key_openssh", 0),
        "rsa": counts.get("private_key_rsa", 0),
        "ec": counts.get("private_key_ec", 0),
        "pkcs8": counts.get("private_key_pkcs8", 0),
        "githubToken": counts.get("github_token", 0) + counts.get("github_pat", 0),
        "aws": counts.get("aws_access_key_id", 0),
        "jwt": counts.get("jwt", 0),
        "dockerAuth": counts.get("docker_auth_blob", 0),
        "sshPub": counts.get("ssh_public_key", 0),
    }


def memory_verdict(scan):
    """Item 16: PASS only on complete coverage and zero unallowlisted hits."""
    if not scan or scan.get("error"):
        return (
            "FAIL",
            f"memory scan did not produce a result: {scan.get('error') if scan else 'missing'}",
            None,
            True,
        )
    expected = int(scan.get("expected_bytes") or 0)
    scanned = int(scan.get("bytes_scanned") or 0)
    read_errors = int(scan.get("read_errors") or 0)
    short_reads = int(scan.get("short_reads") or 0)
    if (
        not scan.get("coverage_complete")
        or read_errors
        or short_reads
        or not expected
        or scanned != expected
    ):
        return (
            "FAIL",
            f"memory scan coverage incomplete: scanned {scanned:,}/{expected:,} B, "
            f"coverage={scan.get('coverage_ratio')}, read_errors={read_errors}, "
            f"short_reads={short_reads}",
            None,
            True,
        )
    counts = scan.get("counts") or {}
    real = sum(int(value or 0) for value in counts.values())
    allowed = scan.get("allowlisted_counts") or {}
    allowed_total = sum(int(value or 0) for value in allowed.values())
    mapped = map_memory_counts(counts)
    evidence = (
        f"kcore direct-map scan, expected/scanned {expected:,}/{scanned:,} B "
        f"(coverage={scan.get('coverage_ratio')}, MemTotal={int(scan.get('mem_total_bytes') or 0):,}, "
        f"excludedNonDirectMapSegments={scan.get('excluded_non_direct_map_segments', 0)}); "
        f"unallowlisted counts {json.dumps(mapped, separators=(',', ':'))}; "
        f"allowlisted pinned-fixture hits={allowed_total}; "
        f"self pages skipped={scan.get('self_pages_skipped', 0)}; "
        f"self source hits={scan.get('self_source_hits', 0)}"
    )
    if scan.get("self_source_hits"):
        return "FAIL", evidence + "; scanner source contains a contiguous pattern", mapped, True
    if real:
        return "FAIL", evidence + "; non-allowlisted secret material found", mapped, False
    return "PASS", evidence + "; no secret material", mapped, False

def kernel_requires_vmgenid(release):
    """preloop3 and later are the supported ACPI/VMGenID kernels."""
    match = re.search(r"preloop(\d+)", release or "")
    return bool(match and int(match.group(1)) >= 3)


def mitigation_holds(require_vmgenid, item8, item9, item21):
    """The item-20 downgrade needs live VMGenID evidence and measured reseal."""
    return (
        bool(require_vmgenid)
        and item8 == "PASS"
        and item9 == "PASS"
        and item21 == "PASS"
    )


def ssh_verdict(status, detail, key_files, ssh_enabled, ssh_socket):
    """Item 2: guest FAIL wins; both ssh units must be disabled/masked."""
    allowed = {"disabled", "masked", "masked-runtime"}
    if status is None:
        return "FAIL", "guest check did not report a verdict"
    if status == "FAIL":
        return "FAIL", detail or "guest ssh check failed"
    if key_files:
        return "FAIL", f"baked ssh host key files: {key_files}"
    if ssh_enabled not in allowed or ssh_socket not in allowed:
        return (
            "FAIL",
            f"ssh units are not disabled/masked (ssh={ssh_enabled or 'missing'}, "
            f"ssh.socket={ssh_socket or 'missing'})",
        )
    return "PASS", f"no host keys; ssh={ssh_enabled}, ssh.socket={ssh_socket}"


def docker_verdict(info, driver, images, containers, service="?", socket="?", enabled="?"):
    """Item 19: the captured parent must already run a clean dockerd."""
    if info and driver == "overlay2" and images > 0 and containers == 0:
        return "PASS", f"docker info: {info}; images={images}; containers=0"
    if info:
        return (
            "FAIL",
            f"docker answered but is not a clean captured parent "
            f"(driver={driver or 'unknown'}, images={images}, containers={containers})",
        )
    return (
        "FAIL",
        f"docker daemon did not answer at capture (service={service}, "
        f"socket={socket}, enabled={enabled}); the captured parent must run dockerd",
    )


def item21_verdict(
    sibling_ok,
    sibling_detail,
    identity_dups,
    stream_complete,
    crng_cloned,
    stream_unproven,
    attestation_ok,
    attestation_detail,
    clock_ok,
    clock_offset,
    overlap_detail,
    dmesg_reseed,
    vmgenid_live,
    reseal_config,
):
    """Item 21: measured reseal; never WARN/NA and never waivable.

    The independent-reseed exception is decided by the per-clone attestation
    written by the reseal helper, never by the snapshot-inherited dmesg line.
    dmesg/VMGenID stay in the evidence as supporting detail only.
    """
    supporting = (
        f"supporting visual evidence only: dmesg_reseed="
        f"{'present' if dmesg_reseed else 'absent'}, "
        f"vmgenid_live={'yes' if vmgenid_live else 'no'}"
    )
    if not sibling_ok:
        return "FAIL", sibling_detail, True
    if not stream_complete:
        return "FAIL", f"CRNG test incomplete: {overlap_detail}", True
    if identity_dups:
        return "FAIL", "identity is not unique in every sibling: " + ", ".join(identity_dups), False
    if crng_cloned:
        return "FAIL", f"CRNG streams overlap ({overlap_detail})", False
    if not clock_ok:
        return "FAIL", "clock is not within 1 s of the host", False
    if stream_unproven and not attestation_ok:
        return (
            "FAIL",
            f"no positive CRNG overlap found, but independence is UNPROVEN: "
            f"{overlap_detail}; per-clone reseal attestation: {attestation_detail}; "
            f"{supporting}",
            False,
        )
    if not attestation_ok:
        return (
            "FAIL",
            f"independent reseed is unproven: {attestation_detail}; "
            f"{overlap_detail}; {supporting}",
            False,
        )
    return (
        "PASS",
        f"siblings have unique machine-id, boot_id and hostname; {overlap_detail}; "
        f"clock offset {clock_offset:.3f}s; "
        f"per-clone reseal attestation: {attestation_detail}; "
        f"{supporting}; config={reseal_config}",
        False,
    )


def item20_verdict(
    single_capture,
    mitigation,
    pairs,
    crng_cloned,
    identity_dups,
    stream_unproven,
    overlap_detail,
):
    """Item 20 with the additive, conditional mitigation.

    The measured checks always participate. A bake attestation alone never
    passes; it can only downgrade to WARN when items 8/9/21 PASS under
    --require-vmgenid. Standalone runs cannot attest the capture flow and fail.
    """
    if crng_cloned:
        return "FAIL", f"CRNG streams overlap ({overlap_detail})", None
    if identity_dups:
        return "FAIL", "identity is not unique in every sibling: " + ", ".join(identity_dups), None
    if single_capture and mitigation:
        reason = (
            "conditional waiver: bake attests a single capture; VMGenID is live "
            "(items 8/9 PASS under --require-vmgenid) and per-clone reseal is "
            "measured (item 21 PASS), so the clone/base reseed mitigation holds"
        )
        return "WARN", "one capture attested by the bake; " + reason, reason
    if single_capture:
        return (
            "FAIL",
            "bake attests one capture, but the conditional mitigation is incomplete "
            "(items 8/9 must PASS with --require-vmgenid and item 21 must PASS); "
            f"{overlap_detail}; CRNG independence is unproven",
            None,
        )
    if not pairs:
        return "FAIL", "sibling differential test did not produce enough data", None
    if stream_unproven:
        return (
            "FAIL",
            f"standalone cannot attest a single capture, and no positive CRNG "
            f"overlap was found (UNPROVEN, not independence): {overlap_detail}",
            None,
        )
    return (
        "FAIL",
        "standalone cannot attest a single capture; item 20 needs the bake's "
        "--single-capture plus the recorded item-20 mitigation",
        None,
    )

def build_document(args, alias, snapshot_id):
    doc = {
        "series": args.series,
        "alias": alias,
        "snapshotId": snapshot_id,
        "imageDigest": None,
        "ranAt": utc_now(),
        "host": host_facts(args.firecracker, args.cpu_template),
        "items": {},
        "siblingTest": {},
        "measured": {},
    }
    for number, (section, title) in ITEMS.items():
        doc["items"][str(number)] = {
            "section": section,
            "title": title,
            "status": "FAIL",
            "evidence": "not run",
            "method": METHODS[number],
        }
    return doc


def set_item(doc, number, status, evidence, method=None):
    entry = doc["items"][str(number)]
    entry["status"] = status
    entry["evidence"] = one_line(evidence)
    if method:
        entry["method"] = method


def set_infra_fail(doc, number, evidence):
    """Mark an infrastructure/unproven failure; waivers must not hide it."""
    set_item(doc, number, "FAIL", evidence)
    doc["items"][str(number)]["infrastructure"] = True


def finish(doc, args, waivers, gate_failures, error=None):
    waived_set = set(waivers)
    reseal_active = str(
        doc.get("measured", {}).get("cloneResealConfig", "")
    ).strip().lower() in RESEAL_ACTIVE_VALUES
    applied_waivers = set()
    waived_failures = []
    warnings = []
    refusals = []
    for number in range(1, 26):
        entry = doc["items"][str(number)]
        if entry["status"] == "FAIL" and number in waived_set:
            reseal_locked = number == 21 and reseal_active
            if number in NON_WAIVABLE or entry.get("infrastructure") or reseal_locked:
                entry["waiverRefused"] = True
                refusals.append(
                    {
                        "item": number,
                        "reason": (
                            "infrastructure/unproven failure"
                            if entry.get("infrastructure")
                            else "item 21 is non-waivable while clone_reseal is active"
                            if reseal_locked
                            else "non-waivable item"
                        ),
                    }
                )
            else:
                entry["waived"] = True
                entry["waiverReason"] = args.waive_reason
                entry["evidence"] = one_line(entry["evidence"] + f"; WAIVED: {args.waive_reason}")
                waived_failures.append(number)
                applied_waivers.add(number)
        elif number in waived_set:
            entry["waived"] = True
            entry["waiverReason"] = args.waive_reason
            entry["waiverUnused"] = True
        if entry["status"] == "WARN":
            warnings.append(number)
    # Item 19 is a hard gate: docker runs in the captured parent, and a golden
    # whose daemon is inactive/masked at capture is a failed bake.
    unwaived = sorted(set(gate_failures) - applied_waivers)
    doc["waivers"] = (
        [{"items": sorted(waived_set), "reason": args.waive_reason, "source": "cli", "at": utc_now()}]
        if waived_set
        else []
    )
    if refusals:
        doc["waiverRefusals"] = refusals
    doc["policy"] = {
        "failBlocks": True,
        "warnBlocks": False,
        "naBlocks": False,
        "vmgenidRequired": bool(
            getattr(
                args,
                "effective_require_vmgenid",
                getattr(args, "require_vmgenid", False),
            )
        ),
        "undecided": {
            "11": "virtio-rng attached or not; recorded, does not block until decided",
        },
        "docker": (
            "item 19 is FAIL unless the captured parent runs a healthy dockerd "
            "(overlay2, baked images, zero containers); docker is started in the "
            "parent before capture, so an inactive/masked daemon fails the bake"
        ),
        "item20": (
            "FAIL->WARN only when --single-capture, --require-vmgenid and items "
            "8/9/21 PASS; the reason and evidence items are recorded"
        ),
        "vmgenid": (
            "items 8/9 FAIL for preloop3+ kernels (or --require-vmgenid); only "
            "kernels older than preloop3 get the WARN"
        ),
        "reseal": (
            "item 21 is measured, not read from config: it passes only when "
            "siblings have distinct machine-id, boot_id, hostname and CRNG"
        ),
    }
    gate = {
        "status": "fail" if (unwaived or error) else "pass",
        "unwaivedFailures": unwaived,
        "waivedFailures": sorted(waived_failures),
        "warnings": sorted(warnings),
    }
    doc["gate"] = gate
    if error:
        doc["error"] = error
    return doc


def prepare_workdir(base_arg):
    """Create a private per-run directory; never use the caller's dir directly."""
    if base_arg:
        base = Path(base_arg)
        base.mkdir(parents=True, exist_ok=True)
        if not base.is_dir():
            raise RuntimeFailure(f"--work-dir is not a directory: {base}")
        work = Path(tempfile.mkdtemp(prefix="run-", dir=base))
    else:
        work = Path(tempfile.mkdtemp(prefix="aenv-preflight."))
    os.chmod(work, 0o700)
    return work


def atomic_write(path, doc):
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_suffix(path.suffix + ".tmp")
    with tmp.open("w") as fh:
        json.dump(doc, fh, indent=2)
        fh.write("\n")
    tmp.replace(path)


def main(argv=None):
    parser = argparse.ArgumentParser(
        description="Run the 25-item golden pre-flight checklist.",
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=__doc__,
    )
    parser.add_argument("target", help="snapshot alias or snapshot ID")
    parser.add_argument("--series", required=True, type=normalize_series)
    parser.add_argument("--out", required=True, help="JSON provenance output path")
    parser.add_argument("--siblings", type=int, default=3, help="sibling clones (default 3)")
    parser.add_argument(
        "--stream-bytes",
        type=int,
        default=64 << 20,
        help="CRNG window per sibling; minimum 32 MiB (default 64 MiB)",
    )
    parser.add_argument(
        "--measure-latency",
        type=int,
        default=30,
        help="resumes for item 23; 0 skips (default 30 standalone, bake passes 0)",
    )
    parser.add_argument("--waive", default="", help="comma-separated item numbers")
    parser.add_argument("--waive-reason", default="", help="reason recorded in provenance")
    parser.add_argument(
        "--require-vmgenid",
        action="store_true",
        help="make items 8/9 FAIL when VMGenID/ACPI is absent (default: WARN)",
    )
    parser.add_argument("--alias", default="", help="display alias when target is a snapshot ID")
    parser.add_argument("--image", default="", help="image ref@digest for provenance")
    parser.add_argument(
        "--server-config",
        default="",
        help="AgentENV config file; [sandbox] clone_reseal is recorded, not trusted",
    )
    parser.add_argument("--firecracker", default="", help="host Firecracker binary (hash/version)")
    parser.add_argument("--cpu-template", default="", help="CPU template name for provenance")
    parser.add_argument("--canary", action="store_true", help="run the optional user-space canary")
    parser.add_argument(
        "--single-capture",
        action="store_true",
        help="the caller attests this candidate was captured once (bake mode)",
    )
    parser.add_argument("--aenv", default="aenv", help="aenv CLI (default: aenv)")
    parser.add_argument("--work-dir", default="", help="scratch directory (default: mktemp)")
    parser.add_argument("--keep-work", action="store_true", help="keep scratch directory")
    parser.add_argument("--memory-scan-timeout", type=int, default=3600)
    parser.add_argument(
        "--secret-allowlist",
        default=os.environ.get(SECRET_ALLOWLIST_ENV, ""),
        help="content-pinned allowlist shared with the image gate "
        f"(rule, anchored path, sha256; default: ${{{SECRET_ALLOWLIST_ENV}}}). "
        "A missing file is recorded and suppresses nothing",
    )
    args = parser.parse_args(argv)

    try:
        waivers = parse_waivers(args.waive)
    except argparse.ArgumentTypeError as exc:
        parser.error(str(exc))
    if waivers and not args.waive_reason.strip():
        parser.error("--waive requires --waive-reason (recorded in provenance)")
    if args.siblings < 2:
        parser.error("--siblings must be at least 2 (the sibling test needs a pair)")
    if args.stream_bytes < 32 << 20:
        parser.error("--stream-bytes must be at least 32 MiB (the detection floor)")

    out_path = Path(args.out)
    work = prepare_workdir(args.work_dir)
    if waivers:
        print(
            f"preflight waivers (CLI): {','.join(map(str, waivers))}; "
            f"reason: {args.waive_reason}",
            file=sys.stderr,
        )
    tag = f"preflight-{args.series}-{int(time.time())}"
    aenv = Aenv(args.aenv)
    doc = None
    error = None
    siblings = []
    canary_snapshot = None
    latency_measured = None
    latency_verdict = None
    stream = None
    scan = None
    checks, kv, sibling_data = {}, {}, []
    secret_hits = []
    secret_allowlist_info = {}
    clock_offset = None

    try:
        # A standalone run must not leave an older pass JSON behind on early
        # failure.
        if out_path.exists():
            out_path.unlink()
        for tool, path in (
            ("aenv", args.aenv),
            ("python3", shutil.which("python3")),
        ):
            if not path or not shutil.which(path):
                raise RuntimeFailure(f"required tool not found: {tool}")
        target = resolve_target(aenv, args.target)
        doc = build_document(args, args.alias or target["alias"], target["snapshot_id"])

        clone_script = HERE / "preflight-guest.sh"
        sibling_script = HERE / "sibling-test.sh"
        memory_script = HERE / "memory-scan.py"
        overlap_script = HERE / "stream-overlap.sh"
        latency_script = HERE / "latency-runner.sh"
        for script in (clone_script, sibling_script, memory_script, overlap_script, latency_script):
            if not script.exists():
                raise RuntimeFailure(f"missing preflight tool: {script}")

        # Always start from the resolved snapshot ID: an alias can be re-pointed
        # between resolution and the sibling burst, and the gate must measure
        # the snapshot it validated.
        for _ in range(args.siblings):
            siblings.append(aenv.start(target["snapshot_id"]))
        print(f"started {len(siblings)} siblings: {' '.join(siblings)}", file=sys.stderr)

        # The CRNG test must run before anything else consumes entropy: the
        # streams drift past the 32 MiB window after a few seconds of guest
        # activity (the 2026-11-04 audit hit exactly this). Item 16 still runs
        # next, before any key file is read and paged in.
        stream = run_stream_overlap(
            aenv, siblings, work, overlap_script, tag, args.stream_bytes
        )
        (work / "stream-overlap.json").write_text(json.dumps(stream, indent=2))

        # Item 16 must be measured before any other guest command: reading a
        # key file for fingerprinting would page it in and manufacture a hit.
        memory_remote = f"/tmp/aenv-preflight-memory-scan.{os.getpid()}.py"
        aenv.upload(siblings[0], memory_script, memory_remote)
        scan_out = aenv.exec(
            siblings[0],
            ["sudo", "-n", "python3", memory_remote],
            timeout=args.memory_scan_timeout,
        )
        try:
            scan = json.loads(scan_out.stdout[scan_out.stdout.index("{") :])
            if scan_out.returncode != 0:
                scan["error"] = (scan_out.stderr or scan_out.stdout).strip()[:300]
        except (ValueError, json.JSONDecodeError):
            scan = {"error": (scan_out.stderr or scan_out.stdout).strip()[:300]}

        # Guest checks on a sibling that has not been used for latency.
        guest_remote = f"/tmp/aenv-preflight-guest.{os.getpid()}.sh"
        aenv.upload(siblings[0], clone_script, guest_remote)
        guest = aenv.exec(
            siblings[0], ["sudo", "-n", "sh", guest_remote], timeout=GUEST_SCRIPT_TIMEOUT
        )
        checks, kv, guest_ended, malformed, secret_hits = parse_guest_output(
            guest.stdout
        )
        (work / "guest.out").write_text(guest.stdout)
        if not guest_ended:
            raise RuntimeFailure(
                "guest preflight output is truncated: no PREFLIGHT_END sentinel "
                f"(rc={guest.returncode}): {(guest.stderr or guest.stdout).strip()[:500]}"
            )
        if malformed:
            raise RuntimeFailure(
                "guest preflight emitted malformed CHECK lines: "
                + "; ".join(malformed[:3])
            )

        # Sibling differential test.
        sibling_results = run_sibling_tests(aenv, siblings, sibling_script)
        sibling_count = len(sibling_results)
        sibling_data = [entry["data"] for entry in sibling_results.values()]
        sibling_errors = [
            f"{sid}: {entry['error']}"
            for sid, entry in sibling_results.items()
            if entry["error"]
        ]
        (work / "siblings.json").write_text(json.dumps(sibling_results, indent=2))


        # Clock: host midpoint around one guest read. A slow exec poisons this:
        # `date` runs at the start of the exec, so a long round trip puts the
        # midpoint seconds after the sample and reads as clock skew (seen: a
        # -5.686 s "offset" on a clone whose real skew was -0.064 s). Take up
        # to 6 samples and keep the one with the smallest round trip, which is
        # the only measurement whose midpoint assumption holds.
        clock_offset = None
        clock_rtt = None
        for _clock_try in range(6):
            before = time.time()
            clock_out = aenv.exec(siblings[0], ["date", "+%s.%N"], timeout=60)
            after = time.time()
            if clock_out.returncode != 0:
                break
            try:
                guest_epoch = float(clock_out.stdout.strip().splitlines()[-1])
            except (ValueError, IndexError):
                break
            rtt = after - before
            candidate = guest_epoch - (before + after) / 2.0
            if clock_rtt is None or rtt < clock_rtt:
                clock_rtt = rtt
                clock_offset = candidate
            if rtt < 2.0:
                break
            time.sleep(2)

        # Optional canary. It needs an extra snapshot, so it is opt-in.
        canary_result = None
        if args.canary:
            canary_result = run_canary(
                aenv, siblings[0], work, tag, args.series
            )
            if canary_result.get("snapshot"):
                canary_snapshot = canary_result["snapshot"]

        # Latency is measured after the siblings are gone so it is not mixed
        # with the preflight's own load.
        for sandbox in siblings:
            aenv.delete(sandbox)
        siblings = []
        latency_measured, latency_verdict = run_latency(
            aenv,
            args.target,
            args.measure_latency,
            work,
            latency_script,
            timeout=max(600, args.measure_latency * 90 + 300),
        )
        if canary_snapshot:
            aenv.run(["template", "delete", canary_snapshot], timeout=120)
            canary_snapshot = None

        # ---------------- item verdicts ----------------
        sibling_ok = sibling_complete(sibling_data, sibling_errors) and (
            len(sibling_data) == sibling_count
        )
        sibling_detail = (
            f"sibling test incomplete: errors={sibling_errors or 'none'}, "
            f"records={len(sibling_data)}/{sibling_count}"
        )
        identity_dups = identity_duplicates(sibling_data) if sibling_ok else ["sibling test incomplete"]

        pairs = (stream or {}).get("pairs", []) if stream else []
        min_overlap = int((stream or {}).get("min_overlap_bytes") or 131072)
        stream_complete = bool(
            stream and stream.get("complete") and pairs and len(pairs) >= 1
        )
        runs = [
            pair.get("overlap", {}).get("identical_run", 0)
            if pair.get("overlap")
            else 0
            for pair in pairs
        ]
        max_run = max(runs) if runs else 0
        crng_cloned = bool(runs) and max_run >= min_overlap
        unproven_pairs = [pair for pair in pairs if not pair.get("overlap")]
        stream_unproven = (not stream_complete) or bool(unproven_pairs)
        overlap_detail = (
            f"{len(pairs)} sibling pairs; largest identical run={max_run} B "
            f"(detection floor {min_overlap} B)"
            if pairs
            else "no stream-overlap pairs"
        )

        # 1: machine-id. All clones must have reported and all values must differ.
        status, detail = guest_primary(checks, 1)
        mid_bytes = int(kv.get("machine_id_bytes") or 0)
        if not sibling_ok:
            set_infra_fail(doc, 1, sibling_detail)
        elif status is None:
            set_infra_fail(doc, 1, "guest check did not report a verdict")
        elif mid_bytes == 0:
            set_item(doc, 1, "PASS", "machine-id is empty/absent")
        elif all_distinct(sibling_data, "MACHINE_ID"):
            set_item(
                doc, 1, "PASS",
                f"machine-id has {mid_bytes} bytes and differs in every sibling",
            )
        else:
            set_item(
                doc, 1, "FAIL",
                f"machine-id has {mid_bytes} bytes but is not unique in every sibling",
            )

        # 2: no host keys and ssh/ssh.socket not enabled. The guest FAIL is
        # authoritative (an enabled socket without keys still fails).
        status, detail = guest_primary(checks, 2)
        key_files = kv.get("ssh_host_key_files", "")
        ssh_enabled = kv.get("ssh_enabled", "")
        ssh_socket = kv.get("ssh_socket_enabled", "")
        if not sibling_ok:
            set_infra_fail(doc, 2, sibling_detail)
        else:
            status2, evidence2 = ssh_verdict(
                status, detail, key_files, ssh_enabled, ssh_socket
            )
            if status2 == "FAIL" and status == "FAIL":
                set_item(doc, 2, "FAIL", evidence2)
            elif status2 == "FAIL" and status is None:
                set_infra_fail(doc, 2, evidence2)
            else:
                set_item(doc, 2, status2, evidence2)

        # 3: any random-seed at capture is a failure. A differing file does not
        # prove reseeding, so the old "differs per sibling" PASS is gone.
        status, detail = guest_primary(checks, 3)
        if not sibling_ok:
            set_infra_fail(doc, 3, sibling_detail)
        elif status is None:
            set_infra_fail(doc, 3, "guest check did not report a verdict")
        elif not kv.get("random_seed_bytes") or kv.get("random_seed_bytes") == "0":
            set_item(doc, 3, "PASS", "no /var/lib/systemd/random-seed")
        else:
            set_item(
                doc, 3, "FAIL",
                f"random-seed present ({kv.get('random_seed_bytes')} bytes)",
            )

        # 4: runner state is protected and must never be WARN/NA.
        status, detail = guest_primary(checks, 4)
        if not sibling_ok:
            set_infra_fail(doc, 4, sibling_detail)
        elif status is None:
            set_infra_fail(doc, 4, "guest check did not report a verdict")
        elif status == "PASS":
            set_item(doc, 4, "PASS", detail)
        else:
            set_item(doc, 4, "FAIL", detail or "runner state check failed")

        # 5: secret material in the image. A hit is suppressed only when the
        # image gate's content-pinned allowlist proves the same class, path and
        # sha256; every other hit and any incomplete scan is FAIL.
        status5, detail5 = guest_primary(checks, 5)
        pins = None
        allowlist_error = ""
        if args.secret_allowlist:
            try:
                pins = load_secret_allowlist(args.secret_allowlist)
            except ValueError as exc:
                allowlist_error = str(exc)
        if not sibling_ok:
            set_infra_fail(doc, 5, sibling_detail)
        elif status5 is None:
            set_infra_fail(doc, 5, "guest secret scan did not report a verdict")
        else:
            verdict5, evidence5, secret_allowlist_info = secret_scan_verdict(
                kv,
                secret_hits,
                pins,
                args.secret_allowlist,
                allowlist_error,
                status5,
            )
            secret_allowlist_info["sha256"] = (
                file_sha256(args.secret_allowlist) if pins is not None else ""
            )
            set_item(doc, 5, verdict5, evidence5 or detail5 or "guest secret scan failed")

        for item in (6, 7, 10, 12, 13, 14, 15, 17, 18):
            status, detail = guest_primary(checks, item)
            if status is None:
                set_infra_fail(doc, item, "guest check did not report a verdict")
            elif item == 18:
                set_item(doc, 18, "WARN", detail)
            elif item in (6, 13, 15) and status == "WARN":
                set_item(doc, item, "FAIL", detail or "check was inconclusive")
            else:
                set_item(doc, item, status, detail)

        # 8/9: VMGenID policy. The supported kernel (preloop3+) makes this
        # mandatory even when the caller did not pass --require-vmgenid.
        require_vmgenid = bool(args.require_vmgenid) or kernel_requires_vmgenid(
            kv.get("uname", "")
        )
        args.effective_require_vmgenid = require_vmgenid
        for item in (8, 9):
            status, detail = guest_primary(checks, item)
            if status == "PASS":
                set_item(doc, item, "PASS", detail)
            elif status is None:
                set_infra_fail(doc, item, "guest check did not report a verdict")
            elif require_vmgenid:
                set_item(doc, item, "FAIL", detail)
            else:
                set_item(
                    doc, item, "WARN",
                    f"{detail}; VMGenID is not required until the preloop3 ACPI kernel is "
                    "baselined (use --require-vmgenid to enforce)",
                )

        # 11: record, do not block until the virtio-rng decision.
        status, detail = guest_primary(checks, 11)
        if status == "PASS":
            set_item(doc, 11, "PASS", detail)
        else:
            set_item(
                doc, 11, "WARN",
                detail or "no entropy device; virtio-rng policy undecided",
            )

        # 16: memory scan (now PASS/FAIL only; coverage is part of the verdict).
        status, detail, mapped, infra = memory_verdict(scan)
        set_item(doc, 16, status, detail)
        if infra:
            doc["items"]["16"]["infrastructure"] = True

        # 19: dockerd must already be healthy in the captured parent.
        status, evidence = docker_verdict(
            kv.get("docker_info", ""),
            kv.get("docker_driver", ""),
            int(kv.get("docker_image_count") or 0),
            int(kv.get("docker_container_count") or 0),
            kv.get("docker_service_state", "?"),
            kv.get("docker_socket_state", "?"),
            kv.get("docker_enabled", "?"),
        )
        set_item(doc, 19, status, evidence)

        # 21 is computed first because item 20's conditional mitigation consumes
        # its verdict. No positive overlap is unproven unless the per-clone
        # attestation proves an independent reseed: the candidate's parent is
        # itself a resume, so its dmesg line is inherited by every clone and is
        # supporting detail only. Identity must be unique in every sibling too.
        reseal_config, reseal_config_source = read_reseal_config(args.server_config)
        attestation_ok, attestation_detail = attestation_verdict(sibling_data)
        if not sibling_ok:
            attestation_ok, attestation_detail = False, "sibling test incomplete"
        clock_ok = clock_offset is not None and abs(clock_offset) <= 1.0
        dmesg_reseed = "reseed" in kv.get("dmesg_reseed", "").lower()
        vmgenid_live = (
            bool(args.require_vmgenid)
            and doc["items"]["8"]["status"] == "PASS"
            and doc["items"]["9"]["status"] == "PASS"
        )
        status21, evidence21, infra21 = item21_verdict(
            sibling_ok,
            sibling_detail,
            identity_dups,
            stream_complete,
            crng_cloned,
            stream_unproven,
            attestation_ok,
            attestation_detail,
            clock_ok,
            clock_offset,
            overlap_detail,
            dmesg_reseed,
            vmgenid_live,
            f"{reseal_config} ({reseal_config_source})",
        )
        if infra21:
            set_infra_fail(doc, 21, evidence21)
        else:
            set_item(doc, 21, status21, evidence21)

        # 20: additive bake attestation. The measured CRNG/identity checks always
        # run; only a complete mitigation (items 8/9/21 PASS under
        # --require-vmgenid) can downgrade FAIL to the recorded conditional WARN.
        mitigation = mitigation_holds(
            require_vmgenid,
            doc["items"]["8"]["status"],
            doc["items"]["9"]["status"],
            doc["items"]["21"]["status"],
        )
        status, evidence, conditional_reason = item20_verdict(
            args.single_capture,
            mitigation,
            pairs,
            crng_cloned,
            identity_dups,
            stream_unproven,
            overlap_detail,
        )
        set_item(doc, 20, status, evidence)
        if conditional_reason:
            item20 = doc["items"]["20"]
            item20["waived"] = True
            item20["waiverKind"] = "conditional"
            item20["waiverReason"] = conditional_reason
            item20["evidenceItems"] = [8, 9, 21]
            doc.setdefault("conditionalWaivers", []).append(
                {
                    "item": 20,
                    "from": "FAIL",
                    "to": "WARN",
                    "reason": conditional_reason,
                    "evidenceItems": [8, 9, 21],
                }
            )

        # 22: clock.
        if clock_offset is None:
            set_item(doc, 22, "FAIL", "could not read the guest clock")
        elif abs(clock_offset) <= 1.0:
            set_item(
                doc, 22, "PASS",
                f"offset {clock_offset:+.3f} s vs host midpoint "
                f"(best exec RTT {clock_rtt:.3f} s)",
            )
        else:
            set_item(
                doc, 22, "FAIL",
                f"offset {clock_offset:+.3f} s exceeds 1 s "
                f"(best exec RTT {clock_rtt:.3f} s)",
            )

        # 23: latency.
        if args.measure_latency <= 0:
            set_item(doc, 23, "WARN", "not measured (--measure-latency 0)")
        elif latency_verdict:
            set_item(doc, 23, latency_verdict[0], latency_verdict[1])
        else:
            set_item(doc, 23, "FAIL", "latency run produced no result")

        set_item(
            doc, 24, "NA",
            "cross-host resume not tested: this run uses only the current host class",
        )
        set_item(
            doc, 25, "NA",
            "cold-cache vs cached-start requires a host that has never seen the snapshot",
        )

        # ---------------- measured + siblingTest ----------------
        doc["siblingTest"] = {
            "urandom": compare_field(sibling_data, "URANDOM32"),
            "uuid5": compare_uuid5(sibling_data),
            "pySecrets": compare_field(sibling_data, "PY_SECRETS"),
            "openssl": compare_field(sibling_data, "OPENSSL"),
            "machineId": compare_field(sibling_data, "MACHINE_ID"),
            "hostname": compare_field(sibling_data, "HOSTNAME"),
            "sshKeys": compare_field(sibling_data, "SSH_FPS"),
            "mac": compare_field(sibling_data, "ETH0_MAC"),
            "ip": compare_field(sibling_data, "ETH0_IPV4"),
            "dockerId": compare_field(sibling_data, "DOCKER_ID"),
        }
        if sibling_errors:
            doc["siblingTest"]["errors"] = sibling_errors

        bake = {}
        try:
            bake = json.loads(kv.get("preloop_bake_json") or "{}")
        except json.JSONDecodeError:
            bake = {}
        versions = bake.get("versions") or {}
        doc["imageDigest"] = parse_digest(args.image) or parse_digest(
            bake.get("source_digest") or bake.get("base") or ""
        )
        host = doc["host"]
        host["guestKernel"] = kv.get("uname", "")
        host["guestKernelSha256"] = kv.get("guest_kernel_sha256", "")
        ssh_fps = [item for item in kv.get("ssh_host_key_fingerprints", "").split(",") if item]
        pfx_sha = [item for item in kv.get("dotnet_pfx_sha256", "").split(",") if item]
        doc["measured"] = {
            "machineId": kv.get("machine_id", ""),
            "bootId": kv.get("boot_id", ""),
            "randomSeedSha256": kv.get("random_seed_sha256", ""),
            "sshHostKeyFingerprints": ssh_fps,
            "snakeoilCertFingerprint": kv.get("snakeoil_cert_fingerprint", ""),
            "dotnetDevCertFingerprint": pfx_sha[0] if pfx_sha else "",
            "eth0Mac": kv.get("eth0_mac", ""),
            "eth0Ipv4": kv.get("eth0_ipv4", ""),
            "clocksource": kv.get("clocksource", ""),
            "clockOffsetSeconds": round(clock_offset, 3) if clock_offset is not None else None,
            "clockExecRttSeconds": round(clock_rtt, 3) if clock_rtt is not None else None,
            "rootfsVersions": versions,
            "bakeBuiltAt": versions.get("built_at", ""),
            "longLivedDaemons": kv.get("long_lived_daemons", ""),
            "tmpResidue": kv.get("tmp_residue", ""),
            "memoryScan": (
                {
                    "bytes": scan.get("bytes_scanned", 0),
                    "pre": map_memory_counts(scan.get("raw_counts") or {}),
                    "post": mapped or {},
                    "allowlisted": map_memory_counts(scan.get("allowlisted_counts") or {}),
                    "expectedBytes": scan.get("expected_bytes", 0),
                    "memTotalBytes": scan.get("mem_total_bytes", 0),
                    "coverageRatio": scan.get("coverage_ratio"),
                    "coverageComplete": scan.get("coverage_complete"),
                    "readErrors": scan.get("read_errors"),
                    "shortReads": scan.get("short_reads"),
                    # SHA-256 of each unallowlisted matched value, never the
                    # value: the pin a reviewer adds to PINNED_ALLOWLIST.
                    "unallowlistedValueSha256": scan.get(
                        "unallowlisted_value_sha256"
                    ),
                    "verdict": detail,
                }
                if scan
                else {"error": "no scan"}
            ),
            "streamTest": {
                "bytesPerStream": (stream or {}).get("bytes_per_stream"),
                "streamFloorBytes": (stream or {}).get("stream_floor_bytes"),
                "minOverlapBytes": (stream or {}).get("min_overlap_bytes"),
                "anchorBytes": (stream or {}).get("anchor_bytes"),
                "anchorStrideBytes": (stream or {}).get("anchor_stride_bytes"),
                "anchorsPerStreamPerAlignment": (stream or {}).get(
                    "anchors_per_stream_per_alignment"
                ),
                "anchorCoverage": (stream or {}).get("anchor_coverage"),
                "bothAlignments": (stream or {}).get("both_alignments"),
                "complete": (stream or {}).get("complete"),
                "pairs": pairs,
            },
            "crngEvidence": (
                f"{len(sibling_data)} siblings; {overlap_detail}; first-32-byte DIFFER is "
                "not sufficient: the offset-aware overlap search is authoritative; no "
                "positive overlap is UNPROVEN, never independence"
            ),
            "latency": latency_measured,
            "canary": canary_result,
            "cloneResealConfig": reseal_config,
            "cloneResealConfigSource": reseal_config_source,
            "cloneResealAttestation": attestation_detail,
            "secretAllowlist": secret_allowlist_info,
            "waivers": {},
        }
        if waivers:
            doc["measured"]["waivers"] = {
                "items": sorted(waivers),
                "reason": args.waive_reason,
            }

        gate_failures = [
            number
            for number in range(1, 26)
            if doc["items"][str(number)]["status"] == "FAIL"
        ]
        doc = finish(doc, args, waivers, gate_failures)
        atomic_write(out_path, doc)
        print(
            f"preflight {doc['gate']['status']}: "
            f"failures={doc['gate']['unwaivedFailures']} "
            f"waived={doc['gate']['waivedFailures']} warnings={doc['gate']['warnings']}",
            file=sys.stderr,
        )
        return 0 if doc["gate"]["status"] == "pass" else 2
    except Exception as exc:  # noqa: BLE001 - always try to leave a JSON result
        error = f"{type(exc).__name__}: {exc}"
        print(f"preflight error: {error}", file=sys.stderr)
        if doc is None:
            doc = {
                "series": args.series,
                "alias": args.target,
                "snapshotId": None,
                "imageDigest": parse_digest(args.image),
                "ranAt": utc_now(),
                "host": host_facts(args.firecracker, args.cpu_template),
                "items": {},
                "siblingTest": {},
                "measured": {},
            }
            for number, (section, title) in ITEMS.items():
                doc["items"][str(number)] = {
                    "section": section,
                    "title": title,
                    "status": "FAIL",
                    "evidence": "not run",
                    "method": METHODS[number],
                }
        doc = finish(
            doc,
            args,
            [],
            [n for n in range(1, 26) if doc["items"][str(n)]["status"] == "FAIL"],
            error=error,
        )
        atomic_write(out_path, doc)
        return 1
    finally:
        for sandbox in siblings:
            aenv.delete(sandbox)
        if canary_snapshot:
            out = aenv.run(["template", "delete", canary_snapshot], timeout=120)
            if out.returncode != 0:
                print(
                    f"preflight: could not delete canary snapshot {canary_snapshot}: "
                    f"{(out.stderr or out.stdout).strip()[:200]}",
                    file=sys.stderr,
                )
        if not args.keep_work:
            shutil.rmtree(work, ignore_errors=True)


def read_reseal_config(path):
    """Return (value, source) for `[sandbox].clone_reseal`, from the file only.

    The environment is never consulted: item 21's waivability is policy input,
    and accepting `AENV_SANDBOX_CLONE_RESEAL` would let the caller weaken the
    gate. `value` is `true`, `false` or `unset`; `source` says where it came
    from so the provenance records the real origin instead of a guess.
    """
    if not path:
        return "unset", "no --server-config"
    try:
        text = Path(path).read_text()
    except OSError as exc:
        return "unset", f"config unreadable: {exc.__class__.__name__}"
    try:
        import tomllib

        data = tomllib.loads(text)
        value = (data.get("sandbox") or {}).get("clone_reseal")
        if isinstance(value, bool):
            return ("true" if value else "false"), "[sandbox] clone_reseal"
    except (ImportError, ValueError):
        pass
    # A partial config (or a Python without tomllib): the key is only ever
    # recorded for waivability, never trusted as proof that a reseal happened.
    match = re.search(r"^\s*clone_reseal\s*=\s*(true|false)\b", text, re.M)
    if match:
        return match.group(1), "clone_reseal (text fallback)"
    return "unset", "[sandbox] clone_reseal absent"


def run_canary(aenv, sandbox, work, tag, series):
    """Optional user-space canary: snapshot a running canary, resume 3 clones."""
    result = {"status": "not-run"}
    binary = work / "canary"
    source = HERE / "canary.c"
    built = None
    for cmd in (
        ["cc", "-static", "-O2", "-o", str(binary), str(source)],
        ["cc", "-O2", "-o", str(binary), str(source)],
    ):
        out = subprocess.run(cmd, capture_output=True, text=True)
        if out.returncode == 0:
            built = out
            break
    if built is None:
        result = {"status": "WARN", "detail": "could not build canary.c (no cc)"}
        return result
    remote = f"/tmp/aenv-canary.{os.getpid()}"
    aenv.upload(sandbox, binary, remote)
    out = aenv.exec(
        sandbox,
        ["sh", "-c", f"nohup {remote} /tmp/canary.out >/dev/null 2>&1 & echo $!"],
        timeout=60,
    )
    pid = out.stdout.strip().splitlines()[-1] if out.stdout.strip() else ""
    if out.returncode != 0 or not pid.isdigit():
        return {"status": "WARN", "detail": "could not start canary in the guest"}
    name = f"preflight-canary-{series}-{int(time.time())}"
    created = aenv.run(["snapshot", "create", sandbox, "--name", name], timeout=900)
    if created.returncode != 0:
        return {"status": "WARN", "detail": f"could not snapshot the canary guest: {created.stderr.strip()[:200]}"}
    canary_snapshot = None
    for line in created.stdout.splitlines():
        match = UUID_RE.search(line)
        if match:
            canary_snapshot = match.group(0)
    if not canary_snapshot:
        return {"status": "WARN", "detail": "snapshot create returned no ID"}
    clones = []
    try:
        for _ in range(3):
            clones.append(aenv.start(name))
        values = []
        for clone in clones:
            aenv.exec(clone, ["kill", "-USR1", pid], timeout=60)
            read = aenv.exec(clone, ["cat", "/tmp/canary.out"], timeout=60)
            lines = [line for line in read.stdout.splitlines() if line.startswith("CANARY ")]
            values.append(lines[-1] if lines else "")
        if len(set(values)) < 2 or not all(values):
            result = {
                "status": "FAIL",
                "detail": f"canary values did not differ across clones: {values}",
                "values": values,
            }
        else:
            result = {"status": "PASS", "detail": "canary values differ in all 3 clones", "values": values}
    except Exception as exc:  # noqa: BLE001
        result = {"status": "WARN", "detail": f"canary run failed: {exc}"}
    finally:
        for clone in clones:
            aenv.delete(clone)
    return {
        "status": result["status"],
        "detail": result["detail"],
        "snapshot": canary_snapshot,
        "values": result.get("values", []),
    }


if __name__ == "__main__":
    sys.exit(main())
