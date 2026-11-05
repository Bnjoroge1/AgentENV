#!/bin/sh
# sibling-test.sh - resume-side entropy/identity differential probe.
#
# Runs inside a guest (root) as the first command after resume and prints
# "KEY=value" lines. Run it in at least three siblings of one snapshot; a value
# that is identical across siblings is a cloned identity or entropy source.
#
# READ THIS BEFORE USING THE OUTPUT: the first-32-bytes and UUID rows are
# necessary but NOT sufficient. Siblings sit at different offsets of one CRNG
# stream because startup consumers advance it by different amounts, so those
# rows can DIFFER even when the CSPRNG state was cloned. The authoritative CRNG
# verdict is the offset-aware overlap search in stream-overlap.sh. Keep both:
# the small rows catch identity (machine-id, hostname, keys, boot_id) and the
# overlap test catches a cloned CRNG.
#
#   aenv exec <sandbox> sudo -n sh sibling-test.sh
set -u
echo "URANDOM32=$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')"
i=1
while [ "$i" -le 5 ]; do
    echo "UUID$i=$(cat /proc/sys/kernel/random/uuid 2>/dev/null || true)"
    i=$((i + 1))
done
echo "PY_SECRETS=$(python3 -c 'import secrets;print(secrets.token_hex(16))' 2>/dev/null || true)"
echo "OPENSSL=$(openssl rand -hex 16 2>/dev/null || true)"
echo "GETRANDOM=$(python3 -c 'import os;print(os.urandom(32).hex())' 2>/dev/null || true)"
echo "MACHINE_ID=$(cat /etc/machine-id 2>/dev/null || true)"
echo "DBUS_MACHINE_ID=$(cat /var/lib/dbus/machine-id 2>/dev/null || true)"
echo "HOSTNAME=$(cat /etc/hostname 2>/dev/null || true)"
echo "HOSTNAMECTL=$(hostnamectl --static 2>/dev/null || true)"
echo "BOOT_ID=$(cat /proc/sys/kernel/random/boot_id 2>/dev/null || true)"
# Per-clone reseal attestation written by guest/reseal-helper.c after a
# successful reseed. Emitted base64 so the host parses the JSON; an absent or
# unreadable file is an empty value and the pre-flight fails closed.
_attest=/run/aenv/reseal-status.json
if [ -r "$_attest" ]; then
    echo "RESEAL_ATTESTATION=$(base64 <"$_attest" | tr -d '\n')"
else
    echo "RESEAL_ATTESTATION="
fi
echo "RANDOM_SEED_SHA=$(sha256sum /var/lib/systemd/random-seed 2>/dev/null | awk '{print $1}' || true)"
echo "SSH_FPS=$(for k in /etc/ssh/ssh_host_*_key.pub; do [ -e "$k" ] && ssh-keygen -lf "$k" 2>/dev/null | awk '{print $2}'; done | tr '\n' ',')"
echo "ETH0_MAC=$(cat /sys/class/net/eth0/address 2>/dev/null || true)"
echo "ETH0_IPV4=$(ip -4 -br addr show eth0 2>/dev/null | awk '{print $3}' || true)"
echo "ETH0_IPV6=$(ip -6 -br addr show eth0 2>/dev/null | awk '{print $3}' || true)"
echo "DOCKER_ID=$(docker info -f '{{.ID}}' 2>/dev/null || echo docker-unavailable)"
echo "ENVD_PID=$(pgrep -x envd 2>/dev/null | head -1 || true)"
echo "UPTIME=$(cut -d' ' -f1 /proc/uptime 2>/dev/null || true)"
echo "WALL_UTC=$(date -u +%s.%N 2>/dev/null || true)"
