"""RESULTS.md / results.json generation."""
import json
from collections import defaultdict

from .core import RESULTS, pct, write_json

TITLES = {
    "baseline": "Baseline (flags off)", "s1": "S1 exec + connect over vsock, negative TCP-drop proof",
    "s2": "S2 long-lived streams, large output, 256 MiB files", "s3": "S3 old vsock-less template with flags on",
    "s4": "S4 pause -> resume", "s5": "S5 capture / fork isolation", "s6": "S6 delete / cleanup (30 cycles)",
    "s7": "S7 concurrency + guest flood", "s8": "S8 hostile guest", "s9": "S9 perf",
    "s10": "S10 product forwarder: host Unix sockets + preamble",
    "s11": "S11 required mode accepts a captured vsock snapshot",
}
ORDER = ["baseline", "s1", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9", "s10", "s11"]


def _verdict(cells):
    if not cells:
        return "NOT RUN"
    if all(c["skipped"] and not c["checks"] for c in cells):
        return "NOT RUN"
    bad = [c for c in cells if c["error"] or any(not k["ok"] for k in c["checks"])]
    return "FAIL" if bad else "PASS"


def _row(label, d):
    n = len(d)
    if not n:
        return "| %s | - |" % label
    return "| %s | n=%d p50=%.2f p90=%.2f p99=%.2f max=%.2f |" % (
        label, n, pct(d, 50), pct(d, 90), pct(d, 99), max(d))


def write_report(rec):
    j = rec.to_json()
    write_json(RESULTS / "results.json", j)
    by_group = defaultdict(list)
    for (g, it), c in sorted(rec.cells.items(), key=lambda kv: (kv[0][0], kv[0][1])):
        by_group[g].append((it, c))
    out = ["# vsock end-to-end results", ""]
    for k in ("run_id", "commit", "firecracker", "kernel", "started", "finished"):
        if k in rec.facts:
            out.append("- %s: `%s`" % (k, rec.facts[k]))
    for k, v in rec.facts.items():
        if k not in ("run_id", "commit", "firecracker", "kernel", "started", "finished", "groups", "repeats"):
            out.append("- %s: `%s`" % (k, v))
    out += ["", "## Summary", "", "| group | verdict | iterations | failed iterations | checks |", "|---|---|---|---|---|"]
    for g in ORDER:
        cells = [c for _, c in by_group.get(g, [])]
        its = len(cells)
        failed = sum(1 for c in cells if c["error"] or any(not k["ok"] for k in c["checks"]))
        nchecks = sum(len(c["checks"]) for c in cells)
        out.append("| %s | **%s** | %d | %d | %d |" % (TITLES[g], _verdict(cells), its, failed, nchecks))
    out += ["", "## Perf", ""]
    for name in sorted(rec.perf):
        out += ["### %s" % name, "", "| arm | stats |", "|---|---|"]
        for arm, vals in sorted(rec.perf[name].items()):
            out.append(_row(arm, vals))
        out.append("")
    out += ["## Device-level raw-vsock reference", "",
            "| direction/load | p50 echo | p99 echo | throughput |",
            "|---|---:|---:|---:|",
            "| idle | 22-25 us | - | - |",
            "| guest->host bulk | - | ~116 us | ~4.1 GiB/s |",
            "| host->guest bulk | - | ~750 us | ~2.3 GiB/s |",
            "", "These are Firecracker device-level references; exec/files include proxy + HTTP overhead.", ""]
    if rec.defects:
        out += ["## Defects", ""]
        for d in rec.defects:
            out += ["### %s" % d.get("title", "defect"),
                    "- scope: `%s`" % d.get("scope", ""),
                    "- minimal reproducer: `%s`" % d.get("repro", ""),
                    "", "```json", json.dumps(d.get("evidence", {}), indent=2), "```", ""]
    for g in ORDER:
        if g not in by_group:
            out += ["### %s: NOT RUN" % TITLES[g], ""]
            continue
        out.append("### %s: %s" % (TITLES[g], _verdict([c for _, c in by_group[g]])))
        for it, c in by_group[g]:
            ok = not c["error"] and all(k["ok"] for k in c["checks"])
            out.append("")
            out.append("**iteration %d: %s**%s" % (it, "pass" if ok else "FAIL",
                                                  (" (NOT RUN: %s)" % c["skipped"]) if c["skipped"] else ""))
            if c["error"]:
                out += ["", "```", c["error"], "```"]
            for x in c.get("expected_failures", []):
                out.append("- **EXPECTED FAIL (pre-existing)** %s -- `%s`" % (x["name"], x["detail"].replace("`", "'")[:500]))
            for k in c["checks"]:
                out.append("- %s %s%s" % ("PASS" if k["ok"] else "**FAIL**", k["name"],
                                          (" -- `%s`" % k["detail"].replace("`", "'")[:300]) if k["detail"] else ""))
            for n in c["notes"]:
                out.append("- note: %s" % n)
            if not ok or it == 1:
                for e in c["evidence"]:
                    out += ["", "<details><summary>evidence: %s</summary>" % e["label"], "", "```", e["text"], "```", "</details>"]
        out.append("")
    (RESULTS / "RESULTS.md").write_text("\n".join(out) + "\n")
