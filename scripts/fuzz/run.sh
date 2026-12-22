#!/usr/bin/env bash
# Differential test of the mezcalstone decoder: the same OP_RETURN scripts go
# through the canonical TypeScript `decipher` and through `mezcal-rs decipher`,
# and the verdicts must agree line for line.
#
#   scripts/fuzz/run.sh <path-to-canonical-mezcal-checkout> [seed ...]
#
# The canonical checkout must have its node_modules installed. The only
# accepted disagreement is an input on which the canonical decoder throws
# (a mint id past u32): mezcal-rs calls that a cenotaph instead of crashing.
set -euo pipefail
ts=$(cd "${1:?usage: run.sh <canonical-mezcal-checkout> [seed ...]}" && pwd); shift
here=$(cd "$(dirname "$0")" && pwd)
bin=${MEZCAL_RS_BIN:-$here/../../target/release/mezcal-rs}
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
# the canonical module validates its environment on import; none of it is used
export BTC_RPC_URL=http://x BTC_RPC_USERNAME=x BTC_RPC_PASSWORD=x DB_HOST=x DB_PORT=1 DB_USER=x DB_PASSWORD=x DB_NAME=x PREFETCH_BLOCKS=0 RPC_PORT=1

(cd "$ts" && node -e '
require("esbuild").build({ entryPoints: [process.argv[1]], outfile: process.argv[2], bundle: true, platform: "node",
  format: "cjs", logLevel: "error", alias: { "@": process.argv[3] + "/src" }, nodePaths: [process.argv[3] + "/node_modules"] })
' "$here/harness.ts" "$work/harness.js" "$ts")

fail=0
for seed in "${@:-1}"; do
  python3 "$here/gen.py" "$seed" > "$work/corpus.tsv"
  node "$work/harness.js" < "$work/corpus.tsv" > "$work/ts.out" 2>/dev/null
  "$bin" decipher < "$work/corpus.tsv" > "$work/rs.out"
  total=$(wc -l < "$work/corpus.tsv")
  throws=$(grep -c '^THROW' "$work/ts.out" || true)
  bad=$(paste "$work/ts.out" "$work/rs.out" | awk -F'\t' '$1 != $2 && !($1 ~ /^THROW block and tx must be valid u32/ && $2 == "C1")' | wc -l)
  echo "seed $seed: $total cases, $bad mismatches ($throws canonical crashes decoded as cenotaphs)"
  if [ "$bad" -ne 0 ]; then
    paste "$work/ts.out" "$work/rs.out" "$work/corpus.tsv" | awk -F'\t' '$1 != $2 && !($1 ~ /^THROW block and tx must be valid u32/ && $2 == "C1")' | head -5 | cut -c1-400
    fail=1
  fi
done
exit $fail
