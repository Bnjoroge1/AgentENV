#!/usr/bin/env bash
# Resolve and prepare one existing R2 snapshot for isolated lazy restore.
# The source OSS config and engine.env are read-only inputs; this script only
# GETs catalog metadata and HEADs referenced data objects.
set -Eeuo pipefail
umask 077
E2E_ROOT="${E2E_ROOT:-$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)}"
export E2E_ROOT
# shellcheck source=lib.sh
. "$E2E_ROOT/scripts/lib.sh"

: "${DRIVE_E2E_NODE_CONFIG:?set DRIVE_E2E_NODE_CONFIG to the read-only node config mount}"
: "${DRIVE_E2E_PRELOOP_ENGINE_ENV:?set DRIVE_E2E_PRELOOP_ENGINE_ENV to the read-only engine.env mount}"
[[ -r "$DRIVE_E2E_NODE_CONFIG" ]] || prereq_missing "node config is not readable: $DRIVE_E2E_NODE_CONFIG"
[[ -r "$DRIVE_E2E_PRELOOP_ENGINE_ENV" ]] || prereq_missing "preloop engine.env is not readable: $DRIVE_E2E_PRELOOP_ENGINE_ENV"
need_cmd python3

python3 - "$DRIVE_E2E_NODE_CONFIG" "$DRIVE_E2E_PRELOOP_ENGINE_ENV" "$DEPS_PATH" "$STATE" <<'PY'
import datetime
import hashlib
import hmac
import json
import os
import re
import sys
import tomllib
import urllib.error
import urllib.parse
import urllib.request
import uuid
from collections import Counter
from pathlib import Path

class PrepareError(Exception):
    pass


def fail(message):
    raise PrepareError(message)


def private_write(path, contents):
    path = Path(path)
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    try:
        os.fchmod(fd, 0o600)
        with os.fdopen(fd, "w", encoding="utf-8") as stream:
            fd = -1
            stream.write(contents)
    finally:
        if fd >= 0:
            os.close(fd)


def engine_value(path, key):
    matches = []
    for line in Path(path).read_text(encoding="utf-8").splitlines():
        line = line.strip()
        if line.startswith("export "):
            line = line[7:].lstrip()
        name, separator, value = line.partition("=")
        if separator and name.strip() == key:
            value = value.strip()
            if len(value) >= 2 and value[0] == value[-1] and value[0] in "\"'":
                value = value[1:-1]
            matches.append(value)
    if len(matches) != 1 or not matches[0]:
        fail(f"expected one nonempty {key} in engine.env")
    return matches[0]


def toml_string(value):
    return json.dumps(value, ensure_ascii=True)


def oss_request(endpoint, bucket, prefix, region, access_id, secret, token, method, key, label):
    parsed = urllib.parse.urlsplit(endpoint)
    object_key = f"{prefix.strip('/')}/" if prefix else ""
    object_key += key
    uri_path = f"{parsed.path.rstrip('/')}/{bucket}/{object_key}"
    canonical_uri = urllib.parse.quote(uri_path, safe="/~")
    host = parsed.netloc
    url = f"{parsed.scheme}://{host}{canonical_uri}"
    now = datetime.datetime.now(datetime.timezone.utc)
    amz_date = now.strftime("%Y%m%dT%H%M%SZ")
    date_stamp = now.strftime("%Y%m%d")
    payload_hash = hashlib.sha256(b"").hexdigest()
    headers = {
        "host": host,
        "x-amz-content-sha256": payload_hash,
        "x-amz-date": amz_date,
    }
    if token:
        headers["x-amz-security-token"] = token
    signed_headers = ";".join(sorted(headers))
    canonical_headers = "".join(f"{name}:{headers[name].strip()}\n" for name in sorted(headers))
    canonical_request = (
        f"{method}\n{canonical_uri}\n\n{canonical_headers}\n"
        f"{signed_headers}\n{payload_hash}"
    )
    scope = f"{date_stamp}/{region}/s3/aws4_request"
    string_to_sign = (
        f"AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n"
        f"{hashlib.sha256(canonical_request.encode()).hexdigest()}"
    )
    date_key = hmac.new(("AWS4" + secret).encode(), date_stamp.encode(), hashlib.sha256).digest()
    region_key = hmac.new(date_key, region.encode(), hashlib.sha256).digest()
    service_key = hmac.new(region_key, b"s3", hashlib.sha256).digest()
    signing_key = hmac.new(service_key, b"aws4_request", hashlib.sha256).digest()
    signature = hmac.new(signing_key, string_to_sign.encode(), hashlib.sha256).hexdigest()
    headers["Authorization"] = (
        f"AWS4-HMAC-SHA256 Credential={access_id}/{scope}, "
        f"SignedHeaders={signed_headers}, Signature={signature}"
    )
    request = urllib.request.Request(url, headers=headers, method=method)
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            size = int(response.headers.get("Content-Length", "0"))
            if method == "HEAD":
                return size, b""
            data = response.read(1_048_577)
            if len(data) > 1_048_576:
                fail(f"R2 {label} metadata exceeded the 1 MiB safety limit")
            return size or len(data), data
    except urllib.error.HTTPError as error:
        fail(f"R2 {label} request returned HTTP {error.code}")
    except (urllib.error.URLError, TimeoutError, OSError):
        fail(f"R2 {label} request failed; credentials and response details were not logged")


def main():
    node_config_path, engine_env_path, deps_path, state_path = sys.argv[1:]
    node = tomllib.loads(Path(node_config_path).read_text(encoding="utf-8"))
    engine_ref = engine_value(engine_env_path, "PRELOOP_RUNNER_BASE_IMAGE")
    prefix, separator, tag = engine_ref.partition(":")
    if prefix != "agentenv-snapshot" or not separator:
        fail("PRELOOP_RUNNER_BASE_IMAGE must use the configured agentenv-snapshot:<alias> form")
    alias = tag
    if not re.fullmatch(r"[A-Za-z0-9_-]+", alias):
        fail("configured snapshot alias contains unsupported characters")

    snapshot = node.get("snapshot", {})
    oss = node.get("backend", {}).get("oss") or {}
    if snapshot.get("repository_backend") != "oss":
        fail("node config does not select the OSS snapshot repository")
    if oss.get("credential_process"):
        fail("node OSS config uses credential_process; only the configured static credential source is supported")
    endpoint = str(oss.get("endpoint", "")).strip()
    parsed_endpoint = urllib.parse.urlsplit(endpoint)
    bucket = str(oss.get("bucket", "")).strip()
    region = str(oss.get("region", "")).strip()
    access_id = oss.get("access_key_id")
    secret = oss.get("access_key_secret")
    token = oss.get("security_token") or ""
    prefix_path = str(oss.get("prefix") or "").strip()
    if parsed_endpoint.scheme != "https" or not parsed_endpoint.hostname or parsed_endpoint.username:
        fail("node OSS endpoint must be an HTTPS endpoint without embedded credentials")
    if not parsed_endpoint.hostname.endswith(".r2.cloudflarestorage.com"):
        fail("configured endpoint is not a Cloudflare R2 endpoint")
    if not bucket or not region or not access_id or not secret:
        fail("node OSS config is missing a required endpoint, bucket, region, or static credential")

    runtime = node.get("firecracker", {})
    node_fc_version = str(runtime.get("version", ""))
    node_fc_binary = Path(str(runtime.get("binary_path", "")))
    if not node_fc_version or not node_fc_binary.is_absolute():
        fail("node config must provide its active Firecracker version and absolute binary path")
    try:
        node_deps_root = node_fc_binary.parents[2]
        kernel_source = Path(str(node.get("kernel", {}).get("image_path", "")))
        kernel_rel = kernel_source.relative_to(node_deps_root)
    except (IndexError, ValueError):
        fail("active node kernel path is not under the configured dependency root")
    if kernel_rel.is_absolute() or ".." in kernel_rel.parts:
        fail("active node kernel dependency path is not a safe relative path")

    _, alias_data = oss_request(
        endpoint, bucket, prefix_path, region, access_id, secret, token,
        "GET", f"catalog/aliases/{alias}.json", "alias metadata",
    )
    try:
        snapshot_id = str(uuid.UUID(json.loads(alias_data)))
    except (ValueError, TypeError, json.JSONDecodeError):
        fail("R2 alias metadata did not resolve to a UUID")
    record_size, record_data = oss_request(
        endpoint, bucket, prefix_path, region, access_id, secret, token,
        "GET", f"catalog/records/{snapshot_id}.json", "snapshot record",
    )
    try:
        record = json.loads(record_data)
    except json.JSONDecodeError:
        fail("R2 snapshot record was not valid JSON")
    committed = record.get("committed") or {}
    runtime_versions = committed.get("runtime_versions") or {}
    firecracker_version = str(runtime_versions.get("firecracker_version", ""))
    tools_version = str(runtime_versions.get("tools_drive_version", ""))
    if not firecracker_version or firecracker_version != node_fc_version:
        fail("snapshot Firecracker version does not match the running node config")
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?", tools_version):
        fail("snapshot metadata has no usable tools-drive version")

    deps = Path(deps_path)
    fc_binary = deps / "firecracker" / firecracker_version / "firecracker"
    tools_image = deps / "tools" / tools_version / "tools.ext4"
    kernel_image = deps / kernel_rel
    if not fc_binary.is_file() or not os.access(fc_binary, os.X_OK):
        fail(f"matching Firecracker binary is missing under DRIVE_E2E_DEPS: {firecracker_version}")
    if not tools_image.is_file():
        fail(f"matching tools image is missing under DRIVE_E2E_DEPS: {tools_version}")
    if not kernel_image.is_file():
        fail("active node-configured kernel image is missing under DRIVE_E2E_DEPS")

    _, manifest_data = oss_request(
        endpoint, bucket, prefix_path, region, access_id, secret, token,
        "GET", f"artifacts/{snapshot_id}/firecracker-manifest.json", "Firecracker manifest",
    )
    try:
        manifest = json.loads(manifest_data)
    except json.JSONDecodeError:
        fail("R2 Firecracker manifest was not valid JSON")
    manifest_head_size, _ = oss_request(
        endpoint, bucket, prefix_path, region, access_id, secret, token,
        "HEAD", f"artifacts/{snapshot_id}/firecracker-manifest.json", "Firecracker manifest HEAD",
    )
    record_head_size, _ = oss_request(
        endpoint, bucket, prefix_path, region, access_id, secret, token,
        "HEAD", f"catalog/records/{snapshot_id}.json", "snapshot record HEAD",
    )
    alias_head_size, _ = oss_request(
        endpoint, bucket, prefix_path, region, access_id, secret, token,
        "HEAD", f"catalog/aliases/{alias}.json", "alias HEAD",
    )
    vm_state_head_size, _ = oss_request(
        endpoint, bucket, prefix_path, region, access_id, secret, token,
        "HEAD", f"artifacts/{snapshot_id}/vm_state.bin", "VM-state HEAD",
    )
    managed_rootfs = []
    external_rootfs_hosts = Counter()
    external_rootfs_record_bytes = 0
    for item in committed.get("rootfs_layers", []):
        if "Managed" in item:
            layer = item["Managed"]
            digest = str(layer.get("digest", ""))
            if not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
                fail("snapshot record contains an invalid managed rootfs layer digest")
            head_size, _ = oss_request(
                endpoint, bucket, prefix_path, region, access_id, secret, token,
                "HEAD", f"managed-layers/{digest}", "managed rootfs layer HEAD",
            )
            managed_rootfs.append({"digest": digest, "record_bytes": layer.get("size"), "head_bytes": head_size})
        elif "External" in item:
            layer = item["External"]
            host = urllib.parse.urlsplit(str(layer.get("repo_blob_url", ""))).hostname
            if host:
                external_rootfs_hosts[host] += 1
            external_rootfs_record_bytes += int(layer.get("size", 0))
        else:
            fail("snapshot record contains an unrecognized rootfs layer")

    memory_layers = []
    for layer in committed.get("memory_layers", []):
        digest = str(layer.get("digest", ""))
        if not re.fullmatch(r"sha256:[0-9a-f]{64}", digest):
            fail("snapshot record contains an invalid memory layer digest")
        head_size, _ = oss_request(
            endpoint, bucket, prefix_path, region, access_id, secret, token,
            "HEAD", f"managed-layers/{digest}", "memory layer HEAD",
        )
        memory_layers.append({"digest": digest, "record_bytes": layer.get("size"), "head_bytes": head_size})

    if not committed or not manifest:
        fail("R2 snapshot is not a committed runnable snapshot")
    if record.get("alias") != alias:
        fail("R2 snapshot record alias differs from the configured alias")
    source = record.get("source") or {}
    source_kind = next(iter(source), "unknown")
    runtime_fields = {
        key: value for key, value in runtime_versions.items()
        if isinstance(value, (str, int, float, bool)) or value is None
    }
    metadata = {
        "alias": alias,
        "snapshot_id": snapshot_id,
        "source_kind": source_kind,
        "virtualization_mode": committed.get("virtualization_mode"),
        "resources": record.get("resources"),
        "created_at_unix_ms": record.get("created_at_unix_ms"),
        "runtime_versions": runtime_fields,
        "snapshot_kernel_identity": {
            "kernel_version": runtime_fields.get("kernel_version") or "unknown",
            "kernel_deps_version": runtime_fields.get("kernel_deps_version") or "",
            "kernel_image_digest": runtime_fields.get("kernel_image_digest") or "",
        },
        "active_node_kernel_deps_relative_path": kernel_rel.as_posix(),
        "active_node_kernel_version_is_not_snapshot_identity": True,
        "manifest_version": manifest.get("version"),
        "rootfs_virtual_size_bytes": (manifest.get("rootfs") or {}).get("virtualSize"),
        "memory_virtual_size_bytes": (manifest.get("memory") or {}).get("virtualSize"),
        "alias_metadata_bytes": len(alias_data),
        "alias_head_bytes": alias_head_size,
        "record_metadata_bytes": len(record_data),
        "record_head_bytes": record_head_size,
        "manifest_metadata_bytes": len(manifest_data),
        "manifest_head_bytes": manifest_head_size,
        "vm_state_head_bytes": vm_state_head_size,
        "managed_rootfs_layers": managed_rootfs,
        "managed_rootfs_head_total_bytes": sum(int(x["head_bytes"]) for x in managed_rootfs),
        "external_rootfs_layer_count": sum(external_rootfs_hosts.values()),
        "external_rootfs_hosts": dict(external_rootfs_hosts),
        "external_rootfs_record_total_bytes": external_rootfs_record_bytes,
        "memory_layers": memory_layers,
        "memory_layer_head_total_bytes": sum(int(x["head_bytes"]) for x in memory_layers),
        "r2_artifact_cache_max_gb": 4,
        "overlaybd_remote_block_cache_max_gb": 2,
        "memory_background_download_enabled": False,
    }

    fragment = ["[backend.oss]"]
    for key, value in (("endpoint", endpoint), ("bucket", bucket)):
        fragment.append(f"{key} = {toml_string(value)}")
    if prefix_path:
        fragment.append(f"prefix = {toml_string(prefix_path)}")
    if region:
        fragment.append(f"region = {toml_string(region)}")
    if oss.get("addressing_style"):
        fragment.append(f"addressing_style = {toml_string(str(oss['addressing_style']))}")
    fragment.extend([
        f"access_key_id = {toml_string(str(access_id))}",
        f"access_key_secret = {toml_string(str(secret))}",
    ])
    if token:
        fragment.append(f"security_token = {toml_string(str(token))}")
    fragment.append("cache_max_size_gb = 4")

    state = Path(state_path)
    os.chmod(state, 0o700)
    private_write(state / "r2-golden-oss.toml", "\n".join(fragment) + "\n")
    private_write(state / "r2-golden.json", json.dumps(metadata, indent=2, sort_keys=True) + "\n")
    env = (
        "DRIVE_E2E_R2_GOLDEN=1\n"
        f"DRIVE_E2E_GOLDEN_ALIAS={alias}\n"
        f"DRIVE_E2E_GOLDEN_SNAPSHOT_ID={snapshot_id}\n"
        "export DRIVE_E2E_R2_GOLDEN DRIVE_E2E_GOLDEN_ALIAS DRIVE_E2E_GOLDEN_SNAPSHOT_ID\n"
    )
    private_write(state / "r2-golden.env", env)
    print(json.dumps(metadata, sort_keys=True))

try:
    main()
except PrepareError as error:
    print(f"r2-golden-prepare: {error}", file=sys.stderr)
    sys.exit(1)
except Exception:
    print("r2-golden-prepare failed; sensitive configuration and response details were withheld", file=sys.stderr)
    sys.exit(1)
PY

cp "$STATE/r2-golden.json" "$EVIDENCE_DIR/r2-golden.json"
chmod 600 "$EVIDENCE_DIR/r2-golden.json"
log "prepared existing R2 golden metadata for $(jq -r '.snapshot_id' "$STATE/r2-golden.json")"
