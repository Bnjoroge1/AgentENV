#!/usr/bin/env python3
"""validate-preflight.py - structural validation without third-party packages.

    python3 validate-preflight.py <preflight.json> [<more.json> ...]

Checks the schema in preflight.schema.json: required top-level keys, all 25
items with a section/title/status/evidence/method, the sibling and measured
maps, and the optional gate. It is deliberately dependency-free so the bake
host does not need jsonschema. Exit 1 and print every problem found.
"""
import json
import re
import sys
from pathlib import Path

SECTIONS = {"BUILD", "SNAP", "COMPAT"}
STATUSES = {"PASS", "FAIL", "WARN", "NA"}
# Must stay identical to run_preflight.NON_WAIVABLE (checked by the test suite);
# item 19 is a hard gate and item 21 is added only while clone_reseal is active.
PROTECTED_ITEMS = frozenset({1, 2, 3, 4, 5, 16, 19, 20})
SERIES_RE = re.compile(r"^github[0-9]{2}$")
TIME_RE = re.compile(r"^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$")
DIGEST_RE = re.compile(r"^sha256:[0-9a-fA-F]{64}$")
HOST_FIELDS = ("name", "cpu", "cpuThreads", "cpuFlagsRng", "microcode", "hostKernel",
               "firecracker", "cpuTemplate")
SIBLING_FIELDS = ("urandom", "uuid5", "pySecrets", "openssl", "machineId", "hostname",
                  "sshKeys", "mac", "ip", "dockerId")
MEASURED_FIELDS = ("machineId", "bootId", "randomSeedSha256", "sshHostKeyFingerprints",
                   "eth0Mac", "eth0Ipv4", "clocksource", "clockOffsetSeconds",
                   "rootfsVersions", "memoryScan", "crngEvidence")


def validate(path):
    errors = []
    try:
        doc = json.loads(Path(path).read_text())
    except (OSError, json.JSONDecodeError) as exc:
        return [f"{path}: cannot read JSON: {exc}"]

    def need(mapping, key, where):
        if key not in mapping:
            errors.append(f"{where}: missing {key}")

    for key in ("series", "alias", "snapshotId", "imageDigest", "ranAt", "host",
                "items", "siblingTest", "measured"):
        need(doc, key, "document")
    if errors:
        return errors

    if not isinstance(doc["series"], str) or not SERIES_RE.fullmatch(doc["series"]):
        errors.append(f"series: expected githubNN, got {doc['series']!r}")
    if not isinstance(doc["alias"], str) or not doc["alias"]:
        errors.append("alias: expected a non-empty string")
    if doc["snapshotId"] is not None and not isinstance(doc["snapshotId"], str):
        errors.append("snapshotId: expected string or null")
    if doc["imageDigest"] is not None and (
        not isinstance(doc["imageDigest"], str) or not DIGEST_RE.fullmatch(doc["imageDigest"])
    ):
        errors.append(f"imageDigest: expected sha256:<64 hex> or null, got {doc['imageDigest']!r}")
    if not isinstance(doc["ranAt"], str) or not TIME_RE.fullmatch(doc["ranAt"]):
        errors.append(f"ranAt: expected YYYY-MM-DDTHH:MM:SSZ, got {doc['ranAt']!r}")

    host = doc["host"]
    if not isinstance(host, dict):
        errors.append("host: expected object")
    else:
        for field in HOST_FIELDS:
            need(host, field, "host")
        if "cpuThreads" in host and (not isinstance(host["cpuThreads"], int) or host["cpuThreads"] < 1):
            errors.append("host.cpuThreads: expected a positive integer")
        if "cpuFlagsRng" in host and not isinstance(host["cpuFlagsRng"], list):
            errors.append("host.cpuFlagsRng: expected array")

    items = doc["items"]
    if not isinstance(items, dict):
        errors.append("items: expected object")
    else:
        for key in items:
            if not re.fullmatch(r"(?:[1-9]|1[0-9]|2[0-5])", str(key)):
                errors.append(f"items: unexpected item key {key!r}")
        for number in range(1, 26):
            key = str(number)
            if key not in items:
                errors.append(f"items: missing item {key}")
                continue
            item = items[key]
            if not isinstance(item, dict):
                errors.append(f"items.{key}: expected object")
                continue
            for field in ("section", "title", "status", "evidence", "method"):
                need(item, field, f"items.{key}")
            if item.get("section") not in SECTIONS:
                errors.append(f"items.{key}.section: unexpected {item.get('section')!r}")
            if item.get("status") not in STATUSES:
                errors.append(f"items.{key}.status: unexpected {item.get('status')!r}")
            for field in ("title", "evidence", "method"):
                if field in item and not isinstance(item[field], str):
                    errors.append(f"items.{key}.{field}: expected string")

    sibling = doc["siblingTest"]
    if not isinstance(sibling, dict):
        errors.append("siblingTest: expected object")
    else:
        for field in SIBLING_FIELDS:
            need(sibling, field, "siblingTest")

    measured = doc["measured"]
    if not isinstance(measured, dict):
        errors.append("measured: expected object")
    else:
        for field in MEASURED_FIELDS:
            need(measured, field, "measured")
        if "sshHostKeyFingerprints" in measured and not isinstance(
            measured["sshHostKeyFingerprints"], list
        ):
            errors.append("measured.sshHostKeyFingerprints: expected array")
        if "rootfsVersions" in measured and not isinstance(measured["rootfsVersions"], dict):
            errors.append("measured.rootfsVersions: expected object")
        if "memoryScan" in measured and not isinstance(measured["memoryScan"], dict):
            errors.append("measured.memoryScan: expected object")

    gate = doc.get("gate")
    if gate is not None:
        if not isinstance(gate, dict):
            errors.append("gate: expected object")
        else:
            if gate.get("status") not in ("pass", "fail"):
                errors.append(f"gate.status: unexpected {gate.get('status')!r}")
            for field in ("unwaivedFailures", "waivedFailures", "warnings"):
                if not isinstance(gate.get(field), list):
                    errors.append(f"gate.{field}: expected array")
            if isinstance(items, dict):
                failing = []
                measured = doc.get("measured") if isinstance(doc.get("measured"), dict) else {}
                reseal_active = str(measured.get("cloneResealConfig", "")).strip().lower() in {"true", "env:true"}
                protected = set(PROTECTED_ITEMS) | ({21} if reseal_active else set())
                for number in range(1, 26):
                    entry = items.get(str(number))
                    if not isinstance(entry, dict):
                        continue
                    # The built-in conditional mitigation is not a waiver:
                    # item 20 marks waived+waiverKind=conditional only when its
                    # own conditions all held. An explicit --preflight-waive
                    # on a protected item still fails.
                    if entry.get("waived") and (
                        number in protected
                        or entry.get("infrastructure")
                    ) and not (
                        entry.get("waiverKind") == "conditional"
                        and number == 20
                    ):
                        errors.append(
                            f"items.{number}: non-waivable/infrastructure failure is marked waived"
                        )
                    if entry.get("status") == "FAIL" and not entry.get("waived"):
                        failing.append(number)
                unwaived = gate.get("unwaivedFailures") or []
                if gate.get("status") == "pass" and failing:
                    errors.append(
                        "gate.status pass but unwaived FAIL items exist: "
                        + ",".join(map(str, failing))
                    )
                if gate.get("status") == "fail" and not unwaived and "error" not in doc:
                    errors.append("gate.status fail but unwaivedFailures is empty")
                for number in gate.get("waivedFailures") or []:
                    if number in protected:
                        errors.append(
                            f"gate.waivedFailures contains protected item {number}"
                        )
                for number in unwaived:
                    if number not in failing:
                        errors.append(
                            f"gate.unwaivedFailures contains {number} but the item is not an unwaived FAIL"
                        )
    if "waivers" in doc and not isinstance(doc["waivers"], list):
        errors.append("waivers: expected array")
    return errors


def main(argv):
    if len(argv) < 2:
        print(__doc__.strip(), file=sys.stderr)
        return 2
    failures = []
    for path in argv[1:]:
        problems = validate(path)
        if problems:
            failures.extend(problems)
            print(f"INVALID {path}", file=sys.stderr)
            for problem in problems:
                print(f"  {problem}", file=sys.stderr)
        else:
            print(f"valid {path}")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
