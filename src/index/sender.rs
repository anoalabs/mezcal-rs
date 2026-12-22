//! Who a transaction is "from".
//!
//! Events and deployer fields name a sender address. When a transaction
//! spends mezcals the answer is simple (the owner of its first mezcal input)
//! and is handled by the caller. This module is the fallback for transactions
//! that bring no mezcals: plain mints and etchings.
//!
//! QUIRK: the canonical indexer resolves that fallback in its block
//! prefetcher, through whichever of these applies first:
//!
//! 1. an input that spends a transaction of the same block: the address of
//!    that very output;
//! 2. an input that spends a transaction the indexer has processed before:
//!    the address of the *first mezcal-bearing output* of that transaction,
//!    whichever output the input actually spends, or UNKNOWN if it had none;
//! 3. for a mint or etching: the address of the first input's previous output;
//! 4. UNKNOWN.
//!
//! Rule 2 is plainly an approximation upstream, but it decides what the
//! canonical index says, so it is reproduced.
//!
//! KNOWN DIVERGENCE: upstream applies rule 1 to its whole prefetch batch, not
//! to the block. While it follows the tip a batch is one block and the two
//! agree. Its original bulk sync of mainnet ran in ten-block batches (aligned
//! at 898749, up to 906400), so there a parent up to nine blocks back still
//! fell under rule 1. This indexer always works block by block: for about 860
//! mints of that period the sender it records is rule 2's answer where the
//! canonical database has rule 1's. Only the `from` of those transactions'
//! events differs; no balance, supply or output does.

use super::tx::{Env, TxCtx};
use crate::db::State;
use crate::mezcalstone::address::script_address;
use crate::types::txid_bytes;
use anyhow::Result;
use bitcoin::{ScriptBuf, Transaction, Txid};

pub trait PrevoutSource {
    /// A transaction of the block being indexed.
    fn in_block(&self, txid: &Txid) -> Option<&Transaction>;
    /// The script of any output on chain (or in the mempool).
    fn script(&self, txid: &Txid, vout: u32) -> Result<Option<ScriptBuf>>;
}

/// The fallback sender of `t`, `None` for UNKNOWN.
pub fn resolve_sender(st: &State, env: &Env, t: &TxCtx) -> Result<Option<String>> {
    let tx = t.tx;
    if tx.is_coinbase() {
        return Ok(Some("COINBASE".to_string()));
    }

    for vin in &tx.input {
        if let Some(parent) = env.prevouts.in_block(&vin.previous_output.txid) {
            return Ok(parent
                .output
                .get(vin.previous_output.vout as usize)
                .and_then(|o| script_address(&o.script_pubkey, env.network)));
        }
    }

    for vin in &tx.input {
        if let Some(row) = st.tx(&txid_bytes(&vin.previous_output.txid))? {
            if row.first_utxo_address == 0 {
                return Ok(None);
            }
            return Ok(Some(st.address_string(row.first_utxo_address)?));
        }
    }

    let stone = t.stone.stone();
    if stone.is_some_and(|s| s.mint.is_some() || s.etching.is_some()) {
        let first = &tx.input[0].previous_output;
        return Ok(env
            .prevouts
            .script(&first.txid, first.vout)?
            .and_then(|script| script_address(&script, env.network)));
    }
    Ok(None)
}
