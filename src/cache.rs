//! The API's in-memory view of the index.
//!
//! The canonical server answers its hot endpoints from a set of maps it
//! rebuilds from Postgres after every batch. This is the same set of maps,
//! built from RocksDB, with two differences in how it is handled:
//!
//! * a rebuild produces a whole new immutable `Cache` that is swapped in
//!   atomically, so a request never sees etchings from one block and events
//!   from another (upstream mutates the live maps one after the other);
//! * rows are kept compact and rendered to JSON per request, instead of
//!   holding every event as a fully joined object. Upstream holds its entire
//!   event history that way, which is most of its multi-gigabyte footprint.

use crate::db::{decode, Db};
use crate::types::*;
use anyhow::Result;
use serde_json::{json, Map, Number, Value};
use std::collections::HashMap;
use std::str::FromStr;
use std::sync::Arc;

pub struct MezcalView {
    pub entry: MezcalEntry,
    /// Holders with a positive balance, largest first.
    pub holders: Vec<(Arc<str>, Amount)>,
    /// As `/etchings/info` returns it: with `id` and `total_holders`.
    pub full: Value,
    /// As it appears nested under a utxo or a balance.
    pub nested: Value,
    /// The nested form before the canonical `simplify` pass: the etch
    /// transaction and the deployer are still one-key objects.
    pub nested_raw: Value,
}

pub struct EventView {
    pub id: u64,
    pub kind: u8,
    pub block: u32,
    pub amount: Amount,
    pub from: Arc<str>,
    pub to: Arc<str>,
    pub txid: [u8; 32],
    pub mezcal: Option<u32>,
}

/// One `(utxo, mezcal)` balance of an unspent output.
pub struct UtxoBalanceView {
    pub txid: [u8; 32],
    pub vout: u32,
    pub value_sats: u64,
    pub block: u32,
    pub mezcal: u32,
    pub balance: Amount,
}

#[derive(Default)]
pub struct Cache {
    /// In etching order.
    pub mezcals: Vec<MezcalView>,
    by_id: HashMap<MezcalId, u32>,
    by_name: HashMap<String, u32>,
    by_seq: HashMap<u32, u32>,
    /// Per address: `(mezcal, balance)` in etching order.
    balances: HashMap<Arc<str>, Vec<(u32, Amount)>>,
    utxos: HashMap<Arc<str>, Vec<UtxoBalanceView>>,
    /// Newest first. Events whose two addresses are equal are left out.
    pub events: Vec<EventView>,
    events_by_address: HashMap<Arc<str>, Vec<u32>>,
    events_by_txid: HashMap<[u8; 32], Vec<u32>>,
}

pub const EVENT_LABELS: [&str; 4] = ["ETCH", "MINT", "TRANSFER", "BURN"];

fn opt_num<T: Into<Value> + Copy>(v: Option<T>) -> Value {
    v.map_or(Value::Null, Into::into)
}

fn opt_str<T: ToString>(v: Option<T>) -> Value {
    v.map_or(Value::Null, |x| Value::String(x.to_string()))
}

/// A JSON number with every digit, however large.
pub fn big_number(amount: Amount) -> Value {
    Value::Number(Number::from_str(&amount.to_string()).expect("decimal digits are a number"))
}

pub fn txid_hex(txid: &[u8; 32]) -> String {
    hex::encode(txid)
}

enum Form {
    Full { holders: usize },
    Nested,
    NestedRaw,
}

fn mezcal_json(m: &MezcalEntry, etch_tx: &str, deployer: &str, form: Form) -> Value {
    let mut o = Map::new();
    if matches!(form, Form::Full { .. }) {
        o.insert("id".into(), m.seq.into());
    }
    o.insert("mezcal_protocol_id".into(), m.id.to_string().into());
    o.insert("block".into(), m.block.into());
    o.insert("name".into(), m.name.clone().into());
    o.insert("symbol".into(), m.symbol.clone().into());
    o.insert("total_supply".into(), m.total_supply.to_string().into());
    o.insert("decimals".into(), m.decimals.into());
    o.insert("premine".into(), m.premine.to_string().into());
    o.insert("mints".into(), m.mints.to_string().into());
    o.insert(
        "price".into(),
        m.price.as_ref().map_or(Value::Null, |terms| {
            terms
                .iter()
                .map(|t| json!({ "amount": t.amount, "pay_to": t.pay_to }))
                .collect()
        }),
    );
    o.insert("mint_cap".into(), opt_str(m.mint_cap));
    o.insert("mint_start".into(), opt_num(m.mint_start));
    o.insert("mint_end".into(), opt_num(m.mint_end));
    o.insert("mint_offset_start".into(), opt_num(m.mint_offset_start));
    o.insert("mint_offset_end".into(), opt_num(m.mint_offset_end));
    o.insert("mint_amount".into(), opt_str(m.mint_amount));
    o.insert("burnt_amount".into(), m.burnt_amount.to_string().into());
    o.insert("unmintable".into(), (m.unmintable as u8).into());
    match form {
        Form::Full { holders } => {
            // COUNT(*) comes out of Postgres as a bigint, i.e. a string.
            o.insert("total_holders".into(), holders.to_string().into());
            o.insert("etch_transaction".into(), etch_tx.into());
            o.insert("deployer_address".into(), deployer.into());
        }
        Form::Nested => {
            o.insert("etch_transaction".into(), etch_tx.into());
            o.insert("deployer_address".into(), deployer.into());
        }
        Form::NestedRaw => {
            o.insert("etch_transaction".into(), json!({ "hash": etch_tx }));
            o.insert("deployer_address".into(), json!({ "address": deployer }));
        }
    }
    Value::Object(o)
}

struct Addresses<'a> {
    db: &'a Db,
    seen: HashMap<u32, Arc<str>>,
}

impl Addresses<'_> {
    fn get(&mut self, id: u32) -> Result<Arc<str>> {
        if let Some(a) = self.seen.get(&id) {
            return Ok(Arc::clone(a));
        }
        let a: Arc<str> = Arc::from(self.db.address_string(id)?);
        self.seen.insert(id, Arc::clone(&a));
        Ok(a)
    }
}

impl Cache {
    pub fn build(db: &Db) -> Result<Cache> {
        let mut addresses = Addresses { db, seen: HashMap::new() };
        let mut cache = Cache::default();

        // ---- holders ----
        let mut holders: HashMap<MezcalId, Vec<(u32, Amount)>> = HashMap::new();
        for (k, v) in db.scan(&[key::BALANCE]) {
            let amount: Amount = decode(&v)?;
            if amount.is_zero() {
                continue;
            }
            let address = u32::from_be_bytes(k[1..5].try_into()?);
            let id = MezcalId::from_bytes(&k[5..13]).expect("balance key");
            holders.entry(id).or_default().push((address, amount));
        }

        // ---- mezcals, in etching order ----
        for (_, v) in db.scan(&[key::MEZCAL_SEQ]) {
            let id: MezcalId = decode(&v)?;
            let Some(entry) = db.mezcal(id)? else {
                continue;
            };
            let mut rows = holders.remove(&id).unwrap_or_default();
            // Largest first; ties by address id, i.e. by who showed up first.
            rows.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            let mut named = Vec::with_capacity(rows.len());
            for (address, amount) in rows {
                named.push((addresses.get(address)?, amount));
            }
            let etch_tx = txid_hex(&entry.etch_txid);
            let deployer = addresses.get(entry.deployer)?;
            let index = cache.mezcals.len() as u32;
            cache.by_id.insert(entry.id, index);
            cache.by_name.insert(entry.name.to_lowercase(), index);
            cache.by_seq.insert(entry.seq, index);
            for (address, amount) in &named {
                cache.balances.entry(Arc::clone(address)).or_default().push((index, *amount));
            }
            cache.mezcals.push(MezcalView {
                full: mezcal_json(&entry, &etch_tx, &deployer, Form::Full { holders: named.len() }),
                nested: mezcal_json(&entry, &etch_tx, &deployer, Form::Nested),
                nested_raw: mezcal_json(&entry, &etch_tx, &deployer, Form::NestedRaw),
                holders: named,
                entry,
            });
        }

        // ---- unspent outputs, in creation order ----
        let mut utxos: Vec<([u8; 32], u32, UtxoRow)> = Vec::new();
        for (k, v) in db.scan(&[key::UTXO]) {
            let (txid, vout) = key::split_outpoint(&k);
            utxos.push((txid, vout, decode(&v)?));
        }
        utxos.sort_by_key(|(_, _, row)| row.seq);
        for (txid, vout, row) in utxos {
            let address = addresses.get(row.address)?;
            let list = cache.utxos.entry(address).or_default();
            for (id, balance) in &row.balances {
                let Some(mezcal) = cache.by_id.get(id) else {
                    continue;
                };
                list.push(UtxoBalanceView {
                    txid,
                    vout,
                    value_sats: row.value_sats,
                    block: row.block,
                    mezcal: *mezcal,
                    balance: *balance,
                });
            }
        }

        // ---- events, newest first ----
        let mut events: Vec<EventView> = Vec::new();
        for (k, v) in db.scan(&[key::EVENT]) {
            let e: EventRow = decode(&v)?;
            if e.from == e.to {
                continue;
            }
            events.push(EventView {
                id: u64::from_be_bytes(k[1..9].try_into()?),
                kind: e.kind,
                block: e.block,
                amount: e.amount,
                from: addresses.get(e.from)?,
                to: addresses.get(e.to)?,
                txid: e.txid,
                mezcal: cache.by_id.get(&e.mezcal).copied(),
            });
        }
        events.reverse();
        for (i, e) in events.iter().enumerate() {
            cache.events_by_address.entry(Arc::clone(&e.from)).or_default().push(i as u32);
            cache.events_by_address.entry(Arc::clone(&e.to)).or_default().push(i as u32);
            cache.events_by_txid.entry(e.txid).or_default().push(i as u32);
        }
        cache.events = events;
        Ok(cache)
    }

    /// By protocol id, else by name (case-insensitively).
    pub fn mezcal(&self, identifier: &str) -> Option<&MezcalView> {
        let index = MezcalId::parse(identifier)
            .and_then(|id| self.by_id.get(&id))
            .or_else(|| self.by_name.get(&identifier.to_lowercase()))?;
        self.mezcals.get(*index as usize)
    }

    pub fn mezcal_by_id(&self, id: MezcalId) -> Option<&MezcalView> {
        self.by_id.get(&id).and_then(|i| self.mezcals.get(*i as usize))
    }

    pub fn mezcal_at(&self, index: u32) -> &MezcalView {
        &self.mezcals[index as usize]
    }

    pub fn balances(&self, address: &str) -> &[(u32, Amount)] {
        self.balances.get(address).map_or(&[], Vec::as_slice)
    }

    pub fn utxos(&self, address: &str) -> Option<&[UtxoBalanceView]> {
        self.utxos.get(address).map(Vec::as_slice)
    }

    pub fn events_of_address(&self, address: &str) -> Option<&[u32]> {
        self.events_by_address.get(address).map(Vec::as_slice)
    }

    pub fn events_of_tx(&self, txid: &[u8; 32]) -> &[u32] {
        self.events_by_txid.get(txid).map_or(&[], Vec::as_slice)
    }

    /// An event as the events endpoint returns it.
    pub fn event_json(&self, e: &EventView) -> Value {
        let mut o = Map::new();
        o.insert("id".into(), e.id.to_string().into());
        o.insert("type".into(), EVENT_LABELS[e.kind as usize & 3].into());
        o.insert("block".into(), e.block.into());
        o.insert("amount".into(), e.amount.to_string().into());
        o.insert("from_address".into(), (&*e.from).into());
        o.insert("to_address".into(), (&*e.to).into());
        o.insert("transaction".into(), txid_hex(&e.txid).into());
        o.insert("mezcal".into(), e.mezcal.map_or(Value::Null, |m| self.mezcal_at(m).full.clone()));
        Value::Object(o)
    }

    /// One row of `/utxos/:address`.
    pub fn utxo_balance_json(&self, u: &UtxoBalanceView, address: &str) -> Value {
        json!({
            "balance": u.balance.to_string(),
            "utxo": {
                "value_sats": u.value_sats.to_string(),
                "block": u.block,
                "vout_index": u.vout,
                "block_spent": null,
                "transaction": txid_hex(&u.txid),
                "transaction_spent": null,
                "address": address,
            },
            "mezcal": self.mezcal_at(u.mezcal).nested,
        })
    }
}
