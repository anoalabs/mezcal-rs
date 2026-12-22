//! Mezcalstone decoding: OP_RETURN script -> payload -> JSON -> validated stone.
//!
//! This is a port of the canonical `decipher` and the zod schema behind it
//! (`mezcal/src/lib/mezcalstone.ts`, zod 3.24.4). Every acceptance rule here is
//! consensus: a stone one implementation accepts and the other calls a
//! cenotaph burns somebody's balance on one side only.

pub mod address;
pub mod script;

use crate::js::{self, json::Value};
use crate::types::MezcalId;
use bitcoin::{Network, Transaction};

const MAX_U32: f64 = 4_294_967_295.0;
const MAX_SATOSHI: f64 = 2_100_000_000_000_000.0;
const PROTOCOL_TAGS: [&str; 3] = ["mezcal", "https://mezcal.sh", "https://t.me/mezcalbtc"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EdictId {
    /// The literal `"0:0"`: the mezcal this very transaction etches.
    SelfRef,
    Id(MezcalId),
    /// Passed the schema but can never name a mezcal (a leading zero, a
    /// component past u32). The canonical indexer compares ids as strings, so
    /// such an edict is skipped rather than rejected.
    Unmatchable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Edict {
    pub id: EdictId,
    pub amount: u128,
    pub output: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PriceTerm {
    pub amount: u64,
    pub pay_to: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Terms {
    pub price: Option<Vec<PriceTerm>>,
    pub amount: u128,
    pub cap: Option<u128>,
    pub height: (Option<u32>, Option<u32>),
    pub offset: (Option<u32>, Option<u32>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Etching {
    pub divisibility: u8,
    pub premine: u128,
    pub mezcal: String,
    pub symbol: String,
    pub terms: Option<Terms>,
    pub turbo: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Mezcalstone {
    pub edicts: Option<Vec<Edict>>,
    pub etching: Option<Etching>,
    pub mint: Option<MezcalId>,
    pub pointer: Option<u32>,
}

/// What a transaction's OP_RETURN amounts to.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Deciphered {
    /// No OP_RETURN output: not a mezcal transaction, though it may still
    /// move mezcals held by its inputs.
    #[default]
    None,
    /// The inputs' mezcals burn. `issues` records *why* it is a cenotaph: the
    /// payload parsed as JSON but failed the schema. It changes nothing about
    /// the burn, but the canonical indexer records a transaction row (and an
    /// address row per output) for exactly these, and that bookkeeping feeds
    /// back into how it later attributes senders.
    Cenotaph {
        issues: bool,
    },
    Stone(Mezcalstone),
}

impl Deciphered {
    /// Whether the canonical indexer processes this transaction even when it
    /// spends no mezcals (its decoded object has more than the `cenotaph` key).
    #[inline]
    pub fn always_processed(&self) -> bool {
        matches!(self, Deciphered::Stone(_) | Deciphered::Cenotaph { issues: true })
    }

    #[inline]
    pub fn is_cenotaph(&self) -> bool {
        matches!(self, Deciphered::Cenotaph { .. })
    }

    #[inline]
    pub fn stone(&self) -> Option<&Mezcalstone> {
        match self {
            Deciphered::Stone(s) => Some(s),
            _ => None,
        }
    }
}

impl Deciphered {
    /// A JSON rendering for logs and for the decoder's differential test.
    pub fn to_json(&self) -> serde_json::Value {
        use serde_json::{json, Map, Value};
        let stone = match self {
            Deciphered::None => return Value::Null,
            Deciphered::Cenotaph { issues } => {
                return json!({ "cenotaph": true, "schema_issues": issues })
            }
            Deciphered::Stone(stone) => stone,
        };
        let mut o = Map::new();
        if let Some(edicts) = &stone.edicts {
            let rows: Vec<Value> = edicts
                .iter()
                .map(|e| {
                    let id = match e.id {
                        EdictId::SelfRef => "self".to_string(),
                        EdictId::Id(id) => id.to_string(),
                        EdictId::Unmatchable => "unmatchable".to_string(),
                    };
                    json!([id, e.amount.to_string(), e.output])
                })
                .collect();
            o.insert("edicts".into(), Value::Array(rows));
        }
        if let Some(e) = &stone.etching {
            let terms = match &e.terms {
                None => Value::Null,
                Some(t) => json!({
                    "price": t.price.as_ref().map(|p| p.iter().map(|x| json!([x.amount.to_string(), x.pay_to])).collect::<Vec<_>>()),
                    "amount": t.amount.to_string(),
                    "cap": t.cap.map(|c| c.to_string()),
                    "height": [t.height.0, t.height.1],
                    "offset": [t.offset.0, t.offset.1],
                }),
            };
            o.insert(
                "etching".into(),
                json!({
                    "d": e.divisibility,
                    "premine": e.premine.to_string(),
                    "name": e.mezcal,
                    "symbol": hex::encode(e.symbol.as_bytes()),
                    "turbo": e.turbo,
                    "terms": terms,
                }),
            );
        }
        if let Some(mint) = stone.mint {
            o.insert("mint".into(), json!(mint.to_string()));
        }
        if let Some(pointer) = stone.pointer {
            o.insert("pointer".into(), json!(pointer));
        }
        Value::Object(o)
    }
}

// ---- schema primitives ----------------------------------------------------

/// `z.number().int().nonnegative().max(max)`
fn uint(v: &Value, max: f64) -> Option<u64> {
    match v {
        Value::Num(n) if js::is_integer(*n) && *n >= 0.0 && *n <= max => Some(*n as u64),
        _ => None,
    }
}

/// A mezcal amount: a non-empty string `BigInt` accepts, within u128.
fn amount(v: &Value) -> Option<u128> {
    match v {
        Value::Str(s) if !s.is_empty() => js::bigint_u128(s),
        _ => None,
    }
}

/// The `satoshi` preprocess: a numeric string is cast when it is a safe
/// integer in range, then the result must be an integer number in range.
fn satoshi(v: &Value) -> Option<u64> {
    let n = match v {
        Value::Str(s) if !js::trim(s).is_empty() => {
            let n = js::number(s);
            if !(js::is_safe_integer(n) && n >= 0.0 && n <= MAX_SATOSHI) {
                return None;
            }
            n
        }
        Value::Num(n) => *n,
        _ => return None,
    };
    (js::is_integer(n) && n >= 0.0 && n <= MAX_SATOSHI).then_some(n as u64)
}

fn object(v: &Value) -> Option<&Value> {
    matches!(v, Value::Obj(_)).then_some(v)
}

fn nullable_u32_pair(v: Option<&Value>) -> Option<(Option<u32>, Option<u32>)> {
    let Some(Value::Arr(items)) = v else {
        return None;
    };
    if items.len() != 2 {
        return None;
    }
    let one = |x: &Value| match x {
        Value::Null => Some(None),
        other => uint(other, MAX_U32).map(|n| Some(n as u32)),
    };
    Some((one(&items[0])?, one(&items[1])?))
}

fn edict_id(s: &str) -> Option<(EdictId, bool)> {
    let (block, tx) = js::split_id(s)?;
    let zero = |x: &str| x.bytes().all(|c| c == b'0');
    // `Number(block) === 0 && Number(tx) !== 0`
    let bad_zero = zero(block) && !zero(tx);
    let id = if s == "0:0" {
        EdictId::SelfRef
    } else {
        match (canonical_u32(block), canonical_u32(tx)) {
            (Some(block), Some(tx)) => EdictId::Id(MezcalId { block, tx }),
            _ => EdictId::Unmatchable,
        }
    };
    Some((id, bad_zero))
}

/// A decimal string exactly as `String(u32)` would print it.
fn canonical_u32(s: &str) -> Option<u32> {
    if s.len() > 1 && s.starts_with('0') {
        return None;
    }
    s.parse::<u32>().ok()
}

fn parse_edict(v: &Value) -> Option<(Edict, bool)> {
    let (id, amt, output) = match v {
        Value::Obj(_) => (v.get("id")?, v.get("amount")?, v.get("output")?),
        Value::Arr(items) if items.len() == 3 => (&items[0], &items[1], &items[2]),
        _ => return None,
    };
    let Value::Str(id) = id else {
        return None;
    };
    let (id, bad_zero) = edict_id(id)?;
    Some((Edict { id, amount: amount(amt)?, output: uint(output, 255.0)? as u8 }, bad_zero))
}

fn parse_price(v: &Value, network: Network) -> Option<Vec<PriceTerm>> {
    // preprocess: an array is taken as is, a lone value is wrapped, null is
    // left alone and then fails `z.array`.
    let single;
    let items: &[Value] = match v {
        Value::Arr(items) => items,
        Value::Null => return None,
        other => {
            single = [other.clone()];
            &single
        }
    };
    items
        .iter()
        .map(|item| {
            let item = object(item)?;
            let amount = satoshi(item.get("amount")?)?;
            let Value::Str(pay_to) = item.get("pay_to")? else {
                return None;
            };
            // `.trim()` is a transform: the trimmed string is what gets stored.
            let pay_to = js::trim(pay_to).to_string();
            address::is_valid_pay_to(&pay_to, network).then_some(PriceTerm { amount, pay_to })
        })
        .collect()
}

fn parse_terms(v: &Value, network: Network) -> Option<Terms> {
    let price = match v.get("price") {
        None => None,
        Some(p) => Some(parse_price(p, network)?),
    };
    let cap = match v.get("cap") {
        None | Some(Value::Null) => None,
        Some(c) => Some(amount(c)?),
    };
    Some(Terms {
        price,
        amount: amount(v.get("amount")?)?,
        cap,
        height: nullable_u32_pair(v.get("height"))?,
        offset: nullable_u32_pair(v.get("offset"))?,
    })
}

fn parse_etching(v: &Value, network: Network) -> Option<Etching> {
    let v = object(v)?;
    let divisibility = uint(v.get("divisibility")?, 18.0)? as u8;
    let premine = amount(v.get("premine")?)?;
    let Value::Str(name) = v.get("mezcal")? else {
        return None;
    };
    let name_ok = (1..=15).contains(&name.len())
        && name.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-');
    if !name_ok {
        return None;
    }
    let Value::Str(symbol) = v.get("symbol")? else {
        return None;
    };
    // `[...symbol].length === 1`: exactly one code point.
    if symbol.chars().count() != 1 {
        return None;
    }
    // `terms` is a union of the terms object and null: the key is mandatory.
    let terms = match v.get("terms")? {
        Value::Null => None,
        t @ Value::Obj(_) => Some(parse_terms(t, network)?),
        _ => return None,
    };
    let turbo = match v.get("turbo") {
        None => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => return None,
    };
    Some(Etching {
        divisibility,
        premine,
        mezcal: name.clone(),
        symbol: symbol.clone(),
        terms,
        turbo,
    })
}

/// The mint id, normalised the way `Number()` normalises it ("007:01" -> 7:1).
fn parse_mint(v: &Value) -> Option<MezcalId> {
    let Value::Str(s) = v else {
        return None;
    };
    let (block, tx) = js::split_id(s)?;
    let num = |x: &str| {
        let t = x.trim_start_matches('0');
        if t.is_empty() {
            Some(0u32)
        } else {
            // BUGFIX: a component past u32 makes the canonical zod transform
            // throw out of `safeParse` and take the whole indexer down. Here
            // it is an ordinary schema failure.
            t.parse::<u32>().ok()
        }
    };
    Some(MezcalId { block: num(block)?, tx: num(tx)? })
}

/// `MezcalstoneSchema.safeParse`: the stone plus whether any edict names
/// block zero with a non-zero index.
fn parse_stone(v: &Value, network: Network) -> Option<(Mezcalstone, bool)> {
    let Value::Obj(items) = v else {
        return None;
    };
    // `.strict()`
    if !items
        .iter()
        .all(|(k, _)| matches!(k.as_str(), "p" | "edicts" | "etching" | "mint" | "pointer"))
    {
        return None;
    }
    match v.get("p")? {
        Value::Str(p) if PROTOCOL_TAGS.contains(&p.as_str()) => {}
        _ => return None,
    }
    let mut bad_zero = false;
    let edicts = match v.get("edicts") {
        None => None,
        Some(Value::Arr(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                let (edict, bad) = parse_edict(item)?;
                bad_zero |= bad;
                out.push(edict);
            }
            Some(out)
        }
        Some(_) => return None,
    };
    let etching = match v.get("etching") {
        None => None,
        Some(e) => Some(parse_etching(e, network)?),
    };
    let mint = match v.get("mint") {
        None => None,
        Some(m) => Some(parse_mint(m)?),
    };
    let pointer = match v.get("pointer") {
        None => None,
        Some(p) => Some(uint(p, MAX_U32)? as u32),
    };
    Some((Mezcalstone { edicts, etching, mint, pointer }, bad_zero))
}

/// Decode an OP_RETURN payload for a transaction with `outputs` outputs.
pub fn decipher_payload(payload: &[u8], outputs: usize, network: Network) -> Deciphered {
    // `Buffer.toString("utf8")`: invalid sequences become U+FFFD.
    let text = String::from_utf8_lossy(payload);
    let Some(value) = js::json::parse(&text) else {
        return Deciphered::Cenotaph { issues: false };
    };
    let Some((stone, bad_zero)) = parse_stone(&value, network) else {
        return Deciphered::Cenotaph { issues: true };
    };
    // An edict may only name an existing output: `output == outputs` (the
    // runes "split across all outputs" form) is a cenotaph here.
    let bad_output = stone.edicts.iter().flatten().any(|e| e.output as usize + 1 > outputs);
    if bad_output || bad_zero {
        return Deciphered::Cenotaph { issues: false };
    }
    Deciphered::Stone(stone)
}

/// The canonical `decipher`: the first OP_RETURN output decides.
pub fn decipher(tx: &Transaction, network: Network) -> Deciphered {
    let Some(out) = tx.output.iter().find(|o| script::is_op_return(o.script_pubkey.as_bytes()))
    else {
        return Deciphered::None;
    };
    match script::op_return_payload(out.script_pubkey.as_bytes()) {
        None => Deciphered::Cenotaph { issues: false },
        Some(payload) => decipher_payload(&payload, tx.output.len(), network),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(json: &str) -> Deciphered {
        decipher_payload(json.as_bytes(), 3, Network::Bitcoin)
    }

    fn stone(json: &str) -> Mezcalstone {
        match d(json) {
            Deciphered::Stone(s) => s,
            other => panic!("expected a stone for {json}, got {other:?}"),
        }
    }

    const ISSUES: Deciphered = Deciphered::Cenotaph { issues: true };
    const BARE: Deciphered = Deciphered::Cenotaph { issues: false };

    #[test]
    fn mint_and_pointer() {
        let s = stone(r#"{"p":"mezcal","mint":"1:0"}"#);
        assert_eq!(s.mint, Some(MezcalId { block: 1, tx: 0 }));
        assert_eq!(
            stone(r#"{"p":"mezcal","mint":"007:01"}"#).mint,
            Some(MezcalId { block: 7, tx: 1 })
        );
        assert_eq!(stone(r#"{"p":"https://mezcal.sh","pointer":1e1}"#).pointer, Some(10));
        assert_eq!(d(r#"{"p":"mezcal","mint":"4294967296:0"}"#), ISSUES);
        assert_eq!(d(r#"{"p":"mezcal","pointer":-1}"#), ISSUES);
        assert_eq!(d(r#"{"p":"mezcal","pointer":null}"#), ISSUES);
        assert_eq!(d(r#"{"mint":"1:0"}"#), ISSUES);
        assert_eq!(d(r#"{"p":"mezcals","mint":"1:0"}"#), ISSUES);
        assert_eq!(d(r#"{"p":"mezcal","mint":"1:0","x":1}"#), ISSUES);
        assert_eq!(d("123"), ISSUES);
        assert_eq!(d("not json"), BARE);
        assert_eq!(stone(r#"{"p":"mezcal"}"#), Mezcalstone::default());
    }

    #[test]
    fn edicts() {
        let s = stone(
            r#"{"p":"mezcal","edicts":[{"id":"0:0","amount":"5","output":2},["898778:1"," 7 ",0]]}"#,
        );
        let e = s.edicts.unwrap();
        assert_eq!(e[0], Edict { id: EdictId::SelfRef, amount: 5, output: 2 });
        assert_eq!(e[1].id, EdictId::Id(MezcalId { block: 898778, tx: 1 }));
        assert_eq!(e[1].amount, 7);
        // output == number of outputs is not a split: it is a cenotaph
        assert_eq!(d(r#"{"p":"mezcal","edicts":[["1:0","1",3]]}"#), BARE);
        assert_eq!(d(r#"{"p":"mezcal","edicts":[["0:5","1",0]]}"#), BARE);
        assert_eq!(d(r#"{"p":"mezcal","edicts":[["1:0","",0]]}"#), ISSUES);
        assert_eq!(d(r#"{"p":"mezcal","edicts":[["1:0","1",0,0]]}"#), ISSUES);
        assert_eq!(d(r#"{"p":"mezcal","edicts":null}"#), ISSUES);
        let s = stone(r#"{"p":"mezcal","edicts":[["01:0","1",0],["00:0","1",0]]}"#);
        assert!(s.edicts.unwrap().iter().all(|e| e.id == EdictId::Unmatchable));
    }

    #[test]
    fn etchings() {
        let s = stone(
            r#"{"p":"mezcal","etching":{"divisibility":8,"premine":"0","mezcal":"logosss","symbol":"ɣ",
            "terms":{"price":[{"amount":970,"pay_to":" bc1p4lx6cglvzxu5wnylfp2kg9aevlf477eg2vrq6wreyuzcznur5kaq7unfr4"},
            {"amount":"30","pay_to":"bc1qvn6ecmzd42ksa252tntu9yw358yhujcznq9zxs"}],
            "amount":"100000000000","cap":"100000","height":[null,null],"offset":[null,null]}}}"#,
        );
        let e = s.etching.unwrap();
        assert!(e.turbo);
        let t = e.terms.unwrap();
        let price = t.price.unwrap();
        assert_eq!(price[0].amount, 970);
        assert_eq!(
            price[0].pay_to,
            "bc1p4lx6cglvzxu5wnylfp2kg9aevlf477eg2vrq6wreyuzcznur5kaq7unfr4"
        );
        assert_eq!(price[1].amount, 30);
        assert_eq!(t.cap, Some(100000));

        let base = |extra: &str| {
            format!(
                r#"{{"p":"mezcal","etching":{{"divisibility":8,"premine":"1","mezcal":"a","symbol":"x"{extra}}}}}"#
            )
        };
        // terms is mandatory, null is fine
        assert_eq!(d(&base("")), ISSUES);
        assert!(matches!(d(&base(r#","terms":null"#)), Deciphered::Stone(_)));
        assert_eq!(d(&base(r#","terms":null,"turbo":null"#)), ISSUES);
        // a single price object is wrapped into an array
        let one = base(
            r#","terms":{"price":{"amount":1,"pay_to":"bc1qvn6ecmzd42ksa252tntu9yw358yhujcznq9zxs"},"amount":"0","height":[0,null],"offset":[null,null]}"#,
        );
        assert_eq!(stone(&one).etching.unwrap().terms.unwrap().price.unwrap().len(), 1);
        for bad in [
            r#"{"p":"mezcal","etching":{"divisibility":19,"premine":"1","mezcal":"a","symbol":"x","terms":null}}"#,
            r#"{"p":"mezcal","etching":{"divisibility":8,"premine":"1","mezcal":"A","symbol":"x","terms":null}}"#,
            r#"{"p":"mezcal","etching":{"divisibility":8,"premine":"1","mezcal":"aaaaaaaaaaaaaaaa","symbol":"x","terms":null}}"#,
            r#"{"p":"mezcal","etching":{"divisibility":8,"premine":"1","mezcal":"a","symbol":"xy","terms":null}}"#,
            r#"{"p":"mezcal","etching":{"divisibility":8,"premine":1,"mezcal":"a","symbol":"x","terms":null}}"#,
            r#"{"p":"mezcal","etching":{"divisibility":8,"premine":"1","mezcal":"a","symbol":"x","terms":{"amount":"1","height":[0],"offset":[null,null]}}}"#,
            r#"{"p":"mezcal","etching":{"divisibility":8,"premine":"1","mezcal":"a","symbol":"x","terms":{"price":null,"amount":"1","height":[0,null],"offset":[null,null]}}}"#,
        ] {
            assert_eq!(d(bad), ISSUES, "{bad}");
        }
        // one emoji is one code point
        assert!(matches!(
            d(
                r#"{"p":"mezcal","etching":{"divisibility":8,"premine":"1","mezcal":"taco","symbol":"🌮","terms":null}}"#
            ),
            Deciphered::Stone(_)
        ));
    }
}
