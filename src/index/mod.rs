//! The block loop: fetch, index, commit, follow the tip, survive reorgs.

pub mod sender;
pub mod transfer;
pub mod tx;

use crate::bitcoind::{Fetcher, PreparedBlock, Rpc};
use crate::config::Config;
use crate::db::{Db, State};
use crate::types::*;
use anyhow::{bail, Result};
use bitcoin::{Network, OutPoint, ScriptBuf, Transaction, Txid};
use sender::PrevoutSource;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tx::{process_tx, Env, LiveSet, TxCtx};

/// Previous outputs for the block being indexed: its own transactions from
/// memory, anything else from the node.
struct BlockPrevouts<'a> {
    block: &'a PreparedBlock,
    rpc: &'a Rpc,
}

impl PrevoutSource for BlockPrevouts<'_> {
    fn in_block(&self, txid: &Txid) -> Option<&Transaction> {
        self.block.transaction(txid)
    }

    fn script(&self, txid: &Txid, vout: u32) -> Result<Option<ScriptBuf>> {
        self.rpc.output_script(txid, vout)
    }
}

enum Step {
    Done,
    Progress,
    Idle,
}

pub struct Indexer {
    pub db: Arc<Db>,
    pub rpc: Rpc,
    pub network: Network,
    config: Config,
    live: LiveSet,
    stop: Arc<AtomicBool>,
}

/// Called with `(height, at_tip)` when the index has caught up with the node,
/// and every few seconds while it is still catching up.
pub type ProgressHook<'a> = &'a mut dyn FnMut(u32, bool);

impl Indexer {
    pub fn new(db: Arc<Db>, config: Config, stop: Arc<AtomicBool>) -> Result<Self> {
        let network = config.network()?;
        let rpc = Rpc::new(
            &config.bitcoind_rpc_url,
            config.bitcoind_rpc_user.as_deref(),
            config.bitcoind_rpc_pass.as_deref(),
        );
        let mut indexer = Self { db, rpc, network, config, live: LiveSet::default(), stop };
        indexer.load_live_set();
        Ok(indexer)
    }

    fn load_live_set(&mut self) {
        use bitcoin::hashes::Hash;
        self.live.clear();
        for (k, _) in self.db.scan(&[key::UTXO]) {
            let (mut txid, vout) = key::split_outpoint(&k);
            txid.reverse();
            self.live.insert(OutPoint { txid: Txid::from_byte_array(txid), vout });
        }
    }

    fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// Index one prepared block and commit it.
    pub fn index_block(&mut self, block: &PreparedBlock) -> Result<()> {
        let mut st = State::new(&self.db)?;
        if self.db.height()?.is_none() {
            for name in SENTINEL_ADDRESSES {
                st.address_id_or_create(name, self.config.genesis_block)?;
            }
        }
        let prevouts = BlockPrevouts { block, rpc: &self.rpc };
        let env = Env {
            network: self.network,
            genesis: self.config.genesis_block,
            logs: self.config.tx_logs,
            prevouts: &prevouts,
        };
        for (index, tx) in block.txs.iter().enumerate() {
            let ctx = TxCtx {
                tx,
                txid: txid_bytes(&block.txids[index]),
                stone: &block.stones[index],
                index: index as u32,
                height: block.height,
            };
            process_tx(&mut st, Some(&mut self.live), &env, &ctx)?;
        }
        st.commit(block.height, block.hash, self.config.undo_depth)
    }

    /// Walk the index back one block.
    fn rollback_one(&mut self) -> Result<u32> {
        let Some(height) = self.db.height()? else {
            bail!("nothing to roll back");
        };
        self.db.rollback(height)?;
        self.load_live_set();
        eprintln!("[index] rolled back block {height}");
        Ok(height)
    }

    /// Whether the block we indexed at our height is still the node's.
    fn tip_is_canonical(&self) -> Result<bool> {
        use bitcoin::hashes::Hash;
        let Some(height) = self.db.height()? else {
            return Ok(true);
        };
        let ours = self.db.block_hash(height)?;
        let theirs: bitcoin::BlockHash = self.rpc.block_hash(height)?.parse()?;
        Ok(ours == Some(theirs.to_byte_array()))
    }

    /// Run until stopped, or until `until` has been indexed.
    ///
    /// A failure (the node restarting, a dropped connection) is logged and
    /// retried: nothing is committed for a block that did not index cleanly,
    /// so the loop simply picks up where the database says it is.
    pub fn run(&mut self, until: Option<u32>, on_progress: ProgressHook) -> Result<()> {
        let poll = Duration::from_millis(self.config.block_poll_ms.max(100));
        let mut announced: Option<u32> = None;
        while !self.stopping() {
            match self.step(until, &mut announced, on_progress) {
                Ok(Step::Done) => return Ok(()),
                Ok(Step::Progress) => {}
                Ok(Step::Idle) => std::thread::sleep(poll),
                Err(e) => {
                    eprintln!("[index] {e:#}; retrying in 5s");
                    self.load_live_set();
                    for _ in 0..50 {
                        if self.stopping() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(100));
                    }
                }
            }
        }
        Ok(())
    }

    fn step(
        &mut self,
        until: Option<u32>,
        announced: &mut Option<u32>,
        on_progress: ProgressHook,
    ) -> Result<Step> {
        // A reorg below our tip: step back until we are on the node's chain.
        if !self.tip_is_canonical()? {
            eprintln!("[index] reorg detected at our tip");
            self.rollback_one()?;
            // The replacement block usually lands at the same height: forget
            // what was announced so the cache is rebuilt for it regardless.
            *announced = None;
            return Ok(Step::Progress);
        }
        let height = self.db.height()?;
        let next = height.map_or(self.config.genesis_block, |h| h + 1);
        let tip = self.rpc.block_count()?;
        let target = until.map_or(tip, |u| u.min(tip));
        if next > target {
            if *announced != height {
                if let Some(h) = height {
                    on_progress(h, true);
                }
                *announced = height;
            }
            if until.is_some_and(|u| height.is_some_and(|h| h >= u)) {
                return Ok(Step::Done);
            }
            return Ok(Step::Idle);
        }
        self.sync_range(next, target, on_progress)?;
        Ok(Step::Progress)
    }

    fn sync_range(&mut self, start: u32, end: u32, on_progress: ProgressHook) -> Result<()> {
        let fetcher = Fetcher::start(
            &self.rpc,
            self.network,
            start,
            end,
            self.config.fetch_workers,
            self.config.prefetch_window.max(1),
        );
        let started = Instant::now();
        let mut last_log = Instant::now();
        for height in start..=end {
            if self.stopping() {
                break;
            }
            let block = fetcher.take(height)?;
            if let Some(ours) = self.db.block_hash(height.wrapping_sub(1))? {
                if ours != block.prev_hash {
                    // The chain moved under us mid-range; the outer loop unwinds.
                    eprintln!("[index] block {height} does not build on our block {}", height - 1);
                    return Ok(());
                }
            }
            self.index_block(&block)?;
            if last_log.elapsed() >= Duration::from_secs(5) || height == end {
                let done = (height - start + 1) as f64;
                let rate = done / started.elapsed().as_secs_f64().max(1e-9);
                if end - start > 2 || self.config.debug {
                    eprintln!(
                        "[index] block {height}/{end}  {rate:.0} blocks/s  live utxos {}",
                        self.live.len()
                    );
                } else {
                    eprintln!("[index] block {height}");
                }
                last_log = Instant::now();
                if height != end {
                    on_progress(height, false);
                }
            }
        }
        Ok(())
    }
}
