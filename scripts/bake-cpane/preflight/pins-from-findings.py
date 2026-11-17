#!/usr/bin/env python3
"""Turn image-gate findings into reviewable allowlist pin lines.

The image gate (scripts/scan-layers-for-secrets.sh) reports findings as TSV:
layer, layer digest, rule, path, content SHA-256. A pin suppresses one exact
file, not a rule, so producing pins mechanically is safe only for rules that can
legitimately match a public fixture. Identity and machine-path findings are
never pinnable: those exist because the image is wrong, and a pin would hide it.

Usage:
  pins-from-findings.py LAYER_FINDINGS.tsv [--pins-out FILE]

Prints, per finding, either a pin line ready for review or a refusal with the
reason. Nothing is written to the allowlist by this script.
"""
from __future__ import annotations

import argparse
import collections
import re
import sys
from pathlib import Path

# Rules whose presence means the image carries baked identity or credentials.
# These are fixed in the image (delete in the same RUN that creates them), never
# pinned.
NEVER_PIN = {
    "machine-id",
    "dbus-machine-id",
    "systemd-random-seed",
    "ssh-host-private-key",
    "tls-private-key",
    "tls-snakeoil-cert",
    "debconf-password-cache",
    "git-credentials",
    "netrc",
    "pgpass",
    "vault-token",
    "docker-registry-auth",
    "aws-credentials",
    "kubeconfig",
    "gh-auth",
    "gcloud-credentials",
    "azure-credentials",
    "pulumi-credentials",
    "shell-history",
    "ssh-client-private-key",
}

# Rules that a public, shipped example can legitimately trip. A pin for one of
# these still needs a human to confirm the bytes are a documented sample.
PINNABLE = {
    "aws-access-key-id",
    "jwt-token",
    "private-key",
    "pkcs12-private-key",
    "github-token",
    "generic-api-key",
}


def pin_path_regex(path: str) -> str:
    """Anchor the path and escape it, keeping dots literal."""
    escaped = "".join("\\" + ch if ch in ".+*?()[]{}|^$\\" else ch for ch in path)
    return f"^{escaped}$"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("findings", type=Path)
    parser.add_argument("--pins-out", type=Path, help="write the reviewable pin lines here instead of stdout")
    args = parser.parse_args()

    findings = []
    for line in args.findings.read_text().splitlines():
        if not line.strip():
            continue
        layer, digest, rule, path, content = (line.split("\t") + [""] * 5)[:5]
        findings.append({"layer": layer, "layerDigest": digest, "rule": rule, "path": path, "sha256": content})

    counts = collections.Counter(f["rule"] for f in findings)
    pins, refusals = [], []
    seen = set()
    for finding in findings:
        rule, path, digest = finding["rule"], finding["path"], finding["sha256"]
        key = (rule, path, digest)
        if key in seen:
            continue
        seen.add(key)
        if rule in NEVER_PIN:
            refusals.append((finding, "must be removed from the image, not pinned"))
        elif rule not in PINNABLE:
            refusals.append((finding, "rule is not in the pin-allowed set"))
        elif not digest:
            refusals.append((finding, "finding carries no content hash, so a pin cannot be exact"))
        else:
            pins.append((finding, f"{rule}\t{pin_path_regex(path)}\t{digest}\tTODO(review): <why these bytes are a public fixture>"))

    outline = []
    outline.append(f"# {args.findings}: {len(findings)} finding(s) in {len(counts)} rule(s)")
    for rule, count in sorted(counts.items()):
        outline.append(f"#   {rule}: {count}")
    outline.append("")
    for finding, line in pins:
        outline.append(f"# {finding['layer']} {finding['path']}")
        outline.append(line)
    if refusals:
        outline.append("")
        outline.append("# NOT pinnable:")
        for finding, reason in refusals:
            outline.append(f"#   {finding['rule']} {finding['path']}: {reason}")

    text = "\n".join(outline) + "\n"
    if args.pins_out:
        args.pins_out.write_text(text)
        print(f"wrote {len(pins)} pin(s), {len(refusals)} refusal(s) to {args.pins_out}", file=sys.stderr)
    else:
        sys.stdout.write(text)
    return 1 if refusals else 0


if __name__ == "__main__":
    raise SystemExit(main())
