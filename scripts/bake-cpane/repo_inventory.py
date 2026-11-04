#!/usr/bin/env python3
"""repo_inventory.py - read-only inventory of the AgentENV snapshot repository.

    python3 repo_inventory.py --config /var/lib/aenv/config/config.toml --output inventory.json

Reads [backend.oss] from the server's own config (static credentials or
credential_process), lists the bucket with boto3, and writes the alias,
record, artifact and managed-layer inventory used by the retirement and
orphan-prune scripts. Credentials are passed only to boto3 and never printed.
"""
import argparse
import json
import os
import re
import shlex
import subprocess
import sys
import time
import tomllib

DIGEST_RE = re.compile(r"sha256:[0-9a-f]{64}")


def oss_settings(path):
    with open(path, "rb") as fh:
        cfg = tomllib.load(fh)
    oss = cfg.get("backend", {}).get("oss")
    if not oss:
        raise SystemExit(f"{path}: no [backend.oss] section")
    creds = {}
    process = oss.get("credential_process")
    if process:
        out = subprocess.check_output(shlex.split(process), text=True)
        data = json.loads(out)
        creds = {
            "aws_access_key_id": data.get("AccessKeyId"),
            "aws_secret_access_key": data.get("SecretAccessKey"),
            "aws_session_token": data.get("SessionToken"),
        }
    else:
        creds = {
            "aws_access_key_id": oss.get("access_key_id"),
            "aws_secret_access_key": oss.get("access_key_secret"),
            "aws_session_token": oss.get("session_token"),
        }
    if not all((oss.get("endpoint"), oss.get("bucket"), creds.get("aws_access_key_id"),
                creds.get("aws_secret_access_key"))):
        raise SystemExit(f"{path}: [backend.oss] lacks endpoint/bucket/credentials")
    return oss, creds


def collect_digests(value, out):
    if isinstance(value, dict):
        for key, child in value.items():
            if key in ("digest", "manifest_digest") and isinstance(child, str) and DIGEST_RE.fullmatch(child):
                out.add(child)
            else:
                collect_digests(child, out)
    elif isinstance(value, list):
        for child in value:
            collect_digests(child, out)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", default="/var/lib/aenv/config/config.toml")
    parser.add_argument("--output", required=True)
    args = parser.parse_args()
    oss, creds = oss_settings(args.config)
    try:
        import boto3
        from botocore.config import Config
    except ImportError:
        raise SystemExit("boto3 is required to read the repository")
    client = boto3.client(
        "s3",
        endpoint_url=oss["endpoint"],
        region_name=oss.get("region", "auto"),
        config=Config(signature_version="s3v4", s3={"addressing_style": "path"}),
        **creds,
    )
    bucket = oss["bucket"]
    objects = []
    paginator = client.get_paginator("list_objects_v2")
    for page in paginator.paginate(Bucket=bucket):
        for item in page.get("Contents", []):
            objects.append({"key": item["Key"], "size": item.get("Size", 0)})
    by_key = {item["key"]: item["size"] for item in objects}

    aliases, records, layers, artifacts = [], [], [], {}
    for item in objects:
        key = item["key"]
        if key.startswith("catalog/aliases/") and key.endswith(".json"):
            name = key[len("catalog/aliases/"):-len(".json")]
            entry = {"name": name, "key": key, "size": item["size"], "snapshotId": None}
            try:
                body = client.get_object(Bucket=bucket, Key=key)["Body"].read()
                parsed = json.loads(body)
                entry["snapshotId"] = parsed if isinstance(parsed, str) else parsed.get("snapshot_id")
            except Exception as exc:  # noqa: BLE001
                entry["parseError"] = str(exc)[:200]
            aliases.append(entry)
        elif key.startswith("catalog/records/") and key.endswith(".json"):
            entry = {"key": key, "size": item["size"], "id": key[len("catalog/records/"):-len(".json")]}
            try:
                body = client.get_object(Bucket=bucket, Key=key)["Body"].read()
                entry["body"] = json.loads(body)
                entry["id"] = entry["body"].get("id", entry["id"])
            except Exception as exc:  # noqa: BLE001
                entry["parseError"] = str(exc)[:200]
            records.append(entry)
        elif key.startswith("managed-layers/"):
            layers.append({"key": key, "digest": key[len("managed-layers/"):], "size": item["size"]})
        elif key.startswith("artifacts/"):
            parts = key.split("/")
            if len(parts) >= 2:
                sid = parts[1]
                stats = artifacts.setdefault(sid, {"snapshotId": sid, "prefix": f"artifacts/{sid}", "count": 0, "bytes": 0})
                stats["count"] += 1
                stats["bytes"] += item["size"]

    record_layers = {}
    for record in records:
        body = record.get("body")
        if body is None:
            continue
        found = set()
        collect_digests(body, found)
        record_layers[record["id"]] = sorted(found)
    missing = [a["name"] for a in aliases if a.get("snapshotId") and a["snapshotId"] not in {r["id"] for r in records}]
    inventory = {
        "bucket": bucket,
        "generatedAt": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "objectCount": len(objects),
        "objectBytes": sum(item["size"] for item in objects),
        "aliases": sorted(aliases, key=lambda item: item["name"]),
        "records": sorted(records, key=lambda item: item["id"]),
        "recordLayers": record_layers,
        "layers": sorted(layers, key=lambda item: item["digest"]),
        "artifacts": sorted(artifacts.values(), key=lambda item: item["snapshotId"]),
        "aliasesMissingRecords": missing,
    }
    os.makedirs(os.path.dirname(os.path.abspath(args.output)), exist_ok=True)
    with open(args.output, "w") as fh:
        json.dump(inventory, fh, indent=2)
        fh.write("\n")
    print(json.dumps({
        "bucket": bucket,
        "objects": inventory["objectCount"],
        "bytes": inventory["objectBytes"],
        "aliases": len(aliases),
        "records": len(records),
        "layers": len(layers),
        "layerBytes": sum(item["size"] for item in layers),
        "aliasesMissingRecords": len(missing),
    }, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
