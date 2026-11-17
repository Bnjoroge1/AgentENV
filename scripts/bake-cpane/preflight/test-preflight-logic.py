#!/usr/bin/env python3
"""Dependency-free checks for preflight verdict and helper logic.

    python3 test-preflight-logic.py

These exercise the real functions with synthetic data: item 19/20 policy,
strict sibling distinctness, offset-aware stream overlap (both alignments,
drift beyond the window, short overlap), kcore coverage/short reads, waiver
protection and per-run work directories.
"""
import argparse
import base64
import importlib.util
import json
import os
import random
import struct
import subprocess
import sys
import tempfile
from pathlib import Path
from types import SimpleNamespace

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import run_preflight as rp  # noqa: E402
import stream_overlap as so  # noqa: E402


def load_memory_scan():
    spec = importlib.util.spec_from_file_location("memory_scan", HERE / "memory-scan.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


memory_scan = load_memory_scan()


def load_validator():
    spec = importlib.util.spec_from_file_location(
        "validate_preflight", HERE / "validate-preflight.py"
    )
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


validator = load_validator()
checks = 0
failures = []


def check(name, condition, detail=""):
    global checks
    checks += 1
    if condition:
        print(f"ok - {name}")
    else:
        print(f"not ok - {name}: {detail}", file=sys.stderr)
        failures.append(name)


# ---- kernel policy --------------------------------------------------------
check("preloop3 requires VMGenID", rp.kernel_requires_vmgenid("6.18.0-preloop3"))
check("preloop4 requires VMGenID", rp.kernel_requires_vmgenid("6.18.0-preloop4"))
check("preloop10 requires VMGenID", rp.kernel_requires_vmgenid("6.18.0-preloop10"))
check("preloop2 does not require VMGenID", not rp.kernel_requires_vmgenid("6.18.0-preloop2"))
check("unknown kernel does not auto-require", not rp.kernel_requires_vmgenid("7.0.0-42-generic"))

# ---- item 20 mitigation ---------------------------------------------------
check("mitigation requires --require-vmgenid", not rp.mitigation_holds(False, "PASS", "PASS", "PASS"))
check("mitigation requires item 8 PASS", not rp.mitigation_holds(True, "WARN", "PASS", "PASS"))
check("mitigation requires item 9 PASS", not rp.mitigation_holds(True, "PASS", "FAIL", "PASS"))
check("mitigation requires item 21 PASS", not rp.mitigation_holds(True, "PASS", "PASS", "FAIL"))
check("mitigation holds when all four hold", rp.mitigation_holds(True, "PASS", "PASS", "PASS"))

status, evidence, reason = rp.item20_verdict(True, True, [{"overlap": None}], False, [], True, "1 pair")
check("bake + mitigation downgrades to WARN", status == "WARN", status)
check("conditional reason is recorded", bool(reason) and "items 8/9" in reason, reason)
check("bake without mitigation stays FAIL", rp.item20_verdict(True, False, [], False, [], True, "none")[0] == "FAIL")
check("CRNG overlap FAILs in bake mode", rp.item20_verdict(True, True, [], True, [], False, "x")[0] == "FAIL")
check("identity duplicate FAILs", rp.item20_verdict(True, True, [], False, ["machine-id"], True, "x")[0] == "FAIL")
check("unproven standalone FAILs", rp.item20_verdict(False, False, [{"overlap": None}], False, [], True, "x")[0] == "FAIL")
check("clean standalone still FAILs (no attestation)", rp.item20_verdict(False, False, [], False, [], False, "x")[0] == "FAIL")

# ---- item 21 reseal attestation ------------------------------------------
def attestation_line(nonce, machine_id, boot_id, bits=512, attempt=1):
    payload = {
        "version": 1,
        "nonce": nonce,
        "machine_id": machine_id,
        "boot_id": boot_id,
        "entropy_bits": bits,
        "attempt": attempt,
        "timestamp": "2026-11-04T00:00:00Z",
    }
    return base64.b64encode(json.dumps(payload).encode()).decode()


def with_attestation(entry, nonce, machine_id=None, boot_id=None, bits=512):
    entry = dict(entry)
    entry["RESEAL_ATTESTATION"] = attestation_line(
        nonce,
        machine_id if machine_id is not None else entry["MACHINE_ID"],
        boot_id if boot_id is not None else entry["BOOT_ID"],
        bits,
    )
    return entry


# Disjoint 32 MiB windows: the cloned-CRNG-with-drift shape is unproven, so
# only the per-clone attestation can justify item 21 PASS.
sib_a = {"MACHINE_ID": "machine-a", "BOOT_ID": "boot-a", "HOSTNAME": "host-a"}
sib_b = {"MACHINE_ID": "machine-b", "BOOT_ID": "boot-b", "HOSTNAME": "host-b"}
sib_c = {"MACHINE_ID": "machine-c", "BOOT_ID": "boot-c", "HOSTNAME": "host-c"}
att_a = with_attestation(sib_a, "0" * 32)
att_b = with_attestation(sib_b, "1" * 32)
att_c = with_attestation(sib_c, "2" * 32)
att_ok, att_detail = rp.attestation_verdict([att_a, att_b, att_c])
check("distinct attestations with live identity verify", att_ok, att_detail)

# One inherited file (identical nonce and parent identity on every sibling):
# this is exactly the N1 construction.
parent = {"MACHINE_ID": "parent-machine", "BOOT_ID": "parent-boot"}
inherited = [with_attestation(parent, "f" * 32, "parent-machine", "parent-boot")] * 3
inh_ok, inh_detail = rp.attestation_verdict(inherited)
check("an inherited identical attestation is rejected", not inh_ok, inh_detail)
check("inherited nonce is named in the detail", "not distinct" in inh_detail, inh_detail)

# The full N1 construction through the real verdicts: disjoint streams (no
# positive overlap), unique identity, the parent's dmesg line, VMGenID live and
# clone_reseal=true. The inherited attestation is the only reseed evidence, and
# it must not let item 21 pass or item 20 take its conditional WARN.
n1_item21 = rp.item21_verdict(
    True, "", [], True, False, True, False, inh_detail, True, 0.0,
    "3 sibling pairs; largest identical run=0 B", True, True, "true (config)",
)[0]
n1_item20 = rp.item20_verdict(
    True, rp.mitigation_holds(True, "PASS", "PASS", n1_item21),
    [{"overlap": None}], False, [], True, "3 sibling pairs; largest identical run=0 B",
)[0]
check("N1: inherited reseed evidence cannot publish a cloned CRNG",
      n1_item21 == "FAIL" and n1_item20 == "FAIL", (n1_item21, n1_item20))

missing_ok, missing_detail = rp.attestation_verdict([att_a, att_b, dict(sib_c)])
check("a sibling missing the attestation fails closed", not missing_ok, missing_detail)

wrong_id_ok, _ = rp.attestation_verdict(
    [with_attestation(sib_a, "3" * 32, "another-machine"), att_b, att_c]
)
check("an attestation for another clone's machine-id is rejected", not wrong_id_ok)

wrong_boot_ok, _ = rp.attestation_verdict(
    [with_attestation(sib_a, "4" * 32, sib_a["MACHINE_ID"], "another-boot"), att_b, att_c]
)
check("an attestation for another clone's boot_id is rejected", not wrong_boot_ok)

weak_ok, weak_detail = rp.attestation_verdict(
    [with_attestation(sib_a, "5" * 32, bits=511), att_b, att_c]
)
check("credited entropy below 512 bits is rejected", not weak_ok, weak_detail)

malformed = dict(att_a)
malformed["RESEAL_ATTESTATION"] = "not-base64!"
check("a malformed attestation fails closed", not rp.attestation_verdict([malformed, att_b, att_c])[0])

check("partial identity FAILs item 21",
      rp.item21_verdict(True, "", ["machine-id"], True, False, True, True, "", True, 0.0,
                        "x", False, True, "cfg")[0] == "FAIL")
check("CRNG overlap FAILs item 21",
      rp.item21_verdict(True, "", [], True, True, False, True, "", True, 0.0,
                        "x", False, True, "cfg")[0] == "FAIL")
check("unproven without attestation FAILs item 21",
      rp.item21_verdict(True, "", [], True, False, True, False, "missing", True, 0.0,
                        "x", False, False, "cfg")[0] == "FAIL")
# The N1 regression: the inherited dmesg line and VMGenID are supporting
# evidence only; neither can substitute for the per-clone attestation.
check("unproven with only dmesg reseed evidence FAILs item 21",
      rp.item21_verdict(True, "", [], True, False, True, False, "missing", True, 0.0,
                        "x", True, False, "cfg")[0] == "FAIL")
check("unproven with only VMGenID evidence FAILs item 21",
      rp.item21_verdict(True, "", [], True, False, True, False, "missing", True, 0.0,
                        "x", False, True, "cfg")[0] == "FAIL")
status21, evidence21, infra21 = rp.item21_verdict(
    True, "", [], True, False, True, True, att_detail, True, 0.0,
    "x", False, False, "true (config)",
)
check("unproven with a verified per-clone attestation PASSes item 21",
      status21 == "PASS" and "per-clone attestation" in evidence21, evidence21)
check("dmesg/VMGenID stay supporting detail in the evidence",
      "supporting visual evidence only" in evidence21, evidence21)
check("attestation PASS is not an infrastructure failure", not infra21)
check("missing sibling is infrastructure FAIL",
      rp.item21_verdict(False, "missing", [], True, False, True, True, "", True, 0.0,
                        "x", False, False, "cfg")[2])
check("incomplete stream is infrastructure FAIL",
      rp.item21_verdict(True, "", [], False, False, True, True, "", True, 0.0,
                        "x", False, False, "cfg")[2])

# Item 20 may use the conditional WARN only when the attestation-backed item 21
# and items 8/9 PASS in the same run.
mitigation = rp.mitigation_holds(True, "PASS", "PASS", status21)
status20, _, reason20 = rp.item20_verdict(
    True, mitigation, [{"overlap": None}], False, [], True, "disjoint"
)
check("attested reseal allows the item 20 conditional WARN", status20 == "WARN", status20)
check("attested conditional WARN is recorded", bool(reason20))
status20_no_vmgenid, _, _ = rp.item20_verdict(
    True, rp.mitigation_holds(True, "WARN", "PASS", status21),
    [{"overlap": None}], False, [], True, "disjoint",
)
check("item 20 stays FAIL without items 8/9 PASS", status20_no_vmgenid == "FAIL", status20_no_vmgenid)
status20_inherited, _, _ = rp.item20_verdict(
    True, rp.mitigation_holds(True, "PASS", "PASS", "FAIL"),
    [{"overlap": None}], False, [], True, "disjoint",
)
check("item 20 stays FAIL when item 21 did not pass", status20_inherited == "FAIL", status20_inherited)

# ---- item 2 ssh -----------------------------------------------------------
check("ssh PASS with no keys and disabled units",
      rp.ssh_verdict("PASS", "", "", "disabled", "disabled")[0] == "PASS")
check("guest FAIL wins even with no key files",
      rp.ssh_verdict("FAIL", "ssh.socket enabled", "", "disabled", "enabled")[0] == "FAIL")
check("masked units are accepted by item 2",
      rp.ssh_verdict("PASS", "", "", "masked", "masked")[0] == "PASS")
check("missing ssh socket KV FAILs",
      rp.ssh_verdict("PASS", "", "", "disabled", "unknown")[0] == "FAIL")
check("host keys FAIL regardless of guest NOTE",
      rp.ssh_verdict("PASS", "", "/etc/ssh/ssh_host_rsa_key", "disabled", "disabled")[0] == "FAIL")

# N2 regression: execute the REAL item-2 block from preflight-guest.sh with
# stubbed systemctl/ls (no host keys, both units disabled) and feed its actual
# output to the real parser. A hand-written "PASS" would mask a guest NOTE.
guest_source = (HERE / "preflight-guest.sh").read_text()
_start = guest_source.index("# ---- 2. ssh host keys")
_end = guest_source.index("# ---- 3. random-seed")
guest_item2 = guest_source[_start:_end]
guest_prelude = r"""
set -u
emit() { printf 'CHECK %s %s - %s\n' "$1" "$2" "$(printf '%s' "$3" | tr '\n' ' ')"; }
kv() { printf 'KV %s %s\n' "$1" "$(printf '%s' "$2" | tr '\n' ' ')"; }
flat() { tr '\n' ',' | sed 's/,$//'; }
kv_count() { printf '%s' "$2" | awk -F, 'NF { print NF; next } { print 0 }'; }
ls() { :; }
systemctl() { case "$1" in is-enabled) echo disabled ;; *) echo inactive ;; esac; }
"""
real_item2 = subprocess.run(
    ["sh", "-c", guest_prelude + guest_item2],
    capture_output=True, text=True, timeout=60,
)
real_lines = [line for line in real_item2.stdout.splitlines() if line.startswith("CHECK 2 ")]
check("the real guest item-2 block reports", bool(real_lines), real_item2.stderr)
check(
    "the real clean-path guest line is PASS, not NOTE",
    bool(real_lines) and all(" PASS " in line for line in real_lines),
    real_lines,
)
real_checks, real_kv, real_ended, real_malformed, _real_hits = rp.parse_guest_output(
    real_item2.stdout + "PREFLIGHT_END\n"
)
real_status, real_detail = rp.guest_primary(real_checks, 2)
check("the real guest line parses to a verdict", real_status in ("PASS", "FAIL", "WARN"), real_status)
real_verdict, real_evidence = rp.ssh_verdict(
    real_status,
    real_detail,
    real_kv.get("ssh_host_key_files", ""),
    real_kv.get("ssh_enabled", ""),
    real_kv.get("ssh_socket_enabled", ""),
)
check(
    "item 2 PASSes on the real clean-path guest output",
    real_status == "PASS" and real_verdict == "PASS",
    f"status={real_status} verdict={real_verdict} evidence={real_evidence}",
)
check("the real item-2 output has the end sentinel and no malformed lines",
      real_ended and not real_malformed, real_malformed)

# ---- item 19 docker -------------------------------------------------------
check("healthy captured dockerd PASSes", rp.docker_verdict("overlay2 systemd 28", "overlay2", 3, 0)[0] == "PASS")
check("a container in the parent FAILs", rp.docker_verdict("overlay2 systemd 28", "overlay2", 3, 1)[0] == "FAIL")
check("non-overlay2 storage FAILs", rp.docker_verdict("vfs systemd 28", "vfs", 3, 0)[0] == "FAIL")
check("no baked images FAILs", rp.docker_verdict("overlay2 systemd 28", "overlay2", 0, 0)[0] == "FAIL")
check("inactive dockerd FAILs", rp.docker_verdict("", "", 0, 0, "inactive", "inactive", "masked")[0] == "FAIL")

# ---- strict sibling predicates -------------------------------------------
a = {"MACHINE_ID": "a", "BOOT_ID": "b1", "HOSTNAME": "h1", "SSH_FPS": "k1"}
b = {"MACHINE_ID": "b", "BOOT_ID": "b2", "HOSTNAME": "h2", "SSH_FPS": "k2"}
c = {"MACHINE_ID": "c", "BOOT_ID": "b3", "HOSTNAME": "h3", "SSH_FPS": "k3"}
check("all distinct when every sibling differs", rp.all_distinct([a, b, c], "MACHINE_ID"))
check("partial identity is not distinct", not rp.all_distinct([a, a, b], "MACHINE_ID"))
check("missing sibling is not distinct", not rp.all_distinct([a, b, {}], "MACHINE_ID"))
check("identity duplicates list names machine-id", "machine-id" in rp.identity_duplicates([a, a, b]))
check("sibling errors are incomplete", not rp.sibling_complete([a, b], ["sid: timeout"]))
check("empty sibling record is incomplete", not rp.sibling_complete([a, {}], []))

# ---- stream overlap, both alignments and drift ---------------------------
base = random.Random(7).randbytes(1 << 20)
check("identical streams overlap", so.pair_overlap(base, base)["overlap"]["identical_run"] == len(base))
check("B ahead is found", so.pair_overlap(base, base[128 << 10 :])["overlap"] is not None)
check("A ahead is found", so.pair_overlap(base[128 << 10 :], base)["overlap"] is not None)
check("a 128 KiB overlap is found", so.pair_overlap(base[: (256 << 10)], base[128 << 10 : 384 << 10])["overlap"] is not None)
# 33 MiB of drift on a 32 MiB window has no shared bytes: unproven, not independent.
left = random.Random(11).randbytes(32 << 20)
right = random.Random(12).randbytes(32 << 20)
check("disjoint windows are unproven", so.pair_overlap(left, right)["unproven"])
# A 64 KiB run is below the 128 KiB detection floor; report unproven.
short_a = base[: (128 << 10)]
short_b = base[(64 << 10) : (192 << 10)]
check("run below floor is unproven", so.pair_overlap(short_a, short_b)["unproven"])

# ---- kcore coverage -------------------------------------------------------
def make_kcore(path, declared, actual):
    ident = b"\x7fELF\x02\x01\x01" + b"\x00" * 9
    phoff = 64
    header = ident + struct.pack("<HHIQQQIHHHHHH", 2, 62, 1, 0, phoff, 0, 0, 64, 56, 1, 0, 0, 0)
    phdr = struct.pack(
        "<IIQQQQQQ", 1, 4, 0x1000, 0xFFFF888000000000, 0, declared, declared, 0
    )
    with open(path, "wb") as fh:
        fh.write(header + phdr + b"\x00" * (0x1000 - len(header) - len(phdr)))
        fh.write(b"\x00" * actual)


with tempfile.TemporaryDirectory() as td:
    complete = os.path.join(td, "complete.kcore")
    short = os.path.join(td, "short.kcore")
    make_kcore(complete, 1 << 20, 1 << 20)
    make_kcore(short, 2 << 20, 1 << 20)
    ok = memory_scan.scan(complete, total_override=1 << 20)
    check("complete synthetic kcore is complete", ok["coverage_complete"], ok)
    bad = memory_scan.scan(short, total_override=2 << 20)
    check("truncated kcore is incomplete", not bad["coverage_complete"], bad)
    check("truncated kcore reports short coverage", bad["bytes_scanned"] < bad["expected_bytes"], bad)

def make_kcore_payload(path, declared, payload):
    ident = b"\x7fELF\x02\x01\x01" + b"\x00" * 9
    phoff = 64
    header = ident + struct.pack("<HHIQQQIHHHHHH", 2, 62, 1, 0, phoff, 0, 0, 64, 56, 1, 0, 0, 0)
    phdr = struct.pack(
        "<IIQQQQQQ", 1, 4, 0x1000, 0xFFFF888000000000, 0, declared, declared, 0
    )
    with open(path, "wb") as fh:
        fh.write(header + phdr + b"\x00" * (0x1000 - len(header) - len(phdr)))
        pad = max(0, (declared - len(payload)) // 2)
        fh.write(b"\x00" * pad + payload + b"\x00" * (declared - pad - len(payload)))


FIXTURE_JWT = (b"eyJ" + b"a" * 20 + b"." + b"b" * 20 + b"." + b"c" * 20)
FIXTURE_SSH = b"ssh-ed25519 AAAA" + b"B" * 60 + b" example@doc"
FOREIGN_SSH = b"ssh-ed25519 AAAA" + b"C" * 60 + b" real@host"
with tempfile.TemporaryDirectory() as td:
    fixture_dir = Path(td) / "fixture"
    fixture_dir.mkdir()
    (fixture_dir / "doc.py").write_bytes(FIXTURE_SSH + b"\n" + FIXTURE_JWT + b"\n")
    saved_roots = memory_scan.FIXTURE_ROOTS
    memory_scan.FIXTURE_ROOTS = (str(fixture_dir),)
    try:
        k = os.path.join(td, "fixture.kcore")
        make_kcore_payload(k, 1 << 20, FIXTURE_SSH + b"\n" + FIXTURE_JWT)
        res = memory_scan.scan(k, total_override=1 << 20)
        check("fixture ssh public key in RAM is provenanced, not counted",
              res["counts"]["ssh_public_key"] == 0
              and res["allowlisted_counts"]["ssh_public_key"] == 1, res["counts"])
        check("fixture JWT in RAM is provenanced, not counted",
              res["counts"]["jwt"] == 0 and res["allowlisted_counts"]["jwt"] == 1,
              res["counts"])
        k2 = os.path.join(td, "foreign.kcore")
        make_kcore_payload(k2, 1 << 20, FOREIGN_SSH)
        res2 = memory_scan.scan(k2, total_override=1 << 20)
        check("a non-fixture ssh public key still counts",
              res2["counts"]["ssh_public_key"] == 1
              and res2["allowlisted_counts"]["ssh_public_key"] == 0, res2["counts"])
    finally:
        memory_scan.FIXTURE_ROOTS = saved_roots


# ---- memory verdict fail-closed ------------------------------------------
clean = {"coverage_complete": True, "expected_bytes": 10, "bytes_scanned": 10,
         "mem_total_bytes": 10, "coverage_ratio": 1.0, "read_errors": 0,
         "short_reads": 0, "counts": {}, "allowlisted_counts": {}, "self_source_hits": 0}
check("clean memory scan PASSes", rp.memory_verdict(clean)[0] == "PASS")
one_token = dict(clean, counts={"github_token": 1})
check("one github_token FAILs", rp.memory_verdict(one_token)[0] == "FAIL")
one_aws = dict(clean, counts={"aws_access_key_id": 1})
check("one AKIA FAILs", rp.memory_verdict(one_aws)[0] == "FAIL")
partial = dict(clean, coverage_complete=False, bytes_scanned=5)
check("partial coverage FAILs as infrastructure", rp.memory_verdict(partial)[0] == "FAIL" and rp.memory_verdict(partial)[3])
check("missing scan FAILs", rp.memory_verdict(None)[0] == "FAIL")

# ---- item 5 content-pinned secret allowlist ------------------------------
# The fixture is a byte-for-byte copy of gh-runner-images PR #2
# scripts/secret-scan-allowlist.txt, so these checks exercise the real format
# the image gate and the guest now share.
SECRET_ALLOWLIST_FIXTURE = HERE / "testdata" / "secret-scan-allowlist.txt"
reference_pins = rp.load_secret_allowlist(str(SECRET_ALLOWLIST_FIXTURE))
check("the image gate allowlist parses with the real parser",
      reference_pins is not None and len(reference_pins) == 30,
      len(reference_pins or []))
check("no reference entry is path-only",
      all(pin["sha256"] and pin["path"] and pin["rule"] for pin in (reference_pins or [])))


def secret_kv(total, overflow="0", failed="0", history=""):
    return {
        "secret_scan_failed": failed,
        "secret_hit_total": str(total),
        "secret_hit_overflow": str(overflow),
        "history_paths": history,
    }


aws_hit = {
    "class": "aws-access-key-id",
    "path": "/root/.local/share/pipx/venvs/ansible-core/lib/python3.12/"
            "site-packages/ansible_collections/community/aws/plugins/modules/"
            "sts_session_token.py",
    "sha256": "3458c1a42dfde7200a8741178aad6a82ebab6e51a179e5b0306db5fb310d3dba",
}
status, evidence, info = rp.secret_scan_verdict(
    secret_kv(1), [aws_hit], reference_pins, str(SECRET_ALLOWLIST_FIXTURE), "", "FAIL"
)
check("exact class/path/sha256 match suppresses a public fixture",
      status == "PASS" and len(info["suppressed"]) == 1 and not info["unsuppressed"],
      (status, evidence, info))

changed = dict(aws_hit, sha256="0" * 64)
status, evidence, info = rp.secret_scan_verdict(
    secret_kv(1), [changed], reference_pins, str(SECRET_ALLOWLIST_FIXTURE), "", "FAIL"
)
check("a changed sha256 is not suppressed",
      status == "FAIL" and "sha256 mismatch" in evidence and changed["sha256"] in evidence,
      evidence)

wrong_class = dict(aws_hit, **{"class": "jwt-token"})
status, evidence, info = rp.secret_scan_verdict(
    secret_kv(1), [wrong_class], reference_pins, str(SECRET_ALLOWLIST_FIXTURE), "", "FAIL"
)
check("a class mismatch is not suppressed",
      status == "FAIL" and "no content pin" in evidence, evidence)

unknown_class = dict(aws_hit, **{"class": "token-ish"})
status, evidence, info = rp.secret_scan_verdict(
    secret_kv(1), [unknown_class], reference_pins, str(SECRET_ALLOWLIST_FIXTURE), "", "FAIL"
)
check("an unknown hit class fails closed",
      status == "FAIL" and "unknown secret class" in evidence, evidence)

with tempfile.TemporaryDirectory() as td:
    path_only = Path(td) / "path-only.txt"
    path_only.write_text("jwt-token\t^root/x\\.py$\n")
    try:
        rp.load_secret_allowlist(str(path_only))
        rejected = False
    except ValueError:
        rejected = True
    check("a path-only allowlist entry is rejected", rejected)
    status, evidence, info = rp.secret_scan_verdict(
        secret_kv(0), [], None, str(path_only),
        "allowlist line 1 has no rule, path and sha256", "PASS",
    )
    check("an invalid allowlist fails closed even without hits",
          status == "FAIL" and info["state"] == "invalid", (status, evidence, info))

    missing = str(Path(td) / "absent.txt")
    status, evidence, info = rp.secret_scan_verdict(
        secret_kv(1), [aws_hit], None, missing, "", "FAIL"
    )
    check("a missing allowlist leaves hits unsuppressed and fails",
          status == "FAIL" and "secret allowlist absent" in evidence
          and info["state"] == "absent",
          (status, evidence, info))
    status, evidence, info = rp.secret_scan_verdict(
        secret_kv(0), [], None, missing, "", "PASS"
    )
    check("a missing allowlist with no hits passes and is recorded",
          status == "PASS" and info["state"] == "absent" and info["entries"] == 0,
          (status, evidence, info))

status, evidence, info = rp.secret_scan_verdict(
    secret_kv(1, overflow="1"), [aws_hit], reference_pins,
    str(SECRET_ALLOWLIST_FIXTURE), "", "FAIL",
)
check("an exhausted hash budget fails closed",
      status == "FAIL" and "hash cap" in evidence, evidence)

status, evidence, info = rp.secret_scan_verdict(
    dict(secret_kv(1), token_scan_paths=aws_hit["path"]), [aws_hit],
    reference_pins, str(SECRET_ALLOWLIST_FIXTURE), "", "FAIL",
)
check("an aggregate path covered by a pinned hit PASSes", status == "PASS", evidence)

status, evidence, info = rp.secret_scan_verdict(
    dict(secret_kv(1), token_scan_paths="/root/not-emitted.py"), [aws_hit],
    reference_pins, str(SECRET_ALLOWLIST_FIXTURE), "", "FAIL",
)
check("an aggregate path with no structured hit fails closed",
      status == "FAIL" and "has no structured hit" in evidence, evidence)

# Guest hit lines keep the path intact (it may contain spaces) and reject a
# malformed hash instead of guessing.
host_key = "/etc/ssh/ssh_host_ed25519_key"
real_checks, real_kv, real_ended, real_malformed, real_hits = rp.parse_guest_output(
    f"KV secret_hit private-key {'a' * 64} {host_key} with space\n"
    "KV secret_hit private-key not-a-hash /x\nPREFLIGHT_END\n"
)
check("structured guest hits parse class, sha256 and path",
      len(real_hits) == 1 and real_hits[0]["class"] == "private-key"
      and real_hits[0]["path"] == host_key + " with space", real_hits)
check("a malformed structured hit is rejected",
      len(real_malformed) == 1, real_malformed)

# ---- waivers --------------------------------------------------------------
for item in (1, 2, 3, 4, 5, 16, 19, 20):
    try:
        rp.parse_waivers(str(item))
        rejected = False
    except argparse.ArgumentTypeError:
        rejected = True
    check(f"item {item} waiver is rejected", rejected)
check("item 6 waiver is accepted", rp.parse_waivers("6") == [6])
check("item 21 waiver is accepted while clone_reseal is absent", rp.parse_waivers("21") == [21])

# finish() refuses a waiver on an infrastructure failure even for a waivable item.
args = SimpleNamespace(
    series="github24", require_vmgenid=False, waive_reason="test-only",
    measure_latency=0, single_capture=False, aliases=None,
    firecracker="", cpu_template="",
)
doc = rp.build_document(args, "alias", "01a1a83e-a6a2-7261-905a-8bb6a4b463cf")
for number in range(1, 26):
    rp.set_item(doc, number, "PASS", "ok")
rp.set_infra_fail(doc, 7, "scan did not run")
doc = rp.finish(doc, args, [7], [7])
check("infrastructure waiver is refused", doc["gate"]["status"] == "fail" and 7 in doc["gate"]["unwaivedFailures"], doc["gate"])
check("waiver refusal is recorded", doc.get("waiverRefusals", [{}])[0].get("item") == 7, doc.get("waiverRefusals"))

# Item 19 is a hard gate: docker must already run in the captured parent.
doc19 = rp.build_document(args, "alias", "01a1a83e-a6a2-7261-905a-8bb6a4b463cf")
for number in range(1, 26):
    rp.set_item(doc19, number, "PASS", "ok")
rp.set_item(doc19, 19, "FAIL", "dockerd inactive")
doc19 = rp.finish(doc19, args, [], [19])
check("item 19 raw FAIL stays FAIL", doc19["items"]["19"]["status"] == "FAIL")
check("item 19 blocks the gate", doc19["gate"]["status"] == "fail" and 19 in doc19["gate"]["unwaivedFailures"], doc19["gate"])
check("item 19 has no policy downgrade", "policy" not in doc19["items"]["19"] and "policyDowngrades" not in doc19["gate"])

# Item 21 is waivable only while clone_reseal is not active.
def item21_doc(config_value):
    doc = rp.build_document(args, "alias", "01a1a83e-a6a2-7261-905a-8bb6a4b463cf")
    for number in range(1, 26):
        rp.set_item(doc, number, "PASS", "ok")
    rp.set_item(doc, 21, "FAIL", "cloned CRNG")
    doc["measured"]["cloneResealConfig"] = config_value
    return rp.finish(doc, args, [21], [21])

doc21_old = item21_doc("false")
check("item 21 waiver passes when clone_reseal is absent", doc21_old["gate"]["status"] == "pass" and doc21_old["items"]["21"].get("waived") is True, doc21_old["gate"])
doc21_new = item21_doc("true")
check("item 21 waiver is refused when clone_reseal is active", doc21_new["gate"]["status"] == "fail" and doc21_new["items"]["21"].get("waiverRefused") is True, doc21_new["gate"])

# ---- work directory -------------------------------------------------------
with tempfile.TemporaryDirectory() as td:
    work = rp.prepare_workdir(td)
    check("work is a child of --work-dir", Path(work).parent == Path(td), work)
    check("work is 0700", (os.stat(work).st_mode & 0o777) == 0o700, oct(os.stat(work).st_mode & 0o777))

# ---- guest protocol sentinel ---------------------------------------------
parsed = rp.parse_guest_output("CHECK 1 PASS - ok\n")
check("missing PREFLIGHT_END is detected", parsed[2] is False)
parsed = rp.parse_guest_output("CHECK 1\nPREFLIGHT_END\n")
check("malformed CHECK is detected", parsed[3] != [])
parsed = rp.parse_guest_output("CHECK 1 PASS - ok\nKV x y\nPREFLIGHT_END\n")
check("well-formed guest output is accepted", parsed[2] and not parsed[3])

# ---- reseal config provenance (file only) --------------------------------
with tempfile.TemporaryDirectory() as td:
    configured = Path(td) / "configured.toml"
    configured.write_text("[sandbox]\nclone_reseal = false\n")
    check("config file records its value and source",
          rp.read_reseal_config(str(configured)) == ("false", "[sandbox] clone_reseal"),
          rp.read_reseal_config(str(configured)))
    fallback = Path(td) / "fallback.toml"
    fallback.write_text("[other]\nclone_reseal = true\n")
    check("text fallback records its real source",
          rp.read_reseal_config(str(fallback)) == ("true", "clone_reseal (text fallback)"),
          rp.read_reseal_config(str(fallback)))
    absent = Path(td) / "absent.toml"
    absent.write_text("[sandbox]\nname = 'x'\n")
    check("absent key is unset and says so",
          rp.read_reseal_config(str(absent)) == ("unset", "[sandbox] clone_reseal absent"),
          rp.read_reseal_config(str(absent)))
    check("no config path is unset", rp.read_reseal_config("")[0] == "unset")
    previous = os.environ.get("AENV_SANDBOX_CLONE_RESEAL")
    os.environ["AENV_SANDBOX_CLONE_RESEAL"] = "true"
    try:
        check("the environment cannot set clone_reseal",
              rp.read_reseal_config(str(absent))[0] == "unset")
    finally:
        if previous is None:
            os.environ.pop("AENV_SANDBOX_CLONE_RESEAL", None)
        else:
            os.environ["AENV_SANDBOX_CLONE_RESEAL"] = previous

# ---- validator gate consistency ------------------------------------------
check("validator and preflight protected sets agree and include 19",
      set(rp.NON_WAIVABLE) == set(validator.PROTECTED_ITEMS) and 19 in rp.NON_WAIVABLE,
      (sorted(rp.NON_WAIVABLE), sorted(validator.PROTECTED_ITEMS)))

args_v = SimpleNamespace(
    series="github24", require_vmgenid=False, waive_reason="",
    measure_latency=0, single_capture=False, aliases=None,
    firecracker="", cpu_template="",
)
with tempfile.TemporaryDirectory() as td:
    good = rp.build_document(args_v, "a", "01a1a83e-a6a2-7261-905a-8bb6a4b463cf")
    for n in range(1, 26):
        rp.set_item(good, n, "PASS", "ok")
    good["gate"] = {"status": "pass", "unwaivedFailures": [], "waivedFailures": [], "warnings": []}
    good["waivers"] = []
    good["siblingTest"] = {
        key: "DIFFER" for key in
        ("urandom", "uuid5", "pySecrets", "openssl", "machineId", "hostname",
         "sshKeys", "mac", "ip", "dockerId")
    }
    good["measured"] = {
        "machineId": "", "bootId": "", "randomSeedSha256": "",
        "sshHostKeyFingerprints": [], "eth0Mac": "", "eth0Ipv4": "",
        "clocksource": "", "clockOffsetSeconds": 0.0, "rootfsVersions": {},
        "memoryScan": {}, "crngEvidence": "",
    }
    path = os.path.join(td, "good.json")
    with open(path, "w") as fh:
        json.dump(good, fh)
    check("validator accepts a consistent pass", validator.validate(path) == [], validator.validate(path))
    bad = json.loads(json.dumps(good))
    bad["gate"]["status"] = "pass"
    bad["gate"]["unwaivedFailures"] = [1]
    bad["items"]["1"]["status"] = "FAIL"
    path = os.path.join(td, "bad.json")
    with open(path, "w") as fh:
        json.dump(bad, fh)
    check("validator rejects pass with unwaived FAIL", bool(validator.validate(path)))
    extra = json.loads(json.dumps(good))
    extra["items"]["26"] = extra["items"]["1"]
    path = os.path.join(td, "extra.json")
    with open(path, "w") as fh:
        json.dump(extra, fh)
    check("validator rejects item 26", bool(validator.validate(path)))
    protected = json.loads(json.dumps(good))
    protected["items"]["1"]["status"] = "FAIL"
    protected["items"]["1"]["waived"] = True
    protected["gate"]["waivedFailures"] = [1]
    protected["gate"]["unwaivedFailures"] = []
    path = os.path.join(td, "protected.json")
    with open(path, "w") as fh:
        json.dump(protected, fh)
    check("validator rejects a protected-item waiver", bool(validator.validate(path)))

    docker_waived = json.loads(json.dumps(good))
    docker_waived["items"]["19"]["status"] = "FAIL"
    docker_waived["items"]["19"]["waived"] = True
    docker_waived["gate"]["waivedFailures"] = [19]
    docker_waived["gate"]["unwaivedFailures"] = []
    path = os.path.join(td, "docker-waived.json")
    with open(path, "w") as fh:
        json.dump(docker_waived, fh)
    check("validator rejects an item 19 waiver", bool(validator.validate(path)))

    docker_fail = json.loads(json.dumps(good))
    docker_fail["items"]["19"]["status"] = "FAIL"
    docker_fail["gate"]["status"] = "fail"
    docker_fail["gate"]["unwaivedFailures"] = [19]
    path = os.path.join(td, "docker-fail.json")
    with open(path, "w") as fh:
        json.dump(docker_fail, fh)
    check("validator accepts a hard item 19 gate failure", validator.validate(path) == [], validator.validate(path))

    reseal_old = json.loads(json.dumps(good))
    reseal_old["items"]["21"]["status"] = "FAIL"
    reseal_old["items"]["21"]["waived"] = True
    reseal_old["gate"]["waivedFailures"] = [21]
    reseal_old["gate"]["unwaivedFailures"] = []
    reseal_old["measured"]["cloneResealConfig"] = "false"
    path = os.path.join(td, "reseal-old.json")
    with open(path, "w") as fh:
        json.dump(reseal_old, fh)
    check("validator accepts item 21 waiver while clone_reseal is absent", validator.validate(path) == [], validator.validate(path))
    reseal_old["measured"]["cloneResealConfig"] = "true"
    path = os.path.join(td, "reseal-active.json")
    with open(path, "w") as fh:
        json.dump(reseal_old, fh)
    check("validator rejects item 21 waiver while clone_reseal is active", bool(validator.validate(path)))

if failures:
    print(f"FAILED: {', '.join(failures)}", file=sys.stderr)
    sys.exit(1)
print(f"1..{checks}")
