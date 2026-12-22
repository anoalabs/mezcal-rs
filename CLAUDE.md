# Working in this repo

mezcal-rs is a Rust port of the TypeScript Mezcal indexer (`~/mezcal`), meant to
produce the same index. Read `README.md` first: it lists what is reproduced on
purpose (`QUIRK` in the source), what is fixed (`BUGFIX`) and what is known to
differ.

## Build / test

- Build: `cargo build --release`
- Tests: `cargo test --release`
- Format with `cargo fmt` (rustfmt.toml is espo's).

## Changing indexing behaviour

Anything in `src/index` or `src/mezcalstone` is consensus. After a change, run
all three before calling it done:

- `scripts/fuzz/run.sh ~/mezcal 1 2 3` (decoder vs the TypeScript decoder)
- `scripts/fuzz/run-state.sh ~/mezcal 1 100` (state machine vs `processBlock`)
- a full sync plus `scripts/compare.sh` against a canonical export

A change to a row type in `src/types.rs` changes the database format: there are
no migrations, resync into a fresh `db_path` (about five minutes).

## Environment

- The canonical indexer runs on this machine from `~/mezcal` (pm2
  `MEZCAL_MAINNET`, API on :9001). Look, never modify or restart it, and only
  read its Postgres database.
- `config.json` holds node credentials and is gitignored.
