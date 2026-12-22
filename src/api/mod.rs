//! The HTTP API: the routes, parameters and JSON shapes of the canonical
//! Express server (`mezcal/src/rpc/mezcal/routes`), served under `/mezcal`.

mod query;
mod transactions;

use crate::bitcoind::Rpc;
use crate::cache::{big_number, txid_hex, Cache};
use crate::config::Config;
use crate::db::Db;
use crate::types::*;
use arc_swap::ArcSwap;
use axum::extract::{Path, RawQuery, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use bitcoin::Network;
use query::Query;
use serde_json::{json, Map, Value};
use std::sync::Arc;
use tokio::sync::broadcast;

pub struct App {
    pub db: Arc<Db>,
    pub cache: ArcSwap<Cache>,
    pub config: Config,
    pub network: Network,
    pub rpc: Rpc,
    pub http: reqwest::Client,
    /// Heights of newly indexed tips, for websocket subscribers.
    pub tips: broadcast::Sender<u32>,
}

type AppState = Arc<App>;

pub fn reply(status: StatusCode, body: Value) -> Response {
    (status, [(header::CONTENT_TYPE, "application/json; charset=utf-8")], body.to_string())
        .into_response()
}

fn ok(body: Value) -> Response {
    reply(StatusCode::OK, body)
}

fn error(status: StatusCode, message: &str) -> Response {
    reply(status, json!({ "error": message }))
}

pub(crate) fn internal_error(e: anyhow::Error) -> Response {
    eprintln!("[api] {e:#}");
    error(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
}

pub fn router(app: AppState) -> Router {
    let routes = Router::new()
        .route("/events/address/{address}", get(events_by_address))
        .route("/balances/utxo/{utxo}", get(balances_of_utxo))
        .route("/balances/utxo/{utxo}/{mezcal}", get(balances_of_utxo_mezcal))
        .route("/balances/address/{address}", get(balances_of_address))
        .route("/balances/address/all/{address}", get(all_balances_of_address))
        .route("/balances/address/{address}/{mezcal}", get(balance_of_address_mezcal))
        .route("/balances/snapshot/{start}/{end}/address/{address}", get(snapshot))
        .route("/balances/snapshot/{start}/{end}/address/{address}/{mezcal}", get(snapshot_mezcal))
        .route("/rpc/info", get(info))
        .route("/utxos/{address}", get(utxos_of_address))
        .route("/etchings/all", get(etchings))
        .route("/etchings/info/{identifier}", get(etching_info))
        .route("/etchings/holders/{identifier}", get(etching_holders))
        .route("/transactions/address/{address}", get(transactions::of_address))
        .route("/transactions/rawlogs/{txid}", get(transactions::raw_logs))
        .route("/transactions/nicelogs/{txid}", get(transactions::nice_logs))
        .route("/transactions/submitmara", post(transactions::submit_mara));
    Router::new()
        .nest("/mezcal", routes)
        .layer(axum::middleware::from_fn_with_state(Arc::clone(&app), authorize))
        .layer(tower_http::cors::CorsLayer::permissive())
        .with_state(app)
}

async fn authorize(
    State(app): State<AppState>,
    headers: HeaderMap,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if let Some(expected) = &app.config.rpc_auth {
        let given = headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok());
        if given != Some(expected.as_str()) {
            return (StatusCode::UNAUTHORIZED, "Unauthorized").into_response();
        }
    }
    next.run(request).await
}

/// Serve the HTTP API (and the tip websocket, if enabled) until `stop` is set
/// or the process is interrupted.
pub async fn serve(app: AppState, stop: Arc<std::sync::atomic::AtomicBool>) -> anyhow::Result<()> {
    use std::sync::atomic::Ordering;
    let shutdown = {
        let stop = Arc::clone(&stop);
        async move {
            let interrupted = tokio::signal::ctrl_c();
            tokio::pin!(interrupted);
            loop {
                tokio::select! {
                    _ = &mut interrupted => break,
                    _ = tokio::time::sleep(std::time::Duration::from_millis(250)) => {
                        if stop.load(Ordering::Relaxed) { break; }
                    }
                }
            }
            stop.store(true, Ordering::SeqCst);
        }
    };

    if app.config.ws.enabled {
        let ws_app = Arc::clone(&app);
        tokio::spawn(async move {
            if let Err(e) = serve_ws(ws_app).await {
                eprintln!("[ws] {e:#}");
            }
        });
    }

    let addr = format!("{}:{}", app.config.host, app.config.port);
    let listener = tokio::net::TcpListener::bind(&addr).await?;
    eprintln!("[api] listening on http://{addr}/mezcal");
    axum::serve(listener, router(app)).with_graceful_shutdown(shutdown).await?;
    Ok(())
}

/// `{"type":"block_tip","height":N}` to every connected client on each new tip.
async fn serve_ws(app: AppState) -> anyhow::Result<()> {
    use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
    async fn client(mut socket: WebSocket, mut tips: broadcast::Receiver<u32>) {
        loop {
            tokio::select! {
                tip = tips.recv() => match tip {
                    Ok(height) => {
                        let text = json!({ "type": "block_tip", "height": height }).to_string();
                        if socket.send(Message::Text(text.into())).await.is_err() { return; }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return,
                },
                incoming = socket.recv() => match incoming {
                    Some(Ok(_)) => continue,
                    _ => return,
                },
            }
        }
    }
    let ws = &app.config.ws;
    let addr: std::net::SocketAddr = format!("{}:{}", app.config.host, ws.port).parse()?;
    let tips = app.tips.clone();
    let router = Router::new().fallback(get(move |upgrade: WebSocketUpgrade| {
        let tips = tips.subscribe();
        async move { upgrade.on_upgrade(move |socket| client(socket, tips)) }
    }));
    match (&ws.cert_path, &ws.key_path) {
        (Some(cert), Some(key)) => {
            let tls = axum_server::tls_rustls::RustlsConfig::from_pem_file(cert, key).await?;
            eprintln!("[ws] block tips on wss://{addr}");
            axum_server::bind_rustls(addr, tls).serve(router.into_make_service()).await?;
        }
        _ => {
            eprintln!("[ws] block tips on ws://{addr}");
            axum::serve(tokio::net::TcpListener::bind(addr).await?, router).await?;
        }
    }
    Ok(())
}

// ---- events ---------------------------------------------------------------

async fn events_by_address(
    State(app): State<AppState>,
    Path(address): Path<String>,
    RawQuery(raw): RawQuery,
) -> Response {
    let q = Query::parse(raw.as_deref());
    let page = q.parse_int("page", Some(10)).filter(|p| *p != 0.0).unwrap_or(1.0).max(1.0);
    let limit = q
        .parse_int("limit", Some(10))
        .filter(|l| *l != 0.0)
        .unwrap_or(25.0)
        .clamp(1.0, 500.0);
    let cache = app.cache.load();
    let Some(indices) = cache.events_of_address(&address) else {
        return ok(
            json!({ "page": page as u64, "pageSize": limit as u64, "total": 0, "totalPages": 0, "data": [] }),
        );
    };
    let offset = ((page - 1.0) * limit) as usize;
    let data: Vec<Value> = indices
        .iter()
        .skip(offset)
        .take(limit as usize)
        .map(|i| &cache.events[*i as usize])
        .filter(|e| e.mezcal.is_some())
        .map(|e| cache.event_json(e))
        .collect();
    ok(json!({
        "page": page as u64,
        "pageSize": limit as u64,
        "total": indices.len(),
        "totalPages": (indices.len() as f64 / limit).ceil() as u64,
        "data": data,
    }))
}

// ---- balances -------------------------------------------------------------

/// `validators.validProtocolId`
fn valid_protocol_id(s: &str) -> bool {
    let parts: Vec<&str> = s.split(':').collect();
    parts.len() == 2 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()))
}

enum UtxoIndex {
    Invalid,
    /// Passed validation but Postgres would reject the output index.
    Unqueryable,
    Ok([u8; 32], u32),
    /// Well-formed but cannot match a stored row (upper-case hash, huge index).
    NoMatch,
}

fn parse_utxo_index(s: &str) -> UtxoIndex {
    let mut parts = s.split(':');
    let hash = parts.next().unwrap_or("");
    let vout = parts.next();
    let hash_ok = hash.len() == 64 && hash.bytes().all(|c| c.is_ascii_hexdigit());
    // `validInt`: `!isNaN(v) && Number(v) >= 0`
    let vout_ok = vout.is_some_and(|v| {
        let n = crate::js::number(v);
        !n.is_nan() && n >= 0.0
    });
    if !hash_ok || !vout_ok {
        return UtxoIndex::Invalid;
    }
    // The value then goes to Postgres as an integer literal.
    let Ok(vout) = vout.unwrap().trim().parse::<i32>() else {
        return UtxoIndex::Unqueryable;
    };
    if vout < 0 || hash.bytes().any(|c| c.is_ascii_uppercase()) {
        return UtxoIndex::NoMatch;
    }
    let mut txid = [0u8; 32];
    hex::decode_to_slice(hash, &mut txid).expect("validated hex");
    UtxoIndex::Ok(txid, vout as u32)
}

fn load_utxo(db: &Db, txid: &[u8; 32], vout: u32) -> anyhow::Result<Option<UtxoRow>> {
    if let Some(row) = db.get_as::<UtxoRow>(&key::utxo(txid, vout))? {
        return Ok(Some(row));
    }
    db.get_as::<UtxoRow>(&key::spent(txid, vout))
}

fn utxo_balances_response(app: &App, utxo: &str, only: Option<&str>) -> Response {
    let (txid, vout) = match parse_utxo_index(utxo) {
        UtxoIndex::Invalid => return error(StatusCode::BAD_REQUEST, "Invalid utxo index provided"),
        UtxoIndex::Unqueryable => {
            return error(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
        }
        UtxoIndex::NoMatch => return ok(json!({ "error": "No UTXO found" })),
        UtxoIndex::Ok(txid, vout) => (txid, vout),
    };
    if only.is_some_and(|id| !valid_protocol_id(id)) {
        return error(StatusCode::BAD_REQUEST, "Invalid mezcal protocol id");
    }
    let only = only.map(MezcalId::parse);
    let row = match load_utxo(&app.db, &txid, vout) {
        Ok(row) => row,
        Err(e) => return internal_error(e),
    };
    let cache = app.cache.load();
    let mut balances = Map::new();
    if let Some(row) = &row {
        for (id, amount) in &row.balances {
            if let Some(wanted) = only {
                if wanted != Some(*id) {
                    continue;
                }
            }
            let Some(mezcal) = cache.mezcal_by_id(*id) else {
                continue;
            };
            balances.insert(
                id.to_string(),
                json!({ "balance": amount.to_string(), "mezcal": mezcal.nested }),
            );
        }
    }
    let (Some(row), false) = (row, balances.is_empty()) else {
        return ok(json!({ "error": "No UTXO found" }));
    };
    let address = match app.db.address_string(row.address) {
        Ok(a) => a,
        Err(e) => return internal_error(e),
    };
    ok(json!({
        "value_sats": row.value_sats.to_string(),
        "block": row.block,
        "vout_index": vout,
        "block_spent": row.spent.map(|s| s.0),
        "transaction": txid_hex(&txid),
        "transaction_spent": row.spent.map(|s| txid_hex(&s.1)),
        "address": address,
        "balances": balances,
    }))
}

async fn balances_of_utxo(State(app): State<AppState>, Path(utxo): Path<String>) -> Response {
    utxo_balances_response(&app, &utxo, None)
}

async fn balances_of_utxo_mezcal(
    State(app): State<AppState>,
    Path((utxo, mezcal)): Path<(String, String)>,
) -> Response {
    utxo_balances_response(&app, &utxo, Some(&mezcal))
}

fn address_balances(cache: &Cache, rows: &[(u32, Amount)]) -> Value {
    let mut balances = Map::new();
    for (mezcal, amount) in rows {
        let view = cache.mezcal_at(*mezcal);
        balances.insert(
            view.entry.id.to_string(),
            json!({ "balance": amount.to_string(), "mezcal": view.full }),
        );
    }
    Value::Object(balances)
}

async fn balances_of_address(
    State(app): State<AppState>,
    Path(address): Path<String>,
    RawQuery(raw): RawQuery,
) -> Response {
    let q = Query::parse(raw.as_deref());
    // `parseInt` without a radix here, so "0x10" is page 16.
    let page = q.parse_int("page", None).filter(|p| *p != 0.0).unwrap_or(1.0).max(1.0);
    let limit = q
        .parse_int("limit", None)
        .filter(|l| *l != 0.0)
        .unwrap_or(50.0)
        .clamp(1.0, 100.0);
    let cache = app.cache.load();
    let all = cache.balances(&address);
    let offset = (((page - 1.0) * limit) as usize).min(all.len());
    let end = (offset + limit as usize).min(all.len());
    ok(json!({
        "address": address,
        "balances": address_balances(&cache, &all[offset..end]),
        "page": page as u64,
        "limit": limit as u64,
        "totalBalances": all.len(),
        "totalPages": (all.len() as f64 / limit).ceil() as u64,
    }))
}

async fn all_balances_of_address(
    State(app): State<AppState>,
    Path(address): Path<String>,
) -> Response {
    let cache = app.cache.load();
    ok(
        json!({ "address": address, "balances": address_balances(&cache, cache.balances(&address)) }),
    )
}

async fn balance_of_address_mezcal(
    State(app): State<AppState>,
    Path((address, mezcal)): Path<(String, String)>,
) -> Response {
    if !valid_protocol_id(&mezcal) {
        return error(StatusCode::BAD_REQUEST, "Invalid mezcal protocol id provided");
    }
    let found = (|| -> anyhow::Result<Option<(MezcalId, Amount)>> {
        let Some(id) = MezcalId::parse(&mezcal) else {
            return Ok(None);
        };
        let Some(row) = app.db.get_as::<AddressRow>(&key::address(&address))? else {
            return Ok(None);
        };
        // A row exists once the address has ever held the mezcal, and stays
        // (at "0") after it is spent.
        Ok(app.db.get_as::<Amount>(&key::balance(row.id, id))?.map(|amount| (id, amount)))
    })();
    let cache = app.cache.load();
    match found {
        Err(e) => internal_error(e),
        Ok(Some((id, amount))) => match cache.mezcal_by_id(id) {
            Some(view) => ok(json!({
                "address": address,
                "balances": { id.to_string(): { "balance": amount.to_string(), "mezcal": view.nested_raw } },
            })),
            None => ok(json!({})),
        },
        Ok(None) => ok(json!({})),
    }
}

/// Balance of an address per block over `[start, end)`.
///
/// BUGFIX: the canonical endpoint (a wasm helper) fails with a 500 unless
/// every output the address ever received was created inside the range. This
/// computes what it was written to compute: an output counts from the block
/// that created it up to, not including, the block that spent it.
fn snapshot_response(
    app: &App,
    start: &str,
    end: &str,
    address: &str,
    only: Option<&str>,
) -> Response {
    let valid_int = |s: &str| {
        let n = crate::js::number(s);
        !n.is_nan() && n >= 0.0
    };
    if !valid_int(start) || !valid_int(end) {
        return error(StatusCode::BAD_REQUEST, "Invalid block range provided");
    }
    if only.is_some_and(|id| !valid_protocol_id(id)) {
        return error(StatusCode::BAD_REQUEST, "Invalid mezcal protocol id");
    }
    let parse =
        |s: &str| crate::js::parse_int(s, Some(10)).filter(|n| *n >= 0.0 && *n <= u32::MAX as f64);
    let (Some(start), Some(end)) = (parse(start), parse(end)) else {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error");
    };
    let (start, end) = (start as u32, end as u32);
    if end < start {
        return error(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error");
    }
    let only = only.map(MezcalId::parse);

    let result = (|| -> anyhow::Result<Option<Value>> {
        let Some(row) = app.db.get_as::<AddressRow>(&key::address(address))? else {
            return Ok(None);
        };
        let mut prefix = vec![key::ADDRESS_UTXO];
        prefix.extend_from_slice(&row.id.to_be_bytes());
        let mut mezcals: Vec<MezcalId> = Vec::new();
        let mut rows: Vec<(u32, u32, MezcalId, Amount)> = Vec::new();
        for (k, _) in app.db.scan(&prefix) {
            let (txid, vout) = key::split_outpoint(&k[4..]);
            let Some(utxo) = load_utxo(&app.db, &txid, vout)? else {
                continue;
            };
            if utxo.block > end {
                continue;
            }
            for (id, amount) in &utxo.balances {
                if let Some(wanted) = only {
                    if wanted != Some(*id) {
                        continue;
                    }
                }
                if !mezcals.contains(id) {
                    mezcals.push(*id);
                }
                rows.push((utxo.block, utxo.spent.map_or(end, |s| s.0), *id, *amount));
            }
        }
        if rows.is_empty() {
            return Ok(None);
        }
        // The same guard as upstream against an absurd range.
        if (end - start) as u64 * mezcals.len() as u64 > 10_000_000 {
            anyhow::bail!("The range and balance size is too large");
        }
        let mut blocks = Map::new();
        for block in start..end {
            let mut per_mezcal = Map::new();
            for id in &mezcals {
                let mut total = Amount::ZERO;
                for (created, spent, row_id, amount) in &rows {
                    if row_id == id && *created <= block && block < (*spent).min(end) {
                        total = total.add(*amount);
                    }
                }
                per_mezcal.insert(id.to_string(), total.to_string().into());
            }
            blocks.insert(block.to_string(), Value::Object(per_mezcal));
        }
        Ok(Some(json!({ "address": address, "balances": blocks })))
    })();
    match result {
        Ok(Some(v)) => ok(v),
        Ok(None) => ok(json!({})),
        Err(e) => internal_error(e),
    }
}

async fn snapshot(
    State(app): State<AppState>,
    Path((start, end, address)): Path<(String, String, String)>,
) -> Response {
    snapshot_response(&app, &start, &end, &address, None)
}

async fn snapshot_mezcal(
    State(app): State<AppState>,
    Path((start, end, address, mezcal)): Path<(String, String, String, String)>,
) -> Response {
    snapshot_response(&app, &start, &end, &address, Some(&mezcal))
}

// ---- info, utxos ----------------------------------------------------------

/// `2025-07-20T17:25:51.428Z`
fn iso_time(ms: u64) -> String {
    let (secs, millis) = (ms / 1000, ms % 1000);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// The canonical `settings` table: the two rows clients read the tip from.
async fn info(State(app): State<AppState>) -> Response {
    let read = || -> anyhow::Result<Value> {
        let created = iso_time(app.db.get_as::<u64>(key::META_CREATED)?.unwrap_or(0));
        let updated = iso_time(app.db.get_as::<u64>(key::META_UPDATED)?.unwrap_or(0));
        let height = app.db.height()?.map_or(0, |h| h);
        Ok(json!([
            { "name": "prefetch", "value": "1", "createdAt": created, "updatedAt": created },
            { "name": "last_block_processed", "value": height.to_string(), "createdAt": created, "updatedAt": updated },
        ]))
    };
    match read() {
        Ok(v) => ok(v),
        Err(e) => internal_error(e),
    }
}

async fn utxos_of_address(State(app): State<AppState>, Path(address): Path<String>) -> Response {
    let cache = app.cache.load();
    let rows: Vec<Value> = cache
        .utxos(&address)
        .unwrap_or(&[])
        .iter()
        .map(|u| cache.utxo_balance_json(u, &address))
        .collect();
    ok(Value::Array(rows))
}

// ---- etchings -------------------------------------------------------------

/// A JS number as `JSON.stringify` prints it (integers in practice).
fn js_number(n: f64) -> Value {
    if !n.is_finite() {
        Value::Null
    } else if n.fract() == 0.0 && n.abs() < 9e15 {
        Value::from(n as i64)
    } else {
        serde_json::Number::from_f64(n).map_or(Value::Null, Value::Number)
    }
}

/// `page`/`limit` the way the etchings routes read them: `Number(q ?? default)`,
/// falling back when that is NaN or 0.
fn paging(q: &Query, default_limit: f64, max_limit: f64) -> (f64, f64, usize, usize) {
    let number = |name: &str| q.number(name).filter(|n| !n.is_nan() && *n != 0.0);
    let page = number("page").unwrap_or(1.0).max(1.0);
    let limit = number("limit").unwrap_or(default_limit).clamp(1.0, max_limit);
    // `Array.prototype.slice` truncates fractional bounds.
    let offset = (page - 1.0) * limit;
    let start = if offset.is_finite() { offset as usize } else { usize::MAX };
    let end = if (offset + limit).is_finite() { (offset + limit) as usize } else { usize::MAX };
    (page, limit, start, end)
}

fn slice<T>(items: &[T], start: usize, end: usize) -> &[T] {
    let start = start.min(items.len());
    &items[start..end.clamp(start, items.len())]
}

async fn etchings(State(app): State<AppState>, RawQuery(raw): RawQuery) -> Response {
    let q = Query::parse(raw.as_deref());
    let (page, limit, start, end) = paging(&q, 100.0, 500.0);
    let status = match q.string("status").map(|s| s.to_lowercase()).as_deref() {
        Some("in-progress") => "in-progress",
        Some("completed") => "completed",
        _ => "all",
    };
    let needle = q.string("q").map(|s| crate::js::trim(&s).to_lowercase()).unwrap_or_default();
    let cache = app.cache.load();
    let filtered: Vec<&Value> = cache
        .mezcals
        .iter()
        .filter(|m| {
            let name = m.entry.name.to_lowercase();
            // Shadowbanned mezcals stay reachable by name or id, just not listed.
            if app.config.shadowbanned_names.iter().any(|banned| *banned == name) {
                return false;
            }
            let (mints, cap) = (m.entry.mints as u128, m.entry.mint_cap);
            let status_ok = match status {
                "in-progress" => !m.entry.unmintable && cap.is_none_or(|cap| mints < cap),
                "completed" => cap == Some(mints),
                _ => true,
            };
            status_ok && (needle.is_empty() || name.contains(&needle))
        })
        .map(|m| &m.full)
        .collect();
    ok(json!({
        "total_etchings": filtered.len(),
        "page": js_number(page),
        "limit": js_number(limit),
        "status": status,
        "q": needle,
        "etchings": slice(&filtered, start, end),
    }))
}

async fn etching_info(State(app): State<AppState>, Path(identifier): Path<String>) -> Response {
    let cache = app.cache.load();
    match cache.mezcal(&identifier) {
        Some(m) => ok(m.full.clone()),
        None => error(StatusCode::NOT_FOUND, "Mezcal not found"),
    }
}

async fn etching_holders(
    State(app): State<AppState>,
    Path(identifier): Path<String>,
    RawQuery(raw): RawQuery,
) -> Response {
    let q = Query::parse(raw.as_deref());
    let (page, limit, start, end) = paging(&q, 100.0, 3000.0);
    let cache = app.cache.load();
    let Some(m) = cache.mezcal(&identifier) else {
        return error(StatusCode::NOT_FOUND, "Mezcal not found");
    };
    // BUGFIX: upstream emits each balance as a JSON number that has been
    // through a double, so anything past 2^53 is rounded. Still a number
    // here, with all its digits.
    let holders: Vec<Value> = slice(&m.holders, start, end)
        .iter()
        .map(|(address, balance)| json!({ "address": &**address, "balance": big_number(*balance) }))
        .collect();
    ok(json!({
        "total_holders": m.holders.len(),
        "page": js_number(page),
        "limit": js_number(limit),
        "holders": holders,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso() {
        assert_eq!(iso_time(1_753_032_351_428), "2025-07-20T17:25:51.428Z");
        assert_eq!(iso_time(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso_time(951_782_400_000), "2000-02-29T00:00:00.000Z");
    }

    #[test]
    fn utxo_index() {
        let h = "77ff893a1e49bc3e156aeea6b7b963d4cb581928066320d35f3f4d8b8a7f86f4";
        assert!(matches!(parse_utxo_index(&format!("{h}:0")), UtxoIndex::Ok(_, 0)));
        assert!(matches!(parse_utxo_index(&format!("{h}: 7")), UtxoIndex::Ok(_, 7)));
        assert!(matches!(parse_utxo_index(h), UtxoIndex::Invalid));
        assert!(matches!(parse_utxo_index("zz:1"), UtxoIndex::Invalid));
        assert!(matches!(parse_utxo_index(&format!("{h}:-1")), UtxoIndex::Invalid));
        assert!(matches!(parse_utxo_index(&format!("{h}:1.5")), UtxoIndex::Unqueryable));
        assert!(matches!(parse_utxo_index(&format!("{h}:")), UtxoIndex::Unqueryable));
        assert!(matches!(parse_utxo_index(&format!("{}:0", h.to_uppercase())), UtxoIndex::NoMatch));
    }
}
