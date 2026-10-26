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

device_pool_target() {
  dmsetup table "$1" 2>/dev/null | awk '$3 == "thin" { print $4; exit }'
}

target_pool_exists() {
  local target=$1
  [[ -n "$target" ]] || return 1
  # A thin table may address the pool by name or by "major:minor".
  # `dmsetup info` resolves names only, so query device numbers through sysfs.
  if [[ "$target" == *:* ]]; then
    [[ -e "/sys/dev/block/$target" ]]
    return
  fi
  dmsetup info "$target" >/dev/null 2>&1
}

# A stale ledger is the only mapping that blocks a new run: DriveManager
# refuses to initialize while `aenv-drive-ledger` names another pool. Removing
# stale drive mappings is left to `pool_cleanup`, because a mapping whose
# creator is still in uninterruptible I/O cannot be removed and must not wedge
# startup.
remove_stale_ledger() {
  local target
  drive_dm_exists aenv-drive-ledger || return 0
  target=$(device_pool_target aenv-drive-ledger)
  target_pool_exists "$target" && return 0
  log "removing stale engine ledger (pool ${target:-unknown} no longer exists)"
  dmsetup remove aenv-drive-ledger >/dev/null 2>&1 ||
    dmsetup remove -f aenv-drive-ledger >/dev/null 2>&1 || true
}

# Remove every drive mapping whose pool no longer exists. Used during cleanup
# only; a crashed run's leftover mappings are otherwise harmless.
remove_stale_engine_mappings() {
  local name target crypt
  remove_stale_ledger
  while IFS= read -r name; do
    [[ -n "$name" ]] || continue
    target=$(device_pool_target "$name")
    target_pool_exists "$target" && continue
    crypt="${name}-crypt"
    if drive_dm_exists "$crypt"; then
      cryptsetup close "$crypt" >/dev/null 2>&1 || dmsetup remove "$crypt" >/dev/null 2>&1 || true
    fi
    log "removing stale drive mapping $name (pool ${target:-unknown} no longer exists)"
    dmsetup remove "$name" >/dev/null 2>&1 || dmsetup remove -f "$name" >/dev/null 2>&1 || true
  done < <(dmsetup ls --noheadings 2>/dev/null |
    awk '$1 ~ /^aenv-drive-/ && $1 != "aenv-drive-ledger" { print $1 }')
}

pool_prepare() {
  need_cmd dmsetup
  need_cmd losetup
  need_cmd truncate
  remove_stale_ledger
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
  # `error_if_no_space` makes an exhausted pool fail writes with EIO instead
  # of queueing them forever. Without it the kernel default is
  # `queue_if_no_space`, and a LUKS format or guest write against an exhausted
  # pool blocks in uninterruptible I/O, wedging the harness container and any
  # process holding the mapping.
  if ! dmsetup create "$POOL" --uuid "$POOL_UUID" --table "0 $data_sectors thin-pool $meta_loop $data_loop 128 32768 2 skip_block_zeroing error_if_no_space"; then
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
  # `dmsetup info -c -o major,minor` prints "major,minor"; thin tables use
  # "major:minor". Normalize before comparing or the ledger is never removed.
  pool_dev=$(dmsetup info -c --noheadings -o major,minor "$POOL" 2>/dev/null | tr -d ' ' | tr ',' ':' || true)
  # The ledger table may address the pool by name or by device number.
  if awk -v pool="$POOL" -v dev="$pool_dev" \
      '$3 == "thin" && ($4 == pool || $4 == dev) { found=1 } END { exit !found }' <<<"$table"; then
    log "removing engine ledger aenv-drive-ledger bound to $POOL"
    dmsetup remove aenv-drive-ledger >/dev/null 2>&1 || true
  fi
}

# Remove every drive mapping whose thin table still points at this run's pool.
# The ownership inventory covers normal scenarios; this sweep is what makes a
# killed server or a failed exhaustion profile recoverable, because a thin
# mapping holds the pool open and blocks `dmsetup remove $POOL`.
remove_pool_bound_mappings() {
  local name target pool_dev
  pool_dev=$(dmsetup info -c --noheadings -o major,minor "$POOL" 2>/dev/null | tr -d ' ' | tr ',' ':' || true)
  while IFS= read -r name; do
    [[ -n "$name" ]] || continue
    target=$(dmsetup table "$name" 2>/dev/null | awk '$3 == "thin" { print $4; exit }')
    [[ -n "$target" ]] || continue
    [[ "$target" == "$POOL" || ( -n "$pool_dev" && "$target" == "$pool_dev" ) ]] || continue
    if drive_dm_exists "$name-crypt"; then
      cryptsetup close "$name-crypt" >/dev/null 2>&1 ||
        dmsetup remove "$name-crypt" >/dev/null 2>&1 || true
    fi
    log "detaching drive mapping $name bound to $POOL"
    dmsetup remove "$name" >/dev/null 2>&1 || true
  done < <(dmsetup ls --noheadings 2>/dev/null |
    awk '$1 ~ /^aenv-drive-/ && $1 != "aenv-drive-ledger" { print $1 }')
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
  remove_pool_bound_mappings
  if dmsetup info "$POOL" >/dev/null 2>&1; then
    # Removing the pool destroys every thin volume in its metadata. If the
    # removal is refused (busy mapping), detach every remaining mapping bound
    # to this pool and retry once.
    if ! dmsetup remove "$POOL" >/dev/null 2>&1; then
      cleanup_owned_mappings
      remove_pool_bound_mappings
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
  # Our own ledger/mappings are stale once the pool is gone; a failed earlier
  # step leaves them behind, so sweep them here too.
  remove_stale_engine_mappings
  log "private thin pool removed: $POOL"
  return 0
}

# Terminate the runtime processes this run owns. `--keep-registry` leaves the
# loopback registry alone: scenarios restart the server mid-run and later cold
# boots still need the seeded image.
kill_our_processes() {
  local keep_registry=0 pid cmd
  [[ "${1:-}" == "--keep-registry" ]] && keep_registry=1
  case_pattern() {
    case "$1" in
      *firecracker*|*uvm-ublk*|*"$SERVER_BIN"*) return 0 ;;
      *"$REGISTRY_BIN"*) (( keep_registry == 0 )) && return 0 ;;
    esac
    return 1
  }
  for pid in $(our_process_pids); do
    [[ "$pid" == "$$" ]] && continue
    cmd=$(proc_cmdline "$pid")
    if case_pattern "$cmd"; then
      log "cleanup: terminating owned process pid=$pid"
      kill -TERM "$pid" 2>/dev/null || true
    fi
  done
  sleep 1
  for pid in $(our_process_pids); do
    [[ "$pid" == "$$" ]] && continue
    cmd=$(proc_cmdline "$pid")
    if case_pattern "$cmd"; then
      kill -KILL "$pid" 2>/dev/null || true
    fi
  done
}
