//! `/mezcal/transactions`: an address's activity feed, merging plain bitcoin
//! transfers (from Esplora), confirmed mezcal events (from the index) and the
//! mezcal events its unconfirmed transactions *would* produce.

use super::{error, ok, reply, App};
use crate::cache::{txid_hex, EVENT_LABELS};
use crate::db::State as IndexState;
use crate::index::sender::PrevoutSource;
use crate::index::tx::{process_tx, Env, TxCtx};
use crate::mezcalstone::decipher;
use crate::types::*;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::response::Response;
use bitcoin::{ScriptBuf, Transaction, Txid};
use serde_json::{json, Value};
use std::sync::Arc;

struct FeedItem {
    confirmed: bool,
    timestamp: f64,
    json: Value,
}

/// Unconfirmed transactions treated as one block on top of the tip.
struct MempoolPrevouts<'a> {
    txs: &'a [(Txid, Transaction)],
    app: &'a App,
}

impl PrevoutSource for MempoolPrevouts<'_> {
    fn in_block(&self, txid: &Txid) -> Option<&Transaction> {
        self.txs.iter().find(|(id, _)| id == txid).map(|(_, tx)| tx)
    }
    fn script(&self, txid: &Txid, vout: u32) -> anyhow::Result<Option<ScriptBuf>> {
        self.app.rpc.output_script(txid, vout)
    }
}

/// Run `txids` (mempool transactions) against the current index without
/// committing anything, and return the events they emit.
fn simulate(app: &App, txids: &[String]) -> anyhow::Result<Vec<Value>> {
    let Some(height) = app.db.height()? else {
        return Ok(Vec::new());
    };
    let mut txs: Vec<(Txid, Transaction)> = Vec::new();
    for txid in txids {
        let txid: Txid = txid.parse()?;
        if let Some(tx) = app.rpc.transaction(&txid)? {
            txs.push((txid, tx));
        }
    }
    let prevouts = MempoolPrevouts { txs: &txs, app };
    let env = Env {
        network: app.network,
        genesis: app.config.genesis_block,
        logs: false,
        prevouts: &prevouts,
    };
    let mut st = IndexState::new(&app.db)?;
    for (index, (txid, tx)) in txs.iter().enumerate() {
        let stone = decipher(tx, app.network);
        let ctx = TxCtx { tx, txid: txid_bytes(txid), stone: &stone, index: index as u32, height };
        process_tx(&mut st, None, &env, &ctx)?;
    }
    let mut events = Vec::new();
    for (_, e) in st.pending_events()? {
        let mezcal = st.mezcal(e.mezcal)?;
        events.push(json!({
            "type": EVENT_LABELS[e.kind as usize & 3],
            "amount": e.amount.to_string(),
            "transaction": txid_hex(&e.txid),
            "from_address": st.address_string(e.from)?,
            "to_address": st.address_string(e.to)?,
            "asset": asset(mezcal.as_ref()),
        }));
    }
    Ok(events)
}

fn asset(mezcal: Option<&MezcalEntry>) -> Value {
    match mezcal {
        Some(m) => {
            json!({ "id": m.id.to_string(), "name": m.name, "symbol": m.symbol, "decimals": m.decimals })
        }
        // What `String(undefined)` / `Number(undefined)` serialise to upstream.
        None => {
            json!({ "id": "undefined", "name": "undefined", "symbol": "undefined", "decimals": null })
        }
    }
}

/// The canonical `mapToMezcalTransactions`.
fn mezcal_item(
    owner: &str,
    kind: &str,
    from: &str,
    to: &str,
    asset: Value,
    amount: &str,
    tx: &Value,
) -> FeedItem {
    let incoming = kind != "TRANSFER" || owner == to;
    let target_address = if kind == "ETCH" || kind == "MINT" {
        "COINBASE"
    } else if incoming {
        to
    } else {
        from
    };
    let confirmed = tx["status"]["confirmed"].as_bool().unwrap_or(false);
    let timestamp = tx_timestamp(tx);
    FeedItem {
        confirmed,
        timestamp,
        json: json!({
            "type": kind,
            "confirmed": confirmed,
            "target": if incoming { "incoming" } else { "outgoing" },
            "target_address": target_address,
            "asset": asset,
            "amount": amount,
            "transaction_id": tx["txid"],
            "timestamp": timestamp as u64,
        }),
    }
}

fn tx_timestamp(tx: &Value) -> f64 {
    tx["status"]["block_time"]
        .as_f64()
        .or_else(|| tx["locktime"].as_f64())
        .unwrap_or(0.0)
}

/// Plain bitcoin movements of each transaction, as upstream derives them:
/// every output not going back to the first input's address, above 1000 sats.
fn btc_items(owner: &str, txs: &[Value]) -> Vec<FeedItem> {
    let mut items = Vec::new();
    for tx in txs {
        // BUGFIX: upstream dereferences the first input's prevout, which a
        // coinbase transaction does not have, and dies. Here it has no sender.
        let sender = tx["vin"][0]["prevout"]["scriptpubkey_address"].as_str();
        let outgoing = sender == Some(owner);
        let confirmed = tx["status"]["confirmed"].as_bool().unwrap_or(false);
        let timestamp = tx_timestamp(tx);
        for out in tx["vout"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
            let to = out["scriptpubkey_address"].as_str();
            let value = out["value"].as_u64().unwrap_or(0);
            if to == sender || value <= 1000 {
                continue;
            }
            let target_address = if outgoing { to } else { sender };
            items.push(FeedItem {
                confirmed,
                timestamp,
                json: json!({
                    "type": "TRANSFER",
                    "target": if outgoing { "outgoing" } else { "incoming" },
                    "target_address": target_address,
                    "confirmed": confirmed,
                    "asset": { "id": "btc", "name": "BTC", "symbol": "BTC", "decimals": 8 },
                    "amount": value.to_string(),
                    "transaction_id": tx["txid"],
                    "timestamp": timestamp as u64,
                }),
            });
        }
    }
    items
}

pub async fn of_address(
    State(app): State<Arc<App>>,
    Path(address): Path<String>,
    RawQuery(raw): RawQuery,
) -> Response {
    let Some(base) = app.config.electrs_esplora_url.clone() else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "Electrum API URL is not configured");
    };
    let q = super::query::Query::parse(raw.as_deref());
    let mut url = format!("{}/address/{}/txs", base.trim_end_matches('/'), address);
    if let Some(last_seen) = q.string("last_seen_txid").filter(|s| !s.is_empty()) {
        url = format!("{url}/chain/{last_seen}");
    }
    let fetched = async {
        let response = app.http.get(&url).send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        response.json::<Vec<Value>>().await.ok()
    };
    let Some(txs) = fetched.await else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "Failed to fetch transactions");
    };

    let mut items: Vec<FeedItem> = Vec::new();

    // Confirmed: every indexed event of each transaction.
    {
        let cache = app.cache.load();
        for tx in txs.iter().filter(|tx| tx["status"]["confirmed"].as_bool() == Some(true)) {
            let mut txid = [0u8; 32];
            if hex::decode_to_slice(tx["txid"].as_str().unwrap_or(""), &mut txid).is_err() {
                continue;
            }
            for i in cache.events_of_tx(&txid) {
                let e = &cache.events[*i as usize];
                let entry = e.mezcal.map(|m| &cache.mezcal_at(m).entry);
                items.push(mezcal_item(
                    &address,
                    EVENT_LABELS[e.kind as usize & 3],
                    &e.from,
                    &e.to,
                    asset(entry),
                    &e.amount.to_string(),
                    tx,
                ));
            }
        }
    }

    // Unconfirmed: what the index would record if they confirmed now.
    let pending: Vec<&Value> = txs
        .iter()
        .filter(|tx| tx["status"]["confirmed"].as_bool() == Some(false))
        .collect();
    if !pending.is_empty() {
        let txids: Vec<String> = pending
            .iter()
            .filter_map(|tx| tx["txid"].as_str().map(str::to_string))
            .collect();
        let sim_app = Arc::clone(&app);
        let simulated = tokio::task::spawn_blocking(move || simulate(&sim_app, &txids)).await;
        let events = match simulated {
            Ok(Ok(events)) => events,
            Ok(Err(e)) => {
                eprintln!("[api] simulating unconfirmed transactions: {e:#}");
                Vec::new()
            }
            Err(_) => Vec::new(),
        };
        for e in events {
            let (from, to) =
                (e["from_address"].as_str().unwrap_or(""), e["to_address"].as_str().unwrap_or(""));
            if from != address && to != address {
                continue;
            }
            let Some(tx) = pending.iter().find(|tx| tx["txid"] == e["transaction"]) else {
                continue;
            };
            let kind = e["type"].as_str().unwrap_or("");
            let item = mezcal_item(
                &address,
                kind,
                from,
                to,
                e["asset"].clone(),
                e["amount"].as_str().unwrap_or("0"),
                tx,
            );
            // A transfer to oneself is noise in the feed.
            if kind == "TRANSFER" && item.json["target_address"] == address.as_str() {
                continue;
            }
            items.push(item);
        }
    }

    items.extend(btc_items(&address, &txs));
    // Unconfirmed first, then newest first; the sort is stable, as in JS.
    items.sort_by(|a, b| {
        a.confirmed
            .cmp(&b.confirmed)
            .then(b.timestamp.partial_cmp(&a.timestamp).unwrap_or(std::cmp::Ordering::Equal))
    });
    ok(Value::Array(items.into_iter().map(|i| i.json).collect()))
}

/// Relay a raw transaction to MARA Slipstream.
pub async fn submit_mara(State(app): State<Arc<App>>, body: axum::body::Bytes) -> Response {
    let tx_hex = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| v.get("tx_hex").and_then(Value::as_str).map(str::to_string))
        .filter(|h| !h.is_empty() && h.bytes().all(|c| c.is_ascii_hexdigit()));
    let Some(tx_hex) = tx_hex else {
        return error(StatusCode::BAD_REQUEST, "Invalid or missing tx_hex");
    };
    let sent = app
        .http
        .post("https://slipstream.mara.com/rest-api/submit-tx")
        .json(&json!({ "tx_hex": tx_hex }))
        .send()
        .await;
    match sent {
        Ok(upstream) => {
            let status =
                StatusCode::from_u16(upstream.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
            let text = upstream.text().await.unwrap_or_default();
            let body = serde_json::from_str::<Value>(&text).unwrap_or(Value::String(text));
            reply(status, body)
        }
        Err(_) => error(StatusCode::BAD_GATEWAY, "Failed to reach Slipstream"),
    }
}

// ---- processing logs --------------------------------------------------------

enum Logs {
    Found(String),
    Missing(&'static str),
    Failed(anyhow::Error),
}

fn load_logs(app: &App, txid: &str) -> Logs {
    let mut id = [0u8; 32];
    if txid.len() != 64 || hex::decode_to_slice(txid, &mut id).is_err() {
        return Logs::Missing("Transaction not found");
    }
    match app.db.get(&key::tx(&id)) {
        Err(e) => return Logs::Failed(e),
        Ok(None) => return Logs::Missing("Transaction not found"),
        Ok(Some(_)) => {}
    }
    match app.db.get(&key::log(&id)) {
        Err(e) => Logs::Failed(e),
        Ok(None) => Logs::Missing("No logs found for this transaction"),
        Ok(Some(raw)) => Logs::Found(String::from_utf8_lossy(&raw).into_owned()),
    }
}

fn text(content_type: &'static str, body: String) -> Response {
    use axum::response::IntoResponse;
    ([(axum::http::header::CONTENT_TYPE, content_type)], body).into_response()
}

fn logs_or_error(app: &App, txid: &str) -> Result<String, Response> {
    match load_logs(app, txid) {
        Logs::Found(logs) => Ok(logs),
        Logs::Missing(message) => Err(error(StatusCode::NOT_FOUND, message)),
        Logs::Failed(e) => Err(super::internal_error(e)),
    }
}

pub async fn raw_logs(State(app): State<Arc<App>>, Path(txid): Path<String>) -> Response {
    match logs_or_error(&app, &txid) {
        Ok(logs) => text("text/html; charset=utf-8", logs),
        Err(response) => response,
    }
}

fn escape_html(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// Pretty-printed JSON as HTML with a class per token kind.
fn highlight(v: &Value, indent: usize, out: &mut String) {
    let pad = |n: usize| "  ".repeat(n);
    let span =
        |class: &str, text: &str| format!("<span class=\"{class}\">{}</span>", escape_html(text));
    match v {
        Value::Null => out.push_str(&span("null", "null")),
        Value::Bool(b) => out.push_str(&span("bool", &b.to_string())),
        Value::Number(n) => out.push_str(&span("number", &n.to_string())),
        Value::String(s) => out.push_str(&span("string", &Value::String(s.clone()).to_string())),
        Value::Array(items) if items.is_empty() => out.push_str("[]"),
        Value::Object(items) if items.is_empty() => out.push_str("{}"),
        Value::Array(items) => {
            out.push_str("[\n");
            for (i, item) in items.iter().enumerate() {
                out.push_str(&pad(indent + 1));
                highlight(item, indent + 1, out);
                out.push_str(if i + 1 < items.len() { ",\n" } else { "\n" });
            }
            out.push_str(&pad(indent));
            out.push(']');
        }
        Value::Object(items) => {
            out.push_str("{\n");
            for (i, (k, item)) in items.iter().enumerate() {
                out.push_str(&pad(indent + 1));
                out.push_str(&span("key", &format!("{}:", Value::String(k.clone()))));
                out.push(' ');
                highlight(item, indent + 1, out);
                out.push_str(if i + 1 < items.len() { ",\n" } else { "\n" });
            }
            out.push_str(&pad(indent));
            out.push('}');
        }
    }
}

/// The log as a page: numbered lines, JSON payloads folded and highlighted.
fn render_logs(txid: &str, logs: &str) -> String {
    let mut lines = String::new();
    for (i, raw) in logs.trim_end().split('\n').enumerate() {
        let start = [raw.find('{'), raw.find('[')].into_iter().flatten().min();
        let parsed = start.and_then(|s| {
            let candidate = raw[s..].trim();
            serde_json::from_str::<Value>(candidate).ok().map(|v| (s, candidate, v))
        });
        let body = match parsed {
            Some((s, candidate, value)) => {
                let escaped = escape_html(candidate);
                let summary = if escaped.chars().count() > 100 {
                    format!("{} …", escaped.chars().take(100).collect::<String>())
                } else {
                    escaped
                };
                let mut pretty = String::new();
                highlight(&value, 0, &mut pretty);
                format!(
                    "{}<details><summary>{summary}</summary><pre class=\"json\">{pretty}</pre></details>",
                    escape_html(&raw[..s])
                )
            }
            None => escape_html(raw),
        };
        lines.push_str(&format!(
            "<div class=\"line\"><span class=\"ln\">{}</span>{body}</div>",
            i + 1
        ));
    }
    format!(
        r#"<!doctype html>
<html><head><meta charset="utf-8" />
<title>Logs for {}</title>
<style>
  body{{background:#141414;color:#e8e8e8;font:14px/1.4 monospace;margin:0}}
  .wrapper{{padding:24px}}
  .line{{white-space:pre-wrap}}
  .ln{{display:inline-block;width:48px;color:#666;user-select:none}}
  .line:nth-child(odd){{background:#1c1c1c}}
  .line:hover{{background:#333}}
  details{{margin-left:8px}}
  summary{{cursor:pointer;color:#6cf}}

  /* JSON syntax colouring */
  .json{{white-space:pre-wrap}}
  .json .key    {{ color:#ce9178 }}
  .json .string {{ color:#ce9178 }}
  .json .number {{ color:#b5cea8 }}
  .json .bool,
  .json .null   {{ color:#569cd6 }}
</style></head><body>
<div class="wrapper">{lines}</div></body></html>"#,
        escape_html(txid)
    )
}

pub async fn nice_logs(
    State(app): State<Arc<App>>,
    Path(txid): Path<String>,
    RawQuery(raw): RawQuery,
    headers: axum::http::HeaderMap,
) -> Response {
    let logs = match logs_or_error(&app, &txid) {
        Ok(logs) => logs,
        Err(response) => return response,
    };
    let q = super::query::Query::parse(raw.as_deref());
    let accepts_html = headers
        .get(axum::http::header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|accept| accept.contains("text/html"));
    if q.string("html").as_deref() == Some("1") || accepts_html {
        text("text/html; charset=utf-8", render_logs(&txid, &logs))
    } else {
        text("text/plain; charset=utf-8", logs)
    }
}
