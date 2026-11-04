#!/bin/sh
# guest-verify.sh - golden image verification contract.
#
# Runs INSIDE a guest booted from a baked golden (aenv sandbox or smolvm
# machine) and emits one line per check:
#
#   CHECK <name> PASS|FAIL|WARN - <detail>
#
# and a machine-readable verdict at the end:
#
#   VERIFY_RESULT fails=N warns=M
#
# Usage: start a throwaway sandbox from the candidate alias, upload this file,
# and run it as root:
#
#   aenv start <alias>
#   aenv upload <sandbox-id> scripts/bake-cpane/guest-verify.sh /tmp/guest-verify.sh
#   aenv exec <sandbox-id> -- sudo sh /tmp/guest-verify.sh | tee guest-verify.log
#
# (Guests baked with the sshd masks have no SSH daemon, so use the AgentENV API
# rather than scp/ssh.)
#
# Dependencies, all expected in the golden itself: docker (it unmasks and starts
# the masked docker.socket/docker.service), `sudo -u runner`, python3, a
# reachable network and registry (it pulls alpine:3.20), and systemd. It changes
# guest state (starts docker, pulls one image, creates and removes a network),
# so run it on a throwaway clone, never on a sandbox shared with a job.
#
# Exit status is nonzero iff fails != 0. The body is deliberately POSIX sh and
# self-contained (no adapter/smolvm/aenv logic) so it can be embedded verbatim
# into a `preloop golden verify` check stage later; the caller only supplies the
# exec mechanism.
set -u

FAILS=0
WARNS=0

# emit NAME STATUS DETAIL
emit() {
    printf 'CHECK %s %s - %s\n' "$1" "$2" "$3"
    case "$2" in
        FAIL) FAILS=$((FAILS + 1)) ;;
        WARN) WARNS=$((WARNS + 1)) ;;
    esac
}

have() { command -v "$1" >/dev/null 2>&1; }

printf 'GUEST_VERIFY start %s kernel=%s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$(uname -r)"

# ---------------------------------------------------------------- identity

check_machine_id() {
    _id=$(cat /etc/machine-id 2>/dev/null || true)
    if [ -z "$_id" ]; then
        emit identity.machine-id PASS "empty (regenerated per clone or empty in golden)"
    elif [ ${#_id} -eq 32 ] && printf '%s' "$_id" | grep -qE '^[0-9a-f]{32}$'; then
        case "$_id" in
            *cpane* | *preloop*) emit identity.machine-id FAIL "host marker in machine-id: $_id" ;;
            *) emit identity.machine-id PASS "32-hex id=$_id" ;;
        esac
    else
        emit identity.machine-id FAIL "malformed machine-id: '$_id'"
    fi
}

check_ssh_host_keys() {
    _keys=$(ls /etc/ssh/ssh_host_* 2>/dev/null || true)
    if [ -z "$_keys" ]; then
        emit identity.ssh-host-keys PASS "absent"
        return
    fi
    _boot=$(stat -c %Y /proc/1 2>/dev/null || echo 0)
    _bad=0
    for _k in $_keys; do
        _m=$(stat -c %Y "$_k" 2>/dev/null || echo 0)
        [ "$_m" -ge "$_boot" ] 2>/dev/null || _bad=1
    done
    if [ "$_bad" -eq 0 ]; then
        emit identity.ssh-host-keys PASS "present and generated at/after boot"
    else
        emit identity.ssh-host-keys WARN "present but older than boot; cannot prove per-clone regeneration"
    fi
}

check_hostname() {
    _hn=$(cat /etc/hostname 2>/dev/null || true)
    if [ -z "$_hn" ]; then
        emit identity.hostname FAIL "empty"
    else
        case "$_hn" in
            *cpane* | *localhost.localdomain* | *agentenv-github-x86*)
                emit identity.hostname FAIL "bake host name leaked: $_hn" ;;
            *) emit identity.hostname PASS "$_hn" ;;
        esac
    fi
}

check_etc_hosts() {
    if grep -qiE '(cpane|preloop|azure|walinuxagent|10\.0\.0\.38)' /etc/hosts 2>/dev/null; then
        _hits=$(grep -iE 'cpane|preloop|azure|walinuxagent|10\.0\.0\.38' /etc/hosts | tr '\n' ';')
        emit identity.hosts FAIL "bake-host/Azure lines: $_hits"
    else
        emit identity.hosts PASS "no bake-host/Azure lines"
    fi
}

check_etc_leak() {
    _leak=$(grep -rIl -E 'cpane|preloop' /etc 2>/dev/null | grep -vE '^/etc/(ssl|ca-certificates|alternatives|preloop-bake\.json)' | head -5 || true)
    if [ -n "$_leak" ]; then
        emit identity.etc-leak FAIL "bake strings in /etc: $(echo "$_leak" | tr '\n' ' ')"
    else
        emit identity.etc-leak PASS "no cpane/preloop strings in /etc"
    fi
}

check_masked_units() {
    _not=""
    for _u in docker.socket docker.service containerd.service \
        cloud-init.service cloud-init-local.service cloud-config.service cloud-final.service \
        cloud-init-hotplugd.socket cloud-init-hotplugd.service \
        walinuxagent.service nvmf-autoconnect.service chrony.service; do
        _exists=$(systemctl list-unit-files "$_u" --no-legend 2>/dev/null | awk 'NF{print $1}')
        [ -z "$_exists" ] && continue
        _st=$(systemctl is-enabled "$_u" 2>/dev/null || true)
        [ "$_st" = masked ] || _not="$_not$_u=$_st "
    done
    if [ -z "$_not" ]; then
        emit identity.masked-units PASS "all present masked units are masked"
    else
        emit identity.masked-units FAIL "not masked: $_not"
    fi
}

check_stray_mounts() {
    _stray=$(findmnt -rno TARGET 2>/dev/null | grep -E '^/(boot|boot/efi|mnt|media|run/media)(/|$)' || true)
    if [ -n "$_stray" ]; then
        emit identity.stray-mounts FAIL "$(echo "$_stray" | tr '\n' ' ')"
    else
        emit identity.stray-mounts PASS "none"
    fi
}

check_listeners() {
    _bad=""
    _soft=""
    for _l in $(ss -ltnH 2>/dev/null | awk '{print $4}'); do
        case "$_l" in
            127.* | \[::1\]:* | *:53) : ;;
            *:22 | *:2222) _bad="$_bad$_l " ;;
            *:49983) _soft="$_soft$_l " ;;
            *) _soft="$_soft$_l " ;;
        esac
    done
    if [ -z "$_bad" ]; then
        emit identity.listeners PASS "no sshd/bake listeners"
    else
        emit identity.listeners FAIL "bake listeners: $_bad"
    fi
    if [ -n "$_soft" ]; then
        emit identity.listeners-agent WARN "guest agent/other listeners: $_soft"
    fi
}

# ------------------------------------------------------------------ docker

check_snapshot_clean() {
    _n=$(docker images -q 2>/dev/null | wc -l | tr -d ' ')
    if [ "${_n:-0}" -eq 0 ]; then
        emit absence.docker-images PASS "no images in the captured golden"
    else
        emit absence.docker-images WARN "$_n image(s) present before any pull"
    fi
}

check_docker_daemon() {
    systemctl unmask docker.socket docker.service containerd.service >/dev/null 2>&1 || true
    systemctl start docker.socket docker.service >/dev/null 2>&1 || true
    _i=0
    while [ $_i -lt 30 ]; do
        docker info >/dev/null 2>&1 && break
        _i=$((_i + 1))
        sleep 1
    done
    if ! docker info >/dev/null 2>&1; then
        emit docker.daemon FAIL "docker did not become ready after unmask+start"
        return 1
    fi
    _drv=$(docker info --format '{{.Driver}}' 2>/dev/null)
    _cgrp=$(docker info --format '{{.CgroupDriver}}' 2>/dev/null)
    if [ "$_drv" = overlay2 ]; then
        emit docker.storage-driver PASS "overlay2"
    else
        emit docker.storage-driver FAIL "driver=$_drv (want overlay2)"
    fi
    if [ "$_cgrp" = systemd ]; then
        emit docker.cgroup-driver PASS "systemd"
    else
        emit docker.cgroup-driver FAIL "cgroup driver=$_cgrp (want systemd)"
    fi
    return 0
}

check_daemon_json() {
    if [ ! -r /etc/docker/daemon.json ]; then
        emit docker.daemon-json WARN "missing /etc/docker/daemon.json"
        return
    fi
    if python3 - <<'PY' >/dev/null 2>&1
import json
d = json.load(open("/etc/docker/daemon.json"))
raise SystemExit(0 if not d.get("dns") else 1)
PY
    then
        emit docker.daemon-json PASS "no dns pin"
    else
        emit docker.daemon-json FAIL "daemon.json pins dns (breaks /etc/hosts resolution)"
    fi
}

check_container_net() {
    if ! docker pull -q alpine:3.20 >/dev/null 2>&1; then
        emit docker.container-net WARN "could not pull alpine:3.20; container checks skipped"
        return 1
    fi
    if docker run --rm alpine:3.20 sh -c 'getent hosts github.com >/dev/null && wget -q -T 10 -O /dev/null https://api.github.com/zen' >/dev/null 2>&1; then
        emit docker.container-net PASS "container resolves github.com and reaches upstream"
    else
        emit docker.container-net FAIL "container cannot resolve/reach github.com"
    fi
    if sudo -u runner docker ps >/dev/null 2>&1; then
        emit docker.runner-access PASS "runner can docker ps"
    else
        emit docker.runner-access FAIL "runner cannot docker ps"
    fi
    return 0
}

check_user_bridge() {
    docker network create verify-net >/dev/null 2>&1 || { emit docker.user-bridge FAIL "could not create user-defined network"; return; }
    docker run -d --rm --name verify-peer --network verify-net alpine:3.20 sleep 120 >/dev/null 2>&1
    sleep 1
    _out=$(docker run --rm --network verify-net alpine:3.20 sh -c 'getent hosts verify-peer; getent hosts github.com; wget -q -T 10 -O /dev/null https://api.github.com/zen && echo NET_OK' 2>&1 || true)
    docker rm -f verify-peer >/dev/null 2>&1 || true
    docker network rm verify-net >/dev/null 2>&1 || true
    case "$_out" in
        *verify-peer*NET_OK*) emit docker.user-bridge PASS "peer name + external DNS + upstream in user bridge" ;;
        *) emit docker.user-bridge FAIL "user bridge resolution failed: $(echo "$_out" | tr '\n' ';')" ;;
    esac
}

check_cgroup_delegation() {
    _cg=$(docker run --rm alpine:3.20 sh -c 'cat /sys/fs/cgroup/cgroup.controllers 2>/dev/null' || true)
    if [ -n "$_cg" ]; then
        emit docker.cgroup-delegation WARN "controllers visible: $_cg"
    else
        emit docker.cgroup-delegation WARN "cgroup v2 controllers not visible in container"
    fi
}

# --------------------------------------------------------- runner workspace

check_runner_smoke() {
    # The redirect is the root shell's, so the log stays readable here even
    # though the probe itself runs as the unprivileged runner user.
    if { sudo -u runner bash -lc /usr/local/bin/runner-smoke; } >/tmp/runner-smoke.out 2>&1; then
        emit runner.smoke PASS "$(tail -1 /tmp/runner-smoke.out)"
    else
        emit runner.smoke FAIL "$(tail -2 /tmp/runner-smoke.out | tr '\n' ';')"
    fi
}

check_runner_sudo() {
    if sudo -u runner sudo -n true >/dev/null 2>&1; then
        emit runner.sudo PASS "passwordless sudo works"
    else
        emit runner.sudo FAIL "sudo -n failed for runner"
    fi
}

check_runner_workspace() {
    if sudo -u runner sh -c 'mkdir -p /home/runner/_work && echo ok > /home/runner/_work/.verify' >/dev/null 2>&1; then
        emit runner.workspace PASS "runner can write /home/runner/_work"
        sudo -u runner rm -f /home/runner/_work/.verify 2>/dev/null || true
    else
        emit runner.workspace FAIL "runner cannot write /home/runner/_work"
    fi
}

check_toolcache_env() {
    if grep -q 'AGENT_TOOLSDIRECTORY' /etc/environment 2>/dev/null && grep -q 'RUNNER_TOOL_CACHE' /etc/environment 2>/dev/null; then
        emit runner.toolcache-env PASS "AGENT_TOOLSDIRECTORY + RUNNER_TOOL_CACHE in /etc/environment"
    else
        emit runner.toolcache-env FAIL "toolcache env missing from /etc/environment"
    fi
}

check_toolcache_runs() {
    _node=$(find /opt/hostedtoolcache -maxdepth 6 -type f -path '*/bin/node' -perm -u+x 2>/dev/null | head -1)
    if [ -n "$_node" ] && sudo -u runner "$_node" --version >/dev/null 2>&1; then
        emit runner.toolcache-node PASS "$_node runs"
    else
        emit runner.toolcache-node WARN "no executable node found in toolcache"
    fi
    _py=$(find /opt/hostedtoolcache -maxdepth 6 -type f -path '*/bin/python3' -perm -u+x 2>/dev/null | head -1)
    if [ -n "$_py" ] && sudo -u runner "$_py" --version >/dev/null 2>&1; then
        emit runner.toolcache-python PASS "$_py runs"
    else
        emit runner.toolcache-python WARN "no executable python3 found in toolcache"
    fi
}

check_mount_target() {
    if [ -d /home/runner/actions-runner ] \
        && sudo -u runner test -w /home/runner/actions-runner \
        && [ "$(stat -c %U /home/runner/actions-runner)" = runner ]; then
        emit runner.mount-target PASS "/home/runner/actions-runner exists, runner-owned, writable"
    else
        emit runner.mount-target FAIL "/home/runner/actions-runner missing/not writable/not runner-owned"
    fi
}

# ---------------------------------------------------------------- network

check_resolve() {
    if getent hosts github.com >/dev/null 2>&1 && getent hosts api.github.com >/dev/null 2>&1; then
        emit network.resolve PASS "github.com + api.github.com resolve"
    else
        emit network.resolve FAIL "cannot resolve github.com/api.github.com"
    fi
}

check_https() {
    _code=$(curl -s -o /dev/null -w '%{http_code}' -m 15 https://github.com 2>/dev/null || echo 000)
    case "$_code" in
        2* | 3*) emit network.github PASS "https://github.com -> $_code" ;;
        *) emit network.github FAIL "https://github.com -> $_code" ;;
    esac
    _code=$(curl -s -o /dev/null -w '%{http_code}' -m 15 https://api.github.com/zen 2>/dev/null || echo 000)
    [ "$_code" = 200 ] && emit network.api PASS "api.github.com/zen -> 200" || emit network.api FAIL "api.github.com/zen -> $_code"
    _code=$(curl -s -o /dev/null -w '%{http_code}' -m 15 https://ghcr.io/v2/ 2>/dev/null || echo 000)
    case "$_code" in
        2* | 3* | 4*) emit network.ghcr PASS "ghcr.io -> $_code" ;;
        *) emit network.ghcr FAIL "ghcr.io -> $_code" ;;
    esac
}

check_mtu() {
    _mtu=$(cat /sys/class/net/eth0/mtu 2>/dev/null || true)
    [ "$_mtu" = 1500 ] && emit network.mtu PASS "eth0 MTU=1500" || emit network.mtu WARN "eth0 MTU=${_mtu:-unknown}"
}

check_clock() {
    _net=$(curl -s -I -m 10 https://github.com 2>/dev/null | sed -n 's/^[Dd]ate: //p' | head -1)
    if [ -z "$_net" ]; then
        emit network.clock WARN "could not read remote Date header"
        return
    fi
    _nr=$(date -d "$_net" +%s 2>/dev/null || echo 0)
    _now=$(date +%s)
    if [ "$_nr" -gt 0 ]; then
        _skew=$((_now - _nr))
        [ "$_skew" -lt 0 ] && _skew=$((-_skew))
        if [ "$_skew" -le 300 ]; then
            emit network.clock PASS "skew=${_skew}s"
        else
            emit network.clock WARN "clock skew=${_skew}s"
        fi
    else
        emit network.clock WARN "could not parse remote Date header"
    fi
}

# ----------------------------------------------------------------- system

check_tmp_mode() {
    _mode=$(stat -c %a /tmp 2>/dev/null)
    [ "$_mode" = 1777 ] && emit system.tmp PASS "mode 1777" || emit system.tmp FAIL "mode $_mode (want 1777)"
}

check_locale() {
    if locale -a 2>/dev/null | grep -qi '^en_US\.utf-\?8$'; then
        emit system.locale PASS "en_US.UTF-8 generated"
    else
        emit system.locale FAIL "en_US.UTF-8 not generated"
    fi
}

check_modules() {
    for _m in overlay br_netfilter iptable_nat; do
        if modprobe "$_m" >/dev/null 2>&1; then
            emit "system.modprobe-$_m" PASS "loads"
        else
            emit "system.modprobe-$_m" FAIL "modprobe failed"
        fi
    done
}

check_kvm() {
    if sudo -u runner sh -c 'exec 3<>/dev/kvm' >/dev/null 2>&1; then
        emit system.kvm PASS "runner can open /dev/kvm"
    else
        emit system.kvm FAIL "runner cannot open /dev/kvm"
    fi
}

check_rootfs_size() {
    _g=$(df -BG --output=size / 2>/dev/null | tail -1 | tr -dc '0-9')
    if [ "${_g:-0}" -ge 60 ]; then
        emit system.rootfs PASS "rootfs size ${_g}G"
    else
        emit system.rootfs FAIL "rootfs size ${_g:-?}G (want ~64G)"
    fi
}

check_udevd() {
    if systemctl is-active systemd-udevd >/dev/null 2>&1; then
        emit system.udevd PASS "systemd-udevd active"
    else
        emit system.udevd FAIL "systemd-udevd not active"
    fi
}

check_limits() {
    # shellcheck disable=SC3045  # dash supports `ulimit -n`; else fails to 0 below
    _n=$(ulimit -n)
    if [ "${_n:-0}" -ge 65536 ]; then
        emit system.nofile PASS "ulimit -n=$_n"
    else
        emit system.nofile WARN "ulimit -n=$_n"
    fi
    if timeout 60 apt-get update -qq >/dev/null 2>&1; then
        emit system.apt PASS "apt-get update works"
    else
        emit system.apt WARN "apt-get update failed"
    fi
}

# ---------------------------------------------------------------- absence

check_no_etc_preloop() {
    [ -e /etc/preloop ] && emit absence.etc-preloop FAIL "/etc/preloop present" || emit absence.etc-preloop PASS "absent"
}

check_no_tailscale() {
    if [ -e /var/lib/tailscale ] || [ -e /etc/tailscale ]; then
        emit absence.tailscale FAIL "tailscale state present"
    else
        emit absence.tailscale PASS "no tailscale state"
    fi
    _hits=$(find /etc /root /home/runner -maxdepth 4 \( -name '*tailscale*' -o -name '*webhook*secret*' -o -name 'app*.pem' \) 2>/dev/null | head -5)
    if [ -z "$_hits" ]; then
        emit absence.secrets PASS "no PEM/webhook/tailscale artifacts"
    else
        emit absence.secrets FAIL "$(echo "$_hits" | tr '\n' ' ')"
    fi
}

check_home_clean() {
    _hist=$(find /root /home/runner -maxdepth 2 \( -name '.bash_history' -o -name '.zsh_history' -o -name '.python_history' \) -size +0 2>/dev/null | head -5)
    [ -z "$_hist" ] && emit absence.shell-history PASS "no non-empty history in runner/root" || emit absence.shell-history WARN "$(echo "$_hist" | tr '\n' ' ')"
    _bake=$(find /root /home/runner -maxdepth 3 \( -name '*bake*' -o -name 'agentenv-*' -o -name 'preloop-*' \) 2>/dev/null | head -5)
    [ -z "$_bake" ] && emit absence.bake-artifacts PASS "none" || emit absence.bake-artifacts WARN "$(echo "$_bake" | tr '\n' ' ')"
    _users=$(awk -F: '$3>=1000 && $1!="runner" && $7!~/(nologin|false)/ {print $1}' /etc/passwd 2>/dev/null | head -5)
    [ -z "$_users" ] && emit absence.users PASS "no unexpected login users" || emit absence.users WARN "extra login users: $(echo "$_users" | tr '\n' ' ')"
}

check_no_build_cache() {
    _bc=$(docker system df 2>/dev/null | awk '/^Build Cache/{print $4}')
    case "$_bc" in
        "" | 0*) emit absence.docker-cache PASS "empty" ;;
        *) emit absence.docker-cache WARN "build cache $_bc" ;;
    esac
}

# -------------------------------------------------------------------- run

check_machine_id
check_ssh_host_keys
check_hostname
check_etc_hosts
check_etc_leak
check_masked_units
check_stray_mounts
check_listeners
check_snapshot_clean
if check_docker_daemon; then
    check_daemon_json
    if check_container_net; then
        check_user_bridge
        check_cgroup_delegation
    fi
fi
check_runner_smoke
check_runner_sudo
check_runner_workspace
check_toolcache_env
check_toolcache_runs
check_mount_target
check_resolve
check_https
check_mtu
check_clock
check_tmp_mode
check_locale
check_modules
check_kvm
check_rootfs_size
check_udevd
check_limits
check_no_etc_preloop
check_no_tailscale
check_home_clean
check_no_build_cache

printf 'VERIFY_RESULT fails=%s warns=%s\n' "$FAILS" "$WARNS"
[ "$FAILS" -eq 0 ]
