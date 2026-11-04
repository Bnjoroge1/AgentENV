#!/usr/bin/env python3
"""Dependency-free checks for preflight verdict and helper logic.

    python3 test-preflight-logic.py

These exercise the real functions with synthetic data: item 19/20 policy,
strict sibling distinctness, offset-aware stream overlap (both alignments,
drift beyond the window, short overlap), kcore coverage/short reads, waiver
protection and per-run work directories.
"""
import argparse
import importlib.util
import os
import random
import struct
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

# ---- item 21 reseal -------------------------------------------------------
check("partial identity FAILs item 21",
      rp.item21_verdict(True, "", ["machine-id"], True, False, True, True, True, 0.0,
                        "x", False, True, "cfg")[0] == "FAIL")
check("CRNG overlap FAILs item 21",
      rp.item21_verdict(True, "", [], True, True, False, True, True, 0.0,
                        "x", False, True, "cfg")[0] == "FAIL")
check("unproven without reseed evidence FAILs item 21",
      rp.item21_verdict(True, "", [], True, False, True, False, True, 0.0,
                        "x", False, False, "cfg")[0] == "FAIL")
check("unproven with dmesg reseed evidence PASSes item 21",
      rp.item21_verdict(True, "", [], True, False, True, True, True, 0.0,
                        "x", True, False, "cfg")[0] == "PASS")
check("unproven with VMGenID evidence PASSes item 21",
      rp.item21_verdict(True, "", [], True, False, True, True, True, 0.0,
                        "x", False, True, "cfg")[0] == "PASS")
check("missing sibling is infrastructure FAIL",
      rp.item21_verdict(False, "missing", [], True, False, True, True, True, 0.0,
                        "x", False, False, "cfg")[2])
check("incomplete stream is infrastructure FAIL",
      rp.item21_verdict(True, "", [], False, False, True, True, True, 0.0,
                        "x", False, False, "cfg")[2])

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

# ---- waivers --------------------------------------------------------------
for item in (1, 2, 3, 4, 5, 16, 20):
    try:
        rp.parse_waivers(str(item))
        rejected = False
    except argparse.ArgumentTypeError:
        rejected = True
    check(f"item {item} waiver is rejected", rejected)
check("item 19 waiver is accepted", rp.parse_waivers("19") == [19])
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

# ---- validator gate consistency ------------------------------------------
import json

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
