#!/usr/bin/env bash
# Materialize /mirrors/<name>.git as a depth-1 bare mirror per repos.json entry.
# Packfiles are kept exactly as received: no repack, no gc, no pruning.
set -Eeuo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repos_file=$script_dir/repos.json
out_dir=/mirrors
attempts=3

log() { printf 'fetch-mirrors: %s\n' "$*" >&2; }
die() { printf 'fetch-mirrors: error: %s\n' "$*" >&2; exit 1; }

usage() {
  cat <<EOF
usage: fetch-mirrors.sh [--repos FILE] [--out DIR] [--attempts N]

Fetch every repository in FILE as a shallow bare mirror holding exactly
refs/tags/bench-new and refs/tags/bench-old, verify each ref against its pinned
peeled commit, and leave the received packfiles untouched.

  --repos FILE    pinned input list (default: $script_dir/repos.json)
  --out DIR       mirror root (default: /mirrors)
  --attempts N    fetch attempts per ref, for network failures (default: 3)
EOF
}

parse_args() {
  while (($#)); do
    case $1 in
      --repos)
        (($# >= 2)) || die "--repos requires a value"
        repos_file=$2
        shift 2
        ;;
      --out)
        (($# >= 2)) || die "--out requires a value"
        out_dir=$2
        shift 2
        ;;
      --attempts)
        (($# >= 2)) || die "--attempts requires a value"
        attempts=$2
        shift 2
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
  [[ $attempts =~ ^[1-9][0-9]*$ ]] || die "--attempts must be a positive integer"
}

# One ref stays in one packfile; a failed fetch leaves no ref behind, so the
# same command can simply be retried.
fetch_ref() { # repo_dir url tag dest_ref
  local repo_dir=$1 url=$2 tag=$3 dest_ref=$4 attempt=1 delay
  while true; do
    if GIT_TERMINAL_PROMPT=0 git -C "$repo_dir" fetch --depth 1 --no-tags \
      "$url" "refs/tags/$tag:$dest_ref"; then
      return 0
    fi
    if ((attempt >= attempts)); then
      return 1
    fi
    delay=$((attempt * 20))
    log "fetching refs/tags/$tag failed (attempt $attempt/$attempts), retrying in ${delay}s"
    sleep "$delay"
    attempt=$((attempt + 1))
    rm -f "$repo_dir"/objects/pack/tmp_pack_* "$repo_dir"/objects/pack/tmp_idx_*
  done
}

verify_ref() { # repo_dir ref want_commit
  local repo_dir=$1 ref=$2 want=$3 got
  got=$(git -C "$repo_dir" rev-parse --verify --quiet "refs/tags/$ref^{commit}") ||
    die "$repo_dir: refs/tags/$ref does not resolve to a commit"
  [[ $got == "$want" ]] || die "$repo_dir: refs/tags/$ref is $got, pinned commit is $want"
  log "verified refs/tags/$ref -> $got"
}

pack_bytes() { # repo_dir
  find "$1/objects/pack" -type f -name '*.pack' -printf '%s\n' 2>/dev/null |
    awk '{ total += $1 } END { print total + 0 }'
}

stage_repo() { # name url new_tag new_commit old_tag old_commit
  local name=$1 url=$2 new_tag=$3 new_commit=$4 old_tag=$5 old_commit=$6
  local repo_dir=$out_dir/$name.git refs expected bytes packs

  log "fetching $name from $url"
  rm -rf -- "$repo_dir"
  git init --bare --quiet "$repo_dir" || die "$name: git init --bare failed"
  # Must be off before the first fetch: git fetch runs auto-maintenance, which
  # could repack the packs exactly as they were received.
  git -C "$repo_dir" config gc.auto 0 || die "$name: git config gc.auto failed"
  git -C "$repo_dir" config maintenance.auto false || die "$name: git config maintenance.auto failed"

  fetch_ref "$repo_dir" "$url" "$new_tag" refs/tags/bench-new ||
    die "$name: fetching refs/tags/$new_tag failed after $attempts attempts"
  verify_ref "$repo_dir" bench-new "$new_commit"

  fetch_ref "$repo_dir" "$url" "$old_tag" refs/tags/bench-old ||
    die "$name: fetching refs/tags/$old_tag failed after $attempts attempts"
  verify_ref "$repo_dir" bench-old "$old_commit"

  [[ $(git -C "$repo_dir" rev-parse --is-shallow-repository) == true ]] ||
    die "$name: repository is not shallow"
  refs=$(git -C "$repo_dir" for-each-ref --format='%(refname)' refs/tags | sort)
  expected=$'refs/tags/bench-new\nrefs/tags/bench-old'
  [[ $refs == "$expected" ]] || die "$name: unexpected tag refs: ${refs//$'\n'/,}"

  # No repack/gc: the image is a data snapshot of the packs as received.
  bytes=$(pack_bytes "$repo_dir")
  packs=$(find "$repo_dir/objects/pack" -type f -name '*.pack' | wc -l)
  printf 'repo %s pack_bytes %s pack_files %s\n' "$name" "$bytes" "$packs"
  total_pack_bytes=$((total_pack_bytes + bytes))
}

main() {
  parse_args "$@"
  [[ -r $repos_file ]] || die "cannot read repos file: $repos_file"
  jq -e '
    .schema == 1 and
    (.repos | type == "array" and length > 0) and
    ([.repos[].name] | length) == ([.repos[].name] | unique | length) and
    all(.repos[];
      (.name | type == "string") and (.url | type == "string") and
      (.new.tag | type == "string") and (.new.commit | type == "string") and
      (.old.tag | type == "string") and (.old.commit | type == "string"))
  ' "$repos_file" >/dev/null || die "invalid repos file: $repos_file"

  mkdir -p -- "$out_dir"
  total_pack_bytes=0

  local name url new_tag new_commit old_tag old_commit
  while IFS=$'\t' read -r name url new_tag new_commit old_tag old_commit; do
    stage_repo "$name" "$url" "$new_tag" "$new_commit" "$old_tag" "$old_commit"
  done < <(jq -r '.repos[] | [.name, .url, .new.tag, .new.commit, .old.tag, .old.commit] | @tsv' "$repos_file")

  printf 'total_pack_bytes %s\n' "$total_pack_bytes"
  log "done: $(find "$out_dir" -maxdepth 1 -type d -name '*.git' | wc -l) mirrors in $out_dir"
}

main "$@"
