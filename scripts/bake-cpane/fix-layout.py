#!/usr/bin/env python3
"""Turn a blob directory into a valid OCI layout for an image whose layers were
fetched separately, then leave it ready for `regctl image copy`.

An interrupted `regctl image copy` leaves the layer blobs but never writes
index.json or the manifest/config blobs, so the layout cannot be pushed. This
fills the missing manifest-level blobs and writes the index that points at the
manifest, verifying every digest it writes.

  fix-layout.py --layout DIR --image-ref ghcr.io/owner/repo@sha256:...
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import subprocess
import sys
from pathlib import Path

REGCTL = os.environ.get("REGCTL", "regctl")


def run(*args: str) -> bytes:
    env = {**os.environ, "GODEBUG": os.environ.get("GODEBUG", "http2client=0")}
    done = subprocess.run([REGCTL, *args], capture_output=True, env=env)
    if done.returncode != 0:
        raise SystemExit(f"regctl {' '.join(args)}: {done.stderr.decode(errors='replace').strip()}")
    return done.stdout


def put(blobs: Path, data: bytes, expected: str) -> dict:
    digest = hashlib.sha256(data).hexdigest()
    if "sha256:" + digest != expected:
        raise SystemExit(f"content hashes to sha256:{digest}, manifest says {expected}")
    (blobs / digest).write_bytes(data)
    return {"digest": expected, "size": len(data)}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--layout", required=True, type=Path)
    parser.add_argument("--image-ref", required=True)
    args = parser.parse_args()

    blobs = args.layout / "blobs" / "sha256"
    blobs.mkdir(parents=True, exist_ok=True)
    (args.layout / "oci-layout").write_text('{"imageLayoutVersion":"1.0.0"}')

    manifest_raw = run("manifest", "get", args.image_ref, "--format", "raw-body")
    manifest_digest = "sha256:" + hashlib.sha256(manifest_raw).hexdigest()
    manifest = json.loads(manifest_raw)
    put(blobs, manifest_raw, manifest_digest)
    print(f"manifest {manifest_digest} {len(manifest_raw)} bytes")

    config_raw = run("blob", "get", args.image_ref.split("@")[0], manifest["config"]["digest"])
    put(blobs, config_raw, manifest["config"]["digest"])
    print(f"config   {manifest['config']['digest']} {len(config_raw)} bytes")

    layers = manifest.get("layers", [])
    have = 0
    for layer in layers:
        path = blobs / layer["digest"].split(":", 1)[1]
        if path.exists() and path.stat().st_size == layer["size"]:
            have += 1
    print(f"layers   {have}/{len(layers)} present")
    if have != len(layers):
        print("missing layers; fetch them before pushing", file=sys.stderr)
        return 1

    index = {
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.index.v1+json",
        "manifests": [{
            "mediaType": manifest.get("mediaType", "application/vnd.oci.image.manifest.v1+json"),
            "digest": manifest_digest,
            "size": len(manifest_raw),
            "annotations": {"org.opencontainers.image.ref.name": "latest"},
        }],
    }
    (args.layout / "index.json").write_text(json.dumps(index))
    print(f"index    -> {manifest_digest} (tag latest)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
