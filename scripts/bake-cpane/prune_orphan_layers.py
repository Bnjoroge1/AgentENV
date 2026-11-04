#!/usr/bin/env python3
"""prune_orphan_layers.py - report/delete managed layers referenced by no record.

    prune_orphan_layers.py --inventory inv.json [--apply]

Dry-run by default. Refuses to run with an unparsable record, a missing record
body, or while the bake lock exists. Never deletes aliases or records. Layer
deletion uses boto3 with the server config, or a test command with
--delete-layer-command.
"""
import argparse
import json
import os
import subprocess
import sys
import time

DEFAULT_LOCKS = (
    os.path.join(os.environ.get("TMPDIR", "/tmp"), "agentenv-github-x86-golden.lock"),
    os.path.expanduser("~/aenv-bake-tmp/agentenv-github-x86-golden.lock"),
)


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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--inventory", default="")
    parser.add_argument("--apply", action="store_true")
    parser.add_argument("--lock-file", action="append", default=[])
    parser.add_argument("--config", default="/var/lib/aenv/config/config.toml")
    parser.add_argument("--delete-layer-command", default="")
    parser.add_argument("--sample", type=int, default=10)
    parser.add_argument("--manifest-out", default="")
    args = parser.parse_args()

    locks = args.lock_file or list(DEFAULT_LOCKS)
    existing = [path for path in locks if os.path.exists(path)]
    if existing:
        print(json.dumps({"status": "refused", "reason": "bake-in-progress", "locks": existing}, indent=2))
        return 2
    temp_inventory = None
    if not args.inventory:
        import tempfile
        fd, temp_inventory = tempfile.mkstemp(prefix="aenv-prune-inventory.", suffix=".json")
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
        with open(args.inventory) as fh:
            inventory = json.load(fh)
    finally:
        if temp_inventory:
            try:
                os.unlink(temp_inventory)
            except OSError:
                pass
    records = inventory.get("records", [])
    bad = [record.get("id") for record in records if record.get("parseError") or "body" not in record]
    if bad:
        print(json.dumps({"status": "refused", "reason": "unparsable-record", "records": bad}, indent=2))
        return 2
    refs = set()
    record_layers = inventory.get("recordLayers")
    if record_layers is not None:
        for digests in record_layers.values():
            refs.update(digests)
    else:
        for record in records:
            collect_digests(record["body"], refs)
    layers = inventory.get("layers", [])
    orphans = [layer for layer in layers if layer["digest"] not in refs]
    bytes_freed = sum(int(layer.get("size", 0)) for layer in orphans)
    manifest = {
        "status": "ok",
        "dryRun": not args.apply,
        "layerObjects": len(layers),
        "layerBytes": sum(int(layer.get("size", 0)) for layer in layers),
        "orphanCount": len(orphans),
        "orphanBytes": bytes_freed,
        "orphanSample": orphans[: args.sample],
        "aliasesMissingRecords": inventory.get("aliasesMissingRecords", []),
        "deleted": [],
        "failures": [],
        "generatedAt": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
    }
    if args.apply:
        if args.delete_layer_command:
            for layer in orphans:
                out = subprocess.run(
                    [args.delete_layer_command, layer["key"]],
                    capture_output=True,
                    text=True,
                    timeout=300,
                )
                entry = dict(layer)
                entry["result"] = "deleted" if out.returncode == 0 else "failed"
                if out.returncode != 0:
                    entry["error"] = (out.stderr or out.stdout).strip()[:300]
                    manifest["failures"].append(entry)
                manifest["deleted"].append(entry)
        else:
            try:
                import boto3
                import tomllib
                from botocore.config import Config
            except ImportError:
                print(json.dumps({"status": "refused", "reason": "boto3-missing"}, indent=2))
                return 2
            with open(args.config, "rb") as fh:
                oss = tomllib.load(fh)["backend"]["oss"]
            creds = {}
            process = oss.get("credential_process")
            if process:
                import shlex
                data = json.loads(subprocess.check_output(shlex.split(process), text=True))
                creds = {"aws_access_key_id": data.get("AccessKeyId"),
                         "aws_secret_access_key": data.get("SecretAccessKey"),
                         "aws_session_token": data.get("SessionToken")}
            else:
                creds = {"aws_access_key_id": oss.get("access_key_id"),
                         "aws_secret_access_key": oss.get("access_key_secret")}
            client = boto3.client(
                "s3", endpoint_url=oss["endpoint"], region_name=oss.get("region", "auto"),
                config=Config(signature_version="s3v4", s3={"addressing_style": "path"}), **creds
            )
            for layer in orphans:
                try:
                    client.delete_object(Bucket=oss["bucket"], Key=layer["key"])
                    entry = dict(layer)
                    entry["result"] = "deleted"
                except Exception as exc:  # noqa: BLE001
                    entry = dict(layer)
                    entry["result"] = "failed"
                    entry["error"] = str(exc)[:300]
                    manifest["failures"].append(entry)
                manifest["deleted"].append(entry)
        manifest["status"] = "warn" if manifest["failures"] else "ok"
    if args.manifest_out:
        os.makedirs(os.path.dirname(os.path.abspath(args.manifest_out)), exist_ok=True)
        with open(args.manifest_out, "w") as fh:
            json.dump(manifest, fh, indent=2)
            fh.write("\n")
    print(json.dumps(manifest, indent=2))
    return 1 if manifest["failures"] else 0


if __name__ == "__main__":
    sys.exit(main())
