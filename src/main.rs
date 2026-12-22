mod api;
mod bitcoind;
mod cache;
mod config;
mod db;
mod dump;
mod index;
mod js;
mod mezcalstone;
mod simulate;
mod types;

use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

// glibc malloc keeps freed block buffers around per thread; jemalloc gives
// them back, which keeps a long-running indexer's footprint flat.
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;

#[derive(Parser)]
#[command(name = "mezcal-rs", about = "Mezcal indexer and API")]
struct Cli {
    #[arg(long, short, default_value = "config.json", global = true)]
    config: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Index the chain and serve the API.
    Run {
        /// Stop once this height is indexed.
        #[arg(long)]
        until: Option<u32>,
        /// Index only; do not start the API.
        #[arg(long)]
        no_api: bool,
    },
    /// Export the index as TSV files for comparison with the canonical database.
    Dump {
        #[arg(long)]
        out: PathBuf,
    },
    /// Undo indexed blocks down to (and excluding) this height.
    Rollback { height: u32 },
    /// Decode `scriptHex<TAB>outputCount` lines from stdin, one verdict per
    /// line. Used to test the decoder against the canonical implementation.
    #[command(hide = true)]
    Decipher,
    /// Index synthetic blocks from a JSON file into a scratch database and
    /// print the result. Used to test the state machine against the
    /// canonical implementation.
    #[command(hide = true)]
    Simulate { input: PathBuf, scratch: PathBuf },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match &cli.command {
        Command::Decipher => return decipher_lines(bitcoin::Network::Bitcoin),
        Command::Simulate { input, scratch } => return simulate::run(input, scratch),
        _ => {}
    }
    let config = config::Config::load(&cli.config)?;
    match cli.command {
        Command::Run { until, no_api } => run(config, until, no_api)?,
        Command::Dump { out } => {
            let db = db::Db::open_read_only(&config.db_path)?;
            dump::dump(&db, &out)?;
        }
        Command::Rollback { height } => {
            let db = db::Db::open(&config.db_path, config.db_cache_mb)?;
            while let Some(h) = db.height()? {
                if h <= height {
                    break;
                }
                db.rollback(h)?;
            }
            eprintln!("index is at {:?}", db.height()?);
        }
        Command::Decipher | Command::Simulate { .. } => unreachable!(),
    }
    Ok(())
}

/// The indexer on its own thread, the API on the async runtime, sharing the
/// database and an atomically swapped cache.
fn run(config: config::Config, until: Option<u32>, no_api: bool) -> Result<()> {
    let db = Arc::new(db::Db::open(&config.db_path, config.db_cache_mb)?);
    let stop = Arc::new(AtomicBool::new(false));
    let mut indexer = index::Indexer::new(Arc::clone(&db), config.clone(), Arc::clone(&stop))?;

    if no_api {
        let handler_stop = Arc::clone(&stop);
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        std::thread::spawn(move || {
            runtime.block_on(async {
                let _ = tokio::signal::ctrl_c().await;
                handler_stop.store(true, Ordering::SeqCst);
            })
        });
        return indexer.run(until, &mut |height, at_tip| {
            if at_tip {
                eprintln!("[index] at tip {height}");
            }
        });
    }

    let (tips, _) = tokio::sync::broadcast::channel(16);
    let app = Arc::new(api::App {
        cache: arc_swap::ArcSwap::from_pointee(cache::Cache::build(&db)?),
        db: Arc::clone(&db),
        network: indexer.network,
        rpc: indexer.rpc.clone(),
        http: reqwest::Client::builder().timeout(std::time::Duration::from_secs(30)).build()?,
        tips,
        config,
    });

    let indexer_app = Arc::clone(&app);
    let indexer_stop = Arc::clone(&stop);
    let indexing = std::thread::Builder::new().name("indexer".into()).spawn(move || {
        let result = indexer.run(until, &mut |height, at_tip| {
            // Rebuild the cache first, announce the tip second: a client that
            // reacts to the announcement must already find the new data.
            match cache::Cache::build(&indexer_app.db) {
                Ok(cache) => indexer_app.cache.store(Arc::new(cache)),
                Err(e) => eprintln!("[cache] rebuild failed: {e:#}"),
            }
            if at_tip {
                eprintln!("[index] at tip {height}");
                let _ = indexer_app.tips.send(height);
            }
        });
        indexer_stop.store(true, Ordering::SeqCst);
        result
    })?;

    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let served = runtime.block_on(api::serve(Arc::clone(&app), Arc::clone(&stop)));
    stop.store(true, Ordering::SeqCst);
    let indexed = indexing.join().map_err(|_| anyhow::anyhow!("indexer thread panicked"))?;
    served.and(indexed)
}

/// One verdict per input line, in the format of `scripts/fuzz/harness.ts`.
fn decipher_lines(network: bitcoin::Network) -> Result<()> {
    use mezcalstone::{script, Deciphered};
    use std::io::{BufRead, Write};
    let stdout = std::io::stdout();
    let mut out = std::io::BufWriter::new(stdout.lock());
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let (hex_script, outputs) = line.split_once('\t').unwrap_or((&line, "1"));
        let bytes = hex::decode(hex_script)?;
        let verdict = match script::op_return_payload(&bytes) {
            None => Deciphered::Cenotaph { issues: false },
            Some(payload) => mezcalstone::decipher_payload(&payload, outputs.parse()?, network),
        };
        match &verdict {
            Deciphered::None => writeln!(out, "NONE")?,
            Deciphered::Cenotaph { issues } => writeln!(out, "C{}", *issues as u8)?,
            Deciphered::Stone(_) => writeln!(out, "S {}", verdict.to_json())?,
        }
    }
    Ok(())
}
