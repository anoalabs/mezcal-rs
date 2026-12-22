//! Test entry point: index synthetic blocks from a JSON file into a scratch
//! database and print the resulting index in the normalised form of
//! `scripts/fuzz/state-harness.ts`, which does the same with the canonical
//! TypeScript indexer.

use crate::bitcoind::prepare;
use crate::db::{decode, Db, State};
use crate::index::sender::PrevoutSource;
use crate::index::tx::{process_tx, Env, LiveSet, TxCtx};
use crate::types::*;
use anyhow::{anyhow, Result};
use bitcoin::consensus::deserialize;
use bitcoin::{Block, Network, ScriptBuf, Transaction, Txid};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;

struct Prevouts<'a> {
    block: &'a crate::bitcoind::PreparedBlock,
    funding: &'a HashMap<Txid, Vec<ScriptBuf>>,
}

impl PrevoutSource for Prevouts<'_> {
    fn in_block(&self, txid: &Txid) -> Option<&Transaction> {
        self.block.transaction(txid)
    }
    fn script(&self, txid: &Txid, vout: u32) -> Result<Option<ScriptBuf>> {
        Ok(self.funding.get(txid).and_then(|outs| outs.get(vout as usize).cloned()))
    }
}

pub fn run(input: &Path, scratch: &Path) -> Result<()> {
    const GENESIS: u32 = 898_750;
    let network = Network::Bitcoin;
    let doc: Value = serde_json::from_str(&std::fs::read_to_string(input)?)?;
    let mut funding: HashMap<Txid, Vec<ScriptBuf>> = HashMap::new();
    for (txid, tx) in doc["funding"].as_object().ok_or_else(|| anyhow!("funding"))? {
        let outs = tx["vout"]
            .as_array()
            .ok_or_else(|| anyhow!("funding vout"))?
            .iter()
            .map(|o| ScriptBuf::from_hex(o["scriptPubKey"]["hex"].as_str().unwrap_or("")))
            .collect::<Result<Vec<_>, _>>()?;
        funding.insert(txid.parse()?, outs);
    }

    // The node also knows every transaction of the chain itself.
    for block in doc["blocks"].as_array().ok_or_else(|| anyhow!("blocks"))? {
        for t in block["tx"].as_array().ok_or_else(|| anyhow!("tx"))? {
            let tx: Transaction = deserialize(&hex::decode(t["hex"].as_str().unwrap_or(""))?)?;
            funding.insert(
                tx.compute_txid(),
                tx.output.into_iter().map(|o| o.script_pubkey).collect(),
            );
        }
    }

    let _ = std::fs::remove_dir_all(scratch);
    let db = Db::open(scratch, 16)?;
    let mut live = LiveSet::default();
    for block in doc["blocks"].as_array().ok_or_else(|| anyhow!("blocks"))? {
        let height = block["height"].as_u64().ok_or_else(|| anyhow!("height"))? as u32;
        let txdata = block["tx"]
            .as_array()
            .ok_or_else(|| anyhow!("tx"))?
            .iter()
            .map(|t| {
                Ok(deserialize::<Transaction>(&hex::decode(t["hex"].as_str().unwrap_or(""))?)?)
            })
            .collect::<Result<Vec<_>>>()?;
        let header = bitcoin::constants::genesis_block(network).header;
        let prepared = prepare(height, Block { header, txdata }, network);
        let mut st = State::new(&db)?;
        if db.height()?.is_none() {
            for name in SENTINEL_ADDRESSES {
                st.address_id_or_create(name, GENESIS)?;
            }
        }
        let prevouts = Prevouts { block: &prepared, funding: &funding };
        let env = Env { network, genesis: GENESIS, logs: false, prevouts: &prevouts };
        for (index, tx) in prepared.txs.iter().enumerate() {
            let ctx = TxCtx {
                tx,
                txid: txid_bytes(&prepared.txids[index]),
                stone: &prepared.stones[index],
                index: index as u32,
                height,
            };
            process_tx(&mut st, Some(&mut live), &env, &ctx)?;
        }
        st.commit(height, [0; 32], 1_000_000)?;
    }

    let mut addresses: HashMap<u32, String> = HashMap::new();
    let mut address_list = Vec::new();
    for (k, v) in db.scan(&[key::ADDRESS_ID]) {
        let address = String::from_utf8(v.to_vec())?;
        addresses.insert(u32::from_be_bytes(k[1..5].try_into()?), address.clone());
        address_list.push(address);
    }
    let addr = |id: u32| addresses.get(&id).cloned().unwrap_or_default();
    let opt = |v: Option<u128>| v.map(|x| x.to_string());

    let mut mezcals = Vec::new();
    for (_, v) in db.scan(&[key::MEZCAL_SEQ]) {
        let m = db.mezcal(decode::<MezcalId>(&v)?)?.ok_or_else(|| anyhow!("mezcal"))?;
        mezcals.push(json!({
            "id": m.id.to_string(), "block": m.block, "name": m.name, "symbol": hex::encode(m.symbol.as_bytes()),
            "decimals": m.decimals, "total_supply": m.total_supply.to_string(), "premine": m.premine.to_string(),
            "mints": m.mints.to_string(), "burnt": m.burnt_amount.to_string(),
            "price": m.price.as_ref().map(|p| p.iter().map(|t| json!([t.amount.to_string(), t.pay_to])).collect::<Vec<_>>()),
            "cap": opt(m.mint_cap), "amount": opt(m.mint_amount), "start": m.mint_start, "end": m.mint_end,
            "ostart": m.mint_offset_start, "oend": m.mint_offset_end, "unmintable": m.unmintable as u8,
            "etch_tx": hex::encode(m.etch_txid), "deployer": addr(m.deployer),
        }));
    }

    let mut utxos = Vec::new();
    for prefix in [key::UTXO, key::SPENT] {
        for (k, v) in db.scan(&[prefix]) {
            let (txid, vout) = key::split_outpoint(&k);
            let u: UtxoRow = decode(&v)?;
            let mut balances: Vec<String> =
                u.balances.iter().map(|(id, a)| format!("{id}={a}")).collect();
            balances.sort();
            let null = String::new(); // Array.join renders null as an empty string
            utxos.push(format!(
                "{}|{vout}|{}|{}|{}|{}|{}|{}",
                hex::encode(txid),
                addr(u.address),
                u.value_sats,
                u.block,
                u.spent.map_or(null.clone(), |s| s.0.to_string()),
                u.spent.map_or(null.clone(), |s| hex::encode(s.1)),
                balances.join(",")
            ));
        }
    }
    utxos.sort();

    let mut balances = Vec::new();
    for (k, v) in db.scan(&[key::BALANCE]) {
        let amount: Amount = decode(&v)?;
        if !amount.is_zero() {
            let id = MezcalId::from_bytes(&k[5..13]).ok_or_else(|| anyhow!("balance key"))?;
            balances
                .push(format!("{}|{id}|{amount}", addr(u32::from_be_bytes(k[1..5].try_into()?))));
        }
    }
    balances.sort();

    // Events: transactions in order, the lines of one transaction sorted.
    let mut events: Vec<String> = Vec::new();
    let mut bucket: Vec<String> = Vec::new();
    let mut current: Option<[u8; 32]> = None;
    for (_, v) in db.scan(&[key::EVENT]) {
        let e: EventRow = decode(&v)?;
        if current != Some(e.txid) {
            bucket.sort();
            events.append(&mut bucket);
            current = Some(e.txid);
        }
        bucket.push(format!(
            "{}|{}|{}|{}|{}|{}",
            hex::encode(e.txid),
            e.kind,
            e.mezcal,
            e.amount,
            addr(e.from),
            addr(e.to)
        ));
    }
    bucket.sort();
    events.append(&mut bucket);

    let mut transactions: Vec<String> =
        db.scan(&[key::TX]).map(|(k, _)| hex::encode(&k[1..33])).collect();
    transactions.sort();

    println!(
        "{}",
        json!({ "crashed": null, "addresses": address_list, "mezcals": mezcals, "utxos": utxos,
                "balances": balances, "events": events, "transactions": transactions })
    );
    drop(db);
    let _ = std::fs::remove_dir_all(scratch);
    Ok(())
}
