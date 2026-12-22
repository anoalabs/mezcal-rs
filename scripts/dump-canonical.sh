#!/usr/bin/env bash
# Export the canonical (TypeScript/Postgres) mezcal index as TSV files, in the
# layout `mezcal-rs dump` writes, so the two can be compared with diff.
#
#   scripts/dump-canonical.sh <out-dir> [max-height]
#
# Connection comes from the usual libpq variables (PGHOST, PGPORT, PGUSER,
# PGPASSWORD, PGDATABASE). Everything is read in one REPEATABLE READ, read-only
# transaction, so the export is a consistent snapshot of a live database.
#
# With max-height, rows of later blocks are left out and later spends are
# shown as unspent, which makes a partial sync comparable. Mezcal totals and
# balances are cumulative and only comparable at the snapshot's own height.
set -euo pipefail
out=${1:?usage: dump-canonical.sh <out-dir> [max-height]}
H=${2:-2147483647}
mkdir -p "$out"
out=$(cd "$out" && pwd)

[[ $H =~ ^[0-9]+$ ]] || { echo "max-height must be a number" >&2; exit 1; }

psql -X -q -v ON_ERROR_STOP=1 <<SQL
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
\pset format unaligned
\pset tuples_only on
\o $out/height
SELECT value FROM settings WHERE name = 'last_block_processed';
\o
\copy (SELECT address, block FROM addresses WHERE block <= $H ORDER BY id) TO '$out/addresses.tsv'
\copy (SELECT m.mezcal_protocol_id, m.block, m.name, m.symbol, m.total_supply, m.decimals, m.premine, m.mints, array_to_json(m.price)::text, m.mint_cap, m.mint_start, m.mint_end, m.mint_offset_start, m.mint_offset_end, m.mint_amount, m.burnt_amount, t.hash, a.address, m.unmintable FROM mezcals m LEFT JOIN transactions t ON t.id = m.etch_transaction_id LEFT JOIN addresses a ON a.id = m.deployer_address_id WHERE m.block <= $H ORDER BY m.id) TO '$out/mezcals.tsv'
\copy (SELECT t.hash, u.vout_index, a.address, u.value_sats, u.block, CASE WHEN u.block_spent <= $H THEN u.block_spent END, CASE WHEN u.block_spent <= $H THEN ts.hash END, (SELECT string_agg(m.mezcal_protocol_id || '=' || ub.balance, ',' ORDER BY ub.id) FROM utxo_balances ub JOIN mezcals m ON m.id = ub.mezcal_id WHERE ub.utxo_id = u.id) FROM utxos u JOIN transactions t ON t.id = u.transaction_id JOIN addresses a ON a.id = u.address_id LEFT JOIN transactions ts ON ts.id = u.transaction_spent_id WHERE u.block <= $H ORDER BY t.hash COLLATE "C", lpad(u.vout_index::text, 10, '0') COLLATE "C", u.id) TO '$out/utxos.raw.tsv'
\copy (SELECT a.address, m.mezcal_protocol_id, sum(b.balance) FROM balances b JOIN addresses a ON a.id = b.address_id JOIN mezcals m ON m.id = b.mezcal_id GROUP BY 1, 2 HAVING sum(b.balance) <> 0) TO '$out/balances.raw.tsv'
\copy (SELECT e.type, e.block, t.hash, m.mezcal_protocol_id, e.amount, f.address, o.address FROM events e LEFT JOIN transactions t ON t.id = e.transaction_id LEFT JOIN mezcals m ON m.id = e.mezcal_id LEFT JOIN addresses f ON f.id = e.from_address_id LEFT JOIN addresses o ON o.id = e.to_address_id WHERE e.block <= $H ORDER BY e.id) TO '$out/events.tsv'
\copy (SELECT hash, block FROM transactions WHERE block <= $H ORDER BY hash COLLATE "C", id) TO '$out/transactions.tsv'
COMMIT;
SQL
LC_ALL=C sort "$out/utxos.raw.tsv" > "$out/utxos.tsv"
LC_ALL=C sort "$out/balances.raw.tsv" > "$out/balances.tsv"
rm -f "$out/utxos.raw.tsv" "$out/balances.raw.tsv"
wc -l "$out"/*.tsv
