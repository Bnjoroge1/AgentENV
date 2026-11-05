#!/usr/bin/env python3
"""retire_old_goldens.py - retire older golden aliases for one series.

    retire_old_goldens.py --series 24 --published <alias> --inventory inv.json
    retire_old_goldens.py ... --apply

Dry-run by default. KEEP: the published alias, protected/active aliases, and
the newest (keep-1) older family candidates. DELETE the rest one at a time with
`aenv template delete <alias>` and record alias, snapshot id, record key,
artifacts prefix, referenced layer count/bytes and the result. Never touches
aliases outside the exact family, unknown names, protected aliases, non-golden
template records, or snapshots with a sandbox (running or paused).

`--apply` is refused without `--i-understand`: the bake passes it only after the
pre-flight gate and candidate validation succeeded, and a standalone operator
must acknowledge that no bake window or pre-flight gate covers the deletion.
"""
import argparse
import json
import os
import re
import subprocess
import sys
from datetime import datetime, timezone

FAMILY_RE = re.compile(r"^preloop-x86-github(22|24|26)-.+-(?P<date>\d{8})(?P<g>g?)$")
ANY_FAMILY_RE = re.compile(r"^preloop-x86-github(22|24|26)-")
LEGACY_RES = (
    re.compile(r"^agentenv-github-x86-\d+-\d+-builder-pack-[0-9a-f]+$"),
    re.compile(r"^preloop-aenv-golden-snap-[0-9a-f]+$"),
    re.compile(r"^aenv-portability-probe$"),
)
DEFAULT_PROTECTED = (
    "preloop-x86-24-04-16g",
    "preloop-x86-github24-parity-618-20261101g",
)


def load_inventory(path):
    with open(path) as fh:
        return json.load(fh)


def collect_digests(value, out):
    if isinstance(value, dict):
        for key, child in value.items():
            if key in ("digest", "manifest_digest") and isinstance(child, str) and child.startswith("sha256:"):
                out.add(child)
            else:
                collect_digests(child, out)
    elif isinstance(value, list):
        for child in value:
            collect_digests(child, out)


def records_by_id(inventory):
    return {record["id"]: record for record in inventory.get("records", [])}


def record_layers(inventory, records):
    mapping = inventory.get("recordLayers") or {}
    result = {}
    for record_id, record in records.items():
        if record_id in mapping:
            result[record_id] = set(mapping[record_id])
            continue
        body = record.get("body")
        if body is None:
            raise SystemExit(f"record {record_id} has no body; refusing to plan")
        found = set()
        collect_digests(body, found)
        result[record_id] = found
    return result


def layer_sizes(inventory):
    return {layer["digest"]: int(layer.get("size", 0)) for layer in inventory.get("layers", [])}


def artifact_stats(inventory):
    return {item["snapshotId"]: item for item in inventory.get("artifacts", [])}


def in_use(aenv):
    """Aliases and snapshot IDs with a sandbox, in any state.

    `aenv ls` calls GET /v2/sandboxes with no state filter. That endpoint
    returns running AND paused sandboxes when no state is requested (see
    `src/api/impls/sandbox.rs`), so every listed entry is refused regardless of
    state; `states` records what the server exposed in the manifest.
    """
    out = subprocess.run([aenv, "ls", "--output", "json"], capture_output=True, text=True, timeout=120)
    if out.returncode != 0:
        raise SystemExit(
            "cannot check running/paused sandboxes; refusing retirement: "
            + (out.stderr or out.stdout).strip()[:300]
        )
    try:
        sandboxes = json.loads(out.stdout)
    except json.JSONDecodeError as exc:
        raise SystemExit(f"aenv ls returned invalid JSON; refusing retirement: {exc}")
    aliases, snapshots, states = set(), set(), []
    for sandbox in sandboxes:
        state = sandbox.get("state")
        if isinstance(state, str) and state and state not in states:
            states.append(state)
        for key in ("alias", "templateAlias", "templateID", "snapshotID", "snapshotId"):
            value = sandbox.get(key)
            if isinstance(value, str):
                aliases.add(value)
                snapshots.add(value)
        for key in ("names", "aliases"):
            for value in sandbox.get(key) or []:
                aliases.add(value)
    return aliases, snapshots, sorted(states)


def parse_protected(values):
    result = set(DEFAULT_PROTECTED)
    for value in values:
        for part in value.split(","):
            part = part.strip()
            if part:
                result.add(part)
    return result


def plan(args):
    inventory = load_inventory(args.inventory)
    records = records_by_id(inventory)
    refs = record_layers(inventory, records)
    sizes = layer_sizes(inventory)
    artifacts = artifact_stats(inventory)
    aliases = {item["name"]: item for item in inventory.get("aliases", [])}
    protected = parse_protected(args.protected_aliases)
    for alias in args.active_alias:
        protected.add(alias)
    running_aliases, running_snapshots, sandbox_states = in_use(args.aenv)

    candidates, kept, skipped, refused = [], [], [], []
    for name, info in aliases.items():
        match = FAMILY_RE.fullmatch(name)
        if not match or match.group(1) != str(args.series):
            continue
        if name == args.published:
            kept.append({"alias": name, "snapshotId": info.get("snapshotId"), "reason": "published"})
            continue
        if name in protected:
            kept.append({"alias": name, "snapshotId": info.get("snapshotId"), "reason": "protected"})
            continue
        snapshot_id = info.get("snapshotId")
        if not snapshot_id:
            skipped.append({"alias": name, "reason": "missing-alias-body"})
            continue
        record = records.get(snapshot_id)
        if record is None:
            refused.append({"alias": name, "snapshotId": snapshot_id, "reason": "missing-record"})
            continue
        if record.get("parseError"):
            refused.append({"alias": name, "snapshotId": snapshot_id, "reason": "unparsable-record"})
            continue
        source = (record.get("body") or {}).get("source") or {}
        if "Template" in source:
            refused.append({"alias": name, "snapshotId": snapshot_id, "reason": "non-golden-template"})
            continue
        if name in running_aliases or snapshot_id in running_snapshots:
            refused.append({"alias": name, "snapshotId": snapshot_id, "reason": "sandbox-in-use"})
            continue
        candidates.append({
            "alias": name,
            "snapshotId": snapshot_id,
            "date": match.group("date"),
            "info": info,
        })

    candidates.sort(key=lambda item: (item["date"], item["alias"]), reverse=True)
    keep_older = candidates[: max(0, args.keep - 1)]
    for item in keep_older:
        kept.append({"alias": item["alias"], "snapshotId": item["snapshotId"], "reason": "newest-keep"})
    delete = [item for item in candidates if item not in keep_older]

    # This bake's builder pack is an exact name, never a pattern over other objects.
    if args.builder_pack:
        info = aliases.get(args.builder_pack)
        if info is None:
            skipped.append({"alias": args.builder_pack, "reason": "builder-pack-not-found"})
        elif args.builder_pack in protected or args.builder_pack in running_aliases:
            refused.append({"alias": args.builder_pack, "reason": "builder-pack-protected-or-in-use"})
        else:
            delete.append({
                "alias": args.builder_pack,
                "snapshotId": info.get("snapshotId"),
                "date": "00000000",
                "info": info,
                "builderPack": True,
            })

    legacy, unknown, other_series = [], [], []
    for name, info in aliases.items():
        if name in (args.published, args.builder_pack) or name in protected:
            continue
        if any(rx.fullmatch(name) for rx in LEGACY_RES):
            legacy.append({"alias": name, "snapshotId": info.get("snapshotId")})
        elif ANY_FAMILY_RE.match(name):
            if not FAMILY_RE.fullmatch(name):
                skipped.append({"alias": name, "reason": "unparseable-family-name"})
            elif FAMILY_RE.fullmatch(name).group(1) != str(args.series):
                other_series.append({"alias": name, "snapshotId": info.get("snapshotId")})
        elif name != args.builder_pack:
            unknown.append({"alias": name, "snapshotId": info.get("snapshotId")})

    if args.include_legacy_bake_artifacts:
        for item in legacy:
            if item["alias"] in running_aliases or item["snapshotId"] in running_snapshots:
                refused.append({**item, "reason": "legacy-sandbox-in-use"})
            else:
                delete.append({
                    "alias": item["alias"],
                    "snapshotId": item["snapshotId"],
                    "date": "00000000",
                    "info": aliases[item["alias"]],
                    "legacy": True,
                })

    deleted_ids = {item.get("snapshotId") for item in delete if item.get("snapshotId")}
    freed_layers = set()
    for digest, ref_ids in ((digest, {rid for rid, refs in refs.items() if digest in refs}) for digest in sizes):
        if ref_ids and ref_ids <= deleted_ids:
            freed_layers.add(digest)
    layer_bytes_freed = sum(sizes.get(digest, 0) for digest in freed_layers)
    artifact_bytes_freed = sum(
        int(artifacts.get(sid, {}).get("bytes", 0)) for sid in deleted_ids if sid
    )

    planned = []
    for item in delete:
        sid = item.get("snapshotId")
        ref = refs.get(sid, set()) if sid else set()
        layer_count = len(ref)
        layer_bytes = sum(sizes.get(digest, 0) for digest in ref)
        art = artifacts.get(sid, {}) if sid else {}
        planned.append({
            "alias": item["alias"],
            "snapshotId": sid,
            "recordKey": f"catalog/records/{sid}.json" if sid else None,
            "artifactsPrefix": art.get("prefix", f"artifacts/{sid}" if sid else None),
            "artifactCount": int(art.get("count", 0)),
            "artifactBytes": int(art.get("bytes", 0)),
            "layerCount": layer_count,
            "layerBytes": layer_bytes,
            "reason": "builder-pack" if item.get("builderPack") else "legacy-bake-artifact" if item.get("legacy") else "older-family-golden",
        })

    return inventory, {
        "dryRun": not args.apply,
        "series": str(args.series),
        "publishedAlias": args.published,
        "keep": args.keep,
        "protectedAliases": sorted(protected),
        "kept": kept,
        "planned": planned,
        "deleted": [],
        "refused": refused,
        "skipped": skipped,
        "sandboxStates": sandbox_states,
        "legacy": legacy,
        "legacyDeleted": bool(args.include_legacy_bake_artifacts),
        "unknown": unknown,
        "otherSeries": other_series,
        "builderPack": args.builder_pack or None,
        "bytesFreed": artifact_bytes_freed + layer_bytes_freed,
        "layerBytesFreed": layer_bytes_freed,
        "artifactBytesFreed": artifact_bytes_freed,
        "failures": [],
        "aliasesMissingRecords": inventory.get("aliasesMissingRecords", []),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--series", required=True, choices=["22", "24", "26"])
    parser.add_argument("--published", required=True)
    parser.add_argument("--inventory", default="")
    parser.add_argument("--config", default="/var/lib/aenv/config/config.toml")
    parser.add_argument("--aenv", default="aenv")
    parser.add_argument("--keep", type=int, default=1)
    parser.add_argument("--protected-aliases", action="append", default=[])
    parser.add_argument("--active-alias", action="append", default=[])
    parser.add_argument("--builder-pack", default="")
    parser.add_argument("--include-legacy-bake-artifacts", action="store_true")
    parser.add_argument("--apply", action="store_true")
    parser.add_argument(
        "--i-understand",
        action="store_true",
        help="required with --apply: acknowledge that no pre-flight gate covers this deletion",
    )
    parser.add_argument("--manifest-out", default="")
    args = parser.parse_args()
    if args.keep < 1:
        parser.error("--keep must be at least 1")
    if args.apply and not args.i_understand:
        print(json.dumps({
            "status": "refused",
            "reason": "apply-requires-acknowledgement",
            "detail": "--apply deletes aliases and records; pass --i-understand only in the "
                      "bake (after its gate) or after verifying the target inventory by hand",
        }, indent=2))
        return 2
    temp_inventory = None
    if not args.inventory:
        import tempfile
        fd, temp_inventory = tempfile.mkstemp(prefix="aenv-retire-inventory.", suffix=".json")
        os.close(fd)
        os.chmod(temp_inventory, 0o600)
        inventory_tool = os.path.join(os.path.dirname(os.path.abspath(__file__)), "repo_inventory.py")
        try:
            subprocess.run(
                [sys.executable, inventory_tool, "--config", args.config, "--output", temp_inventory],
                check=True,
                timeout=300,
            )
        except subprocess.CalledProcessError as exc:
            print(json.dumps({"status": "refused", "reason": "inventory-failed", "rc": exc.returncode}, indent=2))
            return 2
        args.inventory = temp_inventory
    try:
        inventory, manifest = plan(args)
    finally:
        if temp_inventory:
            try:
                os.unlink(temp_inventory)
            except OSError:
                pass
    if args.apply:
        for item in manifest["planned"]:
            out = subprocess.run(
                [args.aenv, "template", "delete", item["alias"]],
                capture_output=True,
                text=True,
                timeout=600,
            )
            entry = dict(item)
            entry["result"] = "deleted" if out.returncode == 0 else "failed"
            if out.returncode != 0:
                entry["error"] = (out.stderr or out.stdout).strip()[:300]
                manifest["failures"].append(entry)
            manifest["deleted"].append(entry)
        success_ids = {
            entry.get("snapshotId") for entry in manifest["deleted"]
            if entry.get("result") == "deleted" and entry.get("snapshotId")
        }
        records = records_by_id(inventory)
        refs = record_layers(inventory, records)
        sizes = layer_sizes(inventory)
        artifacts = artifact_stats(inventory)
        freed = set()
        for digest in sizes:
            ref_ids = {rid for rid, digests in refs.items() if digest in digests}
            if ref_ids and ref_ids <= success_ids:
                freed.add(digest)
        manifest["layerBytesFreed"] = sum(sizes.get(digest, 0) for digest in freed)
        manifest["artifactBytesFreed"] = sum(
            int(artifacts.get(sid, {}).get("bytes", 0)) for sid in success_ids
        )
        manifest["bytesFreed"] = manifest["layerBytesFreed"] + manifest["artifactBytesFreed"]
    else:
        manifest["deleted"] = []
    manifest["status"] = "warn" if manifest["failures"] else "ok"
    manifest["generatedAt"] = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    if args.manifest_out:
        os.makedirs(os.path.dirname(os.path.abspath(args.manifest_out)), exist_ok=True)
        with open(args.manifest_out, "w") as fh:
            json.dump(manifest, fh, indent=2)
            fh.write("\n")
    print(json.dumps(manifest, indent=2))
    return 1 if manifest["failures"] else 0


if __name__ == "__main__":
    sys.exit(main())
