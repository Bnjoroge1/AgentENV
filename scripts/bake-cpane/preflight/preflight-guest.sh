#!/bin/sh
# preflight-guest.sh - in-guest half of the golden pre-flight checklist.
#
# Runs inside a resumed clone as root (uploaded by run-preflight.sh) and prints
# two line kinds:
#
#   CHECK <item> PASS|FAIL|WARN - <detail>
#   KV <name> <value>
#
# The CHECK lines are the guest-side verdicts for items 1-7, 8-14, 18, 19 and
# 22. Host-side items (16 memory scan, 20/21 sibling uniqueness, 23 latency,
# 24/25 fleet compatibility) are produced by run-preflight.sh. KV lines carry
# the measured evidence used to build the JSON provenance. The output never
# contains secret bytes: paths, sizes, key fingerprints and counts only.
#
#   aenv exec <sandbox> sudo -n sh preflight-guest.sh
#
# Keep this POSIX sh and free of bash-isms: Ubuntu runner images ship no
# guaranteed bash beyond /bin/sh.
set -u

emit() { printf 'CHECK %s %s - %s\n' "$1" "$2" "$(printf '%s' "$3" | tr '\n' ' ')"; }
kv() { printf 'KV %s %s\n' "$1" "$(printf '%s' "$2" | tr '\n' ' ')"; }
have() { command -v "$1" >/dev/null 2>&1; }
flat() { tr '\n' ',' | sed 's/,$//'; }
kv_count() { printf '%s' "$2" | awk -F, 'NF { print NF; next } { print 0 }'; }

# ---- measured identity ----------------------------------------------------
_mid="$(cat /etc/machine-id 2>/dev/null || true)"
_mid_bytes="$(stat -c %s /etc/machine-id 2>/dev/null || echo 0)"
kv machine_id "${_mid:-}"
kv machine_id_bytes "${_mid_bytes:-0}"
kv dbus_machine_id "$(cat /var/lib/dbus/machine-id 2>/dev/null || true)"
kv boot_id "$(cat /proc/sys/kernel/random/boot_id 2>/dev/null || true)"
kv hostname "$(cat /etc/hostname 2>/dev/null || true)"
kv eth0_mac "$(cat /sys/class/net/eth0/address 2>/dev/null || true)"
kv eth0_ipv4 "$(ip -4 -br addr show eth0 2>/dev/null | awk '{print $3}' || true)"
kv eth0_ipv6 "$(ip -6 -br addr show eth0 2>/dev/null | awk '{print $3}' || true)"
kv clocksource "$(cat /sys/devices/system/clocksource/clocksource0/current_clocksource 2>/dev/null || true)"
kv kernel_cmdline "$(tr ' ' ',' < /proc/cmdline 2>/dev/null || true)"
kv guest_epoch "$(date -u +%s.%N 2>/dev/null || true)"
kv uname "$(uname -r 2>/dev/null || true)"
kv guest_kernel_sha256 "$(sha256sum "/boot/vmlinuz-$(uname -r)" 2>/dev/null | awk '{print $1}' || true)"
kv long_lived_daemons "$(ps -eo comm --no-headers 2>/dev/null | sort -u | flat || true)"

# ---- 1. machine-id -------------------------------------------------------
if [ "${_mid_bytes:-0}" -eq 0 ]; then
    emit 1 PASS "/etc/machine-id absent or 0 bytes"
else
    emit 1 FAIL "/etc/machine-id has ${_mid_bytes} bytes"
fi
if [ -L /var/lib/dbus/machine-id ]; then
    kv dbus_machine_id_kind "symlink:$(readlink /var/lib/dbus/machine-id 2>/dev/null || true)"
elif [ -s /var/lib/dbus/machine-id ]; then
    kv dbus_machine_id_kind "file"
else
    kv dbus_machine_id_kind "absent"
fi

# ---- 2. ssh host keys ----------------------------------------------------
_ssh_keys="$(ls /etc/ssh/ssh_host_* 2>/dev/null | flat || true)"
kv ssh_host_key_files "$_ssh_keys"
if [ -z "$_ssh_keys" ]; then
    emit 2 PASS "no /etc/ssh/ssh_host_* files"
else
    emit 2 FAIL "baked ssh host key files ($(kv_count x "$_ssh_keys"))"
fi
_ssh_fps=""
for _pub in /etc/ssh/ssh_host_*_key.pub; do
    [ -e "$_pub" ] || continue
    _fp="$(ssh-keygen -lf "$_pub" 2>/dev/null | awk '{print $2}' || true)"
    [ -n "$_fp" ] && _ssh_fps="$_ssh_fps,$_fp"
done
_ssh_fps="${_ssh_fps#,}"
kv ssh_host_key_fingerprints "$_ssh_fps"
_ssh_enabled="$(systemctl is-enabled ssh 2>/dev/null || true)"
_ssh_socket="$(systemctl is-enabled ssh.socket 2>/dev/null || true)"
_ssh_active="$(systemctl is-active ssh 2>/dev/null || true)"
kv ssh_enabled "${_ssh_enabled:-unknown}"
kv ssh_socket_enabled "${_ssh_socket:-unknown}"
kv ssh_active "${_ssh_active:-unknown}"
if [ "$_ssh_enabled" = enabled ] || [ "$_ssh_enabled" = enabled-runtime ] \
    || [ "$_ssh_socket" = enabled ] || [ "$_ssh_socket" = enabled-runtime ]; then
    emit 2 FAIL "ssh service or socket is enabled (ssh=${_ssh_enabled:-?} socket=${_ssh_socket:-?})"
else
    emit 2 PASS "sshd unit state: ssh=${_ssh_enabled:-n/a}/${_ssh_active:-n/a} socket=${_ssh_socket:-n/a}"
fi

# ---- 3. random-seed ------------------------------------------------------
if [ -e /var/lib/systemd/random-seed ]; then
    _seed_bytes="$(stat -c %s /var/lib/systemd/random-seed 2>/dev/null || echo 0)"
    _seed_sha="$(sha256sum /var/lib/systemd/random-seed 2>/dev/null | awk '{print $1}' || true)"
    kv random_seed_bytes "$_seed_bytes"
    kv random_seed_sha256 "$_seed_sha"
    emit 3 FAIL "/var/lib/systemd/random-seed present (${_seed_bytes} bytes)"
else
    kv random_seed_bytes "0"
    kv random_seed_sha256 ""
    emit 3 PASS "no /var/lib/systemd/random-seed"
fi

# ---- 17. tenant data -----------------------------------------------------
_tenant=""
for _p in /home/runner/_work /home/runner/actions-runner/_work \
    /home/runner/actions-runner/_diag /home/runner/actions-runner/.runner \
    /var/lib/waagent /var/lib/tailscale /etc/tailscale; do
    if [ -d "$_p" ]; then
        [ -n "$(find "$_p" -mindepth 1 -print -quit 2>/dev/null || true)" ] && _tenant="$_tenant,$_p"
    elif [ -e "$_p" ]; then
        _tenant="$_tenant,$_p"
    fi
done
if [ -s /home/runner/.ssh/known_hosts ]; then
    _tenant="$_tenant,/home/runner/.ssh/known_hosts"
fi
kv tenant_paths "${_tenant#,}"
if [ -z "$_tenant" ]; then
    emit 17 PASS "no runner work/history, waagent, tailscale or known_hosts"
else
    emit 17 FAIL "tenant or enrollment residue:${_tenant#,}"
fi

# ---- 4. runner state -----------------------------------------------------
_runner=/home/runner/actions-runner
_runner_state=""
for _f in .runner .credentials .credentials_rsaparams .env; do
    [ -e "$_runner/$_f" ] && _runner_state="$_runner_state,$_runner/$_f"
done
_runner_state="${_runner_state#,}"
kv runner_state_paths "$_runner_state"
if [ -z "$_runner_state" ]; then
    emit 4 PASS "actions-runner unconfigured (no .runner/.credentials/.credentials_rsaparams/.env)"
else
    emit 4 FAIL "runner registration state: $_runner_state"
fi
_listener=""
if [ -x "$_runner/bin/Runner.Listener" ]; then
    _listener="$("$_runner/bin/Runner.Listener" --version 2>/dev/null | head -1 || true)"
    emit 4 NOTE "official actions-runner unpacked, Runner.Listener ${_listener:-version-unknown}"
fi
kv runner_listener_version "${_listener:-}"

# ---- 5. credentials anywhere --------------------------------------------
_cred=""
for _p in /root/.docker/config.json /home/runner/.docker/config.json \
    /root/.git-credentials /home/runner/.git-credentials \
    /root/.netrc /home/runner/.netrc /root/.config/gh /home/runner/.config/gh \
    /root/.aws /home/runner/.aws /root/.npmrc /home/runner/.npmrc \
    /root/.pypirc /home/runner/.pypirc /root/.cargo/credentials /home/runner/.cargo/credentials \
    /root/.m2/settings.xml /home/runner/.m2/settings.xml /var/lib/cloud /root/.gnupg \
    /home/ubuntu/.docker/config.json /home/ubuntu/.git-credentials /home/ubuntu/.netrc /home/ubuntu/.config/gh /home/ubuntu/.aws /home/ubuntu/.npmrc /home/ubuntu/.pypirc /home/ubuntu/.cargo/credentials /home/ubuntu/.m2/settings.xml \
    /var/lib/tailscale /etc/tailscale /var/lib/waagent; do
    [ -e "$_p" ] && _cred="$_cred,$_p"
done
_cred="${_cred#,}"
kv credential_store_paths "$_cred"

_hist="$(find /root /home/runner /home/ubuntu /srv -maxdepth 2 \
    \( -name '.bash_history' -o -name '.zsh_history' -o -name '.python_history' \) \
    -size +0 2>/dev/null | flat || true)"
kv history_paths "$_hist"

# Structured hits. Every file matched below is emitted once per matched class
# as `KV secret_hit <class> <sha256|-> <path>`. run_preflight.py suppresses a
# hit only when the image gate's content-pinned allowlist
# (scripts/secret-scan-allowlist.txt in gh-runner-images) names the same class,
# an anchored path and that exact sha256. Only matched files are hashed, and the
# emission is capped so a pathological image cannot make item 5 an unbounded
# hash walk; the overflow count fails closed on the host.
_hit_cap=512
_hits=0
_overflow=0
_scan_failed=0
_hit_dir="$(mktemp -d /tmp/aenv-secret-hits.XXXXXX 2>/dev/null || true)"
_cleanup_hits() { [ -n "${_hit_dir:-}" ] && rm -rf "$_hit_dir"; }
trap _cleanup_hits EXIT
[ -n "$_hit_dir" ] || _scan_failed=1
_sha_of() { sha256sum "$1" 2>/dev/null | awk 'NR == 1 { print $1 }'; }
_hit() { # class sha256 path
    if [ "$_hits" -ge "$_hit_cap" ]; then
        _overflow=$((_overflow + 1))
        return 0
    fi
    kv secret_hit "$1 $2 $3"
    _hits=$((_hits + 1))
}
_hit_path() { # class path; fixed-class file hit, hashed on demand
    if [ "$_hits" -ge "$_hit_cap" ]; then
        _overflow=$((_overflow + 1))
        return 0
    fi
    _hp="$(_sha_of "$2")"
    [ -n "$_hp" ] || _hp="-"
    _hit "$1" "$_hp" "$2"
}
_hit_file_classes() { # path; token and private-key classes found by the scans
    if [ "$_hits" -ge "$_hit_cap" ]; then
        _overflow=$((_overflow + 1))
        return 0
    fi
    _hc="$1"
    _hs="$(_sha_of "$_hc")"
    [ -n "$_hs" ] || _hs="-"
    if grep -qaE -- 'ghp_[A-Za-z0-9]{20,}|ghs_[A-Za-z0-9]{20,}|gho_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}' "$_hc" 2>/dev/null; then
        _hit github-token "$_hs" "$_hc"
    fi
    if grep -qaE -- 'AKIA[0-9A-Z]{16}|ASIA[0-9A-Z]{16}' "$_hc" 2>/dev/null; then
        _hit aws-access-key-id "$_hs" "$_hc"
    fi
    if grep -qaE -- 'eyJ[A-Za-z0-9_-]{20,}\.' "$_hc" 2>/dev/null; then
        _hit jwt-token "$_hs" "$_hc"
    fi
    if grep -qaE -- '-----BEGIN (OPENSSH |RSA |EC |DSA |ENCRYPTED )?PRIVATE KEY-----' "$_hc" 2>/dev/null; then
        _hit private-key "$_hs" "$_hc"
    fi
    if grep -qaE -- '"auths"[[:space:]]*:[[:space:]]*\{' "$_hc" 2>/dev/null; then
        _hit credential-store "$_hs" "$_hc"
    fi
}

_journal=""
_journal_pat='ghp_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|AKIA[0-9A-Z]{16}|BEGIN [A-Z ]*PRIVATE KEY'
if [ ! -d /var/log/journal ]; then
    _scan_failed=1
    _journal="missing:/var/log/journal"
elif [ -z "$_hit_dir" ]; then
    _scan_failed=1
    _journal="missing:hit-workdir"
elif ! have timeout || ! have nice; then
    _scan_failed=1
    _journal="missing:timeout-or-nice"
else
    timeout 30 nice -n 19 grep -rlIE "$_journal_pat" /var/log/journal >"$_hit_dir/journal" 2>/dev/null
    _jrc=$?
    case "$_jrc" in
        0) _journal="$(head -3 "$_hit_dir/journal" | flat)" ;;
        1) _journal="" ;;
        124) _scan_failed=1; _journal="timeout" ;;
        *) _scan_failed=1; _journal="error:$_jrc" ;;
    esac
fi
kv journal_hit_paths "$_journal"
if [ -n "$_hit_dir" ] && [ -s "$_hit_dir/journal" ]; then
    while IFS= read -r _f; do
        _hit_file_classes "$_f"
    done <"$_hit_dir/journal"
fi

# A credential store that is a regular file can be pinned by content; a
# directory (/root/.aws, /root/.gnupg, /var/lib/cloud) cannot, so it carries "-"
# and is never suppressible.
_ifs=$IFS; IFS=,
for _f in $_cred; do
    [ -n "$_f" ] || continue
    if [ -f "$_f" ]; then
        _hit_path credential-store "$_f"
    else
        _hit credential-store - "$_f"
    fi
done
IFS=$_ifs

# Private key material in the places an image bake can leak it. The scan stops
# at those roots; /usr is excluded on purpose because libgnutls/libunistring
# carry test-vector PEM text that is not a credential (see the memory-scan
# allowlist for the same lesson).
_pk=""
for _root in /etc/ssh /etc/ssl/private /root/.ssh /home/runner/.ssh /home/ubuntu/.ssh /srv/.ssh; do
    [ -d "$_root" ] || continue
    _found="$(find "$_root" -maxdepth 3 -type f 2>/dev/null | while IFS= read -r _f; do
        if head -c 4000 "$_f" 2>/dev/null | grep -qE -- '-----BEGIN (OPENSSH |RSA |EC |DSA |ENCRYPTED )?PRIVATE KEY-----'; then
            printf '%s,' "$_f"
        fi
    done)"
    _pk="$_pk$_found"
done
# snakeoil and the .NET development certificate are separate known offenders.
[ -e /etc/ssl/private/ssl-cert-snakeoil.key ] && _pk="${_pk}/etc/ssl/private/ssl-cert-snakeoil.key,"
_pk="$(printf '%s' "$_pk" | tr ',' '\n' | sed '/^$/d' | sort -u | flat)"
_pfx="$(find /root/.dotnet /home/runner/.dotnet /home/ubuntu/.dotnet -type f -name '*.pfx' 2>/dev/null | head -8 | flat || true)"
kv private_key_files "${_pk%,}"
_ifs=$IFS; IFS=,
for _f in $_pk; do
    [ -n "$_f" ] || continue
    _hit_path private-key "$_f"
done
IFS=$_ifs
kv dotnet_pfx_paths "$_pfx"
_pfx_sha=""
_ifs=$IFS; IFS=,
for _f in $_pfx; do
    _s="$(_sha_of "$_f")"
    _pfx_sha="$_pfx_sha,$_s"
    if [ -n "$_s" ]; then
        _hit pkcs12-private-key "$_s" "$_f"
    else
        _hit pkcs12-private-key - "$_f"
    fi
done
IFS=$_ifs
kv dotnet_pfx_sha256 "${_pfx_sha#,}"
kv snakeoil_cert_fingerprint "$(openssl x509 -in /etc/ssl/certs/ssl-cert-snakeoil.pem -noout -fingerprint -sha256 2>/dev/null | sed 's/^.*=//' || true)"

_pat='ghp_[A-Za-z0-9]{20,}|ghs_[A-Za-z0-9]{20,}|gho_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|AKIA[0-9A-Z]{16}|ASIA[0-9A-Z]{16}|eyJ[A-Za-z0-9_-]{20,}\.|"auths"[[:space:]]*:[[:space:]]*\{'
_scan=""
_roots=""
for _r in /etc /root /home/runner /home/ubuntu /srv /var/lib /usr/local /opt; do
    [ -d "$_r" ] && _roots="$_roots $_r"
done
if [ -z "$_roots" ]; then
    _scan_failed=1
    _scan="no-scan-roots"
elif [ -z "$_hit_dir" ]; then
    _scan_failed=1
    _scan="missing:hit-workdir"
elif ! have timeout || ! have nice; then
    _scan_failed=1
    _scan="missing:timeout-or-nice"
elif have ionice; then
    # shellcheck disable=SC2086 # the root list is intentionally word-split
    timeout 1800 nice -n 19 ionice -c 3 grep -rlIE --exclude-dir=hostedtoolcache --exclude-dir=node_modules --exclude-dir=objects --exclude-dir=site-packages --exclude-dir=dist-packages --exclude-dir=.local --exclude-dir=.cache \
        --exclude-dir=overlay2 --exclude-dir=containerd --exclude-dir=volumes --exclude-dir=apt --exclude-dir=dpkg --exclude-dir=snapd \
        --exclude-dir=examples --exclude-dir=aws-cli --exclude-dir=gems --exclude-dir=doc --exclude-dir=docs \
        --exclude='*.rst' --exclude='*.md' --exclude='README*' "$_pat" \
        $_roots >"$_hit_dir/token" 2>/dev/null
    _src=$?
    case "$_src" in
        0) _scan="$(head -8 "$_hit_dir/token" | flat)" ;;
        1) _scan="" ;;
        124) _scan_failed=1; _scan="timeout" ;;
        *) _scan_failed=1; _scan="error:$_src" ;;
    esac
else
    # shellcheck disable=SC2086 # the root list is intentionally word-split
    timeout 1800 nice -n 19 grep -rlIE --exclude-dir=hostedtoolcache --exclude-dir=node_modules --exclude-dir=objects --exclude-dir=site-packages --exclude-dir=dist-packages --exclude-dir=.local --exclude-dir=.cache \
        --exclude-dir=overlay2 --exclude-dir=containerd --exclude-dir=volumes --exclude-dir=apt --exclude-dir=dpkg --exclude-dir=snapd \
        --exclude-dir=examples --exclude-dir=aws-cli --exclude-dir=gems --exclude-dir=doc --exclude-dir=docs \
        --exclude='*.rst' --exclude='*.md' --exclude='README*' "$_pat" \
        $_roots >"$_hit_dir/token" 2>/dev/null
    _src=$?
    case "$_src" in
        0) _scan="$(head -8 "$_hit_dir/token" | flat)" ;;
        1) _scan="" ;;
        124) _scan_failed=1; _scan="timeout" ;;
        *) _scan_failed=1; _scan="error:$_src" ;;
    esac
fi
kv token_scan_paths "$_scan"
if [ -n "$_hit_dir" ] && [ -s "$_hit_dir/token" ]; then
    while IFS= read -r _f; do
        _hit_file_classes "$_f"
    done <"$_hit_dir/token"
fi
kv secret_hit_total "$_hits"
kv secret_hit_overflow "$_overflow"
kv secret_scan_failed "$_scan_failed"
_cleanup_hits

if [ "$_scan_failed" -ne 0 ] || [ "$_overflow" -ne 0 ] || [ -n "$_pk" ] || [ -n "$_pfx" ] || [ -n "$_cred" ] || [ -n "$_hist" ] || [ -n "$_journal" ] || [ -n "$_scan" ]; then
    emit 5 FAIL "credential or private-key material present or secret scan did not complete (failed=$_scan_failed hits=$_hits overflow=$_overflow keys=$(printf '%s' "$_pk" | flat), pfx=$(printf '%s' "$_pfx" | flat), stores=$(printf '%s' "$_cred" | flat), history=$(printf '%s' "$_hist" | flat), journal=$(printf '%s' "$_journal" | flat), tokens=$(printf '%s' "$_scan" | flat))"
else
    emit 5 PASS "no credential stores, history, journald hits, private keys or token files; all scans completed"
fi

# ---- 6. hostname / network residue --------------------------------------
_hn="$(cat /etc/hostname 2>/dev/null || true)"
case "$_hn" in
    "" | *cpane* | *preloop* | *azure* | *cloudapp*) emit 6 FAIL "hostname '$_hn'" ;;
    *) emit 6 PASS "hostname '$_hn' (generic)" ;;
esac
_net=""
[ -e /etc/udev/rules.d/70-persistent-net.rules ] && _net="$_net,udev-persistent-net"
_persist="$(find /etc/udev/rules.d -maxdepth 1 -name '*persistent-net*' -print -quit 2>/dev/null || true)"
[ -n "$_persist" ] && _net="$_net,udev-persistent-net-any"
if [ -d /etc/netplan ] && [ -n "$(find /etc/netplan -type f -print -quit 2>/dev/null || true)" ]; then
    _net="$_net,netplan-dir"
fi
_lease="$(find /var/lib/dhcp /var/lib/NetworkManager -maxdepth 1 \( -name '*.leases' -o -name '*.lease' \) -print -quit 2>/dev/null || true)"
[ -n "$_lease" ] && _net="$_net,dhcp-lease"
kv network_residue "${_net#,}"
if [ -z "$_net" ]; then
    emit 6 PASS "no persistent-net/udev/netplan/dhcp residue"
else
    emit 6 FAIL "network residue:${_net#,}"
fi

# ---- 7. tmp / apt / swap -------------------------------------------------
_tmp="$(find /tmp -mindepth 1 -maxdepth 1 ! -name 'systemd-private-*' -printf '%f\n' 2>/dev/null | flat || true)"
kv tmp_residue "$_tmp"
if [ -z "$_tmp" ]; then
    emit 7 PASS "/tmp empty apart from systemd-private-*"
else
    emit 7 WARN "/tmp content: $_tmp"
fi
_apt="$(find /var/cache/apt/archives -name '*.deb' 2>/dev/null | wc -l | tr -d ' ')"
kv apt_archive_debs "${_apt:-0}"
[ "${_apt:-0}" = 0 ] && emit 7 PASS "apt archive cache empty" || emit 7 WARN "$_apt .deb files in /var/cache/apt/archives"
_sw="$(swapon --show=NAME --noheadings 2>/dev/null | tr '\n' ' ' | sed 's/[[:space:]]*$//' || true)"
kv swap_devices "$_sw"
[ -z "$_sw" ] && emit 7 PASS "no active swap" || emit 7 WARN "swap active: $_sw"
_swapimg="$(ls /swapfile /swap.img 2>/dev/null | flat || true)"
kv swap_images "$_swapimg"
[ -n "$_swapimg" ] && emit 7 NOTE "swap image present on disk: $_swapimg"

# ---- 8. kernel VMGenID / ACPI -------------------------------------------
_cfg=""
if [ -r /proc/config.gz ]; then
    _cfg="$(zcat /proc/config.gz 2>/dev/null || true)"
elif [ -r "/boot/config-$(uname -r)" ]; then
    _cfg="$(cat "/boot/config-$(uname -r)" 2>/dev/null || true)"
fi
_cfg_lines="$(printf '%s\n' "$_cfg" | grep -E '^(CONFIG_VMGENID|CONFIG_ACPI|CONFIG_HW_RANDOM|CONFIG_HW_RANDOM_VIRTIO)=' | flat || true)"
kv kernel_config "$_cfg_lines"
_vmgenid="$(printf '%s\n' "$_cfg" | grep -E '^CONFIG_VMGENID=' | head -1 || true)"
_acpi_off="$(printf '%s\n' "$_cfg" | grep -E '^# CONFIG_ACPI is not set' | head -1 || true)"
_acpi_on="$(printf '%s\n' "$_cfg" | grep -E '^CONFIG_ACPI=' | head -1 || true)"
if [ -n "$_vmgenid" ] && [ -z "$_acpi_off" ] && [ -n "$_acpi_on" ]; then
    emit 8 PASS "kernel $(uname -r): ${_vmgenid} ${_acpi_on}"
elif [ -n "$_vmgenid" ] && [ -n "$_acpi_off" ]; then
    emit 8 FAIL "kernel $(uname -r): CONFIG_VMGENID=y but CONFIG_ACPI is not set (VMGenID cannot bind)"
else
    emit 8 FAIL "kernel $(uname -r): config=${_cfg_lines:-unreadable}"
fi

# ---- 9. dmesg VMGenID probe ---------------------------------------------
_dm="$(dmesg 2>/dev/null | grep -iE 'vmgenid' | tail -3 | tr '\n' '|' || true)"
kv dmesg_vmgenid "$_dm"
_sys="$(ls -d /sys/devices/platform/vmgen* /sys/bus/acpi/devices/vmgen* /sys/bus/acpi/devices/VMGEN* 2>/dev/null | flat || true)"
kv vmgenid_sysfs "$_sys"
_dm_probe="$(printf '%s' "$_dm" | grep -iE 'vmgenid.*(probed|registered|initialized|driver|device)' || true)"
if [ -n "$_sys" ] || [ -n "$_dm_probe" ]; then
    emit 9 PASS "vmgenid evidence: dmesg=${_dm_probe:-none} sysfs=${_sys:-none}"
else
    emit 9 FAIL "no positive VMGenID probe in dmesg and no VMGenID sysfs device"
fi
_dr="$(dmesg 2>/dev/null | grep -iE 'crng|random: ' | tail -3 | tr '\n' '|' || true)"
kv dmesg_random "$_dr"
_dreseed="$(dmesg 2>/dev/null | grep -iE 'crng reseeded|reseeded due to' | tail -3 | tr '\n' '|' || true)"
kv dmesg_reseed "$_dreseed"

# ---- 10. CPU RNG ---------------------------------------------------------
_cpu="$(grep -o -w -E 'rdrand|rdseed' /proc/cpuinfo 2>/dev/null | sort -u | flat || true)"
kv cpu_rng "$_cpu"
[ -n "$_cpu" ] && emit 10 PASS "cpuinfo: $_cpu" || emit 10 FAIL "no rdrand/rdseed in /proc/cpuinfo"

# ---- 11. virtio-rng ------------------------------------------------------
_rng_cur="$(cat /sys/class/misc/hw_random/rng_current 2>/dev/null || true)"
_rng_avail="$(cat /sys/class/misc/hw_random/rng_available 2>/dev/null | flat || true)"
kv rng_current "$_rng_cur"
kv rng_available "$_rng_avail"
_hwrng="absent"
if [ -e /dev/hwrng ]; then
    _hwrng="present:$(stat -c '%F %s' /dev/hwrng 2>/dev/null || echo unknown)"
fi
kv hwrng_device "$_hwrng"
if [ -n "$_rng_cur" ] && [ "$_rng_cur" != none ]; then
    emit 11 PASS "rng_current=$_rng_cur rng_available=[$_rng_avail] hwrng=$_hwrng"
else
    emit 11 WARN "no entropy source attached (rng_current=${_rng_cur:-none} rng_available=[$_rng_avail] hwrng=$_hwrng); virtio-rng policy undecided"
fi

# ---- 12. clocksource / clock --------------------------------------------
_cs="$(cat /sys/devices/system/clocksource/clocksource0/current_clocksource 2>/dev/null || true)"
_kvm="$(grep -o 'clocksource=[^ ]*' /proc/cmdline 2>/dev/null || true)"
kv clocksource_boot_arg "${_kvm:-}"
if [ "$_cs" = kvm-clock ]; then
    emit 12 PASS "current_clocksource=kvm-clock (cmdline: ${_kvm:-not set})"
else
    emit 12 FAIL "current_clocksource=${_cs:-unknown} (cmdline: ${_kvm:-not set})"
fi
emit 12 NOTE "guest epoch=$(date -u +%s.%N 2>/dev/null || echo unknown)"

# ---- 13. versions --------------------------------------------------------
_bake="$(cat /etc/preloop-bake.json 2>/dev/null | tr '\n' ' ' || true)"
kv preloop_bake_json "$_bake"
kv envd_sha256 "$(sha256sum /agentenv/envd 2>/dev/null | cut -c1-16 || true)"
kv pivot_init_sha256 "$(sha256sum /agentenv/pivot-init 2>/dev/null | cut -c1-16 || true)"
kv docker_version "$(docker --version 2>/dev/null || true)"
kv python_version "$(python3 --version 2>&1 || true)"
kv node_version "$(node --version 2>/dev/null || true)"
kv npm_version "$(npm --version 2>/dev/null || true)"
kv git_version "$(git --version 2>/dev/null || true)"
if [ -n "$_bake" ]; then
    emit 13 PASS "bake metadata present; uname=$(uname -r)"
else
    emit 13 FAIL "no /etc/preloop-bake.json; versions cannot be recorded"
fi

# ---- 14. snapshot-time systemd state ------------------------------------
_st="$(systemctl is-system-running 2>/dev/null || true)"
_ut="$(cut -d' ' -f1 /proc/uptime 2>/dev/null || echo 0)"
kv systemd_state "${_st:-unknown}"
kv uptime_seconds "${_ut:-0}"
if [ "$_st" = running ] && awk -v u="${_ut:-0}" 'BEGIN { exit !(u >= 30) }'; then
    emit 14 PASS "systemd state=running uptime=${_ut}s (snapshot captured at >=30 s settled)"
else
    emit 14 FAIL "systemd state=${_st:-unknown} uptime=${_ut}s (needs running and >=30 s)"
fi

# ---- 15. no builder credentials in the snapshot VM ----------------------
_builder=""
for _p in /root/.aenv /etc/aenv /home/runner/.aenv; do
    [ -e "$_p" ] && _builder="$_builder,$_p"
done
if ls -d /tmp/agentenv-* >/dev/null 2>&1; then
    _builder="$_builder,tmp-bake-dir"
fi
# An aenv API key or a preloop runner token in a live process environment means
# the bake leaked a host credential into the snapshot.
_envhits=""
if [ -r /proc/1/environ ]; then
    _envhits="$(grep -lE 'AENV_API_KEY|PRELOOP_RUNNER_TOKEN|GITHUB_TOKEN=' /proc/[0-9]*/environ 2>/dev/null | head -5 | flat || true)"
else
    _builder="$_builder,proc-environ-unreadable"
fi
kv builder_credential_hits "${_builder#,}"
kv builder_process_env_hits "$_envhits"
if [ -n "$_envhits" ]; then
    emit 15 FAIL "process environment contains builder credentials: $_envhits"
elif [ -n "$_builder" ]; then
    emit 15 FAIL "builder-path residue:${_builder#,}"
else
    emit 15 PASS "no builder credential files or process environment"
fi

# ---- 18. connections / processes / containers ---------------------------
_listeners="$(ss -ltnp 2>/dev/null | awk 'NR>1 {print $4}' | flat || true)"
_est="$(ss -tnp 2>/dev/null | awk 'NR>1 && $1=="ESTAB"' | wc -l | tr -d ' ' || true)"
_procs="$(ps -eo comm --no-headers 2>/dev/null | sort | uniq -c | sort -rn | head -8 | tr '\n' ';' || true)"
_dps="$(docker ps -a --format '{{.ID}} {{.Status}}' 2>/dev/null | head -5 | tr '\n' ';' || true)"
kv listeners "$_listeners"
kv established_connections "${_est:-0}"
kv top_processes "$_procs"
kv docker_ps "$_dps"
_ssh_units=""
for _u in ssh.service ssh.socket sshd.service; do
    _en="$(systemctl is-enabled "$_u" 2>/dev/null || true)"
    _ac="$(systemctl is-active "$_u" 2>/dev/null || true)"
    [ -n "$_en$_ac" ] && _ssh_units="$_ssh_units,$_u(enabled=${_en:-unknown},active=${_ac:-unknown})"
done
_ssh_units="${_ssh_units#,}"
kv ssh_unit_states "$_ssh_units"
emit 18 WARN "listeners=[$_listeners] established=${_est:-0} docker_ps=${_dps:-docker-unavailable} ssh_units=[${_ssh_units:-none}]"
case "$_ssh_units" in
    *masked*) emit 18 WARN "ssh unit is masked; the golden must be disabled, inactive and not masked so a clone can start ssh" ;;
esac
case "$_ssh_units" in
    *active=active*) emit 18 WARN "ssh unit is active at capture; expected inactive" ;;
esac
case "$_ssh_units" in
    *enabled=enabled*|*enabled=static*)
        emit 18 WARN "ssh unit is enabled; expected stopped and disabled (not masked)" ;;
esac

# ---- 19. docker health / baked images -----------------------------------
_docker_info="$(timeout 15 docker info --format '{{.Driver}} {{.CgroupDriver}} {{.ServerVersion}}' 2>/dev/null || true)"
_docker_driver="$(timeout 15 docker info --format '{{.Driver}}' 2>/dev/null || true)"
_docker_images="$(timeout 15 docker images --format '{{.Repository}}:{{.Tag}}' 2>/dev/null | wc -l | tr -d ' ' || true)"
_docker_containers="$(timeout 15 docker ps -a -q 2>/dev/null | wc -l | tr -d ' ' || true)"
_docker_svc="$(systemctl is-active docker 2>/dev/null || true)"
_docker_sock="$(systemctl is-active docker.socket 2>/dev/null || true)"
_docker_enabled="$(systemctl is-enabled docker 2>/dev/null || true)"
kv docker_info "$_docker_info"
kv docker_driver "${_docker_driver:-unknown}"
kv docker_image_count "${_docker_images:-0}"
kv docker_container_count "${_docker_containers:-0}"
kv docker_service_state "${_docker_svc:-unknown}"
kv docker_socket_state "${_docker_sock:-unknown}"
kv docker_enabled "${_docker_enabled:-unknown}"
if [ -n "$_docker_info" ] && [ "$_docker_driver" = overlay2 ] && [ "${_docker_images:-0}" -gt 0 ] && [ "${_docker_containers:-0}" = 0 ]; then
    emit 19 PASS "docker info: $_docker_info; images=${_docker_images}; containers=0"
elif [ -n "$_docker_info" ]; then
    emit 19 FAIL "docker answered but is not a clean captured parent (driver=${_docker_driver:-unknown}, images=${_docker_images:-0}, containers=${_docker_containers:-0})"
else
    emit 19 FAIL "docker daemon did not answer at capture (service=${_docker_svc:-unknown}, socket=${_docker_sock:-unknown}, enabled=${_docker_enabled:-unknown}); the parent must run dockerd"
fi

# ---- 22. clock -----------------------------------------------------------
emit 22 NOTE "guest epoch=$(date -u +%s.%N 2>/dev/null || echo unknown)"
printf 'PREFLIGHT_END\n'
