//! Flat TSV export of the whole index, in the same shape `scripts/dump-canonical.sh`
//! exports the canonical Postgres database, so the two can be `diff`ed.
//!
//! Row ids are deliberately absent: the canonical ids depend on how often
//! that process was restarted, not on the chain.

use crate::db::{decode, Db};
use crate::types::*;
use anyhow::Result;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

fn opt<T: ToString>(v: &Option<T>) -> String {
    v.as_ref().map_or_else(|| "\\N".to_string(), |x| x.to_string())
}

/// Postgres `array_to_json(jsonb[])` formatting of a price list.
pub fn price_json(price: &Option<Vec<PriceTermRow>>) -> String {
    match price {
        None => "\\N".to_string(),
        Some(terms) => {
            let items: Vec<String> = terms
                .iter()
                .map(|t| {
                    format!(
                        "{{\"amount\": {}, \"pay_to\": {}}}",
                        t.amount,
                        serde_json::to_string(&t.pay_to).unwrap()
                    )
                })
                .collect();
            format!("[{}]", items.join(","))
        }
    }
}

pub fn dump(db: &Db, dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let file = |name: &str| -> Result<BufWriter<File>> {
        Ok(BufWriter::new(File::create(dir.join(name))?))
    };

    let mut addresses: HashMap<u32, String> = HashMap::new();
    let mut w = file("addresses.tsv")?;
    for (k, v) in db.scan(&[key::ADDRESS_ID]) {
        let id = u32::from_be_bytes(k[1..5].try_into()?);
        let address = String::from_utf8(v.to_vec())?;
        let row: AddressRow = db.get_as(&key::address(&address))?.expect("address row");
        writeln!(w, "{address}\t{}", row.block)?;
        addresses.insert(id, address);
    }
    w.flush()?;
    let addr = |id: u32| addresses.get(&id).cloned().unwrap_or_else(|| format!("?{id}"));

    let mut w = file("mezcals.tsv")?;
    for (_, v) in db.scan(&[key::MEZCAL_SEQ]) {
        let id: MezcalId = decode(&v)?;
        let m = db.mezcal(id)?.expect("mezcal row");
        writeln!(
            w,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            m.id,
            m.block,
            m.name,
            m.symbol,
            m.total_supply,
            m.decimals,
            m.premine,
            m.mints,
            price_json(&m.price),
            opt(&m.mint_cap),
            opt(&m.mint_start),
            opt(&m.mint_end),
            opt(&m.mint_offset_start),
            opt(&m.mint_offset_end),
            opt(&m.mint_amount),
            m.burnt_amount,
            hex::encode(m.etch_txid),
            addr(m.deployer),
            m.unmintable as u8,
        )?;
    }
    w.flush()?;

    let mut w = file("utxos.tsv")?;
    let mut rows: Vec<String> = Vec::new();
    for prefix in [key::UTXO, key::SPENT] {
        for (k, v) in db.scan(&[prefix]) {
            let (txid, vout) = key::split_outpoint(&k);
            let u: UtxoRow = decode(&v)?;
            let balances: Vec<String> =
                u.balances.iter().map(|(id, a)| format!("{id}={a}")).collect();
            rows.push(format!(
                "{}\t{vout}\t{}\t{}\t{}\t{}\t{}\t{}",
                hex::encode(txid),
                addr(u.address),
                u.value_sats,
                u.block,
                opt(&u.spent.map(|s| s.0)),
                opt(&u.spent.map(|s| hex::encode(s.1))),
                balances.join(","),
            ));
        }
    }
    rows.sort();
    for row in rows {
        writeln!(w, "{row}")?;
    }
    w.flush()?;

    let mut w = file("balances.tsv")?;
    let mut rows: Vec<String> = Vec::new();
    for (k, v) in db.scan(&[key::BALANCE]) {
        let address = u32::from_be_bytes(k[1..5].try_into()?);
        let id = MezcalId::from_bytes(&k[5..13]).expect("balance key");
        let amount: Amount = decode(&v)?;
        if amount.is_zero() {
            continue;
        }
        rows.push(format!("{}\t{id}\t{amount}", addr(address)));
    }
    rows.sort();
    for row in rows {
        writeln!(w, "{row}")?;
    }
    w.flush()?;

    let mut w = file("events.tsv")?;
    for (_, v) in db.scan(&[key::EVENT]) {
        let e: EventRow = decode(&v)?;
        writeln!(
            w,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            e.kind,
            e.block,
            hex::encode(e.txid),
            e.mezcal,
            e.amount,
            addr(e.from),
            addr(e.to)
        )?;
    }
    w.flush()?;

    let mut w = file("transactions.tsv")?;
    for (k, v) in db.scan(&[key::TX]) {
        let row: TxRow = decode(&v)?;
        writeln!(w, "{}\t{}", hex::encode(&k[1..33]), row.block)?;
    }
    w.flush()?;

    let mut w = file("height")?;
    writeln!(w, "{}", db.height()?.map_or(-1, |h| h as i64))?;
    w.flush()?;
    Ok(())
}
