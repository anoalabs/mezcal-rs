#!/usr/bin/env bash
# Compare a canonical export (scripts/dump-canonical.sh) with a mezcal-rs
# export (mezcal-rs dump), table by table.
#
#   scripts/compare.sh <canonical-dir> <mezcal-rs-dir> [--partial]
#
# Two orderings are normalised before comparing, because the canonical index
# does not define them:
#
#   * the order of the balances inside one output. The canonical indexer reads
#     them back with an unordered SELECT, so the order it carries forward is
#     whichever index Postgres happened to scan;
#   * as a consequence, the order of the events of one transaction. Events
#     stay grouped per transaction and transactions stay in chain order; only
#     the lines within one transaction are sorted.
#
# The strict (un-normalised) result is printed as well, for information.
#
# One divergence is expected and reported separately rather than as a failure:
# the `from` address of events of the canonical bulk sync (blocks 898750 to
# 906400), which upstream derived from its ten-block prefetch batches and
# mezcal-rs derives block by block (see src/index/sender.rs). Everything else
# about those events must still match. The canonical table can also hold
# duplicate transaction rows from crash-replays; those are folded.
#
# --partial: the mezcal-rs side was synced to a height below the canonical
# snapshot, so cumulative tables (mezcal totals, balances) are skipped.
set -euo pipefail
canon=${1:?usage: compare.sh <canonical-dir> <mezcal-rs-dir> [--partial]}
rs=${2:?usage: compare.sh <canonical-dir> <mezcal-rs-dir> [--partial]}
partial=${3:-}
export LC_ALL=C
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# balances column (8) of utxos.tsv sorted by mezcal id
norm_utxos() {
  awk -F'\t' 'BEGIN { OFS = "\t" } {
    n = split($8, parts, ",")
    for (i = 1; i <= n; i++) for (j = i + 1; j <= n; j++) if (parts[j] < parts[i]) { t = parts[i]; parts[i] = parts[j]; parts[j] = t }
    s = ""
    for (i = 1; i <= n; i++) s = s (i > 1 ? "," : "") parts[i]
    $8 = s; print
  }' "$1"
}

# events sorted within each run of lines that share a transaction
norm_events() {
  awk -F'\t' '{ if ($3 != last) { group++; last = $3 } printf "%09d\t%s\n", group, $0 }' "$1" | sort | cut -f2-
}

status=0
check() { # name, canonical file, rs file
  local n
  n=$(diff "$2" "$3" | grep -c '^[<>]' || true)
  if [ "$n" -eq 0 ]; then
    printf '  %-28s identical (%s rows)\n' "$1" "$(wc -l < "$2")"
  else
    printf '  %-28s %s differing lines (canonical %s rows, mezcal-rs %s rows)\n' "$1" "$n" "$(wc -l < "$2")" "$(wc -l < "$3")"
    { diff "$2" "$3" || true; } | grep "^[<>]" | head -6 | cut -c1-230 | sed "s/^/      /" || true
    status=1
  fi
}

echo "canonical height: $(cat "$canon/height")   mezcal-rs height: $(cat "$rs/height")"
echo "must match:"
norm_utxos "$canon/utxos.tsv" > "$tmp/c.utxos"; norm_utxos "$rs/utxos.tsv" > "$tmp/r.utxos"
norm_events "$canon/events.tsv" > "$tmp/c.events"; norm_events "$rs/events.tsv" > "$tmp/r.events"
# events without the sender column (6)
cut -f1-5,7 "$canon/events.tsv" > "$tmp/c.ev"; cut -f1-5,7 "$rs/events.tsv" > "$tmp/r.ev"
norm_events "$tmp/c.ev" > "$tmp/c.events.nofrom"; norm_events "$tmp/r.ev" > "$tmp/r.events.nofrom"
sort -u "$canon/transactions.tsv" > "$tmp/c.txs"; sort -u "$rs/transactions.tsv" > "$tmp/r.txs"
check "outputs" "$tmp/c.utxos" "$tmp/r.utxos"
check "events (all but sender)" "$tmp/c.events.nofrom" "$tmp/r.events.nofrom"
check "processed transactions" "$tmp/c.txs" "$tmp/r.txs"
if [ "$partial" != "--partial" ]; then
  # mezcals without the deployer column (18), which is a sender too
  cut -f1-17,19 "$canon/mezcals.tsv" > "$tmp/c.mez"; cut -f1-17,19 "$rs/mezcals.tsv" > "$tmp/r.mez"
  check "mezcals (all but deployer)" "$tmp/c.mez" "$tmp/r.mez"
  check "balances" "$canon/balances.tsv" "$rs/balances.tsv"
fi
sort "$canon/addresses.tsv" > "$tmp/c.addr"; sort "$rs/addresses.tsv" > "$tmp/r.addr"

echo "sender attribution (expected to differ only inside the canonical bulk sync):"
paste "$tmp/c.events" "$tmp/r.events" | awk -F'\t' '
  { if ($6 != $13) { n++; if (min == "" || $2 < min) min = $2; if ($2 > max) max = $2; if ($2 > 906400) late++ } }
  END { printf "  %-28s %d of %d events", "event senders", n, NR; if (n) printf " (blocks %s to %s, %d after 906400)", min, max, late; printf "\n"; exit (late > 0) }' || status=1
if [ "$partial" != "--partial" ]; then
  printf '  %-28s %s of %s mezcals\n' "deployers" "$(paste "$canon/mezcals.tsv" "$rs/mezcals.tsv" | awk -F'\t' '$18 != $37' | wc -l)" "$(wc -l < "$canon/mezcals.tsv")"
fi
printf '  %-28s %s only in canonical, %s only in mezcal-rs (of %s)\n' "known addresses" \
  "$(comm -23 "$tmp/c.addr" "$tmp/r.addr" | wc -l)" "$(comm -13 "$tmp/c.addr" "$tmp/r.addr" | wc -l)" "$(wc -l < "$tmp/c.addr")"
echo "for information:"
printf '  %-28s %s\n' "duplicate canonical tx rows" "$(( $(wc -l < "$canon/transactions.tsv") - $(wc -l < "$tmp/c.txs") ))"
printf '  %-28s %s outputs\n' "balance order differs in" "$(diff "$canon/utxos.tsv" "$rs/utxos.tsv" | grep -c '^<' || true)"
exit $status
