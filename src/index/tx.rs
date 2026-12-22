//! One transaction through the mezcal state machine.
//!
//! This follows the canonical `processMezcalstone` step for step: inputs,
//! genesis, etching, mint, edicts, then the bookkeeping. Where the canonical
//! code does something surprising that other implementations must agree on,
//! it is done here too and marked QUIRK. Where it would crash on input a
//! miner can put in a block, the crash is replaced by the nearest sane
//! outcome and marked BUGFIX.

use super::sender::{resolve_sender, PrevoutSource};
use super::transfer::{
    Allocation, MezcalSheet, MezcalstoneTransfer, Output, TransferRules, Transfers,
};
use crate::db::State;
use crate::mezcalstone::address::script_address;
use crate::mezcalstone::{Deciphered, EdictId, Etching};
use crate::types::*;
use anyhow::{anyhow, Result};
use bitcoin::{Network, OutPoint, Transaction};
use std::collections::HashSet;
use std::hash::{BuildHasherDefault, Hasher};

/// Hasher for outpoints: a txid is already uniformly random, so its first
/// eight bytes mixed with the output index are hash enough.
#[derive(Default)]
pub struct OutPointHasher(u64);

impl Hasher for OutPointHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        if bytes.len() >= 8 {
            self.0 ^= u64::from_le_bytes(bytes[..8].try_into().unwrap());
        } else {
            for b in bytes {
                self.0 = self.0.rotate_left(8) ^ *b as u64;
            }
        }
    }
    fn write_u32(&mut self, v: u32) {
        self.0 = (self.0 ^ v as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }
    fn write_usize(&mut self, _: usize) {}
}

/// Every unspent outpoint that holds mezcals. With it in memory, deciding that
/// a transaction is irrelevant costs one hash probe per input and no I/O.
pub type LiveSet = HashSet<OutPoint, BuildHasherDefault<OutPointHasher>>;

pub struct Env<'a> {
    pub network: Network,
    pub genesis: u32,
    /// Record a processing log for each mezcal transaction.
    pub logs: bool,
    pub prevouts: &'a dyn PrevoutSource,
}

pub struct TxCtx<'a> {
    pub tx: &'a Transaction,
    pub txid: [u8; 32],
    pub stone: &'a Deciphered,
    pub index: u32,
    pub height: u32,
}

struct Input {
    txid: [u8; 32],
    vout: u32,
    outpoint: OutPoint,
    row: UtxoRow,
}

/// Lazily resolved sender address: resolving can cost an RPC round trip and
/// most processed transactions never need it.
struct Sender<'a, 'e> {
    from_inputs: Option<String>,
    resolved: Option<String>,
    env: &'a Env<'e>,
}

impl Sender<'_, '_> {
    fn get(&mut self, st: &State, t: &TxCtx) -> Result<&str> {
        if self.resolved.is_none() {
            let sender = match self.from_inputs.take() {
                Some(address) => address,
                None => resolve_sender(st, self.env, t)?.unwrap_or_else(|| "UNKNOWN".to_string()),
            };
            self.resolved = Some(sender);
        }
        Ok(self.resolved.as_deref().unwrap())
    }
}

/// Whether `entry` can be minted by transaction `tx_index` of `block`.
///
/// QUIRK: this is the canonical `isMintOpen`, which is not the ord rule it
/// set out to copy. A bound equal to the creation block is dropped rather
/// than applied, so `mint_end == creation block` means "no end", and an
/// offset end of 0 with no height end closes the mint for good.
pub fn is_mint_open(block: u32, tx_index: u32, entry: &MezcalEntry, genesis: u32) -> bool {
    if entry.unmintable {
        return false;
    }
    if block == entry.id.block && entry.id.tx == tx_index {
        return false;
    }
    let creation =
        if entry.id == MezcalId::GENESIS { genesis as f64 } else { entry.id.block as f64 };
    let offset_start = entry.mint_offset_start.unwrap_or(0) as f64 + creation;
    let offset_end = entry.mint_offset_end.map_or(f64::INFINITY, |v| v as f64) + creation;

    // QUIRK: no cap means no limit (in ord it means no mints at all).
    if let Some(cap) = entry.mint_cap {
        if entry.mints as u128 + 1 > cap {
            return false;
        }
    }

    let mint_start = entry.mint_start.map(|v| v as f64);
    let mint_end = entry.mint_end.map(|v| v as f64);
    // `[a, b].filter(e => e !== creation).map(Number)`: null survives as 0.
    let kept = |a: Option<f64>, b: f64| -> Vec<f64> {
        let mut v = Vec::with_capacity(2);
        if a != Some(creation) {
            v.push(a.unwrap_or(0.0));
        }
        if b != creation {
            v.push(b);
        }
        v
    };
    let starts = kept(mint_start, offset_start);
    let ends = kept(mint_end, offset_end);
    let start = if starts.len() == 2 {
        mint_start.unwrap_or(creation).max(offset_start)
    } else {
        starts.first().copied().unwrap_or(creation)
    };
    let end = if ends.len() == 2 {
        mint_end.unwrap_or(offset_end).min(offset_end)
    } else {
        ends.first().copied().unwrap_or(f64::INFINITY)
    };
    let block = block as f64;
    !(start > block || end < block)
}

/// Sum of the outputs paying `address`, `None` if there is no such output.
fn paid_to(tx: &Transaction, addresses: &[Option<String>], address: &str) -> Option<u64> {
    let mut total = 0u64;
    let mut any = false;
    for (out, a) in tx.output.iter().zip(addresses) {
        if a.as_deref() == Some(address) {
            total += out.value.to_sat();
            any = true;
        }
    }
    any.then_some(total)
}

fn price_terms_met(entry: &MezcalEntry, tx: &Transaction, addresses: &[Option<String>]) -> bool {
    let Some(price) = &entry.price else {
        return true;
    };
    // BUGFIX: the canonical check converts each output value through a float's
    // decimal string, which throws (and halts the indexer) on an output below
    // 100 sats. Sats are compared directly here.
    price
        .iter()
        .all(|term| paid_to(tx, addresses, &term.pay_to).is_some_and(|paid| paid >= term.amount))
}

/// Index one transaction. Returns whether it was processed (as opposed to
/// skipped as unrelated to mezcals).
pub fn process_tx(
    st: &mut State,
    mut live: Option<&mut LiveSet>,
    env: &Env,
    t: &TxCtx,
) -> Result<bool> {
    let tx = t.tx;
    let coinbase = tx.is_coinbase();
    let genesis_coinbase = coinbase && t.height == env.genesis;

    // ---- inputs that hold mezcals ----
    let mut inputs: Vec<Input> = Vec::new();
    if !coinbase {
        for vin in &tx.input {
            if let Some(live) = live.as_deref() {
                if !live.contains(&vin.previous_output) {
                    continue;
                }
            }
            let txid = txid_bytes(&vin.previous_output.txid);
            if let Some(row) = st.utxo(&txid, vin.previous_output.vout)? {
                inputs.push(Input {
                    txid,
                    vout: vin.previous_output.vout,
                    outpoint: vin.previous_output,
                    row,
                });
            }
        }
    }

    // A transaction with no mezcal inputs and nothing to say is not ours.
    if inputs.is_empty() && !t.stone.always_processed() && !genesis_coinbase {
        return Ok(false);
    }

    st.put_tx(&t.txid, &TxRow { block: t.height, first_utxo_address: 0 });

    st.begin_log(env.logs);
    st.log(|| format!("block {} tx #{} {}", t.height, t.index, hex::encode(t.txid)));
    st.log(|| format!("mezcalstone: {}", t.stone.to_json()));
    for input in &inputs {
        st.log(|| {
            format!(
                "input {}:{} carries {}",
                hex::encode(input.txid),
                input.vout,
                sheet_json(input.row.balances.iter().copied())
            )
        });
    }

    // The sender is the owner of the first mezcal input, when there is one.
    let mut from_inputs = None;
    for input in &inputs {
        if input.row.address != ADDR_UNKNOWN && input.row.address != ADDR_OP_RETURN {
            from_inputs = Some(st.address_string(input.row.address)?);
            break;
        }
    }
    let mut sender = Sender { from_inputs, resolved: None, env };

    if genesis_coinbase {
        etch_genesis(st, t)?;
        st.log(|| "genesis: etched taco as 1:0".to_string());
    }

    // ---- outputs ----
    let addresses: Vec<Option<String>> = tx
        .output
        .iter()
        .map(|o| script_address(&o.script_pubkey, env.network))
        .collect();
    let mut outputs: Vec<Output> = Vec::with_capacity(tx.output.len());
    for address in &addresses {
        // QUIRK: an output without an address is OP_RETURN as far as the
        // protocol cares, whatever its script really is.
        let id = match address {
            Some(a) => st.address_id_or_create(a, t.height)?,
            None => ADDR_OP_RETURN,
        };
        outputs.push(Output { address: id, sheet: MezcalSheet::default() });
    }

    let mut unallocated = MezcalSheet::default();
    for input in &inputs {
        if input.row.block < t.height && input.row.balances.len() > 1 {
            // QUIRK: balances of an output from an earlier block are taken in
            // etching order, not in the order they were allocated. Upstream
            // reads them back from Postgres with an unordered SELECT that
            // usually comes out of the (utxo, mezcal) index; "usually" is as
            // far as that order can be reproduced, so the comparison tooling
            // treats the order of balances within an output as unspecified.
            let mut keyed = Vec::with_capacity(input.row.balances.len());
            for (id, amount) in &input.row.balances {
                keyed.push((st.mezcal(*id)?.map_or(u32::MAX, |m| m.seq), *id, *amount));
            }
            keyed.sort_by_key(|(seq, _, _)| *seq);
            for (_, id, amount) in keyed {
                unallocated.add(id, amount);
            }
        } else {
            for (id, amount) in &input.row.balances {
                unallocated.add(*id, *amount);
            }
        }
    }

    let stone = t.stone.stone();
    let self_id = MezcalId { block: t.height, tx: t.index };

    // ---- etching ----
    if let Some(etching) = stone.and_then(|s| s.etching.as_ref()) {
        process_etching(st, t, etching, self_id, &mut sender, &mut unallocated)?;
    }

    // ---- mint ----
    if let Some(mint) = stone.and_then(|s| s.mint) {
        process_mint(st, env, t, mint, &addresses, &mut sender, &mut unallocated)?;
    }

    // ---- edicts and leftovers ----
    st.log(|| format!("unallocated before edicts: {}", sheet_json(unallocated.iter())));
    let mut transfers = Transfers::default();
    if t.stone.is_cenotaph() {
        // Everything the inputs carried burns.
        st.log(|| "cenotaph: everything the inputs carried burns".to_string());
        transfers.burned = unallocated.clone();
    } else {
        let rules = TransferRules;
        let mut alloc = Allocation {
            unallocated: &mut unallocated,
            outputs: &mut outputs,
            transfers: &mut transfers,
        };
        for edict in stone.and_then(|s| s.edicts.as_ref()).into_iter().flatten() {
            let id = match edict.id {
                EdictId::SelfRef => self_id,
                EdictId::Id(id) => id,
                EdictId::Unmatchable => continue,
            };
            if st.mezcal(id)?.is_none() {
                continue; // an edict for a mezcal that does not exist is ignored
            }
            rules.apply_edict(&mut alloc, id, edict.amount, edict.output as u32);
        }
        rules.route_leftovers(&mut alloc, stone.and_then(|s| s.pointer));
    }

    if env.logs {
        for (vout, out) in outputs.iter().enumerate() {
            if out.sheet.has_balance() {
                let to =
                    if out.burns() { "burn".to_string() } else { st.address_string(out.address)? };
                st.log(|| {
                    format!("output {vout} ({to}) receives {}", sheet_json(out.sheet.iter()))
                });
            }
        }
    }

    // ---- events ----
    let burned = std::mem::take(&mut transfers.burned);
    let groups = transfers
        .by_address
        .iter()
        .map(|(address, sheet)| (EVENT_TRANSFER, *address, sheet))
        .chain(std::iter::once((EVENT_BURN, ADDR_OP_RETURN, &burned)));
    for (kind, to, sheet) in groups {
        for (id, amount) in sheet.iter() {
            if amount.is_zero() {
                continue;
            }
            let from = {
                let address = sender.get(st, t)?.to_string();
                st.address_id_or_create(&address, t.height)?
            };
            st.push_event(&EventRow {
                kind,
                block: t.height,
                txid: t.txid,
                mezcal: id,
                amount,
                from,
                to,
            });
        }
    }

    // ---- burnt totals ----
    // QUIRK: `burnt_amount` counts a cenotaph's inputs, or else what reached
    // the *first* address-less output. Mezcals sent to a second one vanish
    // just the same (and get their burn event) but are not added here.
    if t.stone.is_cenotaph() {
        for input in &inputs {
            for (id, amount) in &input.row.balances {
                add_burnt(st, *id, *amount)?;
            }
        }
    } else if let Some(first_burn) = outputs.iter().find(|o| o.burns()) {
        for (id, amount) in first_burn.sheet.iter() {
            add_burnt(st, id, amount)?;
        }
    }

    // ---- spend the inputs ----
    for input in &inputs {
        for (id, amount) in &input.row.balances {
            let balance = st.balance(input.row.address, *id)?;
            let rest = balance.checked_sub(*amount).ok_or_else(|| {
                anyhow!("balance of address {} in {id} would go negative", input.row.address)
            })?;
            st.set_balance(input.row.address, *id, rest);
        }
        st.spend_utxo(&input.txid, input.vout, input.row.clone(), (t.height, t.txid));
        if let Some(live) = live.as_deref_mut() {
            live.remove(&input.outpoint);
        }
    }

    // ---- create the outputs that hold something ----
    let mut first_utxo_address = 0;
    for (vout, out) in outputs.iter().enumerate() {
        if out.burns() || !out.sheet.has_balance() {
            continue;
        }
        // Zero entries (an etching without premine leaves one) still open a
        // balance row for the address; only non-zero ones are stored on the output.
        for (id, amount) in out.sheet.iter() {
            let balance = st.balance(out.address, id)?;
            st.set_balance(out.address, id, balance.add(amount));
        }
        st.create_utxo(
            &t.txid,
            vout as u32,
            UtxoRow {
                seq: 0,
                address: out.address,
                value_sats: tx.output[vout].value.to_sat(),
                block: t.height,
                balances: out.sheet.non_zero(),
                spent: None,
            },
        );
        if first_utxo_address == 0 {
            first_utxo_address = out.address;
        }
        if let Some(live) = live.as_deref_mut() {
            live.insert(OutPoint { txid: tx_id(t), vout: vout as u32 });
        }
    }
    if first_utxo_address != 0 {
        st.put_tx(&t.txid, &TxRow { block: t.height, first_utxo_address });
    }

    // A schema-failing OP_RETURN that moved nothing is not worth a log.
    let relevant = !inputs.is_empty() || t.stone.stone().is_some() || genesis_coinbase;
    if let Some(sender) = &sender.resolved {
        st.log(|| format!("sender: {sender}"));
    }
    st.end_log(&t.txid, relevant);

    Ok(true)
}

/// `{"1:0":"100",...}` without the zero entries, for log lines.
fn sheet_json(items: impl Iterator<Item = (MezcalId, Amount)>) -> String {
    let map: serde_json::Map<String, serde_json::Value> = items
        .filter(|(_, amount)| !amount.is_zero())
        .map(|(id, amount)| (id.to_string(), amount.to_string().into()))
        .collect();
    serde_json::Value::Object(map).to_string()
}

fn tx_id(t: &TxCtx) -> bitcoin::Txid {
    use bitcoin::hashes::Hash;
    let mut b = t.txid;
    b.reverse();
    bitcoin::Txid::from_byte_array(b)
}

fn add_burnt(st: &mut State, id: MezcalId, amount: Amount) -> Result<()> {
    if amount.is_zero() {
        return Ok(());
    }
    let mut entry = st.mezcal(id)?.ok_or_else(|| anyhow!("burning unknown mezcal {id}"))?;
    entry.burnt_amount = entry.burnt_amount.add(amount);
    st.put_mezcal(&entry);
    Ok(())
}

/// The genesis mezcal, etched by the coinbase of the genesis block.
fn etch_genesis(st: &mut State, t: &TxCtx) -> Result<()> {
    if st.mezcal_name_taken("taco")? {
        return Ok(());
    }
    let entry = st.create_mezcal(MezcalEntry {
        seq: 0,
        id: MezcalId::GENESIS,
        block: t.height,
        name: "taco".into(),
        symbol: "🌮".into(),
        decimals: 8,
        premine: Amount::ZERO,
        total_supply: Amount::ZERO,
        mints: 0,
        burnt_amount: Amount::ZERO,
        price: None,
        mint_cap: Some(21_000),
        mint_amount: Some(10_000_000_000),
        mint_start: Some(t.height),
        mint_end: None,
        mint_offset_start: None,
        mint_offset_end: None,
        unmintable: false,
        turbo: true,
        etch_txid: t.txid,
        deployer: ADDR_COINBASE,
    });
    st.push_event(&EventRow {
        kind: EVENT_ETCH,
        block: t.height,
        txid: t.txid,
        mezcal: entry.id,
        amount: Amount::ZERO,
        from: ADDR_COINBASE,
        to: ADDR_OP_RETURN,
    });
    Ok(())
}

fn process_etching(
    st: &mut State,
    t: &TxCtx,
    etching: &Etching,
    id: MezcalId,
    sender: &mut Sender,
    unallocated: &mut MezcalSheet,
) -> Result<()> {
    if st.mezcal(id)?.is_some() || st.mezcal_name_taken(&etching.mezcal)? {
        st.log(|| format!("etching ignored: the name {:?} is taken", etching.mezcal));
        return Ok(());
    }
    let terms = etching.terms.as_ref();
    let price = terms.and_then(|t| t.price.as_ref());
    // Flex mint: no fixed amount, the payment decides how much is minted.
    let is_flex = terms.is_some_and(|t| t.amount == 0) && price.is_some_and(|p| !p.is_empty());
    let has_cap = terms.and_then(|t| t.cap).is_some_and(|cap| cap != 0);
    if !is_flex && terms.is_some_and(|t| t.amount == 0) {
        // A zero amount is only meaningful with a price.
        st.log(|| "etching ignored: mint amount is zero and there is no price".to_string());
        return Ok(());
    }
    if is_flex && (has_cap || price.map_or(0, |p| p.len()) != 1) {
        st.log(|| "etching ignored: a flex mint takes no cap and exactly one price".to_string());
        return Ok(());
    }

    // QUIRK: a NUL symbol is replaced, because Postgres could not store it.
    let symbol =
        if etching.symbol.bytes().all(|b| b == 0) { "¤" } else { etching.symbol.as_str() };

    let deployer = {
        let address = sender.get(st, t)?.to_string();
        st.address_id_or_create(&address, t.height)?
    };
    let premine = Amount::from(etching.premine);
    let entry = st.create_mezcal(MezcalEntry {
        seq: 0,
        id,
        block: t.height,
        name: etching.mezcal.clone(),
        symbol: symbol.to_string(),
        decimals: etching.divisibility,
        premine,
        total_supply: premine,
        mints: 0,
        burnt_amount: Amount::ZERO,
        price: price.map(|p| {
            p.iter()
                .map(|t| PriceTermRow { amount: t.amount, pay_to: t.pay_to.clone() })
                .collect()
        }),
        mint_cap: terms.and_then(|t| t.cap),
        mint_amount: terms.map(|t| t.amount),
        mint_start: terms.and_then(|t| t.height.0),
        mint_end: terms.and_then(|t| t.height.1),
        mint_offset_start: terms.and_then(|t| t.offset.0),
        mint_offset_end: terms.and_then(|t| t.offset.1),
        // Without terms there is nothing to mint.
        unmintable: terms.is_none(),
        turbo: etching.turbo,
        etch_txid: t.txid,
        deployer,
    });
    st.push_event(&EventRow {
        kind: EVENT_ETCH,
        block: t.height,
        txid: t.txid,
        mezcal: entry.id,
        amount: premine,
        from: deployer,
        to: ADDR_OP_RETURN,
    });
    st.log(|| format!("etched {} as {} (premine {premine})", entry.name, entry.id));
    // The premine joins the unallocated sheet even when it is zero, which is
    // why an etching with no premine still leaves a (zero) entry behind.
    unallocated.add(entry.id, premine);
    Ok(())
}

fn process_mint(
    st: &mut State,
    env: &Env,
    t: &TxCtx,
    id: MezcalId,
    addresses: &[Option<String>],
    sender: &mut Sender,
    unallocated: &mut MezcalSheet,
) -> Result<()> {
    let Some(mut entry) = st.mezcal(id)? else {
        st.log(|| format!("mint ignored: mezcal {id} does not exist"));
        return Ok(());
    };
    if !price_terms_met(&entry, t.tx, addresses) {
        st.log(|| format!("mint of {id} ignored: price terms not met"));
        return Ok(());
    }
    if !is_mint_open(t.height, t.index, &entry, env.genesis) {
        st.log(|| {
            format!(
                "mint of {id} ignored: minting is closed ({} of {:?} minted)",
                entry.mints, entry.mint_cap
            )
        });
        return Ok(());
    }

    let fixed = entry.mint_amount.unwrap_or(0);
    let mut amount = Amount::from(fixed);
    if fixed == 0 {
        if let Some(price) = &entry.price {
            // Flex mint: amount = sats paid / price.
            let Some(term) = price.first() else {
                return Ok(());
            };
            if term.amount == 0 {
                // BUGFIX: the canonical indexer throws here and never recovers.
                return Ok(());
            }
            // QUIRK: the payment is summed as floor(btc * 1e8) in doubles, so
            // an output can count for one satoshi less than it holds.
            let mut received = 0u64;
            for (out, address) in t.tx.output.iter().zip(addresses) {
                if address.as_deref() == Some(term.pay_to.as_str()) {
                    received += ((out.value.to_sat() as f64 / 1e8) * 1e8).floor() as u64;
                }
            }
            amount = Amount::from(received / term.amount);
        }
    }
    if amount.is_zero() {
        st.log(|| format!("mint of {id} ignored: nothing to mint"));
        return Ok(());
    }
    st.log(|| format!("minted {amount} of {id} (mint #{})", entry.mints + 1));

    // QUIRK: a mint's `from` is the sender only if that address is already
    // known to the index; a mint never registers a new address.
    let from = {
        let address = sender.get(st, t)?.to_string();
        st.address_id(&address)?.unwrap_or(ADDR_UNKNOWN)
    };
    st.push_event(&EventRow {
        kind: EVENT_MINT,
        block: t.height,
        txid: t.txid,
        mezcal: id,
        // QUIRK: the event carries the mezcal's fixed mint amount, which for a
        // flex mint is zero whatever was actually minted.
        amount: Amount::from(fixed),
        from,
        to: ADDR_OP_RETURN,
    });
    entry.mints += 1;
    entry.total_supply = entry.total_supply.add(amount);
    st.put_mezcal(&entry);
    unallocated.add(id, amount);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> MezcalEntry {
        MezcalEntry {
            seq: 2,
            id: MezcalId { block: 100, tx: 5 },
            block: 100,
            name: "x".into(),
            symbol: "x".into(),
            decimals: 0,
            premine: Amount::ZERO,
            total_supply: Amount::ZERO,
            mints: 0,
            burnt_amount: Amount::ZERO,
            price: None,
            mint_cap: None,
            mint_amount: Some(1),
            mint_start: None,
            mint_end: None,
            mint_offset_start: None,
            mint_offset_end: None,
            unmintable: false,
            turbo: true,
            etch_txid: [0; 32],
            deployer: 4,
        }
    }

    #[test]
    fn mint_window() {
        let g = 50;
        let e = entry();
        assert!(is_mint_open(100, 6, &e, g));
        assert!(!is_mint_open(100, 5, &e, g), "not in the etching transaction itself");
        assert!(is_mint_open(1_000_000, 0, &e, g), "no cap and no end: open forever");

        let capped = MezcalEntry { mint_cap: Some(2), mints: 2, ..entry() };
        assert!(!is_mint_open(101, 0, &capped, g));
        assert!(is_mint_open(101, 0, &MezcalEntry { mints: 1, ..capped.clone() }, g));
        assert!(!is_mint_open(101, 0, &MezcalEntry { mint_cap: Some(0), ..entry() }, g));

        let windowed = MezcalEntry { mint_start: Some(110), mint_end: Some(120), ..entry() };
        assert!(!is_mint_open(109, 0, &windowed, g));
        assert!(is_mint_open(110, 0, &windowed, g));
        assert!(is_mint_open(120, 0, &windowed, g));
        assert!(!is_mint_open(121, 0, &windowed, g));

        let offsets =
            MezcalEntry { mint_offset_start: Some(10), mint_offset_end: Some(20), ..entry() };
        assert!(!is_mint_open(109, 0, &offsets, g));
        assert!(is_mint_open(110, 0, &offsets, g));
        assert!(!is_mint_open(121, 0, &offsets, g));

        // the tighter of height and offset wins
        let both = MezcalEntry {
            mint_start: Some(105),
            mint_offset_start: Some(10),
            mint_end: Some(130),
            mint_offset_end: Some(20),
            ..entry()
        };
        assert!(!is_mint_open(107, 0, &both, g));
        assert!(is_mint_open(115, 0, &both, g));
        assert!(!is_mint_open(125, 0, &both, g));

        // QUIRK: an end at the creation block is dropped, not applied
        assert!(is_mint_open(500, 0, &MezcalEntry { mint_end: Some(100), ..entry() }, g));
        // QUIRK: offset end 0 with no height end closes the mint outright
        assert!(!is_mint_open(100, 6, &MezcalEntry { mint_offset_end: Some(0), ..entry() }, g));
        assert!(!is_mint_open(101, 0, &MezcalEntry { unmintable: true, ..entry() }, g));

        // genesis measures from the genesis block, not from its nominal block 1
        let taco = MezcalEntry { id: MezcalId::GENESIS, mint_start: Some(g), ..entry() };
        assert!(is_mint_open(g, 1, &taco, g));
    }
}
