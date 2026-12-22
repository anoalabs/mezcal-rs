#!/usr/bin/env bash
# Differential test of the state machine: synthetic chains go through the
# canonical TypeScript processBlock and through mezcal-rs, and the resulting
# indexes (mezcals, outputs, balances, events, addresses) must be identical.
#
#   scripts/fuzz/run-state.sh <path-to-canonical-mezcal-checkout> [first-seed] [count]
set -euo pipefail
ts=$(cd "${1:?usage: run-state.sh <canonical-mezcal-checkout> [first-seed] [count]}" && pwd)
first=${2:-1}; count=${3:-20}
here=$(cd "$(dirname "$0")" && pwd)
bin=${MEZCAL_RS_BIN:-$here/../../target/release/mezcal-rs}
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
export BTC_RPC_URL=http://x BTC_RPC_USERNAME=x BTC_RPC_PASSWORD=x DB_HOST=x DB_PORT=1 DB_USER=x DB_PASSWORD=x DB_NAME=x PREFETCH_BLOCKS=0 RPC_PORT=1

(cd "$ts" && node -e '
require("esbuild").build({ entryPoints: [process.argv[1]], outfile: process.argv[2], bundle: true, platform: "node",
  format: "cjs", logLevel: "error", alias: { "@": process.argv[3] + "/src" }, nodePaths: [process.argv[3] + "/node_modules"] })
' "$here/state-harness.ts" "$work/harness.js" "$ts")

fail=0; ok=0; skipped=0
for seed in $(seq "$first" $((first + count - 1))); do
  python3 "$here/gen-state.py" "$seed" > "$work/chain.json"
  node "$work/harness.js" "$work/chain.json" > "$work/ts.json"
  "$bin" simulate "$work/chain.json" "$work/db" > "$work/rs.json"
  verdict=$(python3 - "$work/ts.json" "$work/rs.json" <<'PY'
import json, sys
ts, rs = json.load(open(sys.argv[1])), json.load(open(sys.argv[2]))
if ts["crashed"]:
    print("SKIP canonical crashed: " + ts["crashed"]); sys.exit()
bad = []
for k in ("mezcals", "utxos", "balances", "events", "addresses", "transactions"):
    if ts[k] != rs[k]:
        a, b = ts[k], rs[k]
        i = next((i for i in range(min(len(a), len(b))) if a[i] != b[i]), min(len(a), len(b)))
        bad.append("%s differ at %d (of %d/%d):\n    ts: %s\n    rs: %s" % (k, i, len(a), len(b), json.dumps(a[i] if i < len(a) else None, ensure_ascii=False)[:420], json.dumps(b[i] if i < len(b) else None, ensure_ascii=False)[:420]))
print("OK %d mezcals, %d outputs, %d events" % (len(ts["mezcals"]), len(ts["utxos"]), len(ts["events"])) if not bad else "FAIL\n  " + "\n  ".join(bad))
PY
)
  case "$verdict" in
    OK*) ok=$((ok + 1));;
    SKIP*) skipped=$((skipped + 1)); echo "seed $seed: $verdict";;
    *) fail=$((fail + 1)); echo "seed $seed: $verdict";;
  esac
done
echo "$ok chains identical, $fail differing, $skipped skipped"
[ "$fail" -eq 0 ]
