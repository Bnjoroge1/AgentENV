#!/usr/bin/env python3
"""Aggregate benchmarks/managed-drive results into summary.md/json + SVG figures.

Usage:
    report.py <results-dir> [--baseline rootfs] [--out <dir>]

<results-dir> is a results/<run-id>/ directory holding run.json and
raw/*.jsonl (plus raw/<arm>-r<rep>/fio/<layer>-<profile>.json evidence).

The output is deterministic: keys are sorted, table rows follow the contract
order, and no clock is read.  Numbers are formatted for humans (a few
significant digits); the complete sample lists live in summary.json.

Python 3.9+, standard library only.
"""

from __future__ import annotations

import argparse
import json
import math
import os
import re
import statistics
import sys
from datetime import datetime
from pathlib import Path
from typing import Any, Dict, Iterable, List, Optional, Sequence, Tuple

SCHEMA = 1

# Guest arms in contract order.  Reference arms are direct host runs without a
# VM; they are shown only in the Host reference section and must not enter the
# guest pipeline/meta/lifecycle tables, main fio tables or baseline handling.
ARM_ORDER: Tuple[str, ...] = ("managed", "overlaybd", "rootfs", "tmpfs")
REFERENCE_ARMS: Tuple[str, ...] = ("host-thin", "host-crypt")
ALL_ARMS: Tuple[str, ...] = ARM_ORDER + REFERENCE_ARMS
HOSTREF_CELL = "hostref"
HOSTREF_FIGURE_ARMS: Tuple[str, ...] = REFERENCE_ARMS + ("managed", "overlaybd")

# Fixed palette shared by every figure.  Bar/segment colours come only from
# this map; axis/text colours are neutral greys.
ARM_COLORS: Dict[str, str] = {
    "managed": "#1f5fa8",
    "overlaybd": "#c4521b",
    "rootfs": "#2e7d4f",
    "tmpfs": "#6b4fa1",
    "host-thin": "#0e7490",
    "host-crypt": "#a21caf",
}

DEFAULT_CELLS: Tuple[str, ...] = ("fio", "linux", "kubernetes", "rust", "node")

PIPELINE_TASKS: Tuple[str, ...] = (
    "clone",
    "status-cold",
    "status-warm",
    "grep-cold",
    "checkout",
    "tar-create",
    "rm-tree",
    "tar-extract",
)
SYNC_TASKS = frozenset(("clone", "checkout", "rm-tree", "tar-extract"))
REPO_WRITE_HEAVY = frozenset(("clone", "checkout", "tar-extract"))

FIO_PROFILES: Tuple[str, ...] = (
    "layout-seq-write-1m",
    "seq-read-1m-qd16",
    "seq-write-1m-qd16",
    "rand-read-4k-qd1",
    "rand-read-4k-qd32",
    "rand-write-4k-qd1",
    "rand-write-4k-qd32",
    "rand-rw-4k-qd16",
    "sync-write-4k-qd1",
)
FIO_1M = frozenset(("layout-seq-write-1m", "seq-read-1m-qd16", "seq-write-1m-qd16"))
FIO_WRITE_HEAVY = frozenset(("layout-seq-write-1m", "seq-write-1m-qd16"))
FIO_LAYERS: Tuple[str, ...] = ("raw", "fs")
FIO_DIRECTIONS: Dict[str, Tuple[str, ...]] = {
    "layout-seq-write-1m": ("write",),
    "seq-read-1m-qd16": ("read",),
    "seq-write-1m-qd16": ("write",),
    "rand-read-4k-qd1": ("read",),
    "rand-read-4k-qd32": ("read",),
    "rand-write-4k-qd1": ("write",),
    "rand-write-4k-qd32": ("write",),
    "rand-rw-4k-qd16": ("read", "write"),
    "sync-write-4k-qd1": ("write",),
}
# Headline fio figures: (file suffix, group label, layer profile, direction, metric)
# A metric of p99_us gets one group per direction for the qd1 profiles.
FIO_FIGURES: Tuple[Tuple[str, str, str, str, str], ...] = (
    ("seq-read", "seq-read-1m-qd16 read", "seq-read-1m-qd16", "read", "bw_mib_s"),
    ("seq-write", "seq-write-1m-qd16 write", "seq-write-1m-qd16", "write", "bw_mib_s"),
    ("rand-read-4k-qd32", "rand-read-4k-qd32", "rand-read-4k-qd32", "read", "iops"),
    ("rand-write-4k-qd32", "rand-write-4k-qd32", "rand-write-4k-qd32", "write", "iops"),
)
FIO_P99_PROFILES: Tuple[Tuple[str, str, str], ...] = (
    ("rand-read-4k-qd1 read", "rand-read-4k-qd1", "read"),
    ("rand-write-4k-qd1 write", "rand-write-4k-qd1", "write"),
)

META_PHASES: Tuple[str, ...] = ("create", "stat", "read-cold", "unlink", "create-fsync")
LIFECYCLE_TASKS: Tuple[str, ...] = (
    "drive-create",
    "sandbox-boot",
    "mkfs",
    "sandbox-delete",
    "drive-delete",
)
OTHER_LIFECYCLE = frozenset(("dropcaches",))

SUITE_ORDER: Tuple[str, ...] = ("repo", "fio", "meta", "lifecycle", "setup")
KNOWN_SUITES = frozenset(SUITE_ORDER)

GIB = 1024.0 ** 3
MIB = 1024.0 ** 2

RAW_NAME_RE = re.compile(
    r"^(?P<arm>[A-Za-z0-9_.-]+)-r(?P<rep>\d+)-(?P<cell>[A-Za-z0-9_.-]+)$"
)
SAFE_SLUG_RE = re.compile(r"[^A-Za-z0-9_.-]+")


# ---------------------------------------------------------------------------
# small utilities


def as_dict(value: Any) -> Dict[str, Any]:
    return value if isinstance(value, dict) else {}


def num(value: Any) -> Optional[float]:
    """Return a finite float or None.  Booleans are not numbers here."""
    if isinstance(value, bool) or value is None:
        return None
    if isinstance(value, (int, float)):
        out = float(value)
        if math.isfinite(out):
            return out
    return None


def text(value: Any) -> str:
    if value is None:
        return ""
    if isinstance(value, str):
        return value
    return str(value)


def coerce_int(value: Any) -> Optional[int]:
    """Best-effort integer for a run.json count; booleans are not counts."""
    if isinstance(value, bool) or value is None:
        return None
    if isinstance(value, int):
        return value
    if isinstance(value, float):
        return int(value) if math.isfinite(value) and value.is_integer() else None
    if isinstance(value, str):
        stripped = value.strip()
        if stripped.isdigit():
            return int(stripped)
    return None


def first(*values: Any) -> Any:
    for value in values:
        if value is None or value == "" or value == [] or value == {}:
            continue
        return value
    return None


def push(store: Dict[str, Any], keys: Sequence[str], value: Any) -> None:
    node = store
    for key in keys[:-1]:
        nxt = node.get(key)
        if not isinstance(nxt, dict):
            nxt = {}
            node[key] = nxt
        node = nxt
    node.setdefault(keys[-1], []).append(value)


def get_node(store: Dict[str, Any], keys: Sequence[str]) -> Any:
    node: Any = store
    for key in keys:
        if not isinstance(node, dict) or key not in node:
            return None
        node = node[key]
    return node


def compute_stats(values: Iterable[Any]) -> Dict[str, Any]:
    vals: List[float] = []
    for value in values:
        number = num(value)
        if number is not None:
            vals.append(number)
    vals.sort()
    n = len(vals)
    if n == 0:
        return {
            "n": 0,
            "median": None,
            "min": None,
            "max": None,
            "mean": None,
            "cv": None,
            "samples": [],
        }
    mean = sum(vals) / n
    cv: Optional[float] = None
    if n >= 2 and mean != 0:
        cv = statistics.stdev(vals) / abs(mean)
    return {
        "n": n,
        "median": statistics.median(vals),
        "min": vals[0],
        "max": vals[-1],
        "mean": mean,
        "cv": cv,
        "samples": vals,
    }


def stats_samples(samples: Any) -> Dict[str, Any]:
    if not isinstance(samples, list):
        return compute_stats([])
    return compute_stats([s.get("v") for s in samples if isinstance(s, dict)])


def stats_at(store: Dict[str, Any], *keys: str) -> Dict[str, Any]:
    return stats_samples(get_node(store, keys))


def sample_values(samples: Any) -> List[float]:
    if not isinstance(samples, list):
        return []
    out: List[float] = []
    for sample in samples:
        if isinstance(sample, dict):
            value = num(sample.get("v"))
            if value is not None:
                out.append(value)
    return out


def sample_rep_map(samples: Any) -> Dict[int, List[float]]:
    out: Dict[int, List[float]] = {}
    if not isinstance(samples, list):
        return out
    for sample in samples:
        if not isinstance(sample, dict):
            continue
        value = num(sample.get("v"))
        rep = sample.get("rep")
        if value is None or not isinstance(rep, int):
            continue
        out.setdefault(rep, []).append(value)
    return out


def fmt_sig(value: Optional[float], sig: int = 3) -> str:
    """Human number with about `sig` significant digits, no exponent soup."""
    if value is None or not math.isfinite(float(value)):
        return "\u2014"
    value = float(value)
    if value == 0:
        return "0"
    av = abs(value)
    exponent = int(math.floor(math.log10(av)))
    digits = sig - 1 - exponent
    if digits < 0:
        factor = 10 ** (-digits)
        value = round(value / factor) * factor
        digits = 0
    if digits > 12:
        digits = 12
    rendered = f"{value:,.{digits}f}"
    if "." in rendered:
        rendered = rendered.rstrip("0").rstrip(".")
    return rendered


def fmt_int(value: Optional[float]) -> str:
    if value is None or not math.isfinite(float(value)):
        return "\u2014"
    return f"{int(round(value)):,}"


def fmt_pct(value: Optional[float]) -> str:
    if value is None or not math.isfinite(float(value)):
        return "\u2014"
    return f"{value * 100:.1f}%"


def fmt_ratio(value: Optional[float]) -> str:
    if value is None or not math.isfinite(float(value)) or value <= 0:
        return "\u2014"
    if value >= 10:
        return f"{value:.0f}x"
    if value >= 2:
        return f"{value:.1f}x"
    return f"{value:.2f}x"


def fmt_bytes(value: Optional[float]) -> str:
    if value is None or not math.isfinite(float(value)):
        return "\u2014"
    value = float(value)
    av = abs(value)
    if av >= GIB:
        return f"{fmt_sig(value / GIB)} GiB"
    if av >= MIB:
        return f"{fmt_sig(value / MIB)} MiB"
    if av >= 1024:
        return f"{fmt_sig(value / 1024)} KiB"
    return f"{fmt_sig(value)} B"


def fmt_raw(value: Any) -> str:
    """Render a run.json scalar without squeezing timestamps to 3 digits."""
    if value is None or value == "":
        return "\u2014"
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, float):
        if not math.isfinite(value):
            return "\u2014"
        return repr(value)
    return str(value)


def parse_epoch(value: Any) -> Optional[float]:
    """Epoch seconds from a numeric or timezone-aware ISO-8601 run.json value."""
    if isinstance(value, bool):
        return None
    if isinstance(value, (int, float)):
        number = float(value)
        return number if math.isfinite(number) else None
    if isinstance(value, str):
        try:
            parsed = datetime.fromisoformat(value.replace("Z", "+00:00"))
        except ValueError:
            return None
        if parsed.tzinfo is None:
            return None
        return parsed.timestamp()
    return None


def fmt_any(value: Any, depth: int = 0) -> str:
    if value is None:
        return "\u2014"
    if isinstance(value, bool):
        return "true" if value else "false"
    if isinstance(value, (int, float)):
        return fmt_sig(float(value))
    if isinstance(value, str):
        return value
    if isinstance(value, dict):
        if depth > 2:
            return json.dumps(value, sort_keys=True, separators=(",", ":"))
        return ", ".join(f"{key}={fmt_any(value[key], depth + 1)}" for key in sorted(value, key=str))
    if isinstance(value, list):
        if not value:
            return "\u2014"
        return ", ".join(fmt_any(item, depth + 1) for item in value)
    return str(value)


def flatten_mapping(value: Any, prefix: str = "", depth: int = 0) -> List[Tuple[str, str]]:
    rows: List[Tuple[str, str]] = []
    if isinstance(value, dict):
        for key in sorted(value, key=str):
            label = f"{prefix}.{key}" if prefix else str(key)
            child = value[key]
            if isinstance(child, dict) and depth < 3:
                rows.extend(flatten_mapping(child, label, depth + 1))
            else:
                rows.append((label, fmt_any(child, depth + 1)))
    elif isinstance(value, list):
        if value and all(isinstance(item, dict) for item in value):
            keys: List[str] = []
            for item in value:
                for key in item.keys():
                    if str(key) not in keys:
                        keys.append(str(key))
            for index, item in enumerate(value):
                for key in keys:
                    label = f"{prefix}[{index}].{key}" if prefix else f"[{index}].{key}"
                    rows.append((label, fmt_any(item.get(key), depth + 1)))
        else:
            rows.append((prefix or "value", fmt_any(value)))
    else:
        rows.append((prefix or "value", fmt_any(value)))
    return rows


def mdc(value: Any) -> str:
    return text(value).replace("|", "\\|").replace("\r", " ").replace("\n", " ")


def md_table(headers: Sequence[str], rows: Sequence[Sequence[Any]]) -> List[str]:
    lines = ["| " + " | ".join(mdc(h) for h in headers) + " |"]
    lines.append("| " + " | ".join("---" for _ in headers) + " |")
    for row in rows:
        lines.append("| " + " | ".join(mdc(cell) for cell in row) + " |")
    return lines


def slugify(value: str) -> str:
    slug = SAFE_SLUG_RE.sub("-", value.strip()).strip("-")
    return slug or "x"


def round_json(value: Any, sig: int = 9) -> Any:
    """Round floats to `sig` significant digits, normalise -0.0, sort keys."""
    if isinstance(value, float):
        if not math.isfinite(value):
            return None
        if value == 0:
            return 0.0
        return float(f"{value:.{sig}g}")
    if isinstance(value, dict):
        return {
            str(key): round_json(value[key], sig) for key in sorted(value, key=str)
        }
    if isinstance(value, (list, tuple)):
        return [round_json(item, sig) for item in value]
    if isinstance(value, set):
        return [round_json(item, sig) for item in sorted(value, key=str)]
    return value


def atomic_write(path: Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_text(content, encoding="utf-8")
    os.replace(tmp, path)


# ---------------------------------------------------------------------------
# input loading


def load_run_json(results_dir: Path, warnings: List[str]) -> Dict[str, Any]:
    path = results_dir / "run.json"
    if not path.is_file():
        warnings.append("run.json is missing; header values are inferred from records")
        return {}
    try:
        parsed = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeError, json.JSONDecodeError) as exc:
        warnings.append(f"run.json could not be read: {exc}")
        return {}
    if not isinstance(parsed, dict):
        warnings.append("run.json is not a JSON object")
        return {}
    return parsed


def declared_arms(run: Dict[str, Any]) -> List[str]:
    value = first(run.get("arms"), run.get("arm_order"))
    out: List[str] = []
    if isinstance(value, list):
        for item in value:
            if isinstance(item, str):
                out.append(item)
            elif isinstance(item, dict):
                name = first(item.get("name"), item.get("arm"), item.get("id"))
                if isinstance(name, str):
                    out.append(name)
    elif isinstance(value, dict):
        out.extend(str(key) for key in value.keys())
    elif isinstance(value, str):
        out.append(value)
    deduped: List[str] = []
    for arm in out:
        if arm not in deduped:
            deduped.append(arm)
    return deduped


def declared_cells(run: Dict[str, Any]) -> List[str]:
    value = first(
        run.get("cells"),
        as_dict(run.get("config")).get("cells"),
        as_dict(run.get("inputs")).get("cells"),
    )
    out: List[str] = []
    if isinstance(value, list):
        for item in value:
            if isinstance(item, str):
                out.append(item)
            elif isinstance(item, dict):
                name = first(item.get("name"), item.get("cell"), item.get("id"))
                if isinstance(name, str):
                    out.append(name)
    elif isinstance(value, dict):
        out.extend(str(key) for key in value.keys())
    elif isinstance(value, str):
        out.append(value)
    deduped: List[str] = []
    for cell in out:
        if cell not in deduped:
            deduped.append(cell)
    return deduped or list(DEFAULT_CELLS)


def merge_arms(declared: List[str], records: Sequence[Dict[str, Any]]) -> List[str]:
    observed = {str(record.get("arm")) for record in records if record.get("arm")}
    order: List[str] = []
    for arm in declared:
        if arm not in order:
            order.append(arm)
    # Keep the contract order for observed arms the header did not declare.
    for arm in ALL_ARMS:
        if arm in observed and arm not in order:
            order.append(arm)
    for arm in sorted(observed):
        if arm not in order:
            order.append(arm)
    return order


def merge_cells(declared: List[str], records: Sequence[Dict[str, Any]]) -> List[str]:
    observed = {str(record.get("cell")) for record in records if record.get("cell")}
    order: List[str] = []
    for cell in declared:
        if cell not in order:
            order.append(cell)
    for cell in sorted(observed):
        if cell not in order:
            order.append(cell)
    return order


def load_raw(
    results_dir: Path,
    known_cells: set,
    warnings: List[str],
) -> Tuple[List[Dict[str, Any]], List[Dict[str, str]], List[Path]]:
    raw_dir = results_dir / "raw"
    if not raw_dir.is_dir():
        warnings.append("raw/ directory is missing; no samples were read")
        return [], [], []
    try:
        files = sorted(
            (path for path in raw_dir.glob("*.jsonl") if path.is_file()),
            key=lambda path: path.name,
        )
    except OSError as exc:
        warnings.append(f"raw/ could not be listed: {exc}")
        return [], [], []

    if not files:
        warnings.append("raw/ contains no *.jsonl files")

    records: List[Dict[str, Any]] = []
    malformed: List[Dict[str, str]] = []
    for path in files:
        rel = path.relative_to(results_dir).as_posix()
        match = RAW_NAME_RE.match(path.stem)
        file_arm = match.group("arm") if match else None
        file_rep = int(match.group("rep")) if match else None
        file_cell = match.group("cell") if match else None
        try:
            handle = path.open("r", encoding="utf-8", errors="replace")
        except OSError as exc:
            malformed.append({"source": rel, "problem": f"cannot open: {exc}"})
            continue
        with handle:
            for lineno, line in enumerate(handle, 1):
                if not line.strip():
                    continue
                source = f"{rel}:{lineno}"
                try:
                    obj = json.loads(line)
                except json.JSONDecodeError as exc:
                    malformed.append(
                        {"source": source, "problem": f"invalid JSON: {exc.msg}"}
                    )
                    continue
                if not isinstance(obj, dict):
                    malformed.append(
                        {"source": source, "problem": "line is not a JSON object"}
                    )
                    continue

                arm = obj.get("arm")
                if not isinstance(arm, str) or not arm:
                    arm = file_arm
                rep = obj.get("rep")
                if isinstance(rep, str) and rep.isdigit():
                    rep = int(rep)
                if not isinstance(rep, int) or isinstance(rep, bool):
                    rep = file_rep
                cell = obj.get("cell")
                if not isinstance(cell, str) or not cell:
                    cell = file_cell

                problems: List[str] = []
                if not isinstance(arm, str) or not arm:
                    problems.append("missing arm (record and filename)")
                elif arm not in ALL_ARMS:
                    problems.append(f"unknown arm {arm!r}")
                if not isinstance(rep, int) or isinstance(rep, bool):
                    problems.append("missing rep (record and filename)")
                if not isinstance(cell, str) or not cell:
                    problems.append("missing cell (record and filename)")
                elif cell not in known_cells:
                    problems.append(f"unknown cell {cell!r}")
                status = obj.get("status")
                if not isinstance(status, str) or not status:
                    problems.append("missing status")

                if problems:
                    malformed.append(
                        {"source": source, "problem": "; ".join(problems)}
                    )
                    continue

                normalised = dict(obj)
                normalised["arm"] = arm
                normalised["rep"] = rep
                normalised["cell"] = cell
                normalised["_source"] = source
                records.append(normalised)
    return records, malformed, files


def normalize_repos(value: Any) -> List[Dict[str, Any]]:
    entries: List[Dict[str, Any]] = []
    if isinstance(value, dict):
        if isinstance(value.get("repos"), list):
            return normalize_repos(value.get("repos"))
        if value.get("name") and ("new" in value or "old" in value):
            return normalize_repos([value])
        for name in sorted(value.keys(), key=str):
            item = value[name]
            if isinstance(item, dict):
                entry = dict(item)
                entry.setdefault("name", str(name))
                entries.append(entry)
            else:
                entries.append({"name": str(name), "tag": item})
    elif isinstance(value, list):
        for item in value:
            if isinstance(item, str):
                entries.append({"name": item})
            elif isinstance(item, dict):
                entry = dict(item)
                if not entry.get("name"):
                    name = first(entry.get("repo"), entry.get("id"))
                    if name is not None:
                        entry["name"] = text(name)
                entries.append(entry)
    out: List[Dict[str, Any]] = []
    for entry in entries:
        if entry.get("name"):
            out.append(entry)
    return out


def run_repo_entries(run: Dict[str, Any], warnings: List[str]) -> List[Dict[str, Any]]:
    inputs = as_dict(run.get("inputs"))
    entries = normalize_repos(inputs.get("repos"))
    source = "inputs.repos"
    if not entries:
        entries = normalize_repos(first(run.get("repos"), run.get("pinned_repos")))
        source = "repos"
    if not entries:
        fallback = Path(__file__).resolve().parent.parent / "repos.json"
        if fallback.is_file():
            try:
                entries = normalize_repos(json.loads(fallback.read_text(encoding="utf-8")))
                if entries:
                    warnings.append(
                        f"pinned repositories read from {fallback.name}; run.json has none"
                    )
                    source = "repos.json"
            except (OSError, UnicodeError, json.JSONDecodeError) as exc:
                warnings.append(f"repos.json fallback could not be read: {exc}")
    if entries:
        for entry in entries:
            entry["_source"] = source
    return entries


def repo_tag(entry: Dict[str, Any], side: str) -> Tuple[str, str]:
    raw = entry.get(side)
    if isinstance(raw, dict):
        return text(raw.get("tag")), text(raw.get("commit"))
    if isinstance(raw, str):
        return raw, text(entry.get(f"{side}_commit"))
    return text(entry.get(f"{side}_tag")), text(entry.get(f"{side}_commit"))


def repo_release(entry: Dict[str, Any], side: str) -> Dict[str, Any]:
    raw = entry.get(side)
    return raw if isinstance(raw, dict) else {}


def run_images(run: Dict[str, Any]) -> Any:
    inputs = as_dict(run.get("inputs"))
    return first(
        run.get("images"),
        run.get("image_digests"),
        inputs.get("images"),
        inputs.get("image_digests"),
    )


def run_config(run: Dict[str, Any]) -> Any:
    inputs = as_dict(run.get("inputs"))
    return first(
        run.get("config"),
        run.get("harness_config"),
        inputs.get("config"),
        inputs.get("harness"),
    )


def short_commit(value: str) -> str:
    return value[:12] if value else ""


# ---------------------------------------------------------------------------
# aggregation


def scope_of(record: Dict[str, Any]) -> str:
    parts: List[str] = []
    suite = record.get("suite")
    if suite:
        parts.append(f"suite={suite}")
    for key in ("cell", "repo", "task", "layer", "profile"):
        value = record.get(key)
        if value not in (None, ""):
            parts.append(f"{key}={value}")
    return " ".join(parts)


def is_write_heavy(record: Dict[str, Any]) -> bool:
    suite = record.get("suite")
    if suite == "repo":
        return record.get("task") in REPO_WRITE_HEAVY
    if suite == "fio":
        return record.get("profile") in FIO_WRITE_HEAVY
    return False


def block_has_metrics(block: Dict[str, Any]) -> bool:
    if not block:
        return False
    return any(
        num(block.get(key)) is not None
        for key in ("iops", "bw_bytes", "io_bytes")
    ) or bool(as_dict(block.get("clat_ns"))) or bool(as_dict(block.get("clat")))


def percentile_value(clat: Dict[str, Any], target: float, aliases: Sequence[str]) -> Optional[float]:
    for alias in aliases:
        value = num(clat.get(alias))
        if value is not None:
            return value
    nested = clat.get("percentile")
    if isinstance(nested, dict):
        for key in nested.keys():
            try:
                if abs(float(key) - target) < 1e-6:
                    return num(nested[key])
            except (TypeError, ValueError):
                continue
    return None


def extract_fio_block(block: Dict[str, Any]) -> Dict[str, Optional[float]]:
    clat = as_dict(block.get("clat_ns"))
    if not clat:
        clat = as_dict(block.get("clat"))
    out: Dict[str, Optional[float]] = {
        "iops": num(block.get("iops")),
        "bw_bytes": num(block.get("bw_bytes")),
        "io_bytes": num(block.get("io_bytes")),
        "mean_us": None,
        "p50_us": None,
        "p90_us": None,
        "p99_us": None,
        "p99_9_us": None,
        "p99_99_us": None,
    }
    mean_ns = num(clat.get("mean"))
    if mean_ns is not None:
        out["mean_us"] = mean_ns / 1000.0
    pairs = (
        ("p50_us", 50.0, ("p50", "50")),
        ("p90_us", 90.0, ("p90", "90")),
        ("p99_us", 99.0, ("p99", "99")),
        ("p99_9_us", 99.9, ("p99.9", "p99_9", "99.9")),
        ("p99_99_us", 99.99, ("p99.99", "p99_99", "99.99")),
    )
    for key, target, aliases in pairs:
        value = percentile_value(clat, target, aliases)
        if value is not None:
            out[key] = value / 1000.0
    return out


def extract_sync_flush(block: Dict[str, Any]) -> Dict[str, Optional[float]]:
    sync = as_dict(block.get("sync"))
    if not sync:
        sync = block
    lat = as_dict(sync.get("lat_ns"))
    if not lat:
        lat = as_dict(sync.get("clat_ns"))
    if not lat:
        lat = as_dict(sync.get("lat"))
    mean_ns = num(lat.get("mean"))
    out: Dict[str, Optional[float]] = {"mean_us": None, "p99_us": None}
    if mean_ns is not None:
        out["mean_us"] = mean_ns / 1000.0
    p99 = percentile_value(lat, 99.0, ("p99", "99"))
    if p99 is not None:
        out["p99_us"] = p99 / 1000.0
    return out


def load_evidence_job(
    results_dir: Path,
    arm: str,
    rep: int,
    layer: str,
    profile: str,
    cache: Dict[Tuple[str, int, str, str], Optional[Dict[str, Any]]],
) -> Optional[Dict[str, Any]]:
    key = (arm, rep, layer, profile)
    if key in cache:
        return cache[key]
    path = results_dir / "raw" / f"{arm}-r{rep}" / "fio" / f"{layer}-{profile}.json"
    job: Optional[Dict[str, Any]] = None
    if path.is_file():
        try:
            parsed = json.loads(path.read_text(encoding="utf-8"))
            jobs = parsed.get("jobs") if isinstance(parsed, dict) else None
            if isinstance(jobs, list) and jobs:
                chosen = None
                for item in jobs:
                    if isinstance(item, dict) and item.get("jobname") == profile:
                        chosen = item
                        break
                if chosen is None:
                    chosen = jobs[0] if isinstance(jobs[0], dict) else None
                job = chosen
            elif isinstance(parsed, dict):
                job = parsed
        except (OSError, UnicodeError, json.JSONDecodeError):
            job = None
    cache[key] = job
    return job


class Aggregation:
    def __init__(self) -> None:
        self.repo_wall: Dict[str, Any] = {}
        self.repo_sync: Dict[str, Any] = {}
        self.fio: Dict[str, Any] = {}
        self.fio_flush: Dict[str, Any] = {}
        self.meta: Dict[str, Any] = {}
        self.life: Dict[str, Any] = {}
        self.life_cell: Dict[str, Any] = {}
        self.host_rows: List[Dict[str, Any]] = []
        self.write_rows: List[Dict[str, Any]] = []
        self.cpu_mhz_by_arm: Dict[str, List[float]] = {}
        self.background_cpu_by_arm: Dict[str, List[Dict[str, Any]]] = {}
        self.non_ok: List[Dict[str, Any]] = []
        self.malformed_metrics: List[Dict[str, Any]] = []
        self.missing_sync: List[Dict[str, Any]] = []
        self.outside: List[Dict[str, Any]] = []
        self.integrity: List[Dict[str, Any]] = []
        self.duplicates: List[Dict[str, Any]] = []
        self.coverage: Dict[str, Dict[str, Any]] = {}
        self.records_by_arm: Dict[str, Dict[str, int]] = {}
        self.seen: set = set()
        self.evidence_cache: Dict[Tuple[str, int, str, str], Optional[Dict[str, Any]]] = {}


def aggregate_records(
    records: Sequence[Dict[str, Any]],
    results_dir: Path,
    arm_order: Sequence[str],
) -> Aggregation:
    agg = Aggregation()

    for record in records:
        arm = str(record.get("arm"))
        rep = record.get("rep")
        cell = str(record.get("cell"))
        suite = text(record.get("suite"))
        status = text(record.get("status"))
        source = text(record.get("_source"))

        if suite == "setup" and record.get("task") == "background-cpu":
            # External-load samples are deliberately kept out of the arm record
            # counts, host rows/coverage and every workload table.
            if status != "ok":
                agg.non_ok.append(
                    {
                        "source": source,
                        "arm": arm,
                        "rep": rep,
                        "cell": cell,
                        "scope": scope_of(record),
                        "status": status or "missing",
                        "reason": text(record.get("reason")) or "(no reason given)",
                    }
                )
            else:
                busy_pct = num(as_dict(record.get("host")).get("cpu_busy_pct"))
                if busy_pct is None:
                    agg.malformed_metrics.append(
                        {
                            "source": source,
                            "arm": arm,
                            "rep": rep,
                            "cell": cell,
                            "scope": scope_of(record),
                            "detail": "background-cpu record without host.cpu_busy_pct",
                        }
                    )
                else:
                    key = (arm, rep, "background-cpu", cell)
                    if key in agg.seen:
                        agg.duplicates.append(
                            {
                                "source": source,
                                "scope": scope_of(record),
                                "detail": (
                                    "duplicate background-cpu sample for "
                                    f"arm={arm} rep={rep} cell={cell}"
                                ),
                            }
                        )
                    agg.seen.add(key)
                    agg.background_cpu_by_arm.setdefault(arm, []).append(
                        {"v": busy_pct, "rep": rep, "cell": cell}
                    )
            continue

        counts = agg.records_by_arm.setdefault(
            arm, {"records": 0, "ok": 0, "failed": 0, "skipped": 0, "other": 0}
        )
        counts["records"] += 1
        if status == "ok":
            counts["ok"] += 1
        elif status == "failed":
            counts["failed"] += 1
        elif status == "skipped":
            counts["skipped"] += 1
        else:
            counts["other"] += 1

        if status != "ok":
            agg.non_ok.append(
                {
                    "source": source,
                    "arm": arm,
                    "rep": rep,
                    "cell": cell,
                    "scope": scope_of(record),
                    "status": status or "missing",
                    "reason": text(record.get("reason")) or "(no reason given)",
                }
            )
            continue

        if suite not in KNOWN_SUITES:
            agg.outside.append(
                {
                    "source": source,
                    "scope": scope_of(record),
                    "detail": f"unknown suite {suite!r}",
                }
            )
            continue

        if arm in REFERENCE_ARMS and not (
            suite == "setup"
            or (
                suite == "fio"
                and record.get("layer") == "raw"
                and cell == HOSTREF_CELL
            )
        ):
            agg.integrity.append(
                {
                    "source": source,
                    "scope": scope_of(record),
                    "detail": (
                        "host reference arm outside the hostref/fio/raw contract; "
                        "kept out of guest tables"
                    ),
                }
            )

        if suite == "repo":
            repo = text(record.get("repo"))
            task = text(record.get("task"))
            if not repo or not task:
                agg.malformed_metrics.append(
                    {
                        "source": source,
                        "arm": arm,
                        "rep": rep,
                        "cell": cell,
                        "scope": scope_of(record),
                        "detail": "repo record without repo/task",
                    }
                )
                continue
            if task not in PIPELINE_TASKS:
                agg.outside.append(
                    {
                        "source": source,
                        "scope": scope_of(record),
                        "detail": f"repo task {task!r} is not in the contract pipeline",
                    }
                )
                # still aggregate under the task so it is not silently lost
            if cell and cell != repo:
                agg.integrity.append(
                    {
                        "source": source,
                        "scope": scope_of(record),
                        "detail": f"cell {cell!r} differs from repo {repo!r}",
                    }
                )
            wall = num(record.get("wall_s"))
            if wall is None:
                agg.malformed_metrics.append(
                    {
                        "source": source,
                        "arm": arm,
                        "rep": rep,
                        "cell": cell,
                        "scope": scope_of(record),
                        "detail": "status ok but wall_s is missing",
                    }
                )
            else:
                key = (arm, rep, "repo", repo, task)
                if key in agg.seen:
                    agg.duplicates.append(
                        {
                            "source": source,
                            "scope": scope_of(record),
                            "detail": f"duplicate repo sample for arm={arm} rep={rep} task={task}",
                        }
                    )
                agg.seen.add(key)
                push(
                    agg.repo_wall,
                    (repo, task, arm),
                    {"v": wall, "rep": rep, "cell": cell},
                )
            if task in SYNC_TASKS:
                sync = num(record.get("sync_s"))
                if sync is None:
                    agg.missing_sync.append(
                        {
                            "source": source,
                            "arm": arm,
                            "rep": rep,
                            "cell": cell,
                            "repo": repo,
                            "task": task,
                        }
                    )
                else:
                    push(
                        agg.repo_sync,
                        (repo, task, arm),
                        {"v": sync, "rep": rep, "cell": cell},
                    )

        elif suite == "fio":
            layer = text(record.get("layer"))
            profile = text(record.get("profile"))
            if not layer or not profile:
                agg.malformed_metrics.append(
                    {
                        "source": source,
                        "arm": arm,
                        "rep": rep,
                        "cell": cell,
                        "scope": scope_of(record),
                        "detail": "fio record without layer/profile",
                    }
                )
                continue
            if layer not in FIO_LAYERS:
                agg.outside.append(
                    {
                        "source": source,
                        "scope": scope_of(record),
                        "detail": f"fio layer {layer!r} is not raw/fs",
                    }
                )
            if profile not in FIO_PROFILES:
                agg.outside.append(
                    {
                        "source": source,
                        "scope": scope_of(record),
                        "detail": f"fio profile {profile!r} is not in the contract",
                    }
                )
            directions = FIO_DIRECTIONS.get(profile, ("read", "write"))
            fio = as_dict(record.get("fio"))
            job: Optional[Dict[str, Any]] = None
            used_evidence = False
            usable_directions = 0
            for direction in directions:
                block = as_dict(fio.get(direction))
                if not block_has_metrics(block):
                    job = load_evidence_job(
                        results_dir,
                        arm,
                        rep,
                        layer,
                        profile,
                        agg.evidence_cache,
                    )
                    block = as_dict(job.get(direction)) if job else {}
                    if block_has_metrics(block):
                        used_evidence = True
                if not block_has_metrics(block):
                    continue
                usable_directions += 1
                extracted = extract_fio_block(block)
                key = (arm, rep, "fio", layer, profile, direction)
                if key in agg.seen:
                    agg.duplicates.append(
                        {
                            "source": source,
                            "scope": scope_of(record),
                            "detail": (
                                "duplicate fio sample for "
                                f"arm={arm} rep={rep} layer={layer} "
                                f"profile={profile} direction={direction}"
                            ),
                        }
                    )
                agg.seen.add(key)
                metric_names = (
                    "iops",
                    "bw_bytes",
                    "io_bytes",
                    "mean_us",
                    "p50_us",
                    "p90_us",
                    "p99_us",
                    "p99_9_us",
                    "p99_99_us",
                )
                bw = extracted.get("bw_bytes")
                if bw is not None:
                    push(
                        agg.fio,
                        (layer, profile, direction, arm, "bw_mib_s"),
                        {
                            "v": bw / MIB,
                            "rep": rep,
                            "cell": cell,
                            "evidence": used_evidence,
                        },
                    )
                for metric_name in metric_names:
                    value = extracted.get(metric_name)
                    if value is not None:
                        push(
                            agg.fio,
                            (layer, profile, direction, arm, metric_name),
                            {
                                "v": value,
                                "rep": rep,
                                "cell": cell,
                                "evidence": used_evidence,
                            },
                        )
            if usable_directions == 0:
                agg.malformed_metrics.append(
                    {
                        "source": source,
                        "arm": arm,
                        "rep": rep,
                        "cell": cell,
                        "scope": scope_of(record),
                        "detail": "status ok but no usable fio block (record and evidence)",
                    }
                )

            if profile == "sync-write-4k-qd1":
                flush = extract_sync_flush(fio)
                if flush.get("mean_us") is None:
                    job = load_evidence_job(
                        results_dir,
                        arm,
                        rep,
                        layer,
                        profile,
                        agg.evidence_cache,
                    )
                    if job:
                        flush = extract_sync_flush(job)
                mean_us = flush.get("mean_us")
                if mean_us is not None:
                    push(
                        agg.fio_flush,
                        (layer, profile, arm),
                        {"v": mean_us, "rep": rep, "cell": cell},
                    )

        elif suite == "meta":
            phase = text(first(record.get("task"), record.get("phase")))
            ops = as_dict(record.get("ops"))
            per_s = num(ops.get("per_s"))
            if per_s is None:
                per_s = num(record.get("ops_per_s"))
            if not phase:
                agg.malformed_metrics.append(
                    {
                        "source": source,
                        "arm": arm,
                        "rep": rep,
                        "cell": cell,
                        "scope": scope_of(record),
                        "detail": "meta record without phase/task",
                    }
                )
            elif phase not in META_PHASES:
                agg.outside.append(
                    {
                        "source": source,
                        "scope": scope_of(record),
                        "detail": f"meta phase {phase!r} is not in the contract",
                    }
                )
            if per_s is None:
                agg.malformed_metrics.append(
                    {
                        "source": source,
                        "arm": arm,
                        "rep": rep,
                        "cell": cell,
                        "scope": scope_of(record),
                        "detail": "status ok but ops.per_s is missing",
                    }
                )
            elif phase:
                key = (arm, rep, "meta", phase)
                if key in agg.seen:
                    agg.duplicates.append(
                        {
                            "source": source,
                            "scope": scope_of(record),
                            "detail": f"duplicate meta sample for arm={arm} rep={rep} phase={phase}",
                        }
                    )
                agg.seen.add(key)
                push(agg.meta, (phase, arm), {"v": per_s, "rep": rep, "cell": cell})

        elif suite == "lifecycle":
            task = text(record.get("task"))
            if not task:
                agg.malformed_metrics.append(
                    {
                        "source": source,
                        "arm": arm,
                        "rep": rep,
                        "cell": cell,
                        "scope": scope_of(record),
                        "detail": "lifecycle record without task",
                    }
                )
            elif task not in LIFECYCLE_TASKS and task not in OTHER_LIFECYCLE:
                agg.outside.append(
                    {
                        "source": source,
                        "scope": scope_of(record),
                        "detail": f"lifecycle task {task!r} is not in the contract",
                    }
                )
            elif task in OTHER_LIFECYCLE:
                agg.integrity.append(
                    {
                        "source": source,
                        "scope": scope_of(record),
                        "detail": (
                            f"setup-like task {task!r} was tagged suite=lifecycle; "
                            "retained in summary.json but not in the lifecycle table"
                        ),
                    }
                )
            wall = num(record.get("wall_s"))
            if wall is None:
                agg.malformed_metrics.append(
                    {
                        "source": source,
                        "arm": arm,
                        "rep": rep,
                        "cell": cell,
                        "scope": scope_of(record),
                        "detail": "status ok but wall_s is missing",
                    }
                )
            elif task:
                key = (arm, rep, "lifecycle", cell, task)
                if key in agg.seen:
                    agg.duplicates.append(
                        {
                            "source": source,
                            "scope": scope_of(record),
                            "detail": (
                                "duplicate lifecycle sample for "
                                f"arm={arm} rep={rep} cell={cell} task={task}"
                            ),
                        }
                    )
                agg.seen.add(key)
                push(agg.life, (task, arm), {"v": wall, "rep": rep, "cell": cell})
                push(agg.life_cell, (task, cell, arm), {"v": wall, "rep": rep})

        elif suite == "setup":
            # Setup records are not a table of their own; their host/dev blocks
            # still feed the host-cost section below.
            pass

        # Every ok record can contribute to host accounting, regardless of
        # whether its suite has a numeric table.
        host = as_dict(record.get("host"))
        dev = as_dict(record.get("dev"))
        busy = num(host.get("cpu_busy_s"))
        fc_vcpu = num(host.get("fc_vcpu_s"))
        fc_other = num(host.get("fc_other_s"))
        ublk = num(host.get("ublk_s"))
        nvme_write = num(host.get("nvme_write_bytes"))
        nvme_read = num(host.get("nvme_read_bytes"))
        cpu_mhz = num(host.get("cpu_mhz"))
        dev_read = num(dev.get("read_bytes"))
        dev_write = num(dev.get("write_bytes"))
        has_dev = dev_read is not None or dev_write is not None

        cov = agg.coverage.setdefault(suite, {}).setdefault(
            arm,
            {
                "ok_records": 0,
                "host_records": 0,
                "busy_records": 0,
                "fc_vcpu_records": 0,
                "fc_other_records": 0,
                "ublk_records": 0,
                "nvme_records": 0,
                "cpu_mhz_records": 0,
                "dev_records": 0,
                "busy_dev_records": 0,
                "reps": set(),
            },
        )
        cov["ok_records"] += 1
        cov["reps"].add(rep)
        if host:
            cov["host_records"] += 1
        if busy is not None:
            cov["busy_records"] += 1
        if fc_vcpu is not None:
            cov["fc_vcpu_records"] += 1
        if fc_other is not None:
            cov["fc_other_records"] += 1
        if ublk is not None:
            cov["ublk_records"] += 1
        if nvme_write is not None or nvme_read is not None:
            cov["nvme_records"] += 1
        if cpu_mhz is not None:
            cov["cpu_mhz_records"] += 1
            agg.cpu_mhz_by_arm.setdefault(arm, []).append(cpu_mhz)
        if has_dev:
            cov["dev_records"] += 1
        if busy is not None and has_dev:
            cov["busy_dev_records"] += 1

        row = {
            "suite": suite,
            "arm": arm,
            "rep": rep,
            "cell": cell,
            "source": source,
            "cpu_busy_s": busy,
            "fc_vcpu_s": fc_vcpu,
            "fc_other_s": fc_other,
            "ublk_s": ublk,
            "nvme_write_bytes": nvme_write,
            "nvme_read_bytes": nvme_read,
            "cpu_mhz": cpu_mhz,
            "dev_read_bytes": dev_read,
            "dev_write_bytes": dev_write,
        }
        agg.host_rows.append(row)
        if is_write_heavy(record):
            agg.write_rows.append(row)

    return agg


# ---------------------------------------------------------------------------
# host cost


def aggregate_host(agg: Aggregation) -> Dict[str, Any]:
    per: Dict[Tuple[str, str, int], Dict[str, Any]] = {}
    fields = (
        "cpu_busy_s",
        "fc_vcpu_s",
        "fc_other_s",
        "ublk_s",
        "nvme_write_bytes",
        "nvme_read_bytes",
        "dev_read_bytes",
        "dev_write_bytes",
    )
    for row in agg.host_rows:
        key = (row["suite"], row["arm"], row["rep"])
        bucket = per.setdefault(
            key,
            {
                "records": 0,
                "has_busy": False,
                "has_dev": False,
                "has_dev_read": False,
                "has_dev_write": False,
                "values": {},
            },
        )
        bucket["records"] += 1
        if row["cpu_busy_s"] is not None:
            bucket["has_busy"] = True
        if row["dev_read_bytes"] is not None or row["dev_write_bytes"] is not None:
            bucket["has_dev"] = True
        if row["dev_read_bytes"] is not None:
            bucket["has_dev_read"] = True
        if row["dev_write_bytes"] is not None:
            bucket["has_dev_write"] = True
        for field in fields:
            value = row[field]
            if value is not None:
                bucket["values"][field] = bucket["values"].get(field, 0.0) + value
                bucket["has_" + field] = True

    grouped: Dict[str, Dict[str, List[Dict[str, Any]]]] = {}
    for (suite, arm, rep), bucket in sorted(per.items()):
        grouped.setdefault(suite, {}).setdefault(arm, []).append(bucket)

    out: Dict[str, Any] = {}
    for suite in sorted(grouped, key=lambda s: (SUITE_ORDER.index(s) if s in SUITE_ORDER else 99, s)):
        out[suite] = {}
        for arm in sorted(grouped[suite], key=lambda a: arm_rank(a)):
            reps = grouped[suite][arm]
            cpu_series: Dict[str, List[float]] = {
                "cpu_busy_s": [],
                "fc_vcpu_s": [],
                "fc_other_s": [],
                "ublk_s": [],
                "kernel_other_s": [],
            }
            ratio_series: List[float] = []
            gib_series: List[float] = []
            busy_dev_pairs: List[Tuple[float, float]] = []
            for bucket in reps:
                if not bucket["has_busy"]:
                    continue
                values = bucket["values"]
                busy = values.get("cpu_busy_s", 0.0)
                fc_vcpu = values.get("fc_vcpu_s", 0.0)
                fc_other = values.get("fc_other_s", 0.0)
                ublk = values.get("ublk_s", 0.0)
                remainder = busy - fc_vcpu - fc_other - ublk
                cpu_series["cpu_busy_s"].append(busy)
                cpu_series["fc_vcpu_s"].append(fc_vcpu)
                cpu_series["fc_other_s"].append(fc_other)
                cpu_series["ublk_s"].append(ublk)
                cpu_series["kernel_other_s"].append(remainder)
                if bucket["has_dev"]:
                    read_bytes = values.get("dev_read_bytes", 0.0)
                    write_bytes = values.get("dev_write_bytes", 0.0)
                    guest_bytes = read_bytes + write_bytes
                    guest_gib = guest_bytes / GIB
                    gib_series.append(guest_gib)
                    busy_dev_pairs.append((busy, guest_gib))
                    if guest_gib > 0:
                        ratio_series.append(busy / guest_gib)

            reason = None
            if not cpu_series["cpu_busy_s"]:
                reason = "no host.cpu_busy_s"
            elif not ratio_series:
                if not gib_series:
                    reason = "no dev bytes"
                else:
                    reason = "zero guest bytes"

            out[suite][arm] = {
                "n_reps": len(cpu_series["cpu_busy_s"]),
                "n_ratio_reps": len(ratio_series),
                "cpu_busy_s": compute_stats(cpu_series["cpu_busy_s"]),
                "fc_vcpu_s": compute_stats(cpu_series["fc_vcpu_s"]),
                "fc_other_s": compute_stats(cpu_series["fc_other_s"]),
                "ublk_s": compute_stats(cpu_series["ublk_s"]),
                "kernel_other_s": compute_stats(cpu_series["kernel_other_s"]),
                "cpu_s_per_gib": compute_stats(ratio_series),
                "guest_gib": compute_stats(gib_series),
                "ratio_reason": reason,
            }
    return out


def aggregate_write_amp(agg: Aggregation) -> Dict[str, Any]:
    per: Dict[Tuple[str, int], Dict[str, Any]] = {}
    for row in agg.write_rows:
        if row["arm"] not in ARM_ORDER:
            # Direct host reference runs are not part of the guest VM write path.
            continue
        key = (row["arm"], row["rep"])
        bucket = per.setdefault(
            key,
            {
                "records": 0,
                "valid_records": 0,
                "missing_nvme": 0,
                "missing_dev": 0,
                "nvme": 0.0,
                "dev": 0.0,
                "has_nvme": False,
                "has_dev": False,
            },
        )
        bucket["records"] += 1
        nvme = row.get("nvme_write_bytes")
        dev = row.get("dev_write_bytes")
        if nvme is None:
            bucket["missing_nvme"] += 1
        else:
            bucket["has_nvme"] = True
            bucket["nvme"] += nvme
        if dev is None:
            bucket["missing_dev"] += 1
        else:
            bucket["has_dev"] = True
            bucket["dev"] += dev
        if nvme is not None and dev is not None:
            bucket["valid_records"] += 1

    out: Dict[str, Any] = {}
    arms = sorted({arm for arm, _ in per.keys()}, key=lambda a: arm_rank(a))
    for arm in arms:
        reps = [(rep, bucket) for (a, rep), bucket in sorted(per.items()) if a == arm]
        ratios: List[float] = []
        dev_gib: List[float] = []
        nvme_gib: List[float] = []
        invalid: List[str] = []
        valid_records = 0
        total_records = 0
        for rep, bucket in reps:
            total_records += bucket["records"]
            valid_records += bucket["valid_records"]
            if bucket["has_dev"] and bucket["has_nvme"]:
                dev_gib.append(bucket["dev"] / GIB)
                nvme_gib.append(bucket["nvme"] / GIB)
                if bucket["dev"] > 0:
                    ratios.append(bucket["nvme"] / bucket["dev"])
                else:
                    invalid.append(f"r{rep}: dev.write_bytes=0")
            elif bucket["missing_nvme"] and bucket["missing_dev"]:
                invalid.append(
                    f"r{rep}: host.nvme_write_bytes and dev.write_bytes absent"
                )
            elif bucket["missing_nvme"]:
                invalid.append(f"r{rep}: host.nvme_write_bytes absent")
            elif bucket["missing_dev"]:
                invalid.append(f"r{rep}: dev.write_bytes absent")
            else:
                invalid.append(f"r{rep}: no write-heavy records")

        reason = None
        if total_records == 0:
            reason = "no write-heavy records"
        elif not ratios:
            if any(bucket["missing_nvme"] for _, bucket in reps):
                reason = "host.nvme_write_bytes absent on write-heavy records"
            elif any(bucket["missing_dev"] for _, bucket in reps):
                reason = "dev.write_bytes absent on write-heavy records"
            elif invalid:
                reason = invalid[0]
            else:
                reason = "zero dev.write_bytes"
        out[arm] = {
            "n_reps": len(ratios),
            "records": total_records,
            "valid_records": valid_records,
            "dev_write_gib": compute_stats(dev_gib),
            "nvme_write_gib": compute_stats(nvme_gib),
            "amplification": compute_stats(ratios),
            "reason": reason,
            "invalid_reps": invalid,
        }
    return out


# ---------------------------------------------------------------------------
# verdicts


def arm_rank(arm: str) -> Tuple[int, str]:
    if arm in ALL_ARMS:
        return (ALL_ARMS.index(arm), "")
    return (len(ALL_ARMS), arm)


METRIC_RANK: Dict[str, int] = {
    "throughput": 0,
    "wall_s": 0,
    "pipeline_total": 0,
    "ops/s": 0,
    "sync_s": 1,
    "p50_clat": 1,
    "p99_clat": 2,
    "p99.9_clat": 3,
    "flush_latency": 4,
}


def metric_rank(metric: str) -> int:
    return METRIC_RANK.get(metric, 10)


def classify(a: Dict[str, Any], b: Dict[str, Any], higher_is_better: bool) -> str:
    if a["n"] == 0 or b["n"] == 0:
        return "no data"
    if a["n"] < 3 or b["n"] < 3:
        return "n too small"
    disjoint = a["max"] < b["min"] or b["max"] < a["min"]
    m1, m2 = a["median"], b["median"]
    denom = min(abs(m1), abs(m2))
    if denom == 0:
        relative = 0.0 if m1 == m2 else float("inf")
    else:
        relative = abs(m1 - m2) / denom
    if disjoint and relative > 0.10:
        if (m1 > m2) == higher_is_better:
            return "managed faster"
        return "managed slower"
    return "within noise"


def speed_ratio(a: Dict[str, Any], b: Dict[str, Any], higher_is_better: bool) -> Optional[float]:
    if a["n"] == 0 or b["n"] == 0:
        return None
    m1, m2 = a["median"], b["median"]
    if higher_is_better:
        if m2 == 0:
            return None
        return m1 / m2
    if m1 == 0:
        return None
    return m2 / m1


def relative_median_difference(a: Dict[str, Any], b: Dict[str, Any]) -> Optional[float]:
    if a["n"] == 0 or b["n"] == 0:
        return None
    m1, m2 = a["median"], b["median"]
    denom = min(abs(m1), abs(m2))
    if denom == 0:
        return 0.0 if m1 == m2 else float("inf")
    return abs(m1 - m2) / denom


def ratio_cell(
    a: Dict[str, Any],
    b: Dict[str, Any],
    higher_is_better: bool,
    use_same: bool = True,
) -> str:
    verdict = classify(a, b, higher_is_better)
    if verdict in ("no data",):
        return "\u2014"
    if verdict == "n too small":
        return "n too small"
    if verdict == "within noise":
        relative = relative_median_difference(a, b)
        if use_same and relative is not None and relative <= 0.10:
            return "~same"
        return "within noise"
    ratio = speed_ratio(a, b, higher_is_better)
    if ratio is None or not math.isfinite(ratio) or ratio <= 0:
        return "\u2014"
    if verdict == "managed faster":
        return f"{fmt_ratio(ratio)} faster"
    return f"{fmt_ratio(1.0 / ratio)} slower"


def stat_range(stats: Dict[str, Any], always_n: bool = False) -> str:
    if stats["n"] == 0:
        return "\u2014"
    if stats["n"] == 1:
        base = fmt_sig(stats["median"])
        return f"{base} (n=1)"
    base = (
        f"{fmt_sig(stats['median'])} "
        f"({fmt_sig(stats['min'])}\u2013{fmt_sig(stats['max'])})"
    )
    if always_n:
        base += f", n={stats['n']}"
    elif stats["n"] < 3:
        base += f", n={stats['n']}"
    return base


def stat_full(stats: Dict[str, Any], unit: str = "") -> str:
    if stats["n"] == 0:
        return "\u2014"
    if stats["n"] == 1:
        base = fmt_sig(stats["median"])
        if unit:
            base += f" {unit}"
        return base + " (n=1)"
    base = (
        f"{fmt_sig(stats['median'])}"
        + (f" {unit}" if unit else "")
        + f" [{fmt_sig(stats['min'])}\u2013{fmt_sig(stats['max'])}]"
    )
    suffix = f"n={stats['n']}"
    if stats.get("cv") is not None:
        suffix += f", CV {fmt_pct(stats['cv'])}"
    return f"{base} ({suffix})"


def build_verdicts(
    agg: Aggregation,
    arm_a: str,
    arm_b: str,
    repo_entries: Sequence[Dict[str, Any]],
    repo_order: Sequence[str],
) -> List[Dict[str, Any]]:
    rows: List[Dict[str, Any]] = []

    def add(
        section: str,
        section_rank: int,
        comparison: str,
        metric: str,
        unit: str,
        higher_is_better: bool,
        stats_a: Dict[str, Any],
        stats_b: Dict[str, Any],
        detail: str = "",
    ) -> None:
        if stats_a["n"] == 0 or stats_b["n"] == 0:
            return
        verdict = classify(stats_a, stats_b, higher_is_better)
        ratio = speed_ratio(stats_a, stats_b, higher_is_better)
        rows.append(
            {
                "section": section,
                "section_rank": section_rank,
                "comparison": comparison,
                "metric": metric,
                "unit": unit,
                "higher_is_better": higher_is_better,
                "arm_a": arm_a,
                "arm_b": arm_b,
                "a": stats_a,
                "b": stats_b,
                "ratio": ratio,
                "verdict": verdict,
                "detail": detail,
            }
        )

    repos = set(repo_order)
    for repo in agg.repo_wall.keys():
        repos.add(repo)
    ordered_repos = [r for r in repo_order if r in repos] + sorted(repos - set(repo_order))
    for repo in ordered_repos:
        for task in PIPELINE_TASKS:
            add(
                "repo",
                10,
                f"{repo} / {task}",
                "wall_s",
                "s",
                False,
                stats_at(agg.repo_wall, repo, task, arm_a),
                stats_at(agg.repo_wall, repo, task, arm_b),
            )
            if task in SYNC_TASKS:
                add(
                    "repo",
                    10,
                    f"{repo} / {task}",
                    "sync_s",
                    "s",
                    False,
                    stats_at(agg.repo_sync, repo, task, arm_a),
                    stats_at(agg.repo_sync, repo, task, arm_b),
                )

        stats_a = compute_stats([])
        stats_b = compute_stats([])
        for arm in (arm_a, arm_b):
            _, _, totals = pipeline_summary(agg.repo_wall, repo, arm)
            stats = compute_stats(totals)
            if arm == arm_a:
                stats_a = stats
            else:
                stats_b = stats
        add(
            "repo pipeline",
            11,
            f"{repo} / pipeline total",
            "pipeline_total",
            "s",
            False,
            stats_a,
            stats_b,
            "sum of per-task medians; only replicates with every task",
        )

    for layer in sorted(agg.fio.keys(), key=lambda l: (FIO_LAYERS.index(l) if l in FIO_LAYERS else 99, l)):
        for profile in FIO_PROFILES:
            for direction in FIO_DIRECTIONS.get(profile, ("read", "write")):
                throughput_metric = "bw_mib_s" if profile in FIO_1M else "iops"
                throughput_unit = "MiB/s" if profile in FIO_1M else "IOPS"
                add(
                    "fio",
                    20,
                    f"{layer} / {profile} / {direction}",
                    "throughput",
                    throughput_unit,
                    True,
                    stats_at(agg.fio, layer, profile, direction, arm_a, throughput_metric),
                    stats_at(agg.fio, layer, profile, direction, arm_b, throughput_metric),
                )
                for label, metric in (
                    ("p50_clat", "p50_us"),
                    ("p99_clat", "p99_us"),
                    ("p99.9_clat", "p99_9_us"),
                ):
                    add(
                        "fio",
                        20,
                        f"{layer} / {profile} / {direction}",
                        label,
                        "\u00b5s",
                        False,
                        stats_at(agg.fio, layer, profile, direction, arm_a, metric),
                        stats_at(agg.fio, layer, profile, direction, arm_b, metric),
                    )
        if "sync-write-4k-qd1" in FIO_PROFILES:
            add(
                "fio",
                20,
                f"{layer} / sync-write-4k-qd1 / flush",
                "flush_latency",
                "\u00b5s",
                False,
                stats_at(agg.fio_flush, layer, "sync-write-4k-qd1", arm_a),
                stats_at(agg.fio_flush, layer, "sync-write-4k-qd1", arm_b),
            )

    for phase in META_PHASES:
        add(
            "meta",
            30,
            phase,
            "ops/s",
            "ops/s",
            True,
            stats_at(agg.meta, phase, arm_a),
            stats_at(agg.meta, phase, arm_b),
        )

    for task in LIFECYCLE_TASKS:
        add(
            "lifecycle",
            40,
            task,
            "wall_s",
            "s",
            False,
            stats_at(agg.life, task, arm_a),
            stats_at(agg.life, task, arm_b),
        )

    rows.sort(
        key=lambda row: (
            row["section_rank"],
            row["comparison"],
            metric_rank(row["metric"]),
            row["metric"],
        )
    )
    return rows


def pipeline_summary(
    repo_wall: Dict[str, Any], repo: str, arm: str
) -> Tuple[List[str], Optional[float], List[float]]:
    medians: Dict[str, float] = {}
    missing: List[str] = []
    rep_values: Dict[str, Dict[int, List[float]]] = {}
    for task in PIPELINE_TASKS:
        stats = stats_at(repo_wall, repo, task, arm)
        if stats["n"] == 0:
            missing.append(task)
            continue
        medians[task] = stats["median"]
        rep_values[task] = sample_rep_map(get_node(repo_wall, (repo, task, arm)))
    total: Optional[float] = None
    if not missing:
        total = sum(medians.values())
    all_reps: set = set()
    for mapping in rep_values.values():
        all_reps.update(mapping.keys())
    per_rep_totals: List[float] = []
    for rep in sorted(all_reps):
        if all(rep in rep_values.get(task, {}) for task in PIPELINE_TASKS):
            per_rep_totals.append(
                sum(
                    statistics.median(rep_values[task][rep])
                    for task in PIPELINE_TASKS
                )
            )
    return missing, total, per_rep_totals


# ---------------------------------------------------------------------------
# SVG helpers


def xml_escape(value: Any) -> str:
    return (
        text(value)
        .replace("&", "&amp;")
        .replace("<", "&lt;")
        .replace(">", "&gt;")
        .replace('"', "&quot;")
    )


def coord(value: float) -> str:
    rendered = f"{value:.2f}".rstrip("0").rstrip(".")
    return rendered if rendered not in ("", "-0") else "0"


def nice_scale(vmax: float, want: int = 5) -> Tuple[float, float, List[float]]:
    if not math.isfinite(vmax) or vmax <= 0:
        vmax = 1.0
    raw = vmax / want
    magnitude = 10 ** math.floor(math.log10(raw))
    step = magnitude
    for multiple in (1, 2, 2.5, 5, 10):
        candidate = multiple * magnitude
        if candidate >= raw:
            step = candidate
            break
    top = math.ceil(vmax / step) * step
    if top <= 0:
        top = step
    count = int(round(top / step))
    ticks = [index * step for index in range(count + 1)]
    return top, step, ticks


def decimal_places(step: float) -> int:
    rendered = f"{step:.10f}".rstrip("0")
    if "." not in rendered:
        return 0
    return len(rendered.split(".", 1)[1])


def fmt_tick(value: float, step: float) -> str:
    places = decimal_places(step)
    if places == 0:
        return f"{value:,.0f}"
    return f"{value:,.{places}f}"


def svg_document(title: str, desc: str, width: int, height: int, body: List[str]) -> str:
    lines = [
        '<?xml version="1.0" encoding="UTF-8"?>',
        (
            f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" '
            f'height="{height}" viewBox="0 0 {width} {height}" '
            'role="img" aria-labelledby="title desc">'
        ),
        f"<title id=\"title\">{xml_escape(title)}</title>",
        f"<desc id=\"desc\">{xml_escape(desc)}</desc>",
        '<g font-family="sans-serif" font-size="13" fill="#222222">',
    ]
    lines.extend(body)
    lines.extend(["</g>", "</svg>", ""])
    return "\n".join(lines)


def svg_text(
    x: float,
    y: float,
    value: Any,
    anchor: str = "start",
    size: int = 13,
    weight: str = "normal",
    fill: str = "#222222",
    extra: str = "",
) -> str:
    suffix = f" {extra}" if extra else ""
    return (
        f'<text x="{coord(x)}" y="{coord(y)}" text-anchor="{anchor}" '
        f'font-size="{size}" font-weight="{weight}" fill="{fill}"{suffix}>'
        f"{xml_escape(value)}</text>"
    )


def empty_svg(title: str, message: str) -> str:
    width, height = 900, 240
    body = [
        svg_text(24, 34, title, size=14, weight="bold"),
        svg_text(450, 128, message, anchor="middle", size=13),
        svg_text(
            24,
            height - 24,
            "No data was rendered; see the appendix for failed or skipped samples.",
            size=12,
            fill="#555555",
        ),
    ]
    return svg_document(title, message, width, height, body)


def pipeline_svg(
    repo: str,
    entries: Sequence[Tuple[str, float, List[Tuple[str, float]]]],
    run_id: str,
) -> str:
    """Horizontal stacked bars; one bar per complete arm, sorted fastest first."""
    title = f"{repo} pipeline total (sum of per-task medians)"
    if not entries:
        return empty_svg(title, "No arm completed every pipeline task.")
    width = 900
    left, right, top = 176, 86, 64
    row_height, gap = 44, 14
    plot_width = width - left - right
    height = top + len(entries) * (row_height + gap) + 118
    max_total = max(entry[1] for entry in entries)
    top_value, step, ticks = nice_scale(max_total * 1.02, 5)
    plot_bottom = top + len(entries) * (row_height + gap) - gap

    body: List[str] = [
        svg_text(24, 30, title, size=14, weight="bold"),
        svg_text(
            24,
            50,
            f"Bars: sum of per-task medians (s), complete arms only; run {run_id}",
            size=12,
            fill="#555555",
        ),
    ]
    for tick in ticks:
        x = left + plot_width * (tick / top_value)
        body.append(
            f'<line x1="{coord(x)}" y1="{coord(top - 8)}" '
            f'x2="{coord(x)}" y2="{coord(plot_bottom)}" '
            'stroke="#e2e2e2" stroke-width="1"/>'
        )
        body.append(svg_text(x, plot_bottom + 20, fmt_tick(tick, step), anchor="middle", size=12))
    body.append(
        f'<line x1="{coord(left)}" y1="{coord(plot_bottom)}" '
        f'x2="{coord(left + plot_width)}" y2="{coord(plot_bottom)}" '
        'stroke="#888888" stroke-width="1"/>'
    )
    body.append(
        svg_text(
            left + plot_width / 2,
            plot_bottom + 42,
            "sum of per-task medians (s)",
            anchor="middle",
            size=12,
        )
    )

    for index, (arm, total, segments) in enumerate(entries):
        y = top + index * (row_height + gap)
        body.append(svg_text(left - 12, y + row_height / 2 + 4, arm, anchor="end", size=13))
        cursor = left
        for task_index, (task, value) in enumerate(segments):
            if value <= 0:
                continue
            segment_width = plot_width * value / top_value
            opacity = 1.0 - (task_index * 0.06)
            if opacity < 0.55:
                opacity = 0.55
            body.append(
                f'<rect x="{coord(cursor)}" y="{coord(y)}" '
                f'width="{coord(segment_width)}" height="{coord(row_height)}" '
                f'fill="{ARM_COLORS.get(arm, "#555555")}" '
                f'fill-opacity="{opacity:.2f}" stroke="#ffffff" stroke-width="1"/>'
            )
            if segment_width >= 17:
                body.append(
                    svg_text(
                        cursor + segment_width / 2,
                        y + row_height / 2 + 4,
                        task_index + 1,
                        anchor="middle",
                        size=12,
                        fill="#ffffff" if opacity >= 0.8 else "#1a1a1a",
                    )
                )
            cursor += segment_width
        body.append(
            svg_text(
                cursor + 8,
                y + row_height / 2 + 4,
                f"{fmt_sig(total)} s",
                size=12,
            )
        )

    legend = "  ".join(f"{index + 1} {task}" for index, task in enumerate(PIPELINE_TASKS))
    body.append(svg_text(24, height - 50, f"Segments: {legend}", size=12, fill="#444444"))
    body.append(
        svg_text(
            24,
            height - 26,
            "Each bar is the sum of the per-task medians (s), not a wall-clock pipeline run.",
            size=12,
            fill="#555555",
        )
    )
    return svg_document(title, "Stacked bars of pipeline task medians per arm.", width, height, body)


def grouped_bar_svg(
    title: str,
    subtitle: str,
    groups: Sequence[Tuple[str, Dict[str, Dict[str, Any]]]],
    arm_order: Sequence[str],
    unit: str,
) -> str:
    """Grouped bars (median) with min-max whiskers; arms keep one fixed colour."""
    present: List[str] = []
    for _, data in groups:
        for arm in arm_order:
            if arm in data and data[arm]["n"] > 0 and arm not in present:
                present.append(arm)
    if not present:
        return empty_svg(title, "No samples for this metric.")

    width = 900
    height = 430
    left, right, top, bottom = 92, 36, 96, 84
    plot_width = width - left - right
    plot_height = height - top - bottom
    vmax = 0.0
    for _, data in groups:
        for arm in present:
            stats = data.get(arm)
            if stats and stats["max"] is not None:
                vmax = max(vmax, stats["max"])
    top_value, step, ticks = nice_scale(vmax * 1.05, 5)
    plot_bottom = top + plot_height

    body: List[str] = [
        svg_text(24, 30, title, size=14, weight="bold"),
        svg_text(24, 50, subtitle, size=12, fill="#555555"),
    ]
    legend_x = 24.0
    for arm in present:
        body.append(
            f'<rect x="{coord(legend_x)}" y="64" width="12" height="12" '
            f'fill="{ARM_COLORS.get(arm, "#555555")}"/>'
        )
        body.append(svg_text(legend_x + 18, 75, arm, size=12))
        legend_x += 30 + len(arm) * 7

    for tick in ticks:
        y = plot_bottom - plot_height * (tick / top_value)
        body.append(
            f'<line x1="{coord(left)}" y1="{coord(y)}" '
            f'x2="{coord(left + plot_width)}" y2="{coord(y)}" '
            'stroke="#e2e2e2" stroke-width="1"/>'
        )
        body.append(
            svg_text(left - 10, y + 4, fmt_tick(tick, step), anchor="end", size=12)
        )
    body.append(
        f'<line x1="{coord(left)}" y1="{coord(top)}" '
        f'x2="{coord(left)}" y2="{coord(plot_bottom)}" '
        'stroke="#888888" stroke-width="1"/>'
    )
    body.append(
        f'<line x1="{coord(left)}" y1="{coord(plot_bottom)}" '
        f'x2="{coord(left + plot_width)}" y2="{coord(plot_bottom)}" '
        'stroke="#888888" stroke-width="1"/>'
    )

    slot = plot_width / max(1, len(groups))
    bar_width = min(54.0, max(22.0, slot * 0.62 / max(1, len(present))))
    gap = 6.0
    cluster_width = len(present) * bar_width + (len(present) - 1) * gap
    for group_index, (label, data) in enumerate(groups):
        center = left + slot * (group_index + 0.5)
        start = center - cluster_width / 2
        body.append(
            svg_text(center, plot_bottom + 24, label, anchor="middle", size=12)
        )
        for arm_index, arm in enumerate(present):
            stats = data.get(arm)
            if not stats or stats["n"] == 0:
                continue
            x = start + arm_index * (bar_width + gap)
            value = stats["median"]
            bar_height = plot_height * value / top_value
            y = plot_bottom - bar_height
            body.append(
                f'<rect x="{coord(x)}" y="{coord(y)}" width="{coord(bar_width)}" '
                f'height="{coord(bar_height)}" fill="{ARM_COLORS.get(arm, "#555555")}"/>'
            )
            if stats["n"] >= 2 and stats["min"] is not None and stats["max"] is not None:
                y_min = plot_bottom - plot_height * stats["min"] / top_value
                y_max = plot_bottom - plot_height * stats["max"] / top_value
                mid = x + bar_width / 2
                body.append(
                    f'<line x1="{coord(mid)}" y1="{coord(y_min)}" '
                    f'x2="{coord(mid)}" y2="{coord(y_max)}" '
                    'stroke="#333333" stroke-width="1.25"/>'
                )
                for yy in (y_min, y_max):
                    body.append(
                        f'<line x1="{coord(mid - 6)}" y1="{coord(yy)}" '
                        f'x2="{coord(mid + 6)}" y2="{coord(yy)}" '
                        'stroke="#333333" stroke-width="1.25"/>'
                    )
            body.append(
                svg_text(
                    x + bar_width / 2,
                    y - 6,
                    fmt_sig(value),
                    anchor="middle",
                    size=12,
                )
            )

    label_x = 28
    label_y = top + plot_height / 2
    body.append(
        svg_text(
            label_x,
            label_y,
            unit,
            anchor="middle",
            size=12,
            extra=f'transform="rotate(-90 {coord(label_x)} {coord(label_y)})"',
        )
    )
    body.append(
        svg_text(
            24,
            height - 34,
            "Bars: median across replicates; whiskers: min-max. Per-arm n and CV are in summary.json.",
            size=12,
            fill="#555555",
        )
    )
    body.append(
        svg_text(
            24,
            height - 16,
            "Group labels name the workload; arm colours are fixed across all figures.",
            size=12,
            fill="#555555",
        )
    )
    return svg_document(title, subtitle, width, height, body)


# ---------------------------------------------------------------------------
# report sections


class Report:
    def __init__(self, results_dir: Path, out_dir: Path, baseline: str) -> None:
        self.results_dir = results_dir
        self.out_dir = out_dir
        self.baseline = baseline
        self.warnings: List[str] = []
        self.run: Dict[str, Any] = {}
        self.records: List[Dict[str, Any]] = []
        self.malformed: List[Dict[str, str]] = []
        self.raw_files: List[Path] = []
        self.arm_order: List[str] = []
        self.cells: List[str] = []
        self.repo_entries: List[Dict[str, Any]] = []
        self.agg: Optional[Aggregation] = None
        self.hostagg: Dict[str, Any] = {}
        self.write_amp: Dict[str, Any] = {}
        self.cpu_mhz: Dict[str, Dict[str, Any]] = {}
        self.background_cpu: Dict[str, Dict[str, Any]] = {}
        self.background_cpu_cells: Dict[str, List[str]] = {}
        self.reps_total: Optional[int] = None
        self.verdicts: List[Dict[str, Any]] = []
        self.baseline_verdicts: List[Dict[str, Any]] = []
        self.figures: Dict[str, str] = {}

    # -- loading ----------------------------------------------------------

    def load(self) -> None:
        self.run = load_run_json(self.results_dir, self.warnings)
        declared = declared_arms(self.run)
        cells = declared_cells(self.run)
        self.records, self.malformed, self.raw_files = load_raw(
            self.results_dir, set(cells) | {HOSTREF_CELL}, self.warnings
        )
        self.arm_order = merge_arms(declared, self.records)
        if not self.arm_order:
            self.arm_order = [
                arm for arm in ALL_ARMS
                if any(r.get("arm") == arm for r in self.records)
            ]
        self.cells = merge_cells(cells, self.records)
        self.reps_total = coerce_int(self.run.get("reps_total"))
        if self.reps_total is not None:
            above = sorted(
                {
                    record["rep"]
                    for record in self.records
                    if isinstance(record.get("rep"), int)
                    and record["rep"] > self.reps_total
                }
            )
            if above:
                self.warnings.append(
                    "data quality: raw records contain replicate index(es) "
                    + ", ".join(str(rep) for rep in above)
                    + f" above run.json reps_total={self.reps_total}; the header "
                    "shows reps_total and the extra records are retained in the "
                    "aggregates"
                )
        self.repo_entries = run_repo_entries(self.run, self.warnings)
        self.agg = aggregate_records(self.records, self.results_dir, self.arm_order)
        self.hostagg = aggregate_host(self.agg)
        self.write_amp = aggregate_write_amp(self.agg)
        self.cpu_mhz = {
            arm: compute_stats(values)
            for arm, values in self.agg.cpu_mhz_by_arm.items()
        }
        self.background_cpu = {
            arm: stats_samples(samples)
            for arm, samples in self.agg.background_cpu_by_arm.items()
        }
        self.background_cpu_cells = {
            arm: sorted(
                {
                    text(sample.get("cell"))
                    for sample in samples
                    if isinstance(sample, dict) and sample.get("cell")
                }
            )
            for arm, samples in self.agg.background_cpu_by_arm.items()
        }
        repo_order = self.repo_order()
        self.verdicts = build_verdicts(
            self.agg, "managed", "overlaybd", self.repo_entries, repo_order
        )
        if self.baseline not in ("managed", "overlaybd"):
            self.baseline_verdicts = build_verdicts(
                self.agg, "managed", self.baseline, self.repo_entries, repo_order
            )
        else:
            self.baseline_verdicts = []

    def run_label(self) -> str:
        label = text(first(self.run.get("run_id"), self.run.get("id")))
        if label:
            return label
        return self.results_dir.name or self.results_dir.resolve().name

    def repo_order(self) -> List[str]:
        order: List[str] = []
        for entry in self.repo_entries:
            name = text(entry.get("name"))
            if name and name not in order:
                order.append(name)
        observed = {text(record.get("repo")) for record in self.records if record.get("repo")}
        for name in sorted(observed):
            if name and name not in order:
                order.append(name)
        return order

    def arm_order_for_suite(self, suite: str, guest_only: bool = True) -> List[str]:
        assert self.agg is not None
        present = {
            record.get("arm")
            for record in self.records
            if record.get("suite") == suite
        }
        return [
            arm for arm in self.arm_order
            if arm in present and (not guest_only or arm in ARM_ORDER)
        ]

    def arms_for_fio_layer(self, layer: str) -> List[str]:
        assert self.agg is not None
        present = set()
        for profile in FIO_PROFILES:
            for direction in FIO_DIRECTIONS.get(profile, ("read", "write")):
                node = get_node(self.agg.fio, (layer, profile, direction))
                if isinstance(node, dict):
                    for arm, metrics in node.items():
                        if arm not in ARM_ORDER:
                            continue
                        if not isinstance(metrics, dict):
                            continue
                        if any(sample_values(samples) for samples in metrics.values()):
                            present.add(arm)
        return [arm for arm in self.arm_order if arm in present]

    def repo_has_data(self, repo: str) -> bool:
        assert self.agg is not None
        for task_node in self.agg.repo_wall.get(repo, {}).values():
            if not isinstance(task_node, dict):
                continue
            for arm, samples in task_node.items():
                if arm in ARM_ORDER and sample_values(samples):
                    return True
        return False

    def fio_arm_has_data(
        self, layer: str, profile: str, direction: str, arm: str
    ) -> bool:
        assert self.agg is not None
        node = get_node(self.agg.fio, (layer, profile, direction, arm))
        if not isinstance(node, dict):
            return False
        return any(sample_values(samples) for samples in node.values())

    def fio_row_has_data(
        self, layer: str, profile: str, direction: str, arms: Sequence[str]
    ) -> bool:
        return any(
            self.fio_arm_has_data(layer, profile, direction, arm) for arm in arms
        )

    def fio_layer_has_data(self, layer: str, arms: Sequence[str]) -> bool:
        for profile in FIO_PROFILES:
            for direction in FIO_DIRECTIONS.get(profile, ("read", "write")):
                if self.fio_row_has_data(layer, profile, direction, arms):
                    return True
        return False

    # -- header -----------------------------------------------------------

    def header_markdown(self) -> List[str]:
        assert self.agg is not None
        run = self.run
        run_id = self.run_label()
        lines: List[str] = [f"# Managed drive benchmark: `{run_id}`", ""]
        lines.append(
            "Generated by `benchmarks/managed-drive/report/report.py` from "
            "`run.json` and `raw/*.jsonl` in the results directory. "
            "Only `status == ok` samples are aggregated; every other sample is "
            "listed in the appendix and is never treated as a zero."
        )
        lines.append("")

        commit = first(run.get("git_commit"), as_dict(run.get("git")).get("commit"))
        start = first(
            run.get("started_at"),
            run.get("start_time"),
            run.get("start"),
            as_dict(run.get("run")).get("started_at"),
        )
        end = first(
            run.get("ended_at"),
            run.get("finished_at"),
            run.get("end_time"),
            run.get("end"),
            run.get("completed_at"),
            as_dict(run.get("run")).get("ended_at"),
        )
        start_epoch = parse_epoch(start)
        end_epoch = parse_epoch(end)
        duration = None
        if start_epoch is not None and end_epoch is not None:
            duration = end_epoch - start_epoch
        reps = (
            self.reps_total
            if self.reps_total is not None
            else first(run.get("reps"), run.get("replicates"))
        )
        if reps is None and self.records:
            reps = max((record.get("rep") for record in self.records if isinstance(record.get("rep"), int)), default=0)
        run_rows = [
            ("run id", f"`{run_id}`"),
            ("harness git commit", f"`{commit}`" if commit else "\u2014"),
            ("started", fmt_raw(start)),
            ("ended", fmt_raw(end)),
            ("duration", f"{fmt_sig(duration)} s" if duration is not None else "\u2014"),
            ("replicates", fmt_any(reps) if reps not in (None, 0) else "\u2014"),
            ("cells", ", ".join(f"`{cell}`" for cell in self.cells)),
            ("baseline arm", f"`{self.baseline}` (control reference)"),
        ]
        lines.append("## 1. Run")
        lines.append("")
        lines.extend(md_table(["field", "value"], run_rows))
        lines.append("")
        lines.append(
            "Decisive comparisons in this report are `managed` vs `overlaybd`; "
            "the baseline arm is recorded as context and in `summary.json`."
        )
        lines.append("")

        host = as_dict(run.get("host"))
        governor = text(first(host.get("governor"), run.get("governor")))
        governor_original = text(
            first(host.get("governor_original"), run.get("governor_original"))
        )
        host_rows: List[Tuple[str, str]] = []
        if host:
            host_rows.extend(flatten_mapping(host))
        elif isinstance(run.get("host"), str):
            host_rows.append(("host", text(run.get("host"))))
        else:
            for key in (
                "hostname",
                "kernel",
                "kernel_version",
                "cpu_model",
                "cpu",
                "governor",
                "governor_original",
                "vcpus",
                "memory_gib",
            ):
                if key in run:
                    host_rows.append((key, fmt_any(run[key])))
        seen_keys = {key for key, _ in host_rows}
        for key in (
            "kernel",
            "kernel_version",
            "cpu_model",
            "governor",
            "governor_original",
            "vcpus",
            "memory_gib",
        ):
            value = first(host.get(key), run.get(key))
            if value is not None and key not in seen_keys:
                host_rows.append((key, fmt_any(value)))
        lines.append("### Host and kernel")
        lines.append("")
        if host_rows:
            lines.extend(md_table(["field", "value"], host_rows))
        else:
            lines.append("_No `host` block in `run.json`._")
        if governor.lower() == "powersave":
            original = (
                f" (original: `{governor_original}`)"
                if governor_original and governor_original != governor
                else ""
            )
            lines.append("")
            lines.append(
                f"> **Governor `{governor}`{original}:** clock frequency varied "
                "during the run; CPU-bound comparisons can be affected."
            )
        lines.append("")

        lines.append("### Arms and replicates")
        lines.append("")
        arm_rows: List[List[Any]] = []
        declared = declared_arms(run)
        for arm in self.arm_order:
            counts = self.agg.records_by_arm.get(
                arm, {"records": 0, "ok": 0, "failed": 0, "skipped": 0, "other": 0}
            )
            reps_seen = sorted(
                {
                    record.get("rep")
                    for record in self.records
                    if record.get("arm") == arm and isinstance(record.get("rep"), int)
                }
            )
            observed_cells = {
                record.get("cell")
                for record in self.records
                if record.get("arm") == arm and record.get("cell")
            }
            cells_seen = [cell for cell in self.cells if cell in observed_cells]
            cells_seen.extend(
                sorted(cell for cell in observed_cells if cell not in self.cells)
            )
            arm_rows.append(
                [
                    arm,
                    f"`{arm}` ({'declared' if arm in declared else 'observed'})",
                    ", ".join(str(rep) for rep in reps_seen) or "\u2014",
                    ", ".join(str(cell) for cell in cells_seen) or "\u2014",
                    counts["records"],
                    counts["ok"],
                    counts["failed"],
                    counts["skipped"],
                    counts["other"],
                ]
            )
        if arm_rows:
            lines.extend(
                md_table(
                    [
                        "arm",
                        "source",
                        "replicates",
                        "cells",
                        "records",
                        "ok",
                        "failed",
                        "skipped",
                        "other",
                    ],
                    arm_rows,
                )
            )
        else:
            lines.append("_No arm is declared in `run.json` and no records were read._")
        lines.append("")

        lines.append("### Pinned repositories")
        lines.append("")
        if self.repo_entries:
            repo_rows: List[List[Any]] = []
            for entry in self.repo_entries:
                new_tag, new_commit = repo_tag(entry, "new")
                old_tag, old_commit = repo_tag(entry, "old")
                repo_rows.append(
                    [
                        text(entry.get("name")),
                        text(entry.get("url")),
                        f"`{new_tag}`" if new_tag else "\u2014",
                        f"`{short_commit(new_commit)}`" if new_commit else "\u2014",
                        f"`{old_tag}`" if old_tag else "\u2014",
                        f"`{short_commit(old_commit)}`" if old_commit else "\u2014",
                    ]
                )
            lines.extend(
                md_table(
                    ["repo", "url", "new tag", "new commit", "old tag", "old commit"],
                    repo_rows,
                )
            )
            source = self.repo_entries[0].get("_source") if self.repo_entries else None
            if source:
                lines.append("")
                lines.append(f"_Source: `{source}`._")
        else:
            lines.append("_No pinned repositories in `run.json` (or `repos.json` fallback)._")
        lines.append("")

        lines.append("### Images")
        lines.append("")
        images = run_images(run)
        if images in (None, {}, []):
            lines.append("_No images recorded in `run.json`._")
        elif isinstance(images, dict):
            rows = []
            for name in sorted(images, key=str):
                value = images[name]
                if isinstance(value, dict):
                    bits = ", ".join(
                        f"{key}={fmt_any(value[key])}" for key in sorted(value, key=str)
                    )
                    rows.append((str(name), bits))
                else:
                    rows.append((str(name), fmt_any(value)))
            lines.extend(md_table(["image", "reference"], rows))
        elif isinstance(images, list):
            rows = []
            for index, item in enumerate(images):
                if isinstance(item, dict):
                    rows.append(
                        (
                            text(first(item.get("name"), item.get("image"), index)),
                            ", ".join(
                                f"{key}={fmt_any(item[key])}" for key in sorted(item, key=str)
                            ),
                        )
                    )
                else:
                    rows.append((str(index), fmt_any(item)))
            lines.extend(md_table(["image", "reference"], rows))
        else:
            lines.append(fmt_any(images))
        lines.append("")

        lines.append("### Configuration")
        lines.append("")
        config = run_config(run)
        if config in (None, {}, []):
            lines.append("_No configuration knobs recorded in `run.json`._")
        else:
            rows = flatten_mapping(config)
            if rows:
                lines.extend(md_table(["knob", "value"], rows))
            else:
                lines.append(fmt_any(config))
        lines.append("")

        order = first(run.get("order"), run.get("arm_order"), as_dict(run.get("inputs")).get("order"))
        if order:
            lines.append("### Arm order")
            lines.append("")
            rows = flatten_mapping(order)
            if rows:
                lines.extend(md_table(["replicate / key", "order"], rows))
            else:
                lines.append(fmt_any(order))
            lines.append("")

        return lines

    # -- pipelines --------------------------------------------------------

    def pipeline_section(self) -> List[str]:
        assert self.agg is not None
        lines = ["## 2. Real-world pipelines", ""]
        lines.append(
            "Cells are `median (min\u2013max)` seconds over ok replicates. "
            "`sync_s` is a separate median and is never folded into `wall_s`. "
            "The ratio is `managed` relative to `overlaybd`; a decisive cell needs "
            "n>=3 on both arms, non-overlapping [min,max] ranges, and a >10% "
            "median difference. Ratio cells show a factor only when that rule "
            "passes; otherwise `~same` when the medians are within 10%, `within "
            "noise` when the ranges overlap despite a larger difference, and "
            "`n too small` when either arm has fewer than three samples."
        )
        lines.append("")
        lines.append(
            "Write tasks (with `sync_s`): "
            + ", ".join(f"`{t}`" for t in PIPELINE_TASKS if t in SYNC_TASKS)
            + "."
        )
        lines.append("")

        repos = [repo for repo in self.repo_order() if self.repo_has_data(repo)]
        if not repos:
            lines.append("_No repository cell has ok repo samples._")
            lines.append("")
            return lines

        for repo in repos:
            lines.append(f"### {repo}")
            lines.append("")
            entry = next(
                (item for item in self.repo_entries if text(item.get("name")) == repo),
                None,
            )
            input_line = self.repo_input_line(entry)
            if input_line:
                lines.append(input_line)
                lines.append("")

            arms = self.arm_order_for_suite("repo")
            if not arms:
                lines.append("_No guest repo samples in this cell._")
                lines.append("")
                continue
            show_ratio = "managed" in arms and "overlaybd" in arms
            headers = ["task"]
            headers.extend(arms)
            headers.extend(f"sync_s {arm}" for arm in arms)
            if show_ratio:
                headers.append("managed vs overlaybd")
            rows: List[List[Any]] = []
            for task in PIPELINE_TASKS:
                row: List[Any] = [f"`{task}`"]
                for arm in arms:
                    stats = stats_at(self.agg.repo_wall, repo, task, arm)
                    row.append(stat_range(stats))
                for arm in arms:
                    if task in SYNC_TASKS:
                        sync = stats_at(self.agg.repo_sync, repo, task, arm)
                        row.append(fmt_sig(sync["median"]) if sync["n"] else "\u2014")
                    else:
                        row.append("\u2014")
                if show_ratio:
                    row.append(
                        ratio_cell(
                            stats_at(self.agg.repo_wall, repo, task, "managed"),
                            stats_at(self.agg.repo_wall, repo, task, "overlaybd"),
                            False,
                        )
                    )
                rows.append(row)

            complete: Dict[str, Tuple[float, List[str], List[float]]] = {}
            incomplete: Dict[str, List[str]] = {}
            for arm in arms:
                missing, total, totals = pipeline_summary(self.agg.repo_wall, repo, arm)
                if missing:
                    incomplete[arm] = missing
                elif total is not None:
                    complete[arm] = (total, missing, totals)
            total_row: List[Any] = ["**pipeline total**"]
            for arm in arms:
                total_row.append(
                    f"**{fmt_sig(complete[arm][0])}**" if arm in complete else "\u2014"
                )
            for _ in arms:
                total_row.append("\u2014")
            if show_ratio:
                if "managed" in complete and "overlaybd" in complete:
                    total_row.append(
                        ratio_cell(
                            compute_stats(complete["managed"][2]),
                            compute_stats(complete["overlaybd"][2]),
                            False,
                        )
                    )
                else:
                    total_row.append("\u2014")
            rows.append(total_row)
            lines.extend(md_table(headers, rows))
            lines.append("")

            if incomplete:
                bits = []
                for arm in arms:
                    if arm in incomplete:
                        bits.append(
                            f"`{arm}` (no ok sample for "
                            + ", ".join(f"`{task}`" for task in incomplete[arm])
                            + ")"
                        )
                lines.append("**Incomplete arms:** " + "; ".join(bits) + ".")
            else:
                lines.append("All arms have an ok sample for every pipeline task.")
            lines.append(
                "The pipeline total is the sum of the per-task medians; task samples "
                "may come from different replicates. It is not charted for incomplete arms."
            )
            lines.append("")

            entries = [
                (
                    arm,
                    complete[arm][0],
                    [
                        (
                            task,
                            stats_at(self.agg.repo_wall, repo, task, arm)["median"] or 0.0,
                        )
                        for task in PIPELINE_TASKS
                    ],
                )
                for arm in arms
                if arm in complete
            ]
            entries.sort(key=lambda item: (item[1], arm_rank(item[0])))
            slug = slugify(repo)
            figure_name = f"pipeline-{slug}.svg"
            run_id = self.run_label()
            self.figures[figure_name] = pipeline_svg(repo, entries, run_id)
            lines.append(f"![{repo} pipeline totals](figures/{figure_name})")
            lines.append("")
            lines.append(
                f"*Figure: {repo} pipeline total as the sum of per-task medians (s), "
                "complete arms only, sorted fastest first. Segments follow the task "
                f"order in the table, numbered 1\u2013{len(PIPELINE_TASKS)} where "
                "space permits.*"
            )
            lines.append("")

        return lines

    def repo_input_line(self, entry: Optional[Dict[str, Any]]) -> Optional[str]:
        if not entry:
            return None
        parts: List[str] = []
        for side, label in (("new", "new"), ("old", "old")):
            release = repo_release(entry, side)
            tag, commit = repo_tag(entry, side)
            bits: List[str] = []
            if tag:
                bits.append(f"`{tag}`")
            if commit:
                bits.append(f"`{short_commit(commit)}`")
            files = num(release.get("files"))
            tree_bytes = num(release.get("tree_bytes"))
            if files is not None:
                bits.append(f"{fmt_int(files)} files")
            if tree_bytes is not None:
                bits.append(fmt_bytes(tree_bytes))
            if bits:
                parts.append(f"{label} " + ", ".join(bits))
        mirror = num(entry.get("mirror_bytes"))
        if mirror is not None:
            parts.append(f"mirror {fmt_bytes(mirror)}")
        if not parts:
            return None
        return "Inputs: " + "; ".join(parts) + "."

    # -- fio --------------------------------------------------------------

    def fio_section(self) -> List[str]:
        assert self.agg is not None
        lines = ["## 3. Synthetic block I/O (fio)", ""]
        lines.append(
            "Cells are medians over ok replicates. Throughput is MiB/s for the 1M "
            "profiles and IOPS otherwise; the latency triple is `p50 / p99 / p99.9` "
            "completion latency in \u00b5s. `sync-write-4k-qd1` additionally shows "
            "the fio `sync` block mean flush latency from the full-output evidence "
            "file when present (`n/a` if absent)."
        )
        lines.append("")

        guest_arms = [arm for arm in self.arm_order if arm in ARM_ORDER]
        layers: List[str] = [
            layer for layer in FIO_LAYERS
            if self.fio_layer_has_data(layer, guest_arms)
        ]
        for extra in sorted(
            layer for layer in self.agg.fio.keys()
            if layer not in FIO_LAYERS
            and self.fio_layer_has_data(layer, guest_arms)
        ):
            layers.append(extra)
        if not layers:
            lines.append("_No guest fio samples._")
            lines.append("")
            return lines

        for layer in layers:
            lines.append(f"### Layer `{layer}`")
            lines.append("")
            if layer not in FIO_LAYERS:
                lines.append("_Non-contract layer; shown for completeness._")
                lines.append("")
            arms = self.arms_for_fio_layer(layer)
            if not arms:
                lines.append("_No guest fio samples for this layer._")
                lines.append("")
                continue
            headers = ["profile"] + arms
            rows: List[List[Any]] = []
            for profile in FIO_PROFILES:
                directions = FIO_DIRECTIONS.get(profile, ("read", "write"))
                for direction in directions:
                    if not self.fio_row_has_data(layer, profile, direction, arms):
                        continue
                    label = profile
                    if len(directions) > 1:
                        label = f"{profile} ({direction})"
                    row = [f"`{label}`"]
                    for arm in arms:
                        row.append(
                            self.fio_cell(layer, profile, direction, arm)
                        )
                    rows.append(row)
            if not rows:
                lines.append("_No guest fio rows for this layer._")
                lines.append("")
                continue
            lines.extend(md_table(headers, rows))
            lines.append("")
            lines.append(
                "Cell format: throughput \u00b7 `p50 / p99 / p99.9` latency (\u00b5s). "
                "A dash means no ok sample for that arm and row."
            )
            lines.append("")

            run_id = self.run_label()
            specs: List[Tuple[str, str, List[Tuple[str, str, str]]]] = []
            for suffix, label, profile, direction, metric in FIO_FIGURES:
                specs.append((suffix, label, [(label, profile, direction)]))
            specs.append(
                (
                    "rand-4k-qd1-p99",
                    "rand-4k qd1 p99 completion latency",
                    list(FIO_P99_PROFILES),
                )
            )
            for suffix, figure_label, group_specs in specs:
                if suffix == "rand-4k-qd1-p99":
                    groups = []
                    for group_label, profile, direction in group_specs:
                        stats_map = {
                            arm: stats_at(
                                self.agg.fio,
                                layer,
                                profile,
                                direction,
                                arm,
                                "p99_us",
                            )
                            for arm in arms
                        }
                        if any(stats["n"] for stats in stats_map.values()):
                            groups.append((group_label, stats_map))
                    unit = "\u00b5s"
                    title = f"fio {layer}: {figure_label} (\u00b5s)"
                else:
                    metric = next(
                        metric
                        for candidate_suffix, _, _, _, metric in FIO_FIGURES
                        if candidate_suffix == suffix
                    )
                    groups = []
                    for group_label, profile, direction in group_specs:
                        stats_map = {
                            arm: stats_at(
                                self.agg.fio,
                                layer,
                                profile,
                                direction,
                                arm,
                                metric,
                            )
                            for arm in arms
                        }
                        if any(stats["n"] for stats in stats_map.values()):
                            groups.append((group_label, stats_map))
                    if metric == "bw_mib_s":
                        unit = "MiB/s"
                    else:
                        unit = "IOPS"
                    title = f"fio {layer}: {figure_label} ({unit})"
                if not groups:
                    continue
                figure_name = f"fio-{slugify(layer)}-{suffix}.svg"
                subtitle = (
                    f"Median across ok replicates; whiskers min\u2013max; run {run_id}"
                )
                self.figures[figure_name] = grouped_bar_svg(
                    title, subtitle, groups, arms, unit
                )
                lines.append(f"![{title}](figures/{figure_name})")
                lines.append("")
                lines.append(
                    f"*Figure: {title}. Bars are medians, whiskers are min\u2013max; "
                    "arm colours are fixed across all figures.*"
                )
                lines.append("")

        return lines

    def fio_cell(self, layer: str, profile: str, direction: str, arm: str) -> str:
        assert self.agg is not None
        is_1m = profile in FIO_1M
        throughput_metric = "bw_mib_s" if is_1m else "iops"
        throughput_unit = "MiB/s" if is_1m else "IOPS"
        tp = stats_at(self.agg.fio, layer, profile, direction, arm, throughput_metric)
        p50 = stats_at(self.agg.fio, layer, profile, direction, arm, "p50_us")
        p99 = stats_at(self.agg.fio, layer, profile, direction, arm, "p99_us")
        p999 = stats_at(self.agg.fio, layer, profile, direction, arm, "p99_9_us")
        if tp["n"] == 0 and p50["n"] == 0 and p99["n"] == 0 and p999["n"] == 0:
            return "\u2014"
        parts: List[str] = []
        if tp["n"]:
            parts.append(f"{fmt_sig(tp['median'])} {throughput_unit}")
        else:
            parts.append("\u2014")
        if p50["n"] or p99["n"] or p999["n"]:
            parts.append(
                " / ".join(
                    fmt_sig(stats["median"]) if stats["n"] else "\u2014"
                    for stats in (p50, p99, p999)
                )
            )
        else:
            parts.append("\u2014")
        cell = f"{parts[0]} \u00b7 {parts[1]}"
        if profile == "sync-write-4k-qd1":
            flush = stats_at(self.agg.fio_flush, layer, profile, arm)
            if flush["n"]:
                cell += f" \u00b7 flush {fmt_sig(flush['median'])} \u00b5s"
            else:
                cell += " \u00b7 flush n/a"
        return cell

    # -- host reference ---------------------------------------------------

    def hostref_cost_cell(
        self, profile: str, direction: str, first_arm: str, second_arm: str
    ) -> str:
        assert self.agg is not None
        throughput_metric = "bw_mib_s" if profile in FIO_1M else "iops"
        throughput = ratio_cell(
            stats_at(
                self.agg.fio, "raw", profile, direction, first_arm, throughput_metric
            ),
            stats_at(
                self.agg.fio, "raw", profile, direction, second_arm, throughput_metric
            ),
            True,
        )
        p99 = ratio_cell(
            stats_at(self.agg.fio, "raw", profile, direction, first_arm, "p99_us"),
            stats_at(self.agg.fio, "raw", profile, direction, second_arm, "p99_us"),
            False,
        )
        return f"tput {throughput} \u00b7 p99 {p99}"

    def host_reference_section(self) -> List[str]:
        assert self.agg is not None
        lines = ["## 4. Host reference (no VM)", ""]
        lines.append(
            "`host-thin` runs the same fio profiles directly on the host against "
            "a bare dm-thin volume; `host-crypt` runs them against dm-thin + LUKS2. "
            "Both use cell `hostref`, layer `raw`, and no VM. The managed/overlaybd "
            "columns are the guest raw-layer medians for context."
        )
        lines.append("")

        ref_arms = [
            arm for arm in REFERENCE_ARMS
            if any(
                self.fio_arm_has_data("raw", profile, direction, arm)
                for profile in FIO_PROFILES
                for direction in FIO_DIRECTIONS.get(profile, ("read", "write"))
            )
        ]
        if not ref_arms:
            lines.append("_No hostref fio records (host-thin/host-crypt) in this run._")
            lines.append("")
            return lines

        headers = [
            "profile",
            "host-thin",
            "host-crypt",
            "managed (guest, raw)",
            "overlaybd (guest, raw)",
            "LUKS cost (crypt vs thin)",
            "virtualization cost (managed vs crypt)",
        ]
        rows: List[List[Any]] = []
        for profile in FIO_PROFILES:
            directions = FIO_DIRECTIONS.get(profile, ("read", "write"))
            for direction in directions:
                if not any(
                    self.fio_arm_has_data("raw", profile, direction, arm)
                    for arm in REFERENCE_ARMS
                ):
                    continue
                label = profile
                if len(directions) > 1:
                    label = f"{profile} ({direction})"
                row: List[Any] = [f"`{label}`"]
                for arm in HOSTREF_FIGURE_ARMS:
                    row.append(self.fio_cell("raw", profile, direction, arm))
                row.append(
                    self.hostref_cost_cell(
                        profile, direction, "host-crypt", "host-thin"
                    )
                )
                row.append(
                    self.hostref_cost_cell(profile, direction, "managed", "host-crypt")
                )
                rows.append(row)

        if rows:
            lines.extend(md_table(headers, rows))
            lines.append("")
            lines.append(
                "Cell format matches the fio tables: throughput \u00b7 `p50 / p99 / "
                "p99.9` latency (\u00b5s), plus flush latency for "
                "`sync-write-4k-qd1`. Cost cells show `tput` (MiB/s for 1M "
                "profiles, IOPS otherwise) and `p99` ratios; `>1x slower` means "
                "the first-named arm is slower. Each ratio uses the same decisive "
                "rule; `n too small` means fewer than three samples on a side."
            )
            lines.append("")
        else:
            lines.append("_No contract raw profile has a hostref sample._")
            lines.append("")

        run_id = self.run_label()
        specs: List[Tuple[str, str, List[Tuple[str, str, str]]]] = []
        for suffix, label, profile, direction, metric in FIO_FIGURES:
            specs.append((suffix, label, [(label, profile, direction)]))
        specs.append(
            (
                "rand-4k-qd1-p99",
                "rand-4k qd1 p99 completion latency",
                list(FIO_P99_PROFILES),
            )
        )
        for suffix, figure_label, group_specs in specs:
            if suffix == "rand-4k-qd1-p99":
                groups = []
                metric = "p99_us"
                unit = "\u00b5s"
            else:
                groups = []
                metric = next(
                    metric
                    for candidate_suffix, _, _, _, metric in FIO_FIGURES
                    if candidate_suffix == suffix
                )
                unit = "MiB/s" if metric == "bw_mib_s" else "IOPS"
            for group_label, profile, direction in group_specs:
                stats_map = {
                    arm: stats_at(
                        self.agg.fio, "raw", profile, direction, arm, metric
                    )
                    for arm in HOSTREF_FIGURE_ARMS
                }
                if any(stats["n"] for stats in stats_map.values()):
                    groups.append((group_label, stats_map))
            if not groups:
                continue
            if not any(
                stats["n"]
                for _, stats_map in groups
                for arm, stats in stats_map.items()
                if arm in REFERENCE_ARMS
            ):
                continue
            title = f"Host reference fio raw: {figure_label} ({unit})"
            figure_name = f"fio-hostref-{suffix}.svg"
            subtitle = (
                "Host reference (no VM); median across ok replicates; "
                f"whiskers min\u2013max; run {run_id}"
            )
            self.figures[figure_name] = grouped_bar_svg(
                title,
                subtitle,
                groups,
                list(HOSTREF_FIGURE_ARMS),
                unit,
            )
            lines.append(f"![{title}](figures/{figure_name})")
            lines.append("")
            lines.append(
                f"*Figure: {title}. Host-thin/host-crypt are direct host runs; "
                "managed/overlaybd are guest raw-layer medians. Bars are medians, "
                "whiskers are min\u2013max; arm colours are fixed across all figures.*"
            )
            lines.append("")

        return lines

    # -- meta -------------------------------------------------------------

    def meta_section(self) -> List[str]:
        assert self.agg is not None
        lines = ["## 5. Metadata microbenchmark", ""]
        lines.append(
            "Operations per second per phase, median over ok replicates. Higher is "
            "better. Ratio cells use the same decisive rule as the rest of the report."
        )
        lines.append("")
        arms = self.arm_order_for_suite("meta")
        phases = [
            phase for phase in META_PHASES
            if any(stats_at(self.agg.meta, phase, arm)["n"] > 0 for arm in arms)
        ]
        if not arms or not phases:
            lines.append("_No ok metadata samples._")
            lines.append("")
            return lines
        show_ratio = "managed" in arms and "overlaybd" in arms
        headers = ["phase"] + [f"{arm} (ops/s)" for arm in arms]
        if show_ratio:
            headers.append("managed vs overlaybd")
        rows: List[List[Any]] = []
        for phase in phases:
            row: List[Any] = [f"`{phase}`"]
            for arm in arms:
                row.append(stat_range(stats_at(self.agg.meta, phase, arm)))
            if show_ratio:
                row.append(
                    ratio_cell(
                        stats_at(self.agg.meta, phase, "managed"),
                        stats_at(self.agg.meta, phase, "overlaybd"),
                        True,
                    )
                )
            rows.append(row)
        lines.extend(md_table(headers, rows))
        lines.append("")
        return lines

    # -- host -------------------------------------------------------------

    def host_section(self) -> List[str]:
        assert self.agg is not None
        lines = ["## 6. Host cost", ""]
        lines.append(
            "Host counters are summed per replicate over ok records and then "
            "medianed across replicates. The CPU split is `fc_vcpu_s` (guest "
            "compute), `fc_other_s` (VMM/virtio), `ublk_s` (userspace ublk daemon), "
            "and the remainder `cpu_busy_s - fc_vcpu_s - fc_other_s - ublk_s` "
            "(kernel storage stack/other). A component absent from a record is "
            "counted as zero for that record; the coverage table in the appendix "
            "shows how many records carried each field. A negative remainder means "
            "the accounted components exceed `cpu_busy_s` and is shown as such."
        )
        lines.append("")
        lines.append(
            "Host reference arms (`host-thin`, `host-crypt`) are reported in the "
            "Host reference section and are excluded from the VM CPU split, "
            "CPU-intensity and write-amplification tables."
        )
        lines.append("")

        run_host = as_dict(self.run.get("host"))
        governor = text(first(run_host.get("governor"), self.run.get("governor")))
        governor_original = text(
            first(run_host.get("governor_original"), self.run.get("governor_original"))
        )

        lines.append("### CPU frequency")
        lines.append("")
        mhz_rows: List[List[Any]] = []
        for arm in self.arm_order:
            stats = self.cpu_mhz.get(arm)
            if stats and stats["n"]:
                mhz_rows.append([arm, stats["n"], stat_range(stats)])
        if mhz_rows:
            lines.extend(
                md_table(
                    ["arm", "samples", "cpu_mhz median (min\u2013max)"],
                    mhz_rows,
                )
            )
            lines.append("")
            lines.append(
                "`host.cpu_mhz` is the mean CPU frequency sampled at the end of "
                "each command; the table pools ok records and includes reference "
                "arms."
            )
            if governor.lower() == "powersave":
                original = (
                    f" (original: `{governor_original}`)"
                    if governor_original and governor_original != governor
                    else ""
                )
                lines.append("")
                lines.append(
                    f"The governor was `{governor}`{original}, so clock frequency "
                    "varied during the run; frequency-sensitive comparisons can be "
                    "affected."
                )
        else:
            lines.append("_No `host.cpu_mhz` samples in ok records._")
        lines.append("")

        lines.append("### Background CPU load")
        lines.append("")
        bg_rows: List[List[Any]] = []
        flagged_load: List[Tuple[str, float]] = []
        for arm in self.arm_order:
            stats = self.background_cpu.get(arm)
            if not stats or stats["n"] == 0:
                continue
            cells = self.background_cpu_cells.get(arm, [])
            if stats["n"] == 1:
                pct_text = fmt_sig(stats["median"])
            else:
                pct_text = (
                    f"{fmt_sig(stats['median'])} "
                    f"({fmt_sig(stats['min'])}–{fmt_sig(stats['max'])})"
                )
            bg_rows.append([arm, stats["n"], len(cells), pct_text])
            if stats["median"] is not None and stats["median"] > 10.0:
                flagged_load.append((arm, stats["median"]))
        if bg_rows:
            lines.extend(
                md_table(
                    ["arm", "samples", "cells", "host.cpu_busy_pct median (min\u2013max, %)"],
                    bg_rows,
                )
            )
            lines.append("")
            lines.append(
                "Samples are ok `background-cpu` records (one per cell-run); "
                "`cells` counts distinct cell names. These records are excluded "
                "from the arm record counts, all other workload/host tables, and "
                "the `setup` CPU-split aggregates."
            )
            lines.append("")
            for arm, median in flagged_load:
                lines.append(
                    f"- **External load:** `{arm}` median background CPU was "
                    f"{fmt_sig(median)}%; its numbers were measured under external load."
                )
        else:
            lines.append("_No background-cpu records._")
        lines.append("")

        suite_arms: List[Tuple[str, str]] = []
        for suite in sorted(
            self.hostagg,
            key=lambda s: (SUITE_ORDER.index(s) if s in SUITE_ORDER else 99, s),
        ):
            for arm in self.arm_order:
                if arm in ARM_ORDER and arm in self.hostagg[suite]:
                    suite_arms.append((suite, arm))
        if not suite_arms:
            lines.append("_No guest host counters in ok records._")
            lines.append("")
            return lines

        lines.append("### CPU-seconds split")
        lines.append("")
        headers = [
            "suite",
            "arm",
            "reps",
            "CPU busy (s)",
            "guest compute (s)",
            "VMM/virtio (s)",
            "ublk (s)",
            "kernel/other (s)",
        ]
        rows: List[List[Any]] = []
        for suite, arm in suite_arms:
            item = self.hostagg[suite][arm]
            if item["n_reps"] == 0:
                rows.append(
                    [suite, arm, 0, "n/a", "n/a", "n/a", "n/a", "n/a"]
                )
                continue
            busy_stats = item["cpu_busy_s"]
            busy_median = busy_stats["median"]
            row = [suite, arm, item["n_reps"], stat_range(busy_stats)]
            for key in ("fc_vcpu_s", "fc_other_s", "ublk_s", "kernel_other_s"):
                stats = item[key]
                if stats["n"] == 0:
                    row.append("\u2014")
                    continue
                pct = None
                if busy_median not in (None, 0):
                    pct = stats["median"] / busy_median
                row.append(f"{stat_range(stats)} ({fmt_pct(pct)})")
            rows.append(row)
        lines.extend(md_table(headers, rows))
        lines.append("")
        lines.append(
            "Percentages are share of median `cpu_busy_s` for the same "
            "suite/arm/replicate set."
        )
        lines.append("")
        lines.append(
            "The `kernel/other` remainder is only meaningful when the host is "
            "otherwise idle; unrelated host work is counted there."
        )
        lines.append("")

        lines.append("### CPU-seconds per GiB of guest I/O")
        lines.append("")
        headers = ["suite", "arm", "CPU-s/GiB", "ratio reps", "guest read+write (GiB)"]
        rows = []
        for suite, arm in suite_arms:
            item = self.hostagg[suite][arm]
            ratio = item["cpu_s_per_gib"]
            guest = item["guest_gib"]
            if ratio["n"] == 0:
                reason = item.get("ratio_reason") or "no usable ratio"
                ratio_text = f"n/a ({reason})"
            else:
                ratio_text = stat_range(ratio, always_n=True)
            guest_text = stat_range(guest) if guest["n"] else "\u2014"
            rows.append([suite, arm, ratio_text, ratio["n"], guest_text])
        lines.extend(md_table(headers, rows))
        lines.append("")
        lines.append(
            "The divisor is the sum of `dev.read_bytes` and `dev.write_bytes` for "
            "the same replicate; a missing dev field counts as zero in that sum "
            "(coverage shows which records carried it). Replicates with zero or "
            "absent guest bytes are excluded from the ratio, so `n` can be below "
            "the replicate count. `n/a (zero guest bytes)` and `n/a (no dev "
            "bytes)` are stated explicitly rather than divided by zero."
        )
        lines.append("")

        lines.append("### NVMe write amplification")
        lines.append("")
        lines.append(
            "`host.nvme_write_bytes / dev.write_bytes` over write-heavy records: "
            "repo `clone`, `checkout`, `tar-extract`; fio `layout-seq-write-1m` and "
            "`seq-write-1m-qd16`. Ratios are per replicate, then medianed. "
            "Reference arms are excluded."
        )
        lines.append("")
        guest_write_amp = {
            arm: item for arm, item in self.write_amp.items() if arm in ARM_ORDER
        }
        if not guest_write_amp:
            lines.append("_No write-heavy records with host/dev counters._")
        else:
            headers = [
                "arm",
                "valid reps",
                "dev write (GiB)",
                "NVMe write (GiB)",
                "amplification",
                "note",
            ]
            rows = []
            for arm in self.arm_order:
                if arm not in ARM_ORDER:
                    continue
                if arm not in guest_write_amp:
                    rows.append(
                        [
                            arm,
                            0,
                            "\u2014",
                            "\u2014",
                            "n/a (no write-heavy records)",
                            "\u2014",
                        ]
                    )
                    continue
                item = guest_write_amp[arm]
                amp = item["amplification"]
                if amp["n"]:
                    amp_text = stat_range(amp, always_n=True)
                else:
                    amp_text = f"n/a ({item.get('reason') or 'no ratio'})"
                note_bits = []
                if item["records"] != item["valid_records"]:
                    note_bits.append(
                        f"{item['valid_records']}/{item['records']} records usable"
                    )
                if item.get("invalid_reps"):
                    note_bits.append("; ".join(item["invalid_reps"]))
                rows.append(
                    [
                        arm,
                        item["n_reps"],
                        stat_range(item["dev_write_gib"]) if item["dev_write_gib"]["n"] else "\u2014",
                        stat_range(item["nvme_write_gib"]) if item["nvme_write_gib"]["n"] else "\u2014",
                        amp_text,
                        "; ".join(note_bits) if note_bits else "\u2014",
                    ]
                )
            lines.extend(md_table(headers, rows))
        lines.append("")
        return lines

    # -- lifecycle --------------------------------------------------------

    def lifecycle_section(self) -> List[str]:
        assert self.agg is not None
        lines = ["## 7. Lifecycle", ""]
        lines.append(
            "Medians in seconds. Lifecycle records exist per cell (fresh drive + "
            "fresh sandbox); samples are pooled across all cells for the arm, so "
            "`n` is the number of contributing cell-runs. Higher n is not a "
            "replicate count in the repo/fio sense."
        )
        lines.append("")
        arms = self.arm_order_for_suite("lifecycle")
        tasks = [
            task for task in LIFECYCLE_TASKS
            if any(stats_at(self.agg.life, task, arm)["n"] > 0 for arm in arms)
        ]
        if not arms or not tasks:
            lines.append("_No ok lifecycle samples._")
            lines.append("")
            return lines
        show_ratio = "managed" in arms and "overlaybd" in arms
        headers = ["task"] + [f"{arm} (s)" for arm in arms]
        if show_ratio:
            headers.append("managed vs overlaybd")
        rows: List[List[Any]] = []
        for task in tasks:
            row: List[Any] = [f"`{task}`"]
            for arm in arms:
                stats = stats_at(self.agg.life, task, arm)
                row.append(stat_range(stats, always_n=True))
            if show_ratio:
                row.append(
                    ratio_cell(
                        stats_at(self.agg.life, task, "managed"),
                        stats_at(self.agg.life, task, "overlaybd"),
                        False,
                    )
                )
            rows.append(row)
        lines.extend(md_table(headers, rows))
        lines.append("")
        return lines

    # -- verdicts ---------------------------------------------------------

    def verdict_section(self) -> List[str]:
        lines = ["## 8. Verdicts", ""]
        lines.append("### Headline findings")
        lines.append("")
        decisive = [
            row
            for row in self.verdicts
            if row["verdict"] in ("managed faster", "managed slower")
        ]
        wins = [row for row in decisive if row["verdict"] == "managed faster"]
        losses = [row for row in decisive if row["verdict"] == "managed slower"]
        wins.sort(key=lambda row: (row["ratio"] or 0.0), reverse=True)
        losses.sort(key=lambda row: (1.0 / row["ratio"]) if row["ratio"] else 0.0, reverse=True)
        if not self.verdicts:
            lines.append(
                "No comparison has ok samples on both `managed` and `overlaybd`."
            )
        elif not decisive:
            lines.append(
                "No comparison met the decisive threshold. Differences are within "
                "noise or have too few samples."
            )
        else:
            for row in wins[:5]:
                lines.append(self.headline_bullet(row, "managed faster"))
            for row in losses[:5]:
                lines.append(self.headline_bullet(row, "managed slower"))
            lines.append("")
            lines.append(
                "_Headline selection: the five largest decisive ratios in each "
                "direction; evidence is the medians, ranges and n above._"
            )
        lines.append("")

        lines.append(
            "A comparison is decisive only when both `managed` and `overlaybd` have "
            "n>=3, their [min,max] ranges do not overlap, and their medians differ "
            "by more than 10%. Otherwise it is `within noise`; n<3 is `n too "
            "small`. The ratio is normalised so >1 means managed is faster "
            "(wall/latency ratios are inverted; throughput/ops ratios are direct). "
            "Headline findings are descriptive, not causal."
        )
        lines.append("")
        lines.append("### All comparisons")
        lines.append("")
        if not self.verdicts:
            lines.append("_No comparison has ok samples on both `managed` and `overlaybd`._")
            lines.append("")
            return lines
        headers = [
            "section",
            "comparison",
            "metric",
            "managed",
            "overlaybd",
            "ratio",
            "verdict",
        ]
        rows: List[List[Any]] = []
        for row in self.verdicts:
            rows.append(
                [
                    row["section"],
                    row["comparison"],
                    row["metric"],
                    stat_full(row["a"], row["unit"]),
                    stat_full(row["b"], row["unit"]),
                    ratio_cell(
                        row["a"], row["b"], row["higher_is_better"], use_same=False
                    ),
                    row["verdict"] if row["verdict"] != "no data" else "\u2014",
                ]
            )
        lines.extend(md_table(headers, rows))
        lines.append("")
        lines.append(
            "Comparisons where one arm has no ok sample are omitted from this "
            "table; the section tables and appendix still show the gap."
        )
        lines.append("")
        return lines

    def headline_bullet(self, row: Dict[str, Any], verdict: str) -> str:
        ratio = row["ratio"]
        if ratio is None or not math.isfinite(ratio) or ratio <= 0:
            phrase = "ratio n/a"
        elif verdict == "managed faster":
            phrase = f"{fmt_ratio(ratio)} faster"
        else:
            phrase = f"{fmt_ratio(1.0 / ratio)} slower"
        return (
            f"- **{row['comparison']}** ({row['metric']}): "
            f"managed {stat_full(row['a'], row['unit'])} vs overlaybd "
            f"{stat_full(row['b'], row['unit'])} \u2014 {phrase}; ranges are "
            "disjoint and the medians differ by more than 10%."
        )

    # -- appendix ---------------------------------------------------------

    def appendix_section(self) -> List[str]:
        assert self.agg is not None
        lines = ["## 9. Appendix", ""]
        lines.append(
            "Gaps are never zero. Failed, skipped and malformed samples are listed "
            "here; the section tables show a dash for a missing cell."
        )
        lines.append("")

        lines.append("### Non-ok records")
        lines.append("")
        if self.agg.non_ok:
            rows = []
            for item in sorted(
                self.agg.non_ok,
                key=lambda row: (
                    arm_rank(text(row.get("arm"))),
                    row.get("rep") if isinstance(row.get("rep"), int) else -1,
                    text(row.get("source")),
                ),
            ):
                rows.append(
                    [
                        text(item.get("arm")),
                        item.get("rep"),
                        text(item.get("cell")),
                        text(item.get("scope")),
                        text(item.get("status")),
                        text(item.get("reason")),
                        f"`{item.get('source')}`",
                    ]
                )
            lines.extend(
                md_table(
                    ["arm", "rep", "cell", "scope", "status", "reason", "source"],
                    rows,
                )
            )
        else:
            lines.append("_No failed or skipped records._")
        lines.append("")

        skipped = as_dict(self.run).get("skipped")
        if isinstance(skipped, list) and skipped:
            lines.append("### Cells skipped by the orchestrator (`run.json`)")
            lines.append("")
            rows = []
            for item in skipped:
                if isinstance(item, dict):
                    rows.append(
                        [
                            text(item.get("arm")),
                            text(item.get("cell")),
                            text(item.get("reason")) or "(no reason given)",
                        ]
                    )
                else:
                    rows.append(["\u2014", "\u2014", fmt_any(item)])
            lines.extend(md_table(["arm", "cell", "reason"], rows))
            lines.append("")

        lines.append("### Malformed input")
        lines.append("")
        if self.malformed:
            rows = [
                [f"`{item.get('source')}`", item.get("problem")]
                for item in sorted(self.malformed, key=lambda row: text(row.get("source")))
            ]
            lines.extend(md_table(["source", "problem"], rows))
        else:
            lines.append("_No malformed JSONL lines._")
        lines.append("")

        lines.append("### Ok records without the table metric")
        lines.append("")
        if self.agg.malformed_metrics:
            rows = []
            for item in sorted(
                self.agg.malformed_metrics,
                key=lambda row: (
                    arm_rank(text(row.get("arm"))),
                    row.get("rep") if isinstance(row.get("rep"), int) else -1,
                    text(row.get("source")),
                ),
            ):
                rows.append(
                    [
                        f"`{item.get('source')}`",
                        f"`{item.get('scope')}`",
                        text(item.get("detail")),
                    ]
                )
            lines.extend(md_table(["source", "scope", "detail"], rows))
        else:
            lines.append("_None._")
        lines.append("")

        lines.append("### Write tasks without `sync_s`")
        lines.append("")
        if self.agg.missing_sync:
            groups: Dict[Tuple[str, str, str], List[str]] = {}
            for item in self.agg.missing_sync:
                key = (text(item.get("arm")), text(item.get("repo")), text(item.get("task")))
                groups.setdefault(key, []).append(text(item.get("source")))
            rows = []
            for key in sorted(groups, key=lambda item: (arm_rank(item[0]), item[1], item[2])):
                rows.append(
                    [
                        key[0],
                        key[1],
                        key[2],
                        len(groups[key]),
                        ", ".join(f"`{source}`" for source in groups[key]),
                    ]
                )
            lines.extend(
                md_table(["arm", "repo", "task", "ok records", "sources"], rows)
            )
            lines.append(
                "`sync_s` is reported separately from `wall_s`; these records "
                "contributed to the wall-time table but not the sync column."
            )
        else:
            lines.append("_None._")
        lines.append("")

        lines.append("### Samples outside the contract")
        lines.append("")
        if self.agg.outside:
            rows = []
            for item in sorted(
                self.agg.outside,
                key=lambda row: (text(row.get("source")), text(row.get("scope"))),
            ):
                rows.append(
                    [
                        f"`{item.get('source')}`",
                        f"`{item.get('scope')}`",
                        text(item.get("detail")),
                    ]
                )
            lines.extend(md_table(["source", "scope", "detail"], rows))
            lines.append(
                "These records are disclosed but do not enter the contract tables "
                "or the pipeline totals."
            )
        else:
            lines.append("_None._")
        lines.append("")

        if self.agg.integrity:
            lines.append("### Integrity notes")
            lines.append("")
            rows = [
                [
                    f"`{item.get('source')}`",
                    f"`{item.get('scope')}`",
                    text(item.get("detail")),
                ]
                for item in sorted(self.agg.integrity, key=lambda row: text(row.get("source")))
            ]
            lines.extend(md_table(["source", "scope", "detail"], rows))
            lines.append("")

        if self.agg.duplicates:
            lines.append("### Duplicate samples")
            lines.append("")
            lines.append(
                "The contract expects one sample per (arm, rep, key). Duplicates "
                "are disclosed; they were retained rather than silently dropped."
            )
            lines.append("")
            rows = [
                [
                    f"`{item.get('source')}`",
                    f"`{item.get('scope')}`",
                    text(item.get("detail")),
                ]
                for item in sorted(self.agg.duplicates, key=lambda row: text(row.get("source")))
            ]
            lines.extend(md_table(["source", "scope", "detail"], rows))
            lines.append("")

        lines.append("### Host/dev coverage")
        lines.append("")
        coverage_rows: List[List[Any]] = []
        for suite in sorted(
            self.agg.coverage,
            key=lambda s: (SUITE_ORDER.index(s) if s in SUITE_ORDER else 99, s),
        ):
            for arm in self.arm_order:
                cov = self.agg.coverage[suite].get(arm)
                if not cov:
                    continue
                coverage_rows.append(
                    [
                        suite,
                        arm,
                        len(cov["reps"]),
                        cov["ok_records"],
                        cov["host_records"],
                        cov["busy_records"],
                        cov["fc_vcpu_records"],
                        cov["fc_other_records"],
                        cov["ublk_records"],
                        cov["nvme_records"],
                        cov["cpu_mhz_records"],
                        cov["dev_records"],
                        cov["busy_dev_records"],
                    ]
                )
        if coverage_rows:
            lines.extend(
                md_table(
                    [
                        "suite",
                        "arm",
                        "reps",
                        "ok records",
                        "host",
                        "cpu_busy",
                        "fc_vcpu",
                        "fc_other",
                        "ublk",
                        "nvme",
                        "cpu_mhz",
                        "dev",
                        "busy+dev",
                    ],
                    coverage_rows,
                )
            )
            lines.append(
                "Counts are ok records carrying the field; `busy+dev` is the "
                "intersection used for CPU-seconds per GiB."
            )
        else:
            lines.append("_No ok host/dev coverage._")
        lines.append("")

        if self.warnings:
            lines.append("### Input warnings")
            lines.append("")
            for warning in self.warnings:
                lines.append(f"- {warning}")
            lines.append("")

        lines.append("### Provenance")
        lines.append("")
        lines.append(
            "Each table's inputs are the JSONL files listed below, relative to the "
            "results directory. Fio tables additionally read full fio output from "
            "`raw/<arm>-r<rep>/fio/<layer>-<profile>.json` when present."
        )
        lines.append("")
        header_inputs = ["`run.json`"] if (self.results_dir / "run.json").is_file() else []
        if any(text(entry.get("_source")) == "repos.json" for entry in self.repo_entries):
            header_inputs.append("`repos.json` (fallback, outside the results directory)")
        rows = [["Header", "<br>".join(header_inputs) if header_inputs else "\u2014"]]
        for repo in self.repo_order():
            files = self.files_for(
                lambda record, repo=repo: record.get("suite") == "repo"
                and record.get("repo") == repo
                and record.get("arm") in ARM_ORDER
            )
            rows.append([f"2. pipelines / {repo}", self.format_files(files)])
        fio_layers = list(FIO_LAYERS)
        fio_layers.extend(
            sorted(
                layer for layer in self.agg.fio.keys()
                if layer not in FIO_LAYERS
            )
        )
        for layer in fio_layers:
            files = self.files_for(
                lambda record, layer=layer: record.get("suite") == "fio"
                and record.get("layer") == layer
                and record.get("arm") in ARM_ORDER
            )
            rows.append([f"3. fio / {layer}", self.format_files(files)])
        rows.append(
            [
                "4. host reference",
                self.format_files(
                    self.files_for(
                        lambda record: record.get("cell") == HOSTREF_CELL
                        or (
                            record.get("suite") == "fio"
                            and record.get("layer") == "raw"
                            and record.get("arm") in ALL_ARMS
                        )
                    )
                ),
            ]
        )
        rows.append(
            [
                "5. metadata",
                self.format_files(
                    self.files_for(
                        lambda record: record.get("suite") == "meta"
                        and record.get("arm") in ARM_ORDER
                    )
                ),
            ]
        )
        rows.append(
            [
                "6. host cost / CPU frequency",
                self.format_files(
                    self.files_for(
                        lambda record: record.get("task") != "background-cpu"
                        and (
                            (
                                record.get("arm") in ARM_ORDER
                                and (
                                    as_dict(record.get("host"))
                                    or as_dict(record.get("dev"))
                                )
                            )
                            or num(as_dict(record.get("host")).get("cpu_mhz"))
                            is not None
                        )
                    )
                ),
            ]
        )
        rows.append(
            [
                "6. host cost / background CPU",
                self.format_files(
                    self.files_for(
                        lambda record: record.get("task") == "background-cpu"
                    )
                ),
            ]
        )
        rows.append(
            [
                "7. lifecycle",
                self.format_files(
                    self.files_for(
                        lambda record: record.get("suite") == "lifecycle"
                        and record.get("arm") in ARM_ORDER
                    )
                ),
            ]
        )
        rows.append(
            [
                "8. verdicts",
                self.format_files(
                    self.files_for(
                        lambda record: record.get("arm") in ARM_ORDER
                    )
                ),
            ]
        )
        rows.append(["9. appendix", self.format_files(self.files_for(lambda record: True))])
        lines.extend(md_table(["table", "raw files"], rows))
        lines.append("")
        return lines

    def files_for(self, predicate: Any) -> List[str]:
        sources = set()
        for record in self.records:
            try:
                if not predicate(record):
                    continue
            except Exception:
                continue
            source = text(record.get("_source"))
            if source:
                sources.add(source.rsplit(":", 1)[0])
        return sorted(sources)

    def format_files(self, files: Sequence[str]) -> str:
        if not files:
            return "\u2014"
        # Rendered Markdown wraps long cells only at explicit breaks.
        chunks = [
            ", ".join(f"`{path}`" for path in files[index:index + 6])
            for index in range(0, len(files), 6)
        ]
        return "<br>".join(chunks)

    # -- assembly ---------------------------------------------------------

    def markdown(self) -> str:
        assert self.agg is not None
        lines: List[str] = []
        lines.extend(self.header_markdown())
        lines.extend(self.pipeline_section())
        lines.extend(self.fio_section())
        lines.extend(self.host_reference_section())
        lines.extend(self.meta_section())
        lines.extend(self.host_section())
        lines.extend(self.lifecycle_section())
        lines.extend(self.verdict_section())
        lines.extend(self.appendix_section())
        return "\n".join(lines).rstrip() + "\n"

    def summary_json(self) -> Dict[str, Any]:
        assert self.agg is not None
        run_id = self.run_label()
        out: Dict[str, Any] = {
            "schema": SCHEMA,
            "run_id": run_id,
            "baseline": self.baseline,
            "run": round_json(self.run, sig=12),
            "arms": {},
            "cells": self.cells,
            "repo": {},
            "fio": {},
            "fio_flush": {},
            "meta": {},
            "lifecycle": {},
            "host_cost": {},
            "host_cpu_mhz": {},
            "background_cpu": {},
            "nvme_write_amplification": {},
            "verdicts": [],
            "baseline_comparisons": [],
            "data_quality": {},
            "inputs": {
                "run_json": "run.json" if (self.results_dir / "run.json").is_file() else None,
                "repos_source": (
                    (text(self.repo_entries[0].get("_source")) or None)
                    if self.repo_entries
                    else None
                ),
                "raw_jsonl": [
                    path.relative_to(self.results_dir).as_posix()
                    for path in self.raw_files
                ],
                "fio_evidence": sorted(
                    path.relative_to(self.results_dir).as_posix()
                    for path in (self.results_dir / "raw").glob("*/fio/*.json")
                    if path.is_file()
                )
                if (self.results_dir / "raw").is_dir()
                else [],
            },
        }

        for arm in self.arm_order:
            counts = self.agg.records_by_arm.get(arm, {})
            reps = sorted(
                {
                    record.get("rep")
                    for record in self.records
                    if record.get("arm") == arm and isinstance(record.get("rep"), int)
                }
            )
            out["arms"][arm] = {
                "replicates": reps,
                "records": counts.get("records", 0),
                "ok": counts.get("ok", 0),
                "failed": counts.get("failed", 0),
                "skipped": counts.get("skipped", 0),
                "other": counts.get("other", 0),
            }

        repos = set(self.agg.repo_wall.keys())
        for entry in self.repo_entries:
            if entry.get("name"):
                repos.add(text(entry.get("name")))
        for repo in sorted(repos):
            repo_out: Dict[str, Any] = {"tasks": {}, "sync_s": {}, "pipeline_total": {}}
            task_names = list(PIPELINE_TASKS)
            for task in sorted(self.agg.repo_wall.get(repo, {}).keys()):
                if task not in task_names:
                    task_names.append(task)
            for task in task_names:
                repo_out["tasks"][task] = {}
                for arm in self.arm_order:
                    if arm not in ARM_ORDER:
                        continue
                    stats = stats_at(self.agg.repo_wall, repo, task, arm)
                    if stats["n"]:
                        repo_out["tasks"][task][arm] = stats
                repo_out["sync_s"][task] = {}
                for arm in self.arm_order:
                    if arm not in ARM_ORDER:
                        continue
                    stats = stats_at(self.agg.repo_sync, repo, task, arm)
                    if stats["n"]:
                        repo_out["sync_s"][task][arm] = stats
            for arm in self.arm_order:
                if arm not in ARM_ORDER:
                    continue
                missing, total, totals = pipeline_summary(self.agg.repo_wall, repo, arm)
                repo_out["pipeline_total"][arm] = {
                    "missing_tasks": missing,
                    "sum_of_medians": total,
                    "per_rep_totals": compute_stats(totals),
                }
            out["repo"][repo] = repo_out

        for layer in sorted(self.agg.fio.keys()):
            out["fio"][layer] = {}
            for profile in sorted(self.agg.fio[layer].keys()):
                out["fio"][layer][profile] = {}
                for direction in sorted(self.agg.fio[layer][profile].keys()):
                    out["fio"][layer][profile][direction] = {}
                    arms_node = self.agg.fio[layer][profile][direction]
                    for arm in sorted(arms_node.keys(), key=arm_rank):
                        metrics: Dict[str, Any] = {}
                        for metric in sorted(arms_node[arm].keys()):
                            metrics[metric] = stats_samples(arms_node[arm][metric])
                        out["fio"][layer][profile][direction][arm] = metrics
        for layer in sorted(self.agg.fio_flush.keys()):
            out["fio_flush"][layer] = {}
            for profile in sorted(self.agg.fio_flush[layer].keys()):
                out["fio_flush"][layer][profile] = {}
                for arm in sorted(
                    self.agg.fio_flush[layer][profile].keys(), key=arm_rank
                ):
                    out["fio_flush"][layer][profile][arm] = stats_samples(
                        self.agg.fio_flush[layer][profile][arm]
                    )

        for phase in sorted(self.agg.meta.keys()):
            out["meta"][phase] = {}
            for arm in self.arm_order:
                if arm not in ARM_ORDER:
                    continue
                stats = stats_at(self.agg.meta, phase, arm)
                if stats["n"]:
                    out["meta"][phase][arm] = stats

        lifecycle_out: Dict[str, Any] = {"tasks": {}, "by_cell": {}}
        for task in sorted(self.agg.life.keys()):
            lifecycle_out["tasks"][task] = {}
            for arm in self.arm_order:
                if arm not in ARM_ORDER:
                    continue
                stats = stats_at(self.agg.life, task, arm)
                if stats["n"]:
                    lifecycle_out["tasks"][task][arm] = stats
        for task in sorted(self.agg.life_cell.keys()):
            lifecycle_out["by_cell"][task] = {}
            for cell in self.cells:
                cell_node = get_node(self.agg.life_cell, (task, cell))
                if not isinstance(cell_node, dict):
                    continue
                lifecycle_out["by_cell"][task][cell] = {}
                for arm in self.arm_order:
                    if arm not in ARM_ORDER:
                        continue
                    stats = stats_samples(cell_node.get(arm))
                    if stats["n"]:
                        lifecycle_out["by_cell"][task][cell][arm] = stats
        out["lifecycle"] = lifecycle_out

        for suite in sorted(self.hostagg.keys()):
            out["host_cost"][suite] = {}
            for arm in self.arm_order:
                if arm in ARM_ORDER and arm in self.hostagg[suite]:
                    out["host_cost"][suite][arm] = self.hostagg[suite][arm]
        for arm in self.arm_order:
            if arm in self.cpu_mhz and self.cpu_mhz[arm]["n"]:
                out["host_cpu_mhz"][arm] = self.cpu_mhz[arm]
        for arm in self.arm_order:
            stats = self.background_cpu.get(arm)
            if stats and stats["n"]:
                out["background_cpu"][arm] = {
                    **stats,
                    "cells": self.background_cpu_cells.get(arm, []),
                }
        for arm in self.arm_order:
            if arm not in ARM_ORDER:
                continue
            if arm in self.write_amp:
                out["nvme_write_amplification"][arm] = self.write_amp[arm]
            else:
                out["nvme_write_amplification"][arm] = {
                    "n_reps": 0,
                    "records": 0,
                    "valid_records": 0,
                    "dev_write_gib": compute_stats([]),
                    "nvme_write_gib": compute_stats([]),
                    "amplification": compute_stats([]),
                    "reason": "no write-heavy records",
                    "invalid_reps": [],
                }

        out["verdicts"] = [self.verdict_json(row) for row in self.verdicts]
        out["baseline_comparisons"] = [
            self.verdict_json(row) for row in self.baseline_verdicts
        ]

        cov_out: Dict[str, Any] = {}
        for suite in sorted(self.agg.coverage.keys()):
            cov_out[suite] = {}
            for arm in self.arm_order:
                cov = self.agg.coverage[suite].get(arm)
                if not cov:
                    continue
                cov_out[suite][arm] = {
                    key: (sorted(value) if isinstance(value, set) else value)
                    for key, value in cov.items()
                }
        out["data_quality"] = {
            "records": len(self.records),
            "background_cpu_records": sum(
                stats["n"] for stats in self.background_cpu.values()
            ),
            "malformed_lines": len(self.malformed),
            "non_ok": self.agg.non_ok,
            "malformed": self.malformed,
            "missing_metric": self.agg.malformed_metrics,
            "missing_sync": self.agg.missing_sync,
            "outside_contract": self.agg.outside,
            "integrity": self.agg.integrity,
            "duplicates": self.agg.duplicates,
            "coverage": cov_out,
            "warnings": self.warnings,
        }
        result = round_json(out, sig=9)
        result["run"] = round_json(self.run, sig=12)
        return result

    def verdict_json(self, row: Dict[str, Any]) -> Dict[str, Any]:
        return {
            "section": row["section"],
            "comparison": row["comparison"],
            "metric": row["metric"],
            "unit": row["unit"],
            "higher_is_better": row["higher_is_better"],
            "arm_a": row["arm_a"],
            "arm_b": row["arm_b"],
            "a": row["a"],
            "b": row["b"],
            "ratio": row["ratio"],
            "verdict": row["verdict"],
            "detail": row["detail"],
        }

    def write(self) -> None:
        self.out_dir.mkdir(parents=True, exist_ok=True)
        figures_dir = self.out_dir / "figures"
        figures_dir.mkdir(parents=True, exist_ok=True)
        # Only report-owned figure names are cleared, so a rerun cannot leave a
        # stale chart behind when data disappears.
        # Rendering populates self.figures, so build the markdown before writing.
        markdown = self.markdown()
        summary = self.summary_json()
        for path in sorted(figures_dir.glob("*.svg")):
            if path.name.startswith("pipeline-") or path.name.startswith("fio-"):
                path.unlink()
        for name in sorted(self.figures):
            atomic_write(figures_dir / name, self.figures[name])
        atomic_write(self.out_dir / "summary.md", markdown)
        atomic_write(
            self.out_dir / "summary.json",
            json.dumps(summary, sort_keys=True, indent=2, allow_nan=False) + "\n",
        )


# ---------------------------------------------------------------------------
# CLI


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description=(
            "Aggregate a managed-drive benchmark results directory into "
            "summary.md, summary.json and figures/*.svg."
        )
    )
    parser.add_argument(
        "results_dir",
        type=Path,
        help="results/<run-id>/ containing run.json and raw/*.jsonl",
    )
    parser.add_argument(
        "--baseline",
        default="rootfs",
        choices=ARM_ORDER,
        help=(
            "control arm recorded as the baseline (default: rootfs). Decisive "
            "markdown comparisons are managed vs overlaybd; summary.json also "
            "contains managed-vs-baseline comparisons. Host reference arms "
            "host-thin/host-crypt are not eligible baselines."
        ),
    )
    parser.add_argument(
        "--out",
        type=Path,
        default=None,
        help="output directory (default: the results directory)",
    )
    return parser


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    results_dir: Path = args.results_dir
    if not results_dir.is_dir():
        parser.error(f"results directory does not exist: {results_dir}")
    out_dir: Path = args.out or results_dir
    report = Report(results_dir, out_dir, args.baseline)
    report.load()
    report.write()
    return 0


if __name__ == "__main__":
    sys.exit(main())
