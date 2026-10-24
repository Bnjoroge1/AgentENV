#!/usr/bin/env bash
# Private dm-thin pool lifecycle. Sourced by lib.sh.
#
# Names are derived from RUN_ID and are never the shared `aenv-thinpool`.
# Cleanup removes only this profile's pool, loops recorded in the ownership
# inventory, and drive devices listed in this profile's drive catalog.

pool_env_path() { printf '%s/pool/pool.env' "$STATE"; }

load_pool_env() {
  local path
  path=$(pool_env_path)
  [[ -f "$path" ]] || return 1
  # shellcheck disable=SC1090
  . "$path"
}

loop_attach() {
  local file=$1 dev n attempt
  [[ -f "$file" ]] || die "loop backing file missing: $file"
  for attempt in 1 2 3 4 5; do
    if dev=$(losetup --find --show "$file" 2>/dev/null); then
      if [[ ! -e "$dev" ]]; then
        n=${dev##*[!0-9]}
        mknod -m 660 "$dev" b 7 "$n" 2>/dev/null || true
      fi
      [[ -b "$dev" ]] || { losetup -d "$dev" 2>/dev/null || true; sleep 0.2; continue; }
      printf '%s' "$dev"
      return 0
    fi
    sleep 0.2
  done
  return 1
}

loop_detach_owned() {
  local dev=$1 backing=${2:-}
  [[ -n "$dev" ]] || return 0
  if [[ -n "$backing" ]]; then
    # Only detach a loop whose current backing file is ours.
    if ! losetup -j "$backing" -O NAME --noheadings 2>/dev/null | grep -Fxq "$dev"; then
      return 0
    fi
  fi
  losetup -d "$dev" 2>/dev/null || true
}

pool_prepare() {
  need_cmd dmsetup
  need_cmd losetup
  need_cmd truncate
  local envfile data_file meta_file data_loop meta_loop data_sectors meta_sectors table status
  envfile=$(pool_env_path)
  if load_pool_env && dmsetup info "$POOL" >/dev/null 2>&1; then
    log "private thin pool already exists: $POOL"
    return 0
  fi
  if dmsetup info "$POOL" >/dev/null 2>&1; then
    die "refusing to reuse existing device-mapper name $POOL"
  fi
  data_file="$STATE/pool/data.img"
  meta_file="$STATE/pool/meta.img"
  mkdir -p "$STATE/pool"
  [[ -f "$data_file" ]] || truncate -s "${POOL_DATA_MB}M" "$data_file"
  [[ -f "$meta_file" ]] || truncate -s "${POOL_META_MB}M" "$meta_file"
  data_sectors=$((POOL_DATA_MB * 2048))
  meta_sectors=$((POOL_META_MB * 2048))
  data_loop=$(loop_attach "$data_file") || die "could not attach data loop for $data_file"
  meta_loop=$(loop_attach "$meta_file") || { loop_detach_owned "$data_loop" "$data_file"; die "could not attach metadata loop for $meta_file"; }
  own loop "$data_loop" "{\"backing\":\"$data_file\"}"
  own loop "$meta_loop" "{\"backing\":\"$meta_file\"}"
  log "creating private thin pool $POOL uuid=$POOL_UUID (data ${POOL_DATA_MB}MiB, meta ${POOL_META_MB}MiB, loops $data_loop/$meta_loop)"
  if ! dmsetup create "$POOL" --uuid "$POOL_UUID" --table "0 $data_sectors thin-pool $meta_loop $data_loop 128 32768 1 skip_block_zeroing"; then
    loop_detach_owned "$meta_loop" "$meta_file" || true
    loop_detach_owned "$data_loop" "$data_file" || true
    die "dmsetup create $POOL failed"
  fi
  # In containers without udev, libdevmapper normally creates the node; make
  # it explicit and fail loudly rather than racing a missing /dev/mapper path.
  dmsetup mknodes "$POOL" >/dev/null 2>&1 || true
  [[ -e "/dev/mapper/$POOL" ]] || die "device-mapper node /dev/mapper/$POOL is missing after create"
  own dm "$POOL" '{"role":"pool"}'
  table=$(dmsetup table "$POOL")
  [[ "$table" == *"thin-pool"* ]] || die "pool $POOL is not a thin-pool target: $table"
  status=$(dmsetup status "$POOL")
  [[ "$status" == *"thin-pool"* ]] || die "pool $POOL does not report thin-pool status: $status"
  actual_uuid=$(dmsetup info --columns --noheadings -o uuid "$POOL" 2>/dev/null | tr -d '[:space:]')
  [[ "$actual_uuid" == "$POOL_UUID" ]] || die "pool $POOL dm uuid mismatch: expected $POOL_UUID got $actual_uuid"
  cat > "$envfile" <<EOF
POOL=$POOL
POOL_UUID=$POOL_UUID
POOL_DATA_LOOP=$data_loop
POOL_META_LOOP=$meta_loop
POOL_DATA_FILE=$data_file
POOL_META_FILE=$meta_file
POOL_DATA_MB=$POOL_DATA_MB
POOL_META_MB=$POOL_META_MB
EOF
  chmod 600 "$envfile"
  log "private thin pool ready: $(dmsetup status "$POOL")"
}

pool_usage() {
  local status meta data
  status=$(dmsetup status "$POOL" 2>/dev/null) || return 1
  meta=$(awk '$3=="thin-pool" {print $5; exit}' <<<"$status")
  data=$(awk '$3=="thin-pool" {print $6; exit}' <<<"$status")
  [[ -n "$meta" && -n "$data" ]] || return 1
  local meta_used=${meta%/*} meta_total=${meta#*/}
  local data_used=${data%/*} data_total=${data#*/}
  POOL_META_USED=$meta_used
  POOL_META_TOTAL=$meta_total
  POOL_DATA_USED=$data_used
  POOL_DATA_TOTAL=$data_total
  POOL_META_PERCENT=$(awk -v u="$meta_used" -v t="$meta_total" 'BEGIN { if (t==0) print 0; else printf "%d", (u*100)/t }')
  POOL_DATA_PERCENT=$(awk -v u="$data_used" -v t="$data_total" 'BEGIN { if (t==0) print 0; else printf "%d", (u*100)/t }')
}

pool_assert_usage_available() {
  if ! pool_usage; then fail_assert "thin pool $POOL did not report usage"; return 1; fi
  log "pool usage meta=${POOL_META_USED}/${POOL_META_TOTAL} (${POOL_META_PERCENT}%) data=${POOL_DATA_USED}/${POOL_DATA_TOTAL} (${POOL_DATA_PERCENT}%)"
}

# The catalog is a RocksDB database, so the thin device id is read from the
# live device-mapper table instead: `0 <sectors> thin <pool> <dev_id>`.
catalog_thin_id() {
  local drive_id=$1 thin
  thin=$(drive_thin_name "$drive_id")
  drive_dm_exists "$thin" || return 0
  dmsetup table "$thin" 2>/dev/null | awk '$3 == "thin" { print $5; exit }'
}

cleanup_drive_device() {
  local drive_id=$1 delete_volume=${2:-0} thin crypt thin_id
  thin=$(drive_thin_name "$drive_id")
  crypt=$(drive_crypt_name "$drive_id")
  if drive_dm_exists "$crypt"; then cryptsetup close "$crypt" >/dev/null 2>&1 || true; fi
  if drive_dm_exists "$thin"; then dmsetup remove "$thin" >/dev/null 2>&1 || true; fi
  if [[ "$delete_volume" == "1" ]] && dmsetup info "$POOL" >/dev/null 2>&1; then
    thin_id=$(catalog_thin_id "$drive_id")
    if [[ -n "$thin_id" && "$thin_id" != "null" ]]; then
      dmsetup message "$POOL" 0 "delete $thin_id" >/dev/null 2>&1 || true
    fi
  fi
}

cleanup_owned_mappings() {
  local drive_id
  while IFS= read -r drive_id; do
    [[ -n "$drive_id" ]] || continue
    cleanup_drive_device "$drive_id" 0
  done < <(owned_ids drive)
}

remove_ledger_for_pool() {
  local table
  drive_dm_exists aenv-drive-ledger || return 0
  table=$(dmsetup table aenv-drive-ledger 2>/dev/null || true)
  pool_dev=$(dmsetup info -c --noheadings -o major,minor "$POOL" 2>/dev/null | tr -d ' ' || true)
  # The ledger table may address the pool by name or by device number.
  if awk -v pool="$POOL" -v dev="$pool_dev" \
      '$3 == "thin" && ($4 == pool || $4 == dev) { found=1 } END { exit !found }' <<<"$table"; then
    log "removing engine ledger aenv-drive-ledger bound to $POOL"
    dmsetup remove aenv-drive-ledger >/dev/null 2>&1 || true
  fi
}

# Removing the pool destroys every thin volume in its metadata, mapped or
# not, so this sweep only detaches what still holds a mapping. Unmapped
# volumes cannot be enumerated without thin-provisioning-tools, and the pool
# removal below is the authoritative cleanup.

pool_cleanup() {
  local envfile
  envfile=$(pool_env_path)
  cleanup_owned_mappings
  remove_ledger_for_pool
  if dmsetup info "$POOL" >/dev/null 2>&1; then
    # Removing the pool destroys every thin volume in its metadata. If the
    # removal is refused (busy mapping), fall back to deleting mapped thin
    # volumes explicitly, then retry once.
    if ! dmsetup remove "$POOL" >/dev/null 2>&1; then
      # Something still holds a mapping: detach owned devices and retry.
      cleanup_owned_mappings
      dmsetup remove "$POOL" >/dev/null 2>&1 || true
    fi
  fi
  if load_pool_env; then
    loop_detach_owned "${POOL_META_LOOP:-}" "${POOL_META_FILE:-}"
    loop_detach_owned "${POOL_DATA_LOOP:-}" "${POOL_DATA_FILE:-}"
  fi
  if dmsetup info "$POOL" >/dev/null 2>&1; then
    log "CLEANUP WARNING: private pool $POOL still present"
    dmsetup info "$POOL" >&2 || true
    return 1
  fi
  log "private thin pool removed: $POOL"
  return 0
}

kill_our_processes() {
  local pid cmd
  for pid in $(our_process_pids); do
    [[ "$pid" == "$$" ]] && continue
    cmd=$(tr '\0' ' ' < "/proc/$pid/cmdline" 2>/dev/null || true)
    case "$cmd" in
      *firecracker*|*uvm-ublk*|*"$SERVER_BIN"*|*"$REGISTRY_BIN"*)
        log "cleanup: terminating owned process pid=$pid"
        kill -TERM "$pid" 2>/dev/null || true
        ;;
    esac
  done
  sleep 1
  for pid in $(our_process_pids); do
    [[ "$pid" == "$$" ]] && continue
    cmd=$(tr '\0' ' ' < "/proc/$pid/cmdline" 2>/dev/null || true)
    case "$cmd" in
      *firecracker*|*uvm-ublk*|*"$SERVER_BIN"*|*"$REGISTRY_BIN"*)
        kill -KILL "$pid" 2>/dev/null || true
        ;;
    esac
  done
}
