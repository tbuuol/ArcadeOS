//! Die OPI-Aktionen als JSON-RPC-Methoden (Schritt 6, E3, Nutzer 2026-12-06: 1:1 als ltc20_*/ltcnames_*/litemaps_*).
//! Methode = Familie + "_" + Aktion der Referenz-API (`/v1/{plugin}/{action}`), Parameter = EIN Objekt mit den Query-
//! Parametern der Referenz (Zahlen werden als Text genommen), z. B.
//!   ltc20_get_current_balance_of_wallet {"ticker":"lite","address":"ltc1..."}
//!   ltcnames_get_info_of_sns {"name":"alice.ltc"}      litemaps_get_inscription_id_of_bitmap {"bitmap_number":"1"}
//! Die POST-Routen: ltcnames_by_inscriptions / ltc20_events_by_inscriptions {"inscription_ids":[...]} (der JSON-Rumpf).
//! Ergebnis = `result` der Referenz; ihre Fehler werden JSON-RPC-Fehler: 400 -> -8, 404 -> -5, sonst -1 mit ihrem Text
//! ("bad request: " entfernt wie bei der Referenz). Stand = der Block, den der Index haelt (vor der ersten Inscription-
//! Hoehe: "no indexed blocks").

use crate::index::OrdSink;
use crate::meta::{
    chain,
    plugins::PluginKind,
    protocol::{self, ACTIONS},
    types::BlockRef,
    view::MetaRead,
};
use crate::rpc::{OrdChain, RpcErr};
use serde_json::Value;
use std::collections::HashMap;

const MISC_ERROR: i64 = -1;
const NOT_FOUND: i64 = -5;
const INVALID_PARAMETER: i64 = -8;
const INTERNAL_ERROR: i64 = -32603;

/// (Methoden-Vorsilbe, Plugin-Id)
const FAMILIES: &[(&str, &str)] = &[("ltc20_", "ltc20"), ("ltcnames_", "ltc_names"), ("litemaps_", "litemaps")];

/// Alle Methoden (fuer shared() des Ketten-Moduls)
pub fn methods() -> Vec<String> {
    let mut out = Vec::new();
    for (prefix, _) in FAMILIES {
        for action in ACTIONS {
            out.push(format!("{prefix}{action}"));
        }
    }
    out.push("ltcnames_by_inscriptions".into());
    out.push("ltc20_events_by_inscriptions".into());
    out.extend(ROUTES.iter().map(|(method, _, _)| method.to_string()));
    out
}

/// Eine Methode beantworten; None = keine dieser Methoden
pub fn call(sink: &OrdSink, chain: &dyn OrdChain, method: &str, p: &[Value]) -> Option<Result<Value, RpcErr>> {
    if let Some((_, plugin, path)) = ROUTES.iter().find(|(name, _, _)| *name == method) {
        return Some(chain.ready().and_then(|_| route(sink, chain, plugin, path, p)));
    }
    let (prefix, plugin) = FAMILIES.iter().find(|(prefix, _)| method.starts_with(prefix))?;
    let action = &method[prefix.len()..];
    let batch = match action {
        "by_inscriptions" if *plugin == "ltc_names" => Some(PluginKind::Names),
        "events_by_inscriptions" if *plugin == "ltc20" => Some(PluginKind::Tokens),
        _ if ACTIONS.contains(&action) => None,
        _ => return None,
    };
    Some(chain.ready().and_then(|_| answer(sink, chain, plugin, action, batch, p)))
}

fn answer(
    sink: &OrdSink,
    chain: &dyn OrdChain,
    plugin: &str,
    action: &str,
    batch: Option<PluginKind>,
    p: &[Value],
) -> Result<Value, RpcErr> {
    let meta = sink.meta().ok_or((MISC_ERROR, "the LTC-20/.ltc/.litemap index is not enabled".to_string()))?;
    if p.len() > 1 {
        return Err((MISC_ERROR, format!("{}{action} ( {{query}} )", prefix_of(plugin))));
    }
    let tip = tip(chain, meta.params.first_inscription());
    let (env, _) = sink.db().map_err(|e| (INTERNAL_ERROR, e))?;
    let r = env.read_txn().map_err(|e| (INTERNAL_ERROR, e.to_string()))?;
    let read = MetaRead { table: meta.store().map_err(|e| (INTERNAL_ERROR, e))?, r: &r };
    let result = match batch {
        Some(kind) => {
            let body = p.first().cloned().unwrap_or(Value::Null);
            protocol::by_inscriptions(&read, &meta.registry, tip.as_ref(), plugin, kind, &body)
        }
        None => {
            let query = query(p.first())?;
            protocol::request(&read, &meta.registry, meta.params, tip.as_ref(), plugin, action, &query)
        }
    };
    result.map_err(|e| error(e.to_string()))
}

fn prefix_of(plugin: &str) -> &'static str {
    FAMILIES.iter().find(|(_, id)| *id == plugin).map(|(prefix, _)| *prefix).unwrap_or("")
}

/// Der Block, den der Index haelt, als BlockRef (None vor der Wiedergabe-Untergrenze)
fn tip(chain: &dyn OrdChain, start: u32) -> Option<BlockRef> {
    let height = chain.tip();
    if height < start {
        return None;
    }
    chain.block(height).map(|block| chain::block_ref(height, &block))
}

/// Die Query-Parameter: ein Objekt mit Text- oder Zahlwerten
fn query(p: Option<&Value>) -> Result<HashMap<String, String>, RpcErr> {
    let mut out = HashMap::new();
    let Some(p) = p else {
        return Ok(out);
    };
    let object = p.as_object().ok_or((INVALID_PARAMETER, "expected an object of query parameters".to_string()))?;
    for (key, value) in object {
        let text = match value {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => return Err((INVALID_PARAMETER, format!("{key} must be a string or number"))),
        };
        out.insert(key.clone(), text);
    }
    Ok(out)
}

/// Fehlertext der Referenz -> JSON-RPC-Fehler nach ihrem HTTP-Status (api/mod.rs ApiError, protocol.rs failure,
/// tokens/query.rs, search.rs): 400 -> -8 ("bad request: " entfernt), 404 -> -5 ("not found: " entfernt),
/// 409/413/429/503 (Stand geaendert, zu gross, belegt, noch nicht bereit) -> -1, sonst -32603
fn error(message: String) -> RpcErr {
    if let Some(rest) = message.strip_prefix("bad request: ") {
        return (INVALID_PARAMETER, rest.to_string());
    }
    if let Some(rest) = message.strip_prefix("not found: ") {
        return (NOT_FOUND, rest.to_string());
    }
    let not_found = matches!(
        message.as_str(),
        "plugin is disabled"
            | "endpoint is unavailable for this plugin"
            | "bitmap not found"
            | "sns name not found"
            | "record not found at the indexed tip"
            | "unknown query"
            | "token plugin is disabled"
            | "search is unavailable for this plugin"
            | "search requires a standard name or map index"
    );
    if not_found {
        return (NOT_FOUND, message);
    }
    let known = message.starts_with("checkpoint changed")
        || message.starts_with("query checkpoint changed")
        || message.starts_with("activity response")
        || message.starts_with("query capacity")
        || message.starts_with("activity index")
        || message.starts_with("query unavailable:")
        || message.starts_with("search budget")
        || message.ends_with("; retry later")
        || message == "response too large"
        || message.starts_with("Standard protocol rules are not enabled")
        || message == "OPI database version is not declared for this profile";
    if known {
        return (MISC_ERROR, message);
    }
    // ApiError: Cursor- und Limit-Fehler sind Anfragefehler
    if message.contains("cursor") || message.starts_with("limit must") {
        return (INVALID_PARAMETER, message);
    }
    (INTERNAL_ERROR, message)
}

/// Die uebrigen Routen der Referenz (routes.rs): (Methode, Plugin, Route); Plugin "" = ohne Plugin
pub const ROUTES: &[(&str, &str, &str)] = &[
    ("ordmeta_status", "", "status"),
    ("ordmeta_plugins", "", "plugins"),
    ("ordmeta_state_hashes", "", "state-hashes"),
    ("ltc20_state_hash", "ltc20", "state-hash"),
    ("ltcnames_state_hash", "ltc_names", "state-hash"),
    ("litemaps_state_hash", "litemaps", "state-hash"),
    ("ltc20_events", "ltc20", "events"),
    ("ltcnames_events", "ltc_names", "events"),
    ("litemaps_events", "litemaps", "events"),
    ("ltcnames_claim", "ltc_names", "claim"),
    ("litemaps_claim", "litemaps", "claim"),
    ("ltcnames_search", "ltc_names", "search"),
    ("litemaps_search", "litemaps", "search"),
    ("ltc20_ticker_statistics", "ltc20", "ticker/statistics"),
    ("ltc20_tickers_statistics", "ltc20", "tickers/statistics"),
    ("ltc20_address_transfers", "ltc20", "address/transfers"),
    ("ltc20_inscription_transaction", "ltc20", "inscription/transaction"),
    ("ltc20_ticker", "ltc20", "ticker"),
    ("ltc20_tickers", "ltc20", "tickers"),
    ("ltc20_ticker_holders", "ltc20", "ticker/holders"),
    ("ltc20_address_balances", "ltc20", "address/balances"),
];

fn route(sink: &OrdSink, chain: &dyn OrdChain, plugin: &str, route: &str, p: &[Value]) -> Result<Value, RpcErr> {
    use crate::meta::routes::{Ctx, Runtime};
    let meta = sink.meta().ok_or((MISC_ERROR, "the LTC-20/.ltc/.litemap index is not enabled".to_string()))?;
    if p.len() > 1 {
        return Err((MISC_ERROR, format!("{route} ( {{query}} )")));
    }
    let query = query(p.first())?;
    let (env, _) = sink.db().map_err(|e| (INTERNAL_ERROR, e))?;
    let r = env.read_txn().map_err(|e| (INTERNAL_ERROR, e.to_string()))?;
    let table = meta.store().map_err(|e| (INTERNAL_ERROR, e))?;
    let runtime = if route == "status" {
        // ohne Rueckweg (Nutzer 2026-12-06): Status meldet keinen
        let (undo_blocks, undo_bytes, undo_start_height) = (0, 0, None);
        Some(Runtime {
            source_tip: chain.tip(),
            undo_blocks,
            undo_bytes,
            undo_start_height,
            undo_retention_blocks: 0,
            database_bytes: env.real_disk_size().map_err(|e| (INTERNAL_ERROR, e.to_string()))?,
            total_rows: table.len(&r).map_err(|e| (INTERNAL_ERROR, e))?,
        })
    } else {
        None
    };
    let read = MetaRead { table, r: &r };
    let ctx = Ctx { read: &read, registry: &meta.registry, params: meta.params };
    route_with(&ctx, plugin, route, &query, runtime.as_ref())
}

/// Eine Route auf einem Lesestand (`runtime` nur fuer status)
pub fn route_with(
    ctx: &crate::meta::routes::Ctx<'_, '_, '_>,
    plugin: &str,
    route: &str,
    query: &HashMap<String, String>,
    runtime: Option<&crate::meta::routes::Runtime>,
) -> Result<Value, RpcErr> {
    use crate::meta::routes;
    let result = match route {
        "status" => routes::status(ctx, runtime.ok_or((INTERNAL_ERROR, "status needs the chain state".to_string()))?),
        "plugins" => Ok(routes::plugins(ctx.registry)),
        "state-hashes" | "state-hash" => {
            let hash: HashQuery = typed(query, &["height"])?;
            let plugin = if plugin.is_empty() { hash.plugin.as_deref() } else { Some(plugin) };
            routes::state_hashes(ctx, plugin, hash.height, hash.block_hash.as_deref())
                .and_then(|report| Ok(serde_json::to_value(report)?))
        }
        "events" => routes::events(ctx, plugin, typed(query, &["from_height", "to_height", "limit", "page"])?),
        "claim" => {
            let key = query.get("key").ok_or((INVALID_PARAMETER, "key is required".to_string()))?;
            routes::claim(ctx, plugin, key)
        }
        "search" => routes::search(ctx, plugin, query),
        "ticker/statistics" | "tickers/statistics" | "address/transfers" | "inscription/transaction" => {
            let kind = match route {
                "ticker/statistics" => "token",
                "tickers/statistics" => "tokens",
                "address/transfers" => "notes",
                _ => "transaction",
            };
            routes::token_statistics(ctx, plugin, kind, typed(query, &["page", "limit"])?)
        }
        _ => routes::catalog(ctx, plugin, route, query),
    };
    result.map_err(|e| error(e.to_string()))
}

/// routes/mod.rs HashQuery
#[derive(Default, serde::Deserialize)]
struct HashQuery {
    plugin: Option<String>,
    height: Option<u32>,
    block_hash: Option<String>,
}

/// Die Query-Parameter in die Abfrage-Struktur der Referenz (axum Query: Zahlen aus Text, unbekannte Felder je nach
/// Struktur abgelehnt)
fn typed<T: serde::de::DeserializeOwned>(query: &HashMap<String, String>, numbers: &[&str]) -> Result<T, RpcErr> {
    let bad = |e: String| (INVALID_PARAMETER, format!("Failed to deserialize query string: {e}"));
    let mut object = serde_json::Map::new();
    for (key, value) in query {
        let value = if numbers.contains(&key.as_str()) {
            Value::from(value.parse::<u64>().map_err(|e| bad(format!("{key}: {e}")))?)
        } else {
            Value::String(value.clone())
        };
        object.insert(key.clone(), value);
    }
    serde_json::from_value(Value::Object(object)).map_err(|e| bad(e.to_string()))
}
