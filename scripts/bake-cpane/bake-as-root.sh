#!/bin/bash
# Run one golden bake as root.
#
# The legacy CLI prepares /run/preloop-vm-staging and /run/preloop-vm-secrets,
# so an unprivileged account cannot bake. The sandbox service credential is read
# from the operator's aenv config and exported, never printed.
#
#   bake-as-root.sh SERIES REF@sha256:... ALIAS
set -u
[ "$(id -u)" = 0 ] || { echo "bake-as-root: must run as root" >&2; exit 2; }
series=${1:?series}
ref=${2:?image reference}
alias=${3:?alias}
cred=${AENV_CREDENTIALS:-$HOME/.config/aenv/credentials}
[ -r "$cred" ] || { echo "bake-as-root: cannot read $cred" >&2; exit 2; }
AENV_URL=$(sed -n 's/^url *= *"\(.*\)"/\1/p' "$cred")
AENV_API_KEY=$(sed -n 's/^api_key *= *"\(.*\)"/\1/p' "$cred")
[ -n "$AENV_URL" ] && [ -n "$AENV_API_KEY" ] || { echo "bake-as-root: credentials incomplete" >&2; exit 2; }
export AENV_URL AENV_API_KEY
export PRELOOP_BIN=${PRELOOP_BIN:-/home/bnjoroge/preloop-old/target/release/preloop}
export AENV_BAKE_KEEP_FAILED=1
exec /home/bnjoroge/bake-series.sh "$series" "$ref" "$alias"
