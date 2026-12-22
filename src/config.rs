//! `config.json`.

use anyhow::{bail, Context, Result};
use bitcoin::Network;
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// mainnet | testnet | signet | regtest
    #[serde(default = "default_network")]
    pub network: String,
    pub bitcoind_rpc_url: String,
    #[serde(default)]
    pub bitcoind_rpc_user: Option<String>,
    #[serde(default)]
    pub bitcoind_rpc_pass: Option<String>,
    /// Esplora-compatible REST endpoint (electrs). Enables `/mezcal/transactions`.
    #[serde(default)]
    pub electrs_esplora_url: Option<String>,
    #[serde(default = "default_db_path")]
    pub db_path: PathBuf,
    /// First block of the protocol; the coinbase of this block etches `taco`.
    #[serde(default = "default_genesis")]
    pub genesis_block: u32,

    /// HTTP API bind address.
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    /// If set, every request must carry this exact `Authorization` header.
    #[serde(default)]
    pub rpc_auth: Option<String>,
    #[serde(default)]
    pub ws: WsConfig,

    /// Threads fetching and decoding blocks ahead of the indexer.
    #[serde(default = "default_fetch_workers")]
    pub fetch_workers: usize,
    /// How many blocks the fetcher may hold ahead of the indexer.
    #[serde(default = "default_prefetch_window")]
    pub prefetch_window: u32,
    /// How often to ask the node for a new tip.
    #[serde(default = "default_poll_ms")]
    pub block_poll_ms: u64,
    /// Blocks of undo history kept, i.e. the deepest reorg survivable.
    #[serde(default = "default_undo_depth")]
    pub undo_depth: u32,
    /// RocksDB block cache size.
    #[serde(default = "default_cache_mb")]
    pub db_cache_mb: usize,
    /// Mezcal names kept out of `/mezcal/etchings/all` (still reachable directly).
    #[serde(default = "default_shadowbanned")]
    pub shadowbanned_names: Vec<String>,
    /// Keep a short processing log per mezcal transaction (served by
    /// `/mezcal/transactions/rawlogs` and `/nicelogs`).
    #[serde(default = "default_true")]
    pub tx_logs: bool,
    #[serde(default)]
    pub debug: bool,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct WsConfig {
    /// Serve `{"type":"block_tip","height":N}` pushes over a websocket.
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_ws_port")]
    pub port: u16,
    /// With both set the socket is served over TLS (wss), otherwise plain ws.
    #[serde(default)]
    pub cert_path: Option<PathBuf>,
    #[serde(default)]
    pub key_path: Option<PathBuf>,
}

fn default_network() -> String {
    "mainnet".into()
}
fn default_db_path() -> PathBuf {
    "./db".into()
}
fn default_genesis() -> u32 {
    898_750
}
fn default_host() -> String {
    "0.0.0.0".into()
}
fn default_port() -> u16 {
    9101
}
fn default_ws_port() -> u16 {
    9102
}
fn default_fetch_workers() -> usize {
    12
}
fn default_true() -> bool {
    true
}
fn default_prefetch_window() -> u32 {
    48
}
fn default_poll_ms() -> u64 {
    2000
}
fn default_undo_depth() -> u32 {
    144
}
fn default_cache_mb() -> usize {
    256
}
fn default_shadowbanned() -> Vec<String> {
    ["nigger", "beaner", "puto"].iter().map(|s| s.to_string()).collect()
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("reading config {}", path.display()))?;
        let config: Config = serde_json::from_str(&raw)
            .with_context(|| format!("parsing config {}", path.display()))?;
        config.network()?;
        Ok(config)
    }

    pub fn network(&self) -> Result<Network> {
        Ok(match self.network.as_str() {
            "mainnet" | "bitcoin" => Network::Bitcoin,
            "testnet" | "testnet3" => Network::Testnet,
            "signet" => Network::Signet,
            "regtest" => Network::Regtest,
            other => bail!("unknown network {other:?}"),
        })
    }
}
