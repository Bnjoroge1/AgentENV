#!/usr/bin/env bash
# Generate src/bin/vsock_e2e_server.rs inside a BUILD COPY of the product tree.
#
#   gen.sh <product-source-dir>
#
# The generated binary is src/bin/server.rs with `main` renamed to `real_main`
# plus a tiny `main` that registers the e2e host services first. Nothing in the
# repository is edited; the file only exists in the extracted build tree.
set -Eeuo pipefail
SHIM_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
SRC="${1:?usage: gen.sh <product-source-dir>}"
SERVER_RS="$SRC/src/bin/server.rs"
OUT="$SRC/src/bin/vsock_e2e_server.rs"
[[ -f "$SERVER_RS" ]] || { echo "missing $SERVER_RS" >&2; exit 1; }
grep -q '^async fn main() -> anyhow::Result<()> {$' "$SERVER_RS" ||
  { echo "server.rs main signature changed; update server-shim/gen.sh" >&2; exit 1; }
{
  sed 's/^async fn main() -> anyhow::Result<()> {$/async fn real_main() -> anyhow::Result<()> {/' "$SERVER_RS"
  printf '\n// ---- vsock-e2e shim (generated; not part of the product) ----\n'
  printf 'mod e2e_services {\n'
  cat "$SHIM_DIR/e2e_services.rs"
  printf '}\n\n'
  printf 'fn main() -> anyhow::Result<()> {\n    e2e_services::register_e2e_services();\n    real_main()\n}\n'
} > "$OUT"
