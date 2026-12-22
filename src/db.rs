//! RocksDB handle and the per-block write overlay.
//!
//! A block is indexed against a `State`: reads fall through to the database,
//! writes stay in memory until `commit` turns them into one atomic batch.
//! The batch carries an undo record (the pre-image of every key it touches),
//! which is all a reorg needs to walk the index back a block.
//!
//! A `State` that is never committed is a free what-if: the API uses one to
//! run unconfirmed transactions against the tip.

use crate::types::*;
use anyhow::{anyhow, Context, Result};
use borsh::{BorshDeserialize, BorshSerialize};
use rocksdb::{
    BlockBasedOptions, Cache, DBCompressionType, Direction, IteratorMode, Options, WriteBatch, DB,
};
use std::collections::HashMap;
use std::path::Path;

pub struct Db {
    db: DB,
}

impl Db {
    pub fn open(path: impl AsRef<Path>, cache_mb: usize) -> Result<Self> {
        let cache = Cache::new_lru_cache(cache_mb.max(8) << 20);
        let mut table = BlockBasedOptions::default();
        table.set_block_cache(&cache);
        table.set_cache_index_and_filter_blocks(true);
        table.set_pin_l0_filter_and_index_blocks_in_cache(true);
        // Most lookups while syncing are misses (is this address known? was
        // that parent transaction processed?): bloom filters answer those.
        table.set_bloom_filter(10.0, false);

        let mut opts = Options::default();
        opts.create_if_missing(true);
        opts.set_block_based_table_factory(&table);
        opts.set_compression_type(DBCompressionType::Lz4);
        opts.set_max_open_files(512);
        opts.set_max_background_jobs(4);
        opts.set_keep_log_file_num(4);
        let db = DB::open(&opts, &path)
            .with_context(|| format!("opening database at {}", path.as_ref().display()))?;
        Ok(Self { db })
    }

    pub fn open_read_only(path: impl AsRef<Path>) -> Result<Self> {
        let opts = Options::default();
        let db = DB::open_for_read_only(&opts, &path, false)
            .with_context(|| format!("opening database at {}", path.as_ref().display()))?;
        Ok(Self { db })
    }

    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        Ok(self.db.get(key)?)
    }

    pub fn get_as<T: BorshDeserialize>(&self, key: &[u8]) -> Result<Option<T>> {
        match self.db.get_pinned(key)? {
            Some(v) => Ok(Some(decode(&v)?)),
            None => Ok(None),
        }
    }

    /// Every `(key, value)` under a one-byte table prefix, in key order.
    pub fn scan(&self, prefix: &[u8]) -> impl Iterator<Item = (Box<[u8]>, Box<[u8]>)> + '_ {
        let prefix = prefix.to_vec();
        self.db
            .iterator(IteratorMode::From(&prefix, Direction::Forward))
            .map(|r| r.expect("rocksdb iterator failed"))
            .take_while(move |(k, _)| k.starts_with(&prefix))
    }

    pub fn height(&self) -> Result<Option<u32>> {
        self.get_as::<u32>(key::META_HEIGHT)
    }

    pub fn block_hash(&self, height: u32) -> Result<Option<[u8; 32]>> {
        self.get_as::<[u8; 32]>(&key::block_hash(height))
    }

    pub fn counters(&self) -> Result<Counters> {
        Ok(self.get_as::<Counters>(key::META_COUNTERS)?.unwrap_or_default())
    }

    pub fn address_string(&self, id: u32) -> Result<String> {
        let raw = self
            .get(&key::address_id(id))?
            .ok_or_else(|| anyhow!("unknown address id {id}"))?;
        Ok(String::from_utf8(raw)?)
    }

    pub fn mezcal(&self, id: MezcalId) -> Result<Option<MezcalEntry>> {
        self.get_as(&key::mezcal(id))
    }

    /// Undo the most recently indexed block. Returns the new height.
    pub fn rollback(&self, height: u32) -> Result<()> {
        let undo: Vec<(Vec<u8>, Option<Vec<u8>>)> =
            self.get_as(&key::undo(height))?.ok_or_else(|| {
                anyhow!("no undo record for block {height}: cannot roll back past it")
            })?;
        let mut batch = WriteBatch::default();
        for (k, previous) in undo {
            match previous {
                Some(v) => batch.put(k, v),
                None => batch.delete(k),
            }
        }
        batch.delete(key::undo(height));
        self.db.write(batch)?;
        Ok(())
    }
}

pub fn encode<T: BorshSerialize>(v: &T) -> Vec<u8> {
    borsh::to_vec(v).expect("borsh encoding cannot fail")
}

pub fn decode<T: BorshDeserialize>(bytes: &[u8]) -> Result<T> {
    T::try_from_slice(bytes).map_err(|e| anyhow!("corrupt row: {e}"))
}

pub struct State<'a> {
    db: &'a Db,
    writes: HashMap<Vec<u8>, Option<Vec<u8>>>,
    counters: Counters,
    /// Log lines of the transaction being processed, when logging is on.
    trace: Option<Vec<String>>,
}

impl<'a> State<'a> {
    pub fn new(db: &'a Db) -> Result<Self> {
        Ok(Self { db, writes: HashMap::new(), counters: db.counters()?, trace: None })
    }

    fn raw(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        match self.writes.get(key) {
            Some(v) => Ok(v.clone()),
            None => self.db.get(key),
        }
    }

    fn read<T: BorshDeserialize>(&self, key: &[u8]) -> Result<Option<T>> {
        match self.writes.get(key) {
            Some(Some(v)) => Ok(Some(decode(v)?)),
            Some(None) => Ok(None),
            None => self.db.get_as(key),
        }
    }

    fn put<T: BorshSerialize>(&mut self, key: Vec<u8>, value: &T) {
        self.writes.insert(key, Some(encode(value)));
    }

    fn delete(&mut self, key: Vec<u8>) {
        self.writes.insert(key, None);
    }

    // ---- per-transaction log ----

    pub fn begin_log(&mut self, enabled: bool) {
        self.trace = enabled.then(Vec::new);
    }

    /// Append a line; the closure only runs when logging is on.
    pub fn log(&mut self, line: impl FnOnce() -> String) {
        if let Some(trace) = &mut self.trace {
            trace.push(line());
        }
    }

    /// Store the collected lines under `txid` (or drop them).
    pub fn end_log(&mut self, txid: &[u8; 32], keep: bool) {
        if let Some(trace) = self.trace.take() {
            if keep && !trace.is_empty() {
                self.writes.insert(key::log(txid), Some(trace.join("\n").into_bytes()));
            }
        }
    }

    // ---- addresses ----

    pub fn address_id(&self, addr: &str) -> Result<Option<u32>> {
        Ok(self.read::<AddressRow>(&key::address(addr))?.map(|r| r.id))
    }

    /// The id of `addr`, assigning the next one on first sight.
    pub fn address_id_or_create(&mut self, addr: &str, block: u32) -> Result<u32> {
        if let Some(id) = self.address_id(addr)? {
            return Ok(id);
        }
        let id = self.counters.next_address;
        self.counters.next_address += 1;
        self.put(key::address(addr), &AddressRow { id, block });
        self.writes.insert(key::address_id(id), Some(addr.as_bytes().to_vec()));
        Ok(id)
    }

    pub fn address_string(&self, id: u32) -> Result<String> {
        let raw = self
            .raw(&key::address_id(id))?
            .ok_or_else(|| anyhow!("unknown address id {id}"))?;
        Ok(String::from_utf8(raw)?)
    }

    // ---- transactions ----

    pub fn tx(&self, txid: &[u8; 32]) -> Result<Option<TxRow>> {
        self.read(&key::tx(txid))
    }

    pub fn put_tx(&mut self, txid: &[u8; 32], row: &TxRow) {
        self.put(key::tx(txid), row);
    }

    // ---- mezcals ----

    pub fn mezcal(&self, id: MezcalId) -> Result<Option<MezcalEntry>> {
        self.read(&key::mezcal(id))
    }

    pub fn mezcal_name_taken(&self, name: &str) -> Result<bool> {
        Ok(self.raw(&key::mezcal_name(name))?.is_some())
    }

    pub fn put_mezcal(&mut self, entry: &MezcalEntry) {
        self.put(key::mezcal(entry.id), entry);
    }

    /// Store a freshly etched mezcal, giving it the next sequence number.
    pub fn create_mezcal(&mut self, mut entry: MezcalEntry) -> MezcalEntry {
        entry.seq = self.counters.next_mezcal;
        self.counters.next_mezcal += 1;
        self.put(key::mezcal_name(&entry.name), &entry.id);
        self.put(key::mezcal_seq(entry.seq), &entry.id);
        self.put_mezcal(&entry);
        entry
    }

    // ---- utxos ----

    pub fn utxo(&self, txid: &[u8; 32], vout: u32) -> Result<Option<UtxoRow>> {
        self.read(&key::utxo(txid, vout))
    }

    pub fn create_utxo(&mut self, txid: &[u8; 32], vout: u32, mut row: UtxoRow) {
        row.seq = self.counters.next_utxo;
        self.counters.next_utxo += 1;
        self.put(key::utxo(txid, vout), &row);
        self.writes.insert(key::address_utxo(row.address, txid, vout), Some(Vec::new()));
    }

    pub fn spend_utxo(
        &mut self,
        txid: &[u8; 32],
        vout: u32,
        mut row: UtxoRow,
        by: (u32, [u8; 32]),
    ) {
        row.spent = Some(by);
        self.delete(key::utxo(txid, vout));
        self.put(key::spent(txid, vout), &row);
    }

    // ---- balances ----

    pub fn balance(&self, address: u32, id: MezcalId) -> Result<Amount> {
        Ok(self.read(&key::balance(address, id))?.unwrap_or(Amount::ZERO))
    }

    /// A balance row outlives its balance: an address that held a mezcal and
    /// spent it all keeps a zero row, and the API tells that apart from an
    /// address that never held it.
    pub fn set_balance(&mut self, address: u32, id: MezcalId, amount: Amount) {
        self.put(key::balance(address, id), &amount);
    }

    // ---- events ----

    pub fn push_event(&mut self, event: &EventRow) -> u64 {
        let id = self.counters.next_event;
        self.counters.next_event += 1;
        self.put(key::event(id), event);
        id
    }

    /// Events written since this state was created, oldest first.
    pub fn pending_events(&self) -> Result<Vec<(u64, EventRow)>> {
        let mut out = Vec::new();
        for (k, v) in &self.writes {
            if k.first() == Some(&key::EVENT) {
                if let Some(v) = v {
                    out.push((u64::from_be_bytes(k[1..9].try_into()?), decode::<EventRow>(v)?));
                }
            }
        }
        out.sort_by_key(|(id, _)| *id);
        Ok(out)
    }

    /// Write everything as block `height`, with its undo record.
    pub fn commit(mut self, height: u32, hash: [u8; 32], undo_depth: u32) -> Result<()> {
        let counters = self.counters.clone();
        self.put(key::META_COUNTERS.to_vec(), &counters);
        self.put(key::META_HEIGHT.to_vec(), &height);
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64);
        if self.db.get(key::META_CREATED)?.is_none() {
            self.put(key::META_CREATED.to_vec(), &now);
        }
        self.put(key::META_UPDATED.to_vec(), &now);
        self.put(key::block_hash(height), &hash);

        let mut batch = WriteBatch::default();
        let mut undo: Vec<(Vec<u8>, Option<Vec<u8>>)> = Vec::with_capacity(self.writes.len());
        for (k, v) in &self.writes {
            undo.push((k.clone(), self.db.get(k)?));
            match v {
                Some(v) => batch.put(k, v),
                None => batch.delete(k),
            }
        }
        batch.put(key::undo(height), encode(&undo));
        if height > undo_depth {
            batch.delete(key::undo(height - undo_depth));
        }
        self.db.db.write(batch)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("mezcal-rs-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn snapshot(db: &Db) -> Vec<(Box<[u8]>, Box<[u8]>)> {
        // Everything except the undo records themselves and the clock.
        db.scan(&[])
            .filter(|(k, _)| k[0] != b'U' && &**k != key::META_UPDATED && &**k != key::META_CREATED)
            .collect()
    }

    #[test]
    fn commit_then_rollback_restores_every_key() {
        let dir = scratch("rollback");
        let db = Db::open(&dir, 8).unwrap();
        let id = MezcalId { block: 5, tx: 1 };

        let mut st = State::new(&db).unwrap();
        let a = st.address_id_or_create("alice", 1).unwrap();
        st.set_balance(a, id, Amount::from(10u64));
        let utxo = UtxoRow {
            seq: 0,
            address: a,
            value_sats: 546,
            block: 1,
            balances: vec![(id, Amount::from(10u64))],
            spent: None,
        };
        st.create_utxo(&[1; 32], 0, utxo.clone());
        st.commit(1, [1; 32], 10).unwrap();
        let after_one = snapshot(&db);

        let mut st = State::new(&db).unwrap();
        let b = st.address_id_or_create("bob", 2).unwrap();
        assert_eq!(b, a + 1);
        let row = st.utxo(&[1; 32], 0).unwrap().unwrap();
        st.spend_utxo(&[1; 32], 0, row, (2, [2; 32]));
        st.set_balance(a, id, Amount::ZERO);
        st.set_balance(b, id, Amount::from(10u64));
        st.push_event(&EventRow {
            kind: EVENT_TRANSFER,
            block: 2,
            txid: [2; 32],
            mezcal: id,
            amount: Amount::from(10u64),
            from: a,
            to: b,
        });
        st.commit(2, [2; 32], 10).unwrap();
        assert_eq!(db.height().unwrap(), Some(2));
        assert!(db.get(&key::utxo(&[1; 32], 0)).unwrap().is_none());
        assert!(db.get(&key::spent(&[1; 32], 0)).unwrap().is_some());

        db.rollback(2).unwrap();
        assert_eq!(db.height().unwrap(), Some(1));
        assert_eq!(snapshot(&db), after_one);
        // ids are handed out again from where block 1 left them
        let mut st = State::new(&db).unwrap();
        assert_eq!(st.address_id_or_create("carol", 2).unwrap(), b);

        db.rollback(1).unwrap();
        assert_eq!(db.height().unwrap(), None);
        assert!(snapshot(&db).is_empty());
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn undo_records_are_pruned_past_the_depth() {
        let dir = scratch("prune");
        let db = Db::open(&dir, 8).unwrap();
        for height in 1..=5u32 {
            State::new(&db).unwrap().commit(height, [height as u8; 32], 2).unwrap();
        }
        assert!(db.get(&key::undo(3)).unwrap().is_none());
        assert!(db.get(&key::undo(4)).unwrap().is_some());
        assert!(db.rollback(5).is_ok() && db.rollback(4).is_ok());
        assert!(db.rollback(3).is_err(), "cannot roll back past the undo depth");
        drop(db);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn amounts_round_trip() {
        for v in [
            Amount::ZERO,
            Amount::from(1u64),
            Amount::from(u128::MAX),
            Amount::from(u128::MAX).add(Amount::from(u128::MAX)),
        ] {
            assert_eq!(decode::<Amount>(&encode(&v)).unwrap(), v);
        }
        assert_eq!(encode(&Amount::from(255u64)).len(), 2);
    }
}
