#!/usr/bin/env bash
# Stage the immutable benchmark inputs: importable OCI tar archives for the
# base/mirrors/scratch images plus inputs.json provenance.
set -Eeuo pipefail

SCRIPT_DIR=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
readonly SCRIPT_DIR
BENCH_DIR=$(dirname -- "$SCRIPT_DIR")
readonly BENCH_DIR
readonly DOCKER_DIR=$BENCH_DIR/docker
readonly REPOS_FILE=$BENCH_DIR/repos.json
readonly IMAGE_NAMES=(base mirrors scratch)

DATA_DIR=${BENCH_DATA:-$HOME/bench/data}
ONLY=
FORCE=0
REGCTL=${REGCTL:-}
HOST_PLATFORM=
CONTAINERD_STORE=0
NORMALIZED=0

declare -a TMP_PATHS=()
declare -a TMP_CONTAINERS=()

log() { printf 'stage-inputs: %s\n' "$*" >&2; }
die() {
  printf 'stage-inputs: error: %s\n' "$*" >&2
  exit 1
}

cleanup() {
  local path container
  for container in "${TMP_CONTAINERS[@]}"; do
    docker rm -f "$container" >/dev/null 2>&1 || true
  done
  for path in "${TMP_PATHS[@]}"; do
    rm -rf -- "$path"
  done
}
trap cleanup EXIT

usage() {
  cat <<EOF
usage: stage-inputs.sh [--data-dir DIR] [--only base|mirrors|scratch] [--force]

Builds the benchmark input images, saves each as an importable OCI tar under
DIR/oci, verifies every tar with regctl, and writes DIR/inputs.json.

  --data-dir DIR   output root (default: \$BENCH_DATA or \$HOME/bench/data)
  --only NAME      stage one image; entries for the others are carried over
                   from an existing inputs.json when one is present
  --force          rebuild and re-save even when the tar already exists

environment: BENCH_DATA (default data dir), REGCTL (regctl binary path)
requires: docker, python3, regctl, bash >= 4.4
EOF
}

parse_args() {
  while (($#)); do
    case $1 in
      --data-dir)
        (($# >= 2)) || die "--data-dir requires a value"
        DATA_DIR=$2
        shift 2
        ;;
      --only)
        (($# >= 2)) || die "--only requires a value"
        ONLY=$2
        shift 2
        ;;
      --force)
        FORCE=1
        shift
        ;;
      -h | --help)
        usage
        exit 0
        ;;
      *)
        die "unknown argument: $1 (see --help)"
        ;;
    esac
  done
  if [[ -n $ONLY ]]; then
    [[ $ONLY =~ ^(base|mirrors|scratch)$ ]] || die "--only must be base, mirrors or scratch"
  fi
}

image_ref() {
  case $1 in
    base) printf 'bench/base:1\n' ;;
    mirrors) printf 'bench/mirrors:1\n' ;;
    scratch) printf 'bench/scratch:1\n' ;;
  esac
}

file_size() {
  wc -c <"$1" | tr -d '[:space:]'
}

detect_docker() {
  command -v docker >/dev/null 2>&1 || die "docker is not installed"
  command -v python3 >/dev/null 2>&1 || die "python3 is not installed"
  HOST_PLATFORM=$(docker version --format '{{.Server.Os}}/{{.Server.Arch}}' 2>/dev/null) ||
    die "cannot talk to the docker daemon"
  if docker info 2>/dev/null | grep -q 'io\.containerd\.snapshotter'; then
    CONTAINERD_STORE=1
  fi
  log "docker $HOST_PLATFORM, storage driver $(docker info --format '{{.Driver}}' 2>/dev/null || echo unknown), containerd image store: $CONTAINERD_STORE"
}

resolve_regctl() {
  if [[ -n $REGCTL ]]; then
    [[ -x $REGCTL ]] || die "REGCTL=$REGCTL is not executable"
    return
  fi
  local candidate
  candidate=$(find "$HOME/aenv-bench-home/deps/regctl" -mindepth 2 -maxdepth 2 -type f -name regctl 2>/dev/null | sort -V | tail -n1 || true)
  if [[ -n $candidate ]]; then
    REGCTL=$candidate
    return
  fi
  candidate=$(command -v regctl 2>/dev/null || true)
  [[ -n $candidate ]] || die "regctl not found; set REGCTL or install it under \$HOME/aenv-bench-home/deps/regctl/<version>/regctl"
  REGCTL=$candidate
}

build_image() { # name
  local name=$1 ref dockerfile context
  ref=$(image_ref "$name")
  dockerfile=$DOCKER_DIR/Dockerfile.$name
  [[ -f $dockerfile ]] || die "missing $dockerfile"
  if [[ $name == mirrors ]]; then
    # The fetch stage expects repos.json and fetch-mirrors.sh at the context root.
    context=$(mktemp -d "${TMPDIR:-/tmp}/bench-mirrors-context.XXXXXX")
    TMP_PATHS+=("$context")
    cp -- "$REPOS_FILE" "$context/repos.json"
    cp -- "$DOCKER_DIR/fetch-mirrors.sh" "$context/fetch-mirrors.sh"
    chmod +x "$context/fetch-mirrors.sh"
  else
    context=$DOCKER_DIR
  fi
  log "docker build -t $ref -f $dockerfile $context"
  docker build -t "$ref" -f "$dockerfile" "$context" || die "docker build failed for $ref"
}

ensure_image_loaded() { # ref tar
  local ref=$1 tar=$2
  docker image inspect "$ref" >/dev/null 2>&1 && return 0
  log "image $ref is not in the local store; loading $tar"
  docker load -i "$tar" >&2 || die "cannot load $ref from $tar"
}

# docker save under a containerd image store can emit an index whose other
# platform manifests are not part of the tar (regctl then refuses the archive).
# Reducing index.json to the one complete, host-platform image manifest keeps
# every referenced blob in the archive and makes it importable.
normalize_tar() { # tar platform name
  python3 - "$@" <<'PY'
import io
import json
import os
import sys
import tarfile

path, platform, name = sys.argv[1], sys.argv[2], sys.argv[3]
os_name, _, arch = platform.partition("/")
arch = arch.split("/", 1)[0]
MANIFEST_MT = "application/vnd.oci.image.manifest.v1+json"
INDEX_MT = "application/vnd.oci.image.index.v1+json"


def fail(message):
    print(f"stage-inputs: normalize {name}: {message}", file=sys.stderr)
    sys.exit(1)


with tarfile.open(path, "r:") as tar:
    members = tar.getmembers()
    files = {member.name: member for member in members if member.isfile()}
    if "index.json" not in files:
        print(f"stage-inputs: normalize {name}: no index.json (legacy docker archive), left as-is", file=sys.stderr)
        sys.exit(0)
    index = json.loads(tar.extractfile(files["index.json"]).read())

    def blob(digest):
        algo, _, hexdigest = digest.partition(":")
        member = files.get(f"blobs/{algo}/{hexdigest}")
        if member is None:
            return None
        return json.loads(tar.extractfile(member).read())

    def leaves(descriptor, platform_hint=None):
        document = blob(descriptor["digest"]) if descriptor.get("digest") else None
        if document is None:
            return []
        media_type = descriptor.get("mediaType", "")
        if media_type == MANIFEST_MT:
            return [(descriptor, document)]
        if media_type == INDEX_MT:
            found = []
            for child in document.get("manifests", []):
                found.extend(leaves(child, child.get("platform") or platform_hint))
            return found
        return []

    def complete(manifest):
        digests = [manifest.get("config", {}).get("digest", "")]
        digests += [layer.get("digest", "") for layer in manifest.get("layers", [])]
        for digest in digests:
            algo, _, hexdigest = digest.partition(":")
            if not hexdigest or f"blobs/{algo}/{hexdigest}" not in files:
                return False
        return True

    manifests = index.get("manifests", [])
    candidates = []
    for descriptor in manifests:
        candidates.extend(leaves(descriptor, descriptor.get("platform")))

    chosen = None
    for descriptor, manifest in candidates:
        hint = descriptor.get("platform") or {}
        if hint.get("os") == os_name and hint.get("architecture") == arch and complete(manifest):
            chosen = descriptor
            break
    if chosen is None:
        for descriptor, manifest in candidates:
            if complete(manifest):
                chosen = descriptor
                break
    if chosen is None:
        fail(f"no complete image manifest among {len(manifests)} index entries for {platform}")

    if len(manifests) == 1 and manifests[0].get("mediaType") == MANIFEST_MT:
        sys.exit(0)


    repaired = {
        "schemaVersion": 2,
        "mediaType": index.get("mediaType", INDEX_MT),
        "manifests": [chosen],
    }
    payload = json.dumps(repaired, separators=(",", ":")).encode()
    replacement = f"{path}.normalize"
    with tarfile.open(replacement, "w", format=tarfile.PAX_FORMAT) as out:
        for member in members:
            if member.name == "index.json":
                new_info = tarfile.TarInfo(member.name)
                new_info.size = len(payload)
                new_info.mode = member.mode
                new_info.mtime = member.mtime
                new_info.uid = member.uid
                new_info.gid = member.gid
                new_info.uname = member.uname
                new_info.gname = member.gname
                out.addfile(new_info, io.BytesIO(payload))
            elif member.isfile():
                out.addfile(member, tar.extractfile(member))
            else:
                out.addfile(member)
    os.replace(replacement, path)
    print(
        f"stage-inputs: normalize {name}: index reduced to 1 of {len(manifests)} manifests "
        f"({chosen.get('digest')})",
        file=sys.stderr,
    )
    sys.exit(10)
PY
}

save_and_normalize() { # name ref tar method
  local name=$1 ref=$2 tar=$3 method=$4 normalize_status
  local -a save_args=()
  if [[ $method == platform ]]; then
    save_args+=(--platform "$HOST_PLATFORM")
  fi
  log "docker save${save_args[*]:+ ${save_args[*]}} -o $tar $ref"
  docker save "${save_args[@]}" -o "$tar" "$ref" || return 1
  normalize_status=0
  normalize_tar "$tar" "$HOST_PLATFORM" "$name" || normalize_status=$?
  case $normalize_status in
    0) NORMALIZED=0 ;;
    10) NORMALIZED=1 ;;
    *) return 1 ;;
  esac
}

verify_tar() { # name tar
  local name=$1 tar=$2 dir
  dir=$(mktemp -d "${TMPDIR:-/tmp}/bench-oci-verify.XXXXXX")
  TMP_PATHS+=("$dir")
  log "regctl image import ocidir://$dir/oci:$name $tar"
  if ! "$REGCTL" image import "ocidir://$dir/oci:$name" "$tar"; then
    log "regctl image import FAILED for $name"
    return 1
  fi
  "$REGCTL" manifest get "ocidir://$dir/oci:$name" >&2 ||
    log "warning: imported $name but manifest get failed"
  log "regctl import ok: $name ($(file_size "$tar") bytes)"
  rm -rf -- "$dir"
}

collect_tool_versions() { # ref
  local ref=$1 raw fio_version git_version python_version jq_version mke2fs_version
  raw=$(docker run --rm "$ref" sh -c 'fio --version; git --version; python3 --version; jq --version; mke2fs -V' 2>&1) ||
    die "cannot run $ref to collect tool versions"
  fio_version=$(printf '%s\n' "$raw" | awk '/^fio-/{print; exit}')
  git_version=$(printf '%s\n' "$raw" | awk '/^git version /{print; exit}')
  python_version=$(printf '%s\n' "$raw" | awk '/^Python /{print; exit}')
  jq_version=$(printf '%s\n' "$raw" | awk '/^jq-/{print; exit}')
  mke2fs_version=$(printf '%s\n' "$raw" | awk '/^mke2fs /{print; exit}')
  [[ -n $fio_version && -n $git_version && -n $python_version && -n $jq_version && -n $mke2fs_version ]] ||
    die "unexpected tool version output from $ref: $raw"
  python3 -c 'import json, sys; print(json.dumps(dict((k, v) for k, v in (a.split("=", 1) for a in sys.argv[1:]))))' \
    "fio=$fio_version" \
    "git=$git_version" \
    "python3=$python_version" \
    "jq=$jq_version" \
    "mke2fs=$mke2fs_version"
}

record_image() { # name ref image_id tar bytes method
  local name=$1 ref=$2 image_id=$3 tar=$4 bytes=$5 method=$6 tools=""
  if [[ $name == base ]]; then
    tools=$(collect_tool_versions "$ref")
  fi
  [[ -n $image_id ]] || die "missing docker image id for $ref"
  printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$name" "$ref" "$image_id" "$tar" "$bytes" "$method" "$tools" >>"$IMAGES_TSV"
  log "staged $name: $tar ($bytes bytes, $method)"
}

previous_save_method() { # name
  python3 - "$PREV_INPUTS" "$1" <<'PY'
import json
import sys

path, name = sys.argv[1], sys.argv[2]
try:
    with open(path) as fh:
        document = json.load(fh)
    print(document["images"][name].get("save_method", "reused"))
except Exception:
    print("reused")
PY
}

stage_image() { # name
  local name=$1 ref tar tmp image_id method
  ref=$(image_ref "$name")
  tar=$DATA_DIR/oci/$name.tar

  if [[ -f $tar && $FORCE -eq 0 ]]; then
    ensure_image_loaded "$ref" "$tar"
    image_id=$(docker image inspect -f '{{.Id}}' "$ref") || die "cannot inspect $ref"
    if verify_tar "$name" "$tar"; then
      log "reusing $tar (pass --force to rebuild)"
      record_image "$name" "$ref" "$image_id" "$tar" "$(file_size "$tar")" "$(previous_save_method "$name")"
      return
    fi
    log "existing $tar does not import; rebuilding"
  fi

  build_image "$name"
  image_id=$(docker image inspect -f '{{.Id}}' "$ref") || die "cannot inspect $ref after build"

  for method in plain platform; do
    tmp=$(mktemp --suffix=.tar "$DATA_DIR/oci/.$name.XXXXXX")
    TMP_PATHS+=("$tmp")
    if ! save_and_normalize "$name" "$ref" "$tmp" "$method"; then
      log "docker save ($method) failed or its index has no complete manifest; trying the next save mode"
      rm -f -- "$tmp"
      continue
    fi
    mv -f -- "$tmp" "$tar"
    chmod 0644 -- "$tar"
    if verify_tar "$name" "$tar"; then
      if [[ $NORMALIZED -eq 1 ]]; then
        method="$method+index-normalize"
      fi
      record_image "$name" "$ref" "$image_id" "$tar" "$(file_size "$tar")" "$method"
      return
    fi
    log "archive saved with $method does not import; trying the next save mode"
  done

  die "could not produce a regctl-importable tar for $name"
}

collect_repos() { # mirrors_ref out_json
  local ref=$1 out=$2 container tmp
  container=$(docker create "$ref" /bin/true) || die "cannot create a container from $ref"
  TMP_CONTAINERS+=("$container")
  tmp=$(mktemp -d "${TMPDIR:-/tmp}/bench-mirrors.XXXXXX")
  TMP_PATHS+=("$tmp")
  docker cp "$container:/mirrors" "$tmp/mirrors" >&2 || die "cannot copy /mirrors out of $ref"
  docker rm "$container" >/dev/null
  TMP_CONTAINERS=()

  python3 - "$REPOS_FILE" "$tmp/mirrors" "$out" <<'PY'
import json
import os
import subprocess
import sys


def run(*args):
    return subprocess.run(args, check=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE).stdout


repos_file, root, out_path = sys.argv[1], sys.argv[2], sys.argv[3]
with open(repos_file) as fh:
    spec = json.load(fh)

result = []
for repo in spec["repos"]:
    name = repo["name"]
    repo_dir = os.path.join(root, name + ".git")
    if not os.path.isdir(repo_dir):
        sys.exit(f"stage-inputs: error: {repo_dir} is missing from the mirrors image")
    entry = {"name": name, "mirror_bytes": int(run("du", "-sb", repo_dir).split()[0])}
    for key, ref in (("new", "refs/tags/bench-new"), ("old", "refs/tags/bench-old")):
        want = repo[key]["commit"]
        got = run("git", "-C", repo_dir, "rev-parse", "--verify", "--quiet", ref + "^{commit}").decode().strip()
        if got != want:
            sys.exit(f"stage-inputs: error: {name} {ref} is {got}, pinned {want}")
        files = 0
        tree_bytes = 0
        for line in run("git", "-C", repo_dir, "ls-tree", "-r", "-l", ref).splitlines():
            meta, _, _path = line.partition(b"\t")
            fields = meta.split()
            if len(fields) < 4 or fields[1] != b"blob":
                continue
            files += 1
            if fields[3] != b"-":
                tree_bytes += int(fields[3])
        entry[key] = {"tag": repo[key]["tag"], "commit": want, "files": files, "tree_bytes": tree_bytes}
        print(
            f"stage-inputs: {name} {key} {entry[key]['tag']}: files={files} tree_bytes={tree_bytes}",
            file=sys.stderr,
        )
    print(f"stage-inputs: {name}: mirror_bytes={entry['mirror_bytes']}", file=sys.stderr)
    result.append(entry)

with open(out_path, "w") as fh:
    json.dump(result, fh, indent=2)
    fh.write("\n")
PY
}

preserve_repos() {
  if [[ -f $PREV_INPUTS ]]; then
    log "preserving repos from $PREV_INPUTS"
    python3 -c 'import json, sys; json.dump(json.load(open(sys.argv[1]))["repos"], open(sys.argv[2], "w"), indent=2)' \
      "$PREV_INPUTS" "$REPOS_JSON"
  else
    log "no previous inputs.json; repos left empty (mirrors not staged)"
    printf '[]\n' >"$REPOS_JSON"
  fi
}

write_inputs() { # merge
  python3 - "$INPUTS_JSON" "$IMAGES_TSV" "$REPOS_JSON" "$STAGED_AT" "$HOSTNAME_VALUE" "$PREV_INPUTS" "$1" <<'PY'
import json
import os
import sys

out_path, images_tsv, repos_json, staged_at, host, prev_path, merge = sys.argv[1:8]

images = {}
with open(images_tsv) as fh:
    for line in fh:
        line = line.rstrip("\n")
        if not line:
            continue
        name, ref, image_id, tar, tar_bytes, save_method, tools = line.split("\t")
        entry = {
            "ref": ref,
            "image_id": image_id,
            "tar": tar,
            "tar_bytes": int(tar_bytes),
            "save_method": save_method,
        }
        if tools:
            entry["tool_versions"] = json.loads(tools)
        images[name] = entry

if merge == "1" and os.path.exists(prev_path):
    with open(prev_path) as fh:
        previous = json.load(fh)
    carried = previous.get("images", {})
    carried.update(images)
    images = carried

with open(repos_json) as fh:
    repos = json.load(fh)

document = {
    "schema": 1,
    "staged_at": staged_at,
    "host": host,
    "images": images,
    "repos": repos,
}
tmp_path = out_path + ".tmp"
with open(tmp_path, "w") as fh:
    json.dump(document, fh, indent=2, sort_keys=False)
    fh.write("\n")
os.replace(tmp_path, out_path)
PY
}

main() {
  parse_args "$@"
  detect_docker
  resolve_regctl
  log "using regctl $REGCTL"

  [[ -r $REPOS_FILE ]] || die "cannot read $REPOS_FILE"
  python3 -c 'import json, sys; json.load(open(sys.argv[1]))' "$REPOS_FILE" ||
    die "invalid JSON: $REPOS_FILE"

  mkdir -p -- "$DATA_DIR" || die "cannot create data dir: $DATA_DIR"
  DATA_DIR=$(cd -- "$DATA_DIR" && pwd)
  mkdir -p -- "$DATA_DIR/oci"

  PREV_INPUTS=$DATA_DIR/inputs.json
  INPUTS_JSON=$DATA_DIR/inputs.json
  IMAGES_TSV=$(mktemp "${TMPDIR:-/tmp}/bench-images.XXXXXX")
  TMP_PATHS+=("$IMAGES_TSV")
  REPOS_JSON=$(mktemp "${TMPDIR:-/tmp}/bench-repos.XXXXXX")
  TMP_PATHS+=("$REPOS_JSON")

  local targets=("${IMAGE_NAMES[@]}")
  if [[ -n $ONLY ]]; then
    targets=("$ONLY")
  fi
  local name
  for name in "${targets[@]}"; do
    stage_image "$name"
  done

  if [[ -z $ONLY || $ONLY == mirrors ]]; then
    collect_repos "$(image_ref mirrors)" "$REPOS_JSON"
  else
    preserve_repos
  fi

  STAGED_AT=$(date -u +%Y-%m-%dT%H:%M:%SZ)
  HOSTNAME_VALUE=$(hostname | tr -d '[:space:]')
  if [[ -n $ONLY ]]; then
    write_inputs 1
  else
    write_inputs 0
  fi

  printf 'inputs: %s\n' "$INPUTS_JSON"
  for name in "${IMAGE_NAMES[@]}"; do
    if [[ -f $DATA_DIR/oci/$name.tar ]]; then
      printf '%s.tar %s bytes\n' "$name" "$(file_size "$DATA_DIR/oci/$name.tar")"
    fi
  done
}

if [[ ${BASH_SOURCE[0]} == "$0" ]]; then
  main "$@"
fi
