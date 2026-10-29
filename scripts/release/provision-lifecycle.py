#!/usr/bin/env python3
"""Provision digest-verified Firecracker runtimes for the lifecycle gate.

Runs from the trusted base checkout with a read-only token. Candidate code is
never executed here: only release metadata and release assets are read, and
archive members are limited to the release layout's regular files.

Two tiers share one verifier:
- validation (default, used by provisioning): the index may be complete:false when
  missing_architectures names what it omits. A prerelease needs a matching
  release-pins.json. A local-build-record origin is accepted only for such a
  prerelease. A github-actions origin must pass gh attestation verification.
- production (used by the merge gate in track-upstream.py): the release is
  published, the index is complete with both architectures (each authenticated by
  SHA256SUMS), built by github-actions, pinned, and carries validation evidence.
"""
import argparse
import base64
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path, PurePosixPath
import re
import subprocess
import sys
import tarfile
import tomllib
import urllib.parse
import urllib.request

spec = importlib.util.spec_from_file_location("tracker", Path(__file__).with_name("track-upstream.py"))
tracker = importlib.util.module_from_spec(spec)
spec.loader.exec_module(tracker)

FORK_ARCH = "x86_64"
PRODUCTION_ARCHES = frozenset({"x86_64", "aarch64"})
FORK_TARGET = "x86_64-unknown-linux-musl"
CONTRACT_PATH = "resources/preloop-runtime.json"
ATTESTATION_SIGNER = "preloopdev/firecracker/.github/workflows/preloop-runtime-release.yml"
PINS_ASSET = "release-pins.json"
EVIDENCE_ASSET = "validation-evidence.json"
ALLOWED_ORIGINS = frozenset({"github-actions", "local-build-record"})
EVIDENCE_KEYS = frozenset({"schema_version", "runtime_version", "tag_commit", "release_id", "architectures",
                           "archives", "suites", "index_sha256", "pins_sha256"})
EVIDENCE_INFORMATIONAL = frozenset({"validator", "validated_at"})
ARCHIVE_KEYS = frozenset({"architecture", "archive", "asset_id", "sha256"})
SUITE_KEYS = frozenset({"name", "result"})


class _NoCredentialRedirect(urllib.request.HTTPRedirectHandler):
    """Asset redirects leave GitHub; the API credential must never follow them."""

    def redirect_request(self, req, fp, code, msg, headers, newurl):
        redirected = super().redirect_request(req, fp, code, msg, headers, newurl)
        if redirected is not None:
            redirected.remove_header("Authorization")
        return redirected


def sha256_hex(data):
    return hashlib.sha256(data).hexdigest()


def download_asset(api, asset):
    digest = asset.get("digest") or ""
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
        raise ValueError("release asset has no usable GitHub SHA256 digest")
    headers = {"Accept": "application/octet-stream", "X-GitHub-Api-Version": "2022-11-28"}
    if api.token:
        headers["Authorization"] = "Bearer " + api.token
    opener = urllib.request.build_opener(_NoCredentialRedirect())
    with opener.open(urllib.request.Request(asset["url"], headers=headers), timeout=120) as response:
        data = response.read()
    if sha256_hex(data) != digest.removeprefix("sha256:"):
        raise ValueError("release asset checksum mismatch")
    return data


def asset_named(release, name):
    matches = [asset for asset in release["assets"] if asset["name"] == name and asset["state"] == "uploaded"]
    if len(matches) != 1:
        raise ValueError("expected exactly one uploaded release asset: " + name)
    return matches[0]


def optional_asset(release, name):
    matches = [asset for asset in release["assets"] if asset["name"] == name and asset["state"] == "uploaded"]
    if len(matches) > 1:
        raise ValueError("expected at most one uploaded release asset: " + name)
    return matches[0] if matches else None


def parse_sha256sums(text):
    sums = {}
    for line in text.splitlines():
        match = re.fullmatch(r"([0-9a-f]{64}) [ *](.+)", line)
        if not match or match[2] in sums:
            raise ValueError("invalid or duplicate SHA256SUMS entry")
        sums[match[2]] = match[1]
    return sums


def matches_binary(filename, name):
    return filename == name or filename.startswith(name + "-v")


def write_executable(path, content):
    path.write_bytes(content)
    path.chmod(0o755)


def runtime(api, repository, tag, artifact, output, baseline):
    """Legacy deployed runtime: pinned by independently recorded release, asset, and executable digests."""
    release = api.request(f"repos/{repository}/releases/tags/{tracker.encoded(tag)}")
    if release["draft"] or release["prerelease"]:
        raise ValueError("legacy release must be a published, non-prerelease release")
    sha = api.commit(repository, tag)
    asset = asset_named(release, artifact)
    if (release["id"] != baseline["release_id"] or asset["id"] != baseline["asset_id"]
            or sha != baseline["tag_commit"] or asset.get("digest") != "sha256:" + baseline["artifact_sha256"]):
        raise ValueError("legacy release, tag, or asset differs from the independently pinned baseline")
    data = download_asset(api, asset)
    extracted = {}
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as archive:
        for name in ("firecracker", "cpu-template-helper"):
            matches = [member for member in archive.getmembers()
                       if member.isfile() and matches_binary(PurePosixPath(member.name).name, name)]
            if len(matches) != 1:
                raise ValueError(f"legacy archive does not contain exactly one {name}")
            with archive.extractfile(matches[0]) as stream:
                content = stream.read()
            if not content.startswith(b"\x7fELF"):
                raise ValueError(f"legacy {name} is not an ELF binary")
            extracted[name] = content
    executable_sha256 = sha256_hex(extracted["firecracker"])
    if executable_sha256 != baseline["executable_sha256"]:
        raise ValueError("legacy executable differs from the deployed build")
    output.mkdir(parents=True, exist_ok=False)
    for name, content in extracted.items():
        write_executable(output / name, content)
    evidence = {"role": "legacy", "repository": repository, "tag": tag, "tag_commit": sha,
                "release_id": release["id"], "artifact": artifact,
                "artifact_sha256": sha256_hex(data), "executable_sha256": executable_sha256}
    (output / "verified-provenance.json").write_text(json.dumps(evidence, indent=2) + "\n")
    return evidence


def check_release_pins(api, release, tag, sha, artifact, *, required):
    """release-pins.json is a release asset naming this release and its exact live asset identities.

    Returns (pins, sha256 of the attached file), or None when it is absent and not required.
    """
    pins_asset = optional_asset(release, PINS_ASSET)
    if pins_asset is None:
        if required:
            raise ValueError("release-pins.json is required for this runtime and is not attached")
        return None
    raw = download_asset(api, pins_asset)
    pins = json.loads(raw)
    if (pins.get("release_id") != release["id"] or pins.get("tag_commit") != sha
            or pins.get("tag") != tag or pins.get("runtime_version") != tag):
        raise ValueError("release-pins.json does not match the release id, tag, or tag commit")
    if not isinstance(pins.get("generated_in_actions"), bool):
        raise ValueError("release-pins.json must state generated_in_actions")
    entries = {entry["name"]: entry for entry in pins.get("assets", [])}
    if artifact not in entries:
        raise ValueError("release-pins.json does not pin the candidate archive")
    live = {asset["name"]: asset for asset in release["assets"] if asset["state"] == "uploaded"}
    for name, entry in entries.items():
        asset = live.get(name)
        if (asset is None or asset["id"] != entry["asset_id"] or asset["size"] != entry["bytes"]
                or asset.get("digest") != "sha256:" + entry["sha256"]):
            raise ValueError(f"release-pins.json does not match the live asset {name}")
    return pins, sha256_hex(raw)


def contract_target(contract, arch):
    """The musl target that the runtime contract declares for one architecture, or None."""
    architectures = contract.get("architectures")
    entry = architectures.get(arch) if isinstance(architectures, dict) else None
    return entry.get("target") if isinstance(entry, dict) else None


def fork_metadata(api, release, tag, artifact, *, production=False):
    """Verify the runtime index, SHA256SUMS, pins, per-arch provenance, and contract without downloading archives.

    Validation accepts complete:false only when missing_architectures names what the index omits. Production
    requires complete:true with both architectures, each archive and provenance authenticated by SHA256SUMS.
    """
    if release["draft"]:
        raise ValueError("candidate runtime is a draft and cannot be downloaded")
    if production and release["prerelease"]:
        raise ValueError("candidate runtime is still a prerelease; publish it only after lifecycle validation")
    sha = api.commit(tracker.FORK_REPOSITORY, tag)
    index_bytes = download_asset(api, asset_named(release, "provenance.json"))
    index = json.loads(index_bytes)
    sums_bytes = download_asset(api, asset_named(release, "SHA256SUMS"))
    sums = parse_sha256sums(sums_bytes.decode())
    complete, missing = index.get("complete"), index.get("missing_architectures")
    if not isinstance(complete, bool) or not isinstance(missing, list):
        raise ValueError("runtime index must state complete and missing_architectures")
    if complete != (not missing):
        raise ValueError("runtime index complete flag disagrees with missing_architectures")
    if production and not complete:
        raise ValueError("production runtime index must be complete")
    if index.get("source_commit") != sha:
        raise ValueError("runtime index source commit differs from the tag commit")
    assets = index.get("assets")
    if not isinstance(assets, dict) or FORK_ARCH not in assets or FORK_ARCH in missing:
        raise ValueError("runtime index must list the x86_64 archive")
    if production and set(assets) != PRODUCTION_ARCHES:
        raise ValueError("production runtime index must cover both architectures")
    for arch, entry in assets.items():
        if (not isinstance(entry, dict) or sums.get(entry.get("archive")) != entry.get("archive_sha256")
                or sums.get(entry.get("provenance")) != entry.get("provenance_sha256")):
            raise ValueError(f"SHA256SUMS does not authenticate the {arch} archive and provenance")
        if production:
            asset_named(release, entry["archive"])
            asset_named(release, entry["provenance"])
    entry = assets[FORK_ARCH]
    if entry.get("archive") != artifact:
        raise ValueError("runtime index does not name the candidate archive")
    per_arch_bytes = download_asset(api, asset_named(release, entry["provenance"]))
    if sums.get("provenance.json") != sha256_hex(index_bytes):
        raise ValueError("SHA256SUMS does not authenticate the runtime index")
    if sha256_hex(per_arch_bytes) != entry.get("provenance_sha256"):
        raise ValueError("per-arch provenance digest differs from the runtime index")
    per_arch = json.loads(per_arch_bytes)
    origin = per_arch.get("build_origin")
    if origin not in ALLOWED_ORIGINS or index.get("build_origin") != origin:
        raise ValueError("runtime build origin is unknown or differs between index and per-arch provenance")
    if origin == "local-build-record":
        if production:
            raise ValueError("production runtimes must be built by github-actions, not local-build-record")
        if not release["prerelease"]:
            raise ValueError("local-build-record runtimes are accepted only as a prerelease for validation")
    expected = {"build_origin": origin, "arch": FORK_ARCH, "target": FORK_TARGET, "source_commit": sha,
                "artifact": artifact, "artifact_sha256": entry["archive_sha256"],
                "binary_sha256": entry["binary_sha256"]}
    mismatched = sorted(key for key, value in expected.items() if per_arch.get(key) != value)
    if mismatched:
        raise ValueError("per-arch provenance disagrees with the runtime index: " + ", ".join(mismatched))
    if index.get("contract_sha256") != per_arch.get("contract_sha256"):
        raise ValueError("runtime index and per-arch contract digests differ")
    contract_file = api.request(f"repos/{tracker.FORK_REPOSITORY}/contents/{CONTRACT_PATH}?ref={sha}")
    contract_bytes = base64.b64decode(contract_file["content"])
    if sha256_hex(contract_bytes) != per_arch.get("contract_sha256"):
        raise ValueError("runtime contract bytes differ from the provenance contract digest")
    contract = json.loads(contract_bytes)
    if (not isinstance(contract, dict) or contract.get("runtime_version") != tag
            or contract_target(contract, FORK_ARCH) != FORK_TARGET):
        raise ValueError("runtime contract does not describe this release")
    pinned = check_release_pins(api, release, tag, sha, artifact,
                                required=release["prerelease"] or production)
    pins, pins_sha256 = pinned if pinned else (None, None)
    if pins is not None and pins["generated_in_actions"] != (origin == "github-actions"):
        raise ValueError("release-pins.json generated_in_actions disagrees with the build origin")
    return {"sha": sha, "index": index, "index_sha256": sha256_hex(index_bytes), "entry": entry,
            "per_arch": per_arch, "contract": contract, "pins": pins, "pins_sha256": pins_sha256,
            "files": {"provenance.json": index_bytes, entry["provenance"]: per_arch_bytes,
                      "SHA256SUMS": sums_bytes}}



def require_validation_evidence(api, release, tag, artifact, meta):
    """Merge gate: validation-evidence.json names exactly this release, its index and pins, and the archives it validated.

    Unknown keys are refused. Every listed architecture needs one archive entry, and every entry must match the index
    and the live asset. Every suite must pass.
    """
    asset = optional_asset(release, EVIDENCE_ASSET)
    if asset is None:
        raise ValueError("production runtime requires attached validation-evidence.json")
    evidence = json.loads(download_asset(api, asset))
    if not isinstance(evidence, dict):
        raise ValueError("validation-evidence.json must be a JSON object")
    unknown = sorted(set(evidence) - EVIDENCE_KEYS - EVIDENCE_INFORMATIONAL)
    if unknown:
        raise ValueError("validation-evidence.json has unknown keys: " + ", ".join(unknown))
    if evidence.get("schema_version") is None:
        raise ValueError("validation-evidence.json omits schema_version")
    architectures = evidence.get("architectures")
    archives = evidence.get("archives")
    if (not isinstance(architectures, list) or not all(isinstance(arch, str) for arch in architectures)
            or FORK_ARCH not in architectures or len(set(architectures)) != len(architectures)):
        raise ValueError("validation-evidence.json must list x86_64 once among its architectures")
    if (not isinstance(archives, list) or not all(
            isinstance(item, dict) and set(item) == ARCHIVE_KEYS and isinstance(item["architecture"], str)
            for item in archives)):
        raise ValueError("validation-evidence.json archives must hold exactly architecture, archive, asset_id, sha256")
    if sorted(item["architecture"] for item in archives) != sorted(architectures):
        raise ValueError("validation-evidence.json archives must match its architectures exactly")
    index_assets = meta["index"]["assets"]
    live = {item["name"]: item for item in release["assets"] if item["state"] == "uploaded"}
    mismatched = [key for key, value in {
        "runtime_version": tag, "tag_commit": meta["sha"], "release_id": release["id"],
        "index_sha256": meta["index_sha256"], "pins_sha256": meta["pins_sha256"],
    }.items() if evidence.get(key) != value]
    for item in archives:
        arch = item["architecture"]
        entry = index_assets.get(arch)
        if entry is None or entry.get("archive") != item["archive"] or entry.get("archive_sha256") != item["sha256"]:
            mismatched.append(f"archives[{arch}]")
        elif live.get(item["archive"], {}).get("id") != item["asset_id"]:
            mismatched.append(f"archives[{arch}].asset_id")
    x86 = next(item for item in archives if item["architecture"] == FORK_ARCH)
    if x86["archive"] != artifact:
        mismatched.append(f"archives[{FORK_ARCH}].archive")
    if mismatched:
        raise ValueError("validation-evidence.json does not match the release: " + ", ".join(sorted(set(mismatched))))
    suites = evidence.get("suites")
    if (not isinstance(suites, list) or not suites
            or any(not isinstance(suite, dict) or set(suite) != SUITE_KEYS or suite.get("result") != "pass"
                   for suite in suites)):
        raise ValueError("validation-evidence.json must record every lifecycle suite as passing")
    return evidence


def verify_attestation(path, source_commit):
    """Signer and source check through gh: the signing run's source digest must equal the built source commit."""
    command = ["gh", "attestation", "verify", str(path), "--repo", tracker.FORK_REPOSITORY,
               "--signer-workflow", ATTESTATION_SIGNER, "--source-digest", source_commit]
    result = subprocess.run(command, capture_output=True, text=True, check=False)
    if result.returncode != 0:
        # Diagnostics stay out of the log: gh output can echo request details.
        raise ValueError(f"build attestation verification failed for {path.name}")


def extract_fork_archive(data, tag, binaries, contract_digest, output):
    """Extract only the listed, verified ELF binaries from the release layout; refuse links, escapes, and extras."""
    root = f"release-{tag}-{FORK_ARCH}"
    if "firecracker" not in binaries or "cpu-template-helper" not in binaries:
        raise ValueError("runtime index omits a required binary digest")
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as archive:
        members = archive.getmembers()
        for member in members:
            name = PurePosixPath(member.name)
            if not name.parts or name.parts[0] != root or ".." in name.parts or name.is_absolute():
                raise ValueError("archive member is outside the release layout")
            if not (member.isfile() or member.isdir()):
                raise ValueError("archive contains a link or special file")
        for member in members:
            if member.isfile():
                with archive.extractfile(member) as stream:
                    magic = stream.read(4)
                if magic == b"\x7fELF" and not any(
                        matches_binary(PurePosixPath(member.name).name, binary) for binary in binaries):
                    raise ValueError("archive contains an executable that the runtime index does not list")
        contracts = [member for member in members
                     if member.isfile() and PurePosixPath(member.name).name == "preloop-runtime-contract.json"]
        if len(contracts) != 1:
            raise ValueError("archive must contain exactly one preloop-runtime-contract.json")
        with archive.extractfile(contracts[0]) as stream:
            if sha256_hex(stream.read()) != contract_digest:
                raise ValueError("preloop-runtime-contract.json does not match contract_sha256")
        content = {}
        for binary, expected in binaries.items():
            matches = [member for member in members
                       if member.isfile() and matches_binary(PurePosixPath(member.name).name, binary)]
            if len(matches) != 1:
                raise ValueError(f"archive must contain exactly one {binary}")
            with archive.extractfile(matches[0]) as stream:
                blob = stream.read()
            if not blob.startswith(b"\x7fELF") or sha256_hex(blob) != expected:
                raise ValueError(f"{binary} does not match the runtime build provenance")
            content[binary] = blob
    for binary in ("firecracker", "cpu-template-helper"):
        write_executable(output / binary, content[binary])
    return {binary: sha256_hex(blob) for binary, blob in content.items()}


def fork_runtime(api, release, tag, artifact, output):
    meta = fork_metadata(api, release, tag, artifact)
    entry, per_arch = meta["entry"], meta["per_arch"]
    data = download_asset(api, asset_named(release, artifact))
    if sha256_hex(data) != entry["archive_sha256"]:
        raise ValueError("archive digest differs from the runtime index")
    output.mkdir(parents=True, exist_ok=False)
    authenticated = {artifact: data, **meta["files"]}
    for name, content in authenticated.items():
        (output / name).write_bytes(content)
    if per_arch["build_origin"] == "github-actions":
        for name in authenticated:
            verify_attestation(output / name, meta["sha"])
    binary_digests = extract_fork_archive(data, tag, per_arch["binary_sha256"], per_arch["contract_sha256"], output)
    evidence = {"role": "candidate", "repository": tracker.FORK_REPOSITORY, "tag": tag,
                "source_commit": meta["sha"], "release_id": release["id"], "artifact": artifact,
                "artifact_sha256": entry["archive_sha256"], "build_origin": per_arch["build_origin"],
                "prerelease": release["prerelease"], "pinned": meta["pins"] is not None,
                "binary_sha256": binary_digests, "executable_sha256": binary_digests["firecracker"],
                "contract": meta["contract"]}
    (output / "verified-provenance.json").write_text(json.dumps(evidence, indent=2) + "\n")
    return evidence


def check_manifest_archive_pin(current, artifact_sha256):
    """A manifest that pins sha256.x86_64 must name exactly the provisioned archive."""
    pins = current.get("sha256")
    if pins is None:
        return
    if not isinstance(pins, dict):
        raise ValueError("candidate manifest sha256 must be a table keyed by architecture")
    pinned = pins.get(FORK_ARCH)
    if pinned is not None and pinned != artifact_sha256:
        raise ValueError("candidate manifest sha256 differs from the provisioned archive")


def check_manifest_executable_pin(current, executable_sha256):
    """A manifest that pins executable_sha256.x86_64 must name exactly the verified runtime binary."""
    pins = current.get("executable_sha256")
    if pins is None:
        return
    if not isinstance(pins, dict):
        raise ValueError("candidate manifest executable_sha256 must be a table keyed by architecture")
    pinned = pins.get(FORK_ARCH)
    if pinned is not None and pinned != executable_sha256:
        raise ValueError("candidate manifest executable_sha256 differs from the verified runtime binary")


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repository", required=True)
    parser.add_argument("--sha", required=True)
    parser.add_argument("--output", type=Path, required=True)
    args = parser.parse_args(argv)
    if not tracker.SHA.fullmatch(args.sha):
        parser.error("--sha must be a full commit SHA")
    api = tracker.GitHub(os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN"))
    manifest = api.request(f"repos/{args.repository}/contents/config/deps_manifest.toml?ref={args.sha}")
    current = tomllib.loads(base64.b64decode(manifest["content"]).decode())["firecracker"]["kvm"]
    url = current["url"].replace("{version}", current["version"]).replace("{arch}", FORK_ARCH)
    match = tracker.FORK_RUNTIME_URL.fullmatch(url)
    if match is None:
        raise ValueError("candidate must use a published preloopdev/firecracker release, never stock Firecracker")
    tag, artifact = (urllib.parse.unquote(part) for part in match.groups())
    root = args.output.resolve()
    root.mkdir(parents=True, exist_ok=False)
    pin = json.loads((tracker.ROOT / ".github/runtime-lifecycle-baseline.json").read_text())
    legacy = runtime(api, pin["repository"], pin["tag"], pin["artifact"], root / "legacy", pin)
    release = api.request(f"repos/{tracker.FORK_REPOSITORY}/releases/tags/{tracker.encoded(tag)}")
    candidate = fork_runtime(api, release, tag, artifact, root / "candidate")
    check_manifest_archive_pin(current, candidate["artifact_sha256"])
    check_manifest_executable_pin(current, candidate["executable_sha256"])
    if legacy["artifact_sha256"] == candidate["artifact_sha256"]:
        raise ValueError("lifecycle coexistence requires two distinct runtime artifacts")
    report = {"legacy": legacy, "candidate": candidate}
    (root / "provisioning.json").write_text(json.dumps(report, indent=2) + "\n")
    print(json.dumps(report, indent=2))
    return 0


if __name__ == "__main__":
    sys.exit(main())
