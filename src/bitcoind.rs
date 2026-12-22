//! Bitcoin Core JSON-RPC, and a parallel block prefetcher on top of it.

use crate::mezcalstone::{decipher, Deciphered};
use anyhow::{anyhow, bail, Context, Result};
use bitcoin::consensus::deserialize;
use bitcoin::{Block, Network, ScriptBuf, Transaction, Txid};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

#[derive(Clone)]
pub struct Rpc {
    agent: ureq::Agent,
    url: String,
    auth: Option<String>,
}

impl Rpc {
    pub fn new(url: &str, user: Option<&str>, pass: Option<&str>) -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_secs(10))
            .timeout(Duration::from_secs(120))
            .max_idle_connections_per_host(64)
            .build();
        let auth = user.map(|u| {
            let raw = format!("{u}:{}", pass.unwrap_or(""));
            format!("Basic {}", base64(raw.as_bytes()))
        });
        Self { agent, url: url.to_string(), auth }
    }

    pub fn call(&self, method: &str, params: Value) -> Result<Value> {
        let mut req = self.agent.post(&self.url).set("Content-Type", "application/json");
        if let Some(auth) = &self.auth {
            req = req.set("Authorization", auth);
        }
        let body = json!({ "jsonrpc": "1.0", "id": 0, "method": method, "params": params });
        let response = match req.send_json(body) {
            Ok(r) => r,
            // Core answers RPC-level errors with a 4xx/5xx and a JSON body.
            Err(ureq::Error::Status(_, r)) => r,
            Err(e) => return Err(anyhow!("bitcoind {method}: {e}")),
        };
        let mut v: Value = response
            .into_json()
            .with_context(|| format!("bitcoind {method}: unreadable reply"))?;
        if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
            bail!("bitcoind {method}: {err}");
        }
        Ok(v.get_mut("result").map(Value::take).unwrap_or(Value::Null))
    }

    pub fn block_count(&self) -> Result<u32> {
        let v = self.call("getblockcount", json!([]))?;
        v.as_u64()
            .map(|n| n as u32)
            .ok_or_else(|| anyhow!("getblockcount: not a number"))
    }

    pub fn block_hash(&self, height: u32) -> Result<String> {
        let v = self.call("getblockhash", json!([height]))?;
        v.as_str()
            .map(str::to_string)
            .ok_or_else(|| anyhow!("getblockhash: not a string"))
    }

    /// A block, fetched as raw hex.
    ///
    /// The reply is megabytes of hex inside a JSON envelope. Running it through
    /// a streaming JSON parser costs more than everything else the fetcher
    /// does, so the hex is cut out of the body directly.
    pub fn block(&self, hash: &str) -> Result<Block> {
        let mut req = self.agent.post(&self.url).set("Content-Type", "application/json");
        if let Some(auth) = &self.auth {
            req = req.set("Authorization", auth);
        }
        let body = json!({ "jsonrpc": "1.0", "id": 0, "method": "getblock", "params": [hash, 0] });
        let response = match req.send_json(body) {
            Ok(r) => r,
            Err(ureq::Error::Status(code, r)) => {
                bail!("bitcoind getblock: HTTP {code}: {}", r.into_string().unwrap_or_default())
            }
            Err(e) => return Err(anyhow!("bitcoind getblock: {e}")),
        };
        let mut raw = Vec::with_capacity(4 << 20);
        response.into_reader().read_to_end(&mut raw)?;
        const OPEN: &[u8] = b"\"result\":\"";
        let start = raw
            .windows(OPEN.len())
            .position(|w| w == OPEN)
            .map(|i| i + OPEN.len())
            .ok_or_else(|| {
                anyhow!(
                    "bitcoind getblock: {}",
                    String::from_utf8_lossy(&raw[..raw.len().min(300)])
                )
            })?;
        let len = raw[start..]
            .iter()
            .position(|b| *b == b'"')
            .ok_or_else(|| anyhow!("bitcoind getblock: truncated reply"))?;
        let mut bytes = vec![0u8; len / 2];
        hex::decode_to_slice(&raw[start..start + len], &mut bytes)?;
        Ok(deserialize(&bytes)?)
    }

    /// A transaction by id; `None` if the node does not have it.
    pub fn transaction(&self, txid: &Txid) -> Result<Option<Transaction>> {
        match self.call("getrawtransaction", json!([txid.to_string(), false])) {
            Ok(v) => {
                let hex = v.as_str().ok_or_else(|| anyhow!("getrawtransaction: not a string"))?;
                Ok(Some(deserialize(&hex::decode(hex)?)?))
            }
            // -5: no such mempool or blockchain transaction
            Err(e) if e.to_string().contains("\"code\":-5") => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn output_script(&self, txid: &Txid, vout: u32) -> Result<Option<ScriptBuf>> {
        Ok(self
            .transaction(txid)?
            .and_then(|tx| tx.output.get(vout as usize).map(|o| o.script_pubkey.clone())))
    }
}

fn base64(input: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let n = (chunk[0] as u32) << 16
            | (*chunk.get(1).unwrap_or(&0) as u32) << 8
            | *chunk.get(2).unwrap_or(&0) as u32;
        out.push(T[(n >> 18) as usize & 63] as char);
        out.push(T[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        out.push(if chunk.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    out
}

/// A block with everything that can be computed without index state already
/// computed: txids and decoded mezcalstones.
pub struct PreparedBlock {
    pub height: u32,
    pub hash: [u8; 32],
    pub prev_hash: [u8; 32],
    pub txs: Vec<Transaction>,
    pub txids: Vec<Txid>,
    pub stones: Vec<Deciphered>,
    by_txid: OnceLock<HashMap<Txid, u32>>,
}

impl PreparedBlock {
    /// A transaction of this block by id. The lookup table is built on first use.
    pub fn transaction(&self, txid: &Txid) -> Option<&Transaction> {
        let map = self
            .by_txid
            .get_or_init(|| self.txids.iter().enumerate().map(|(i, t)| (*t, i as u32)).collect());
        map.get(txid).map(|i| &self.txs[*i as usize])
    }
}

pub fn prepare(height: u32, block: Block, network: Network) -> PreparedBlock {
    use bitcoin::hashes::Hash;
    let hash = block.block_hash().to_byte_array();
    let prev_hash = block.header.prev_blockhash.to_byte_array();
    let txids = block.txdata.iter().map(|tx| tx.compute_txid()).collect();
    let stones = block.txdata.iter().map(|tx| decipher(tx, network)).collect();
    PreparedBlock {
        height,
        hash,
        prev_hash,
        txs: block.txdata,
        txids,
        stones,
        by_txid: OnceLock::new(),
    }
}

struct Shared {
    ready: Mutex<BTreeMap<u32, Result<PreparedBlock>>>,
    changed: Condvar,
    next: AtomicU32,
    /// Lowest height the consumer has not taken yet.
    consumed: AtomicU32,
    stop: AtomicBool,
}

/// Fetches and prepares blocks `start..=end` on worker threads, handing them
/// out in order. At most `window` blocks are held ahead of the consumer.
pub struct Fetcher {
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
}

impl Fetcher {
    pub fn start(
        rpc: &Rpc,
        network: Network,
        start: u32,
        end: u32,
        workers: usize,
        window: u32,
    ) -> Self {
        let shared = Arc::new(Shared {
            ready: Mutex::new(BTreeMap::new()),
            changed: Condvar::new(),
            next: AtomicU32::new(start),
            consumed: AtomicU32::new(start),
            stop: AtomicBool::new(false),
        });
        let count = workers.clamp(1, (end - start + 1) as usize);
        let workers = (0..count)
            .map(|_| {
                let (shared, rpc) = (Arc::clone(&shared), rpc.clone());
                std::thread::spawn(move || loop {
                    let height = shared.next.fetch_add(1, Ordering::SeqCst);
                    if height > end || shared.stop.load(Ordering::Relaxed) {
                        return;
                    }
                    // Stay within the window so a slow consumer bounds memory.
                    {
                        let mut guard = shared.ready.lock().unwrap();
                        while height >= shared.consumed.load(Ordering::SeqCst) + window
                            && !shared.stop.load(Ordering::Relaxed)
                        {
                            guard = shared.changed.wait(guard).unwrap();
                        }
                    }
                    if shared.stop.load(Ordering::Relaxed) {
                        return;
                    }
                    let fetched = rpc
                        .block_hash(height)
                        .and_then(|hash| rpc.block(&hash))
                        .map(|block| prepare(height, block, network));
                    shared.ready.lock().unwrap().insert(height, fetched);
                    shared.changed.notify_all();
                })
            })
            .collect();
        Self { shared, workers }
    }

    /// The next block in order; blocks until it is ready.
    pub fn take(&self, height: u32) -> Result<PreparedBlock> {
        let mut guard = self.shared.ready.lock().unwrap();
        loop {
            if let Some(block) = guard.remove(&height) {
                self.shared.consumed.store(height + 1, Ordering::SeqCst);
                self.shared.changed.notify_all();
                return block;
            }
            guard = self.shared.changed.wait(guard).unwrap();
        }
    }
}

impl Drop for Fetcher {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        self.shared.changed.notify_all();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}
