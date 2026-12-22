# mezcal-rs

A Rust implementation of the [Mezcal](https://github.com/bitapeslabs/mezcal)
indexer and its HTTP API. It reads blocks from Bitcoin Core, keeps the index in
RocksDB, and serves the same `/mezcal/...` routes as the TypeScript server.

It is built to produce the same index as the TypeScript indexer ("canonical"
below), quirks included, and to be checked against it: the repository carries
the tooling that does the checking.

## Running

```
cp config.json.sample config.json      # fill in the bitcoind credentials
cargo build --release
./target/release/mezcal-rs run         # index, follow the tip, serve the API
```

Bitcoin Core needs `txindex=1`. Nothing else is required; `electrs_esplora_url`
only enables `/mezcal/transactions/address`.

| Command | |
|---|---|
| `run [--until N] [--no-api]` | Index and serve. `--until` stops at a height. |
| `dump --out DIR` | Export the index as TSV, for comparison (below). |
| `rollback N` | Undo indexed blocks above height `N`. |

### config.json

| Key | Default | |
|---|---|---|
| `network` | `mainnet` | `mainnet`, `testnet`, `signet`, `regtest` |
| `bitcoind_rpc_url`, `_user`, `_pass` | | Bitcoin Core JSON-RPC |
| `electrs_esplora_url` | none | Esplora REST endpoint |
| `db_path` | `./db` | RocksDB directory |
| `genesis_block` | `898750` | The block whose coinbase etches `taco` |
| `host`, `port` | `0.0.0.0`, `9101` | HTTP API |
| `rpc_auth` | none | If set, the exact `Authorization` header every request must carry |
| `ws.enabled`, `ws.port` | `false`, `9102` | Websocket pushing `{"type":"block_tip","height":N}` |
| `ws.cert_path`, `ws.key_path` | none | Both set: the websocket is served over TLS |
| `fetch_workers` | `12` | Threads fetching and decoding blocks ahead of the indexer |
| `prefetch_window` | `48` | Blocks held ahead of the indexer (bounds memory) |
| `block_poll_ms` | `2000` | How often to look for a new tip |
| `undo_depth` | `144` | Blocks of undo history, i.e. the deepest reorg survived |
| `db_cache_mb` | `256` | RocksDB block cache |
| `tx_logs` | `true` | Keep a processing log per mezcal transaction |
| `shadowbanned_names` | three names | Hidden from `/etchings/all`, still reachable directly |

## How it works

```
bitcoind ──getblock──▶ fetch workers ──ordered──▶ indexer ──atomic batch──▶ RocksDB
                       (decode block,             (one block                    │
                        txids, mezcalstones)       at a time)                   ▼
                                                                    cache snapshot ──▶ API
```

* **Fetch workers** (`src/bitcoind.rs`) download blocks in parallel and do
  everything that needs no index state: deserialising, hashing txids, decoding
  OP_RETURN payloads. Blocks are handed to the indexer in order.
* **The indexer** (`src/index`) applies one block at a time. It keeps the set of
  unspent mezcal-bearing outpoints in memory, so deciding that a transaction is
  irrelevant costs a hash probe per input and no I/O. `tx.rs` is the protocol;
  `transfer.rs` moves balances from inputs to outputs with the same trait shape
  as espo's rune transfer.
* **Storage** (`src/db.rs`, key layout in `src/types.rs`): a block is indexed
  into an in-memory overlay and written as one atomic batch together with an
  undo record (the previous value of every key it touched). A reorg is handled
  by replaying undo records backwards until the index is on the node's chain.
* **The cache** (`src/cache.rs`) is an immutable snapshot of what the hot API
  routes need, rebuilt after each new tip and swapped in atomically.
* **The decoder** (`src/mezcalstone`, `src/js`) is a port of the canonical zod
  schema together with the slices of JavaScript it rests on: `JSON.parse`,
  `BigInt(string)`, `Number(string)`, bitcoinjs script decompilation and address
  validation.

## Parity with the canonical indexer

Measured on mainnet at height 981133 against the canonical Postgres database:

| | |
|---|---|
| Outputs (address, value, balances, spent-by) | 78,416 of 78,416 identical |
| Events (type, block, tx, mezcal, amount, receiver) | 123,614 of 123,614 identical |
| Mezcals (supply, mints, burnt, terms, price, ...) | 49 of 49 identical |
| Balances | 1,369 of 1,369 identical |
| Known addresses, in id order | 194,708 of 194,708 identical |
| Processed transactions | 823,656 of 823,656 identical |
| Event sender (`from`) | 121,890 of 123,614 identical, see below |
| API responses, 1,268 sampled paths | identical after normalising ids and unordered lists |

### What differs, and why

**Senders of 1,724 early events.** The canonical indexer attributes a
transaction with no mezcal inputs (a plain mint or etching) to the real owner
of an input only if that input's parent is in the same *prefetch batch*;
otherwise it falls back to a coarser rule (`src/index/sender.rs`). At the tip a
batch is one block. Its original bulk sync of mainnet ran in batches of ten
blocks (aligned at 898749, up to 906400), so a parent up to nine blocks back
still counted. mezcal-rs always works block by block. For about 860 mints
between blocks 898754 and 905280 the two therefore name a different `from`
address. Nothing else about those events differs, and no balance, supply or
output is affected. With the ten-block schedule emulated, all 123,614 senders
matched; it was left out deliberately, as an artefact of one sync run.

**Row ids.** `id` on a mezcal and on an event are Postgres sequence values in
the canonical API. Those sequences skip whenever that process restarts (the
49th mezcal has id 1183), so they are not derivable from the chain. mezcal-rs
numbers both densely from 1.

**Order where upstream has none.** The balances of one output, an address's
utxo list, holders with equal balances, and events of one transaction come out
of unordered Postgres queries upstream. mezcal-rs uses a fixed order (etching
order, creation order, address id). The comparison tools sort these before
comparing.

**Duplicate rows.** The canonical database holds 12 duplicated transaction rows
from two crashes that replayed a batch. They are not reproduced.

### Quirks that are reproduced

These are behaviours of the canonical indexer that another implementation has
to share to stay in consensus. Each is marked `QUIRK` in the source.

* An edict whose output equals the number of outputs is a cenotaph, not a
  split across outputs.
* A `pointer` of 0 is ignored; a pointer past the last output falls back to
  the first spendable output instead of burning.
* Any output Core prints without an address (bare pubkey, bare multisig,
  nonstandard) counts as OP_RETURN: mezcals sent there burn.
* No mint cap means unlimited mints. A mint window bound equal to the creation
  block is dropped rather than applied; an offset end of 0 closes the mint.
* A flex mint's payment is summed as `floor(btc * 1e8)` in doubles, and its
  mint event records an amount of 0.
* `burnt_amount` counts what reached the *first* address-less output only.
* A mint's `from` is the sender only if that address is already known.
* An OP_RETURN that is valid JSON but not a valid mezcalstone still gets a
  transaction row and an address row per output, which later feeds sender
  attribution.
* Edict ids are compared as strings (`"01:0"` never matches), mint ids
  numerically (`"01:0"` is `1:0`). Amounts go through `BigInt()`: `" 7 "`,
  `"0x10"` and `"+5"` are valid amounts.

### Bugs that are fixed

Marked `BUGFIX` in the source. In each case the canonical indexer stops or
answers wrongly on input anyone can produce.

| Canonical behaviour | mezcal-rs |
|---|---|
| No reorg handling (the check is commented out): a replaced block stays indexed | Per-block undo records; reorgs are rolled back |
| A mint id with a component past u32 throws out of the schema and kills the process | Ordinary cenotaph |
| A priced mint with an output under 100 sats throws (float to string to BigInt) | Sats compared as integers |
| A flex mint against a price of 0 throws | Mint ignored |
| A crash between commit and cursor update replays the batch and duplicates rows | Cursor and data commit atomically |
| Cache maps are replaced one by one, so a request can see two different blocks | One immutable snapshot, swapped atomically |
| Block-tip push is sent before the block is committed | Sent after commit and cache rebuild |
| The block prefetcher's row cache grows without bound; every event is held as a joined object (6.5 GB resident) | About 80 MB resident |
| Holder balances past 2^53 are rounded through a double | Exact |
| `/balances/snapshot` fails unless every output lies inside the range | Computes the range |
| `/transactions/address` dereferences a coinbase input's missing prevout | Handled |

### Checking it yourself

```
# 1. export both sides at the same height
PGHOST=... PGUSER=... PGPASSWORD=... PGDATABASE=mezcal scripts/dump-canonical.sh /tmp/canon
./target/release/mezcal-rs run --until "$(cat /tmp/canon/height)" --no-api
./target/release/mezcal-rs dump --out /tmp/rs
scripts/compare.sh /tmp/canon /tmp/rs

# 2. compare the two running APIs
scripts/api-paths.py /tmp/canon > /tmp/paths.txt
scripts/compare-api.py http://127.0.0.1:9001 http://127.0.0.1:9101 /tmp/paths.txt

# 3. differential tests against the TypeScript source (needs its checkout with node_modules)
scripts/fuzz/run.sh ~/mezcal 1 2 3            # decoder: ~13k mutated OP_RETURN scripts per seed
scripts/fuzz/run-state.sh ~/mezcal 1 100      # state machine: synthetic chains through processBlock
```

`dump-canonical.sh` reads the canonical database in a single read-only
transaction. The fuzzers bundle the canonical TypeScript with esbuild and run
it unmodified; for the state machine its Postgres layer is replaced by an
in-memory shim.

## Performance

Mainnet, genesis (898750) to 981133, 82,384 blocks, on the machine that also
runs the node:

| | |
|---|---|
| Full sync | 4 min 19 s (about 320 blocks/s, limited by `getblock`) |
| Database | 96 MB |
| Resident memory while serving | about 80 MB |

## Tests

```
cargo test --release
```
