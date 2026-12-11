//! The JSON-RPC methods (spec 6): OPI-style actions (`ltc20_`, `ltcnames_`, `litemaps_` + action), the routes of 6.5,
//! the activity queries of 6.6 and the state hash reports of 7.3. Read only.

use crate::addr::{hex, script_of_address, script_of_query, standard_address, unhex, wallet};
use crate::amount::{scaled, scaled_u128, stripped};
use crate::hash::sha256;
use crate::ltc20::{balance_load, key_balance, key_history, key_reservation, key_token, Reservation, Token};
use crate::names::{domain, first_word, key_asset as key_name_asset, key_name, name_of, record, Registration, MAX_WORD};
use crate::maps::{key_asset as key_map_asset, key_claim};
use crate::state::{self, identity, Blocks, Checkpoint, APP_VERSION};
use crate::store::{be32, k, key_tracked, lscript, u32_at, BlockHash, Db, Insc, Plugin, PLUGINS};
use crate::unicode::lower;
use crate::ProtocolsSink;
use arcade_chain::Block;
use chaind_ord::index::entry::key as ordkey;
use chaind_ord::index::store::Store as OrdStore;
use chaind_ord::inscriptions::inscription_id::txid_from_hex;
use chaind_ord::inscriptions::InscriptionId;
use chaind_core::kv::RoTxn;
use serde_json::{json, Map, Value};
use std::ops::Bound;

/// (code, text) as a JSON-RPC error
pub type RpcErr = (i64, String);
type Res = Result<Value, RpcErr>;

/// List results above this many rows fail
pub const MAX_ROWS: usize = 10_000;

/// What the methods need from the chain (the chain module provides it)
pub trait ProtoChain {
  /// May it answer at all (stage Live, index caught up)? Otherwise the error.
  fn ready(&self) -> Result<(), RpcErr>;
  /// Hash (display hex) of the active chain's block at a height
  fn block_hash(&self, height: u32) -> Option<String>;
  /// Time of the block at a height
  fn block_time(&self, height: u32) -> Option<u32>;
  /// The raw block at a height
  fn block(&self, height: u32) -> Option<Block>;
  /// The best header (status: source_tip)
  fn source_tip(&self) -> u32;
}

/// The reference's error texts to JSON-RPC codes (spec 6.2)
pub fn error(text: &str) -> RpcErr {
  if let Some(x) = text.strip_prefix("bad request: ") {
    return (-8, x.to_string());
  }
  if let Some(x) = text.strip_prefix("not found: ") {
    return (-5, x.to_string());
  }
  const NOT_FOUND: [&str; 9] = [
    "plugin is disabled",
    "endpoint is unavailable for this plugin",
    "bitmap not found",
    "sns name not found",
    "record not found at the indexed tip",
    "unknown query",
    "token plugin is disabled",
    "search is unavailable for this plugin",
    "search requires a standard name or map index",
  ];
  if NOT_FOUND.contains(&text) {
    return (-5, text.to_string());
  }
  if text.starts_with("checkpoint changed")
    || text.starts_with("query capacity")
    || text.ends_with("retry later")
    || text == "response too large"
    || text.starts_with("activity index")
    || text.starts_with("query unavailable: ")
    || text.starts_with("search budget")
    || text == "OPI database version is not declared for this profile"
  {
    return (-1, text.to_string());
  }
  if text.contains("cursor") || text.starts_with("limit must") {
    return (-8, text.to_string());
  }
  (-32603, text.to_string())
}

fn fail<T>(text: impl AsRef<str>) -> Result<T, RpcErr> {
  Err(error(text.as_ref()))
}

/// Internal errors (storage) keep their text
fn internal(e: String) -> RpcErr {
  (-32603, e)
}

const OPI_ACTIONS: [&str; 20] = [
  "block_height",
  "get_hash_of_all_activity",
  "get_hash_of_all_current_balances",
  "get_current_balance_of_wallet",
  "balance_on_block",
  "activity_on_block",
  "event",
  "holders",
  "get_valid_tx_notes_of_wallet",
  "get_valid_tx_notes_of_ticker",
  "extras_block_height",
  "event_hash_version",
  "db_version",
  "get_hash_of_all_registered_names",
  "get_info_of_sns",
  "get_inscriptions_of_domain",
  "get_registered_namespaces",
  "get_hash_of_all_bitmaps",
  "get_inscription_id_of_bitmap",
  "by_inscription",
];

/// The actions a family answers (spec 6.3 table and 6.5)
fn actions(p: Plugin) -> &'static [&'static str] {
  match p {
    Plugin::Ltc20 => &[
      "block_height",
      "get_hash_of_all_activity",
      "get_hash_of_all_current_balances",
      "get_current_balance_of_wallet",
      "balance_on_block",
      "activity_on_block",
      "event",
      "holders",
      "get_valid_tx_notes_of_wallet",
      "get_valid_tx_notes_of_ticker",
      "extras_block_height",
      "event_hash_version",
      "db_version",
      "events_by_inscriptions",
      "state_hash",
      "events",
      "ticker",
      "tickers",
      "ticker_holders",
      "address_balances",
      "ticker_statistics",
      "tickers_statistics",
      "address_transfers",
      "inscription_transaction",
    ],
    Plugin::Names => &[
      "block_height",
      "get_hash_of_all_activity",
      "get_hash_of_all_registered_names",
      "get_info_of_sns",
      "get_inscriptions_of_domain",
      "get_registered_namespaces",
      "by_inscription",
      "by_inscriptions",
      "state_hash",
      "events",
      "claim",
      "search",
    ],
    Plugin::Litemaps => &[
      "block_height",
      "get_hash_of_all_activity",
      "get_hash_of_all_bitmaps",
      "get_inscription_id_of_bitmap",
      "by_inscription",
      "state_hash",
      "events",
      "claim",
      "search",
    ],
  }
}

fn prefix(p: Plugin) -> &'static str {
  // Bitcoin (OPI's modules brc20, sns, bitmap; brc20-spec A1)
  match (crate::chain(), p) {
    (crate::Chain::Litecoin, Plugin::Ltc20) => "ltc20_",
    (crate::Chain::Litecoin, Plugin::Names) => "ltcnames_",
    (crate::Chain::Litecoin, Plugin::Litemaps) => "litemaps_",
    (crate::Chain::Bitcoin, Plugin::Ltc20) => "brc20_",
    (crate::Chain::Bitcoin, Plugin::Names) => "sns_",
    (crate::Chain::Bitcoin, Plugin::Litemaps) => "bitmap_",
  }
}

/// Every method name (for the share port's list)
pub fn methods(chain: crate::Chain) -> Vec<String> {
  crate::with_chain(chain, methods_)
}

fn methods_() -> Vec<String> {
  let mut v = vec!["ordmeta_status".to_string(), "ordmeta_plugins".to_string(), "ordmeta_state_hashes".to_string()];
  for p in PLUGINS {
    for a in actions(p) {
      v.push(format!("{}{a}", prefix(p)));
    }
  }
  v
}

/// The query parameters: at most one positional parameter, an object of strings or numbers (numbers as text)
struct Q {
  m: Map<String, Value>,
}

impl Q {
  fn parse(method: &str, p: &[Value], raw: bool) -> Result<Q, RpcErr> {
    if p.len() > 1 {
      return Err((-1, format!("usage: {method} [{{\"name\": value, ...}}] (one JSON object)")));
    }
    let m = match p.first() {
      None | Some(Value::Null) => Map::new(),
      Some(Value::Object(o)) => o.clone(),
      Some(_) => return Err((-8, "parameters must be one JSON object".into())),
    };
    if !raw {
      for (k, v) in &m {
        if k.contains('[') || k.contains(']') {
          return fail(format!("bad request: invalid parameter {k}"));
        }
        if !matches!(v, Value::String(_) | Value::Number(_)) {
          return fail(format!("bad request: parameter {k} must be a string or a number"));
        }
      }
    }
    Ok(Q { m })
  }

  fn opt(&self, k: &str) -> Option<String> {
    match self.m.get(k)? {
      Value::String(s) => Some(s.clone()),
      Value::Number(n) => Some(n.to_string()),
      _ => None,
    }
  }

  fn text(&self, k: &str) -> Result<Option<String>, RpcErr> {
    match self.opt(k) {
      Some(s) if s.len() > MAX_WORD || s.contains('\0') => fail(format!("bad request: invalid {k}")),
      x => Ok(x),
    }
  }

  fn req(&self, k: &str) -> Result<String, RpcErr> {
    self.text(k)?.ok_or_else(|| error(&format!("bad request: missing {k}")))
  }

  fn u32(&self, k: &str) -> Result<Option<u32>, RpcErr> {
    match self.opt(k) {
      None => Ok(None),
      Some(s) => match (s.bytes().all(|b| b.is_ascii_digit()) && !s.is_empty()).then(|| s.parse::<u32>().ok()).flatten() {
        Some(n) => Ok(Some(n)),
        None => fail(format!("bad request: invalid {k}")),
      },
    }
  }

  fn range(&self, k: &str, lo: u64, hi: u64, default: u64) -> Result<u64, RpcErr> {
    match self.opt(k) {
      None => Ok(default),
      Some(s) => match s.parse::<u64>() {
        Ok(n) if (lo..=hi).contains(&n) && s.bytes().all(|b| b.is_ascii_digit()) => Ok(n),
        _ if k == "limit" => fail(format!("limit must be between {lo} and {hi}")),
        _ => fail(format!("bad request: {k} must be between {lo} and {hi}")),
      },
    }
  }

  fn script(&self) -> Result<Option<Vec<u8>>, RpcErr> {
    let (a, s) = (self.text("address")?, self.text("pkscript")?);
    if a.is_none() && s.is_none() {
      return Ok(None);
    }
    match script_of_query(a.as_deref(), s.as_deref()) {
      Some(x) => Ok(Some(x)),
      None => fail("bad request: invalid address or pkscript"),
    }
  }
}

/// "<64 hex>i<1..10 digits fitting 32 bits>" (txid lowercased)
pub fn parse_id(s: &str) -> Option<InscriptionId> {
  let (t, i) = s.split_once('i')?;
  if t.len() != 64 || i.is_empty() || i.len() > 10 || !i.bytes().all(|b| b.is_ascii_digit()) {
    return None;
  }
  Some(InscriptionId { txid: txid_from_hex(&t.to_ascii_lowercase()).ok()?, index: i.parse().ok()? })
}

/// One read transaction over both tables
struct Rd<'a> {
  r: RoTxn<'a>,
  db: &'a Db,
  ord: &'a OrdStore,
  sink: &'a ProtocolsSink,
  chain: &'a dyn ProtoChain,
  tip: u32,
}

impl Rd<'_> {
  fn seq_of(&self, id: &str) -> Result<Option<u32>, RpcErr> {
    let Some(id) = parse_id(id) else { return Ok(None) };
    Ok(self.ord.get(&self.r, &ordkey::id(&id)).map_err(internal)?.and_then(|v| v.as_slice().try_into().ok()).map(u32::from_be_bytes))
  }

  fn json<T: for<'x> serde::Deserialize<'x>>(&self, key: &[u8]) -> Result<Option<T>, RpcErr> {
    self.db.get_json(&self.r, key).map_err(internal)
  }

  fn visit_prefix(&self, pre: &[u8], f: &mut dyn FnMut(&[u8], &[u8]) -> Result<bool, String>) -> Result<(), RpcErr> {
    self.db.prefix(&self.r, pre, f).map_err(internal)
  }

  fn token(&self, tick: &str) -> Result<Option<Token>, RpcErr> {
    self.json(&key_token(tick))
  }

  fn tracked(&self, seq: u32) -> Result<Insc, RpcErr> {
    state::tracked(&self.r, self.db, seq).map_err(internal)
  }

  /// BRC2.0 holders of a ticker (0 on Litecoin)
  fn prog_holders(&self, ticker: &str) -> Result<u64, RpcErr> {
    state::prog_holders(&self.r, self.db, ticker).map_err(internal)
  }

  /// A script's BRC2.0 balance (18-scaled) from the EVM's latest state; "0" without an EVM or when it cannot answer
  fn prog_balance(&self, script: &[u8], ticker: &str) -> String {
    match self.sink.prog() {
      Some(p) => p.balance(&hex(script), ticker).map(|v| v.to_string()).unwrap_or_else(|_| "0".into()),
      None => "0".into(),
    }
  }

  fn hash_of(&self, h: u32) -> Option<String> {
    self.chain.block_hash(h)
  }

  /// height / block_hash, if given, must be the tip
  fn at_tip(&self, q: &Q, hk: &str, text: &str) -> Result<(), RpcErr> {
    if let Some(h) = q.opt(hk) {
      if h != self.tip.to_string() {
        return fail(text);
      }
    }
    if let Some(b) = q.opt("block_hash") {
      if Some(b.to_ascii_lowercase()) != self.hash_of(self.tip) {
        return fail(text);
      }
    }
    Ok(())
  }
}

const CHANGED: &str = "checkpoint changed; request hashes again at a matching height and block hash";

fn indexer_version() -> String {
  format!("ord-metaprotocols {APP_VERSION}")
}

/// Answer a method of the protocols; None = not one of them
pub fn call(sink: &ProtocolsSink, chain: &dyn ProtoChain, method: &str, p: &[Value]) -> Option<Res> {
  crate::with_chain(sink.config().chain, || call_(sink, chain, method, p))
}

fn call_(sink: &ProtocolsSink, chain: &dyn ProtoChain, method: &str, p: &[Value]) -> Option<Res> {
  let fam = [Plugin::Ltc20, Plugin::Names, Plugin::Litemaps].into_iter().find(|f| method.starts_with(prefix(*f)));
  if fam.is_none() && !method.starts_with("ordmeta_") {
    return None;
  }
  // one picture for the whole call: Ord's RAM layer as it is now (user 2026-12-11: Ord up to the tip)
  Some(sink.ord().pinned(|| dispatch(sink, chain, fam, method, p)))
}

fn dispatch(sink: &ProtocolsSink, chain: &dyn ProtoChain, fam: Option<Plugin>, method: &str, p: &[Value]) -> Res {
  let action = fam.map(|f| &method[prefix(f).len()..]).unwrap_or(method);
  if let Some(f) = fam {
    if !actions(f).contains(&action) {
      if OPI_ACTIONS.contains(&action) || actions(Plugin::Ltc20).contains(&action) || actions(Plugin::Names).contains(&action) {
        return fail("endpoint is unavailable for this plugin");
      }
      return fail("unknown query");
    }
  } else if !["ordmeta_status", "ordmeta_plugins", "ordmeta_state_hashes"].contains(&method) {
    return fail("unknown query");
  }
  let raw = matches!(action, "by_inscriptions" | "events_by_inscriptions");
  let q = Q::parse(method, p, raw)?;
  chain.ready()?;
  if method == "ordmeta_plugins" {
    let cfg = sink.config();
    let list: Vec<Value> = PLUGINS
      .iter()
      .map(|&p| {
        let (kind, version, params, _) = identity(p, cfg);
        json!({"id": p.id(), "version": version, "chain": crate::chain().name(), "kind": kind, "parameters": params})
      })
      .collect();
    return Ok(json!({"plugins": list}));
  }
  let (_, db) = sink.db().map_err(internal)?;
  let (_, ord) = sink.ord().db().map_err(internal)?;
  // disk + Ord's RAM layer, pinned for the whole call (pinned in `call`)
  let r = sink.ord().read_txn().map_err(internal)?;
  let done = sink.stored_done(&r).map_err(internal)?;
  if method == "ordmeta_status" {
    return status(sink, chain, &r, db, done);
  }
  // OPI's brc20 answers its database version 8 (brc20-spec A2); LTC-20 declares none
  if fam == Some(Plugin::Ltc20) && action == "db_version" && crate::chain() == crate::Chain::Bitcoin {
    return Ok(json!(8));
  }
  if fam == Some(Plugin::Ltc20) && action == "db_version" {
    return fail("OPI database version is not declared for this profile");
  }
  let tip = match done.filter(|&d| d >= sink.config().start) {
    Some(t) => t,
    None => return fail("bad request: no indexed blocks"),
  };
  let rd = Rd { r, db, ord, sink, chain, tip };
  if method == "ordmeta_state_hashes" {
    let plugin = match q.text("plugin")? {
      None => None,
      Some(x) => Some(Plugin::by_id(&x).ok_or_else(|| error("bad request: unknown plugin"))?),
    };
    return state_hashes(&rd, &q, plugin);
  }
  let f = fam.unwrap();
  match action {
    "block_height" | "extras_block_height" => Ok(json!(tip)),
    "event_hash_version" => Ok(json!(3)),
    "get_hash_of_all_activity" => activity_hash(&rd, &q, f),
    "get_hash_of_all_current_balances" | "get_hash_of_all_registered_names" | "get_hash_of_all_bitmaps" => ledger(&rd, &q, f),
    "get_current_balance_of_wallet" => current_balance(&rd, &q),
    "balance_on_block" => balance_on_block(&rd, &q),
    "activity_on_block" => activity_on_block(&rd, &q, f),
    "event" => events_of(&rd, f, &q.req("inscription_id")?).map(Value::Array),
    "events_by_inscriptions" => events_by_inscriptions(&rd, &q),
    "holders" => holders(&rd, &q),
    "get_valid_tx_notes_of_wallet" => notes_of_wallet(&rd, &q),
    "get_valid_tx_notes_of_ticker" => notes_of_ticker(&rd, &q),
    "get_info_of_sns" => info_of_sns(&rd, &q),
    "get_inscriptions_of_domain" => inscriptions_of_domain(&rd, &q),
    "get_registered_namespaces" => namespaces(&rd),
    "get_inscription_id_of_bitmap" => bitmap(&rd, &q),
    "by_inscription" => by_inscription(&rd, f, &q.req("inscription_id")?).and_then(|x| match x {
      Some(v) => Ok(v),
      None => fail(if f == Plugin::Names { "sns name not found" } else { "bitmap not found" }),
    }),
    "by_inscriptions" => by_inscriptions(&rd, &q),
    "state_hash" => state_hashes(&rd, &q, Some(f)),
    "events" => activity_query(&rd, &q, f),
    "claim" => claim(&rd, &q, f),
    "search" => search(&rd, &q, f),
    "ticker" => ticker(&rd, &q),
    "tickers" => tickers(&rd, &q),
    "ticker_holders" => ticker_holders(&rd, &q),
    "address_balances" => address_balances(&rd, &q),
    "ticker_statistics" => ticker_statistics(&rd, &q),
    "tickers_statistics" => tickers_statistics(&rd, &q),
    "address_transfers" => address_transfers(&rd, &q),
    "inscription_transaction" => inscription_transaction(&rd, &q),
    _ => fail("unknown query"),
  }
}

fn activity_hash(rd: &Rd, q: &Q, p: Plugin) -> Res {
  let text = q.req("block_height")?;
  let h: u32 = match q.u32("block_height")? {
    Some(h) => h,
    None => return fail("bad request: missing block_height"),
  };
  if h > rd.tip {
    return fail("bad request: block not indexed yet");
  }
  if let Some(b) = q.opt("block_hash") {
    if Some(b.to_ascii_lowercase()) != rd.hash_of(h) {
      return fail("checkpoint changed; block hash differs");
    }
  }
  let rec = rd.db.get(&rd.r, &p.key_hash(h)).map_err(internal)?.and_then(|v| BlockHash::load(&v));
  let Some(rec) = rec else { return fail("bad request: block hash history unavailable") };
  let mut v = json!({"block_height": text, "block_event_hash": rec.block, "cumulative_event_hash": rec.cumulative,
    "indexer_version": indexer_version()});
  if p == Plugin::Ltc20 {
    // BRC2.0 (Bitcoin): the EVM's trace hashes as OPI records them (brc20-spec A3); LTC-20 has none
    let t: crate::brc20::Trace = rd.json(&crate::brc20::key_trace(h))?.unwrap_or_default();
    v["block_trace_hash"] = json!(t.block);
    v["cumulative_trace_hash"] = json!(t.cumulative);
  }
  Ok(v)
}

fn ledger(rd: &Rd, q: &Q, p: Plugin) -> Res {
  rd.at_tip(q, "block_height", CHANGED)?;
  let (field, h) = match p {
    Plugin::Ltc20 => ("current_balances_hash", state::ledger_ltc20(&rd.r, rd.db)),
    Plugin::Names => ("current_sns_names_hash", state::ledger_names(&rd.r, rd.db)),
    Plugin::Litemaps => ("current_bitmaps_hash", state::ledger_maps(&rd.r, rd.db)),
  };
  Ok(json!({"block_height": rd.tip, "indexer_version": indexer_version(), field: h.map_err(internal)?}))
}

fn current_balance(rd: &Rd, q: &Q) -> Res {
  let tick = lower(&q.req("ticker")?);
  let Some(script) = q.script()? else { return fail("bad request: address or pkscript required") };
  let Some(t) = rd.token(&tick)? else { return fail("bad request: no balance found") };
  let Some(v) = rd.db.get(&rd.r, &key_balance(&tick, &script)).map_err(internal)? else { return fail("bad request: no balance found") };
  let (a, r) = balance_load(&v);
  Ok(json!({"overall_balance": scaled(a + r, t.dec), "available_balance": scaled(a, t.dec), "block_height": rd.tip}))
}

fn balance_on_block(rd: &Rd, q: &Q) -> Res {
  let Some(h) = q.u32("block_height")? else { return fail("bad request: missing block_height") };
  if h > rd.tip.saturating_add(1) {
    return fail("bad request: block not indexed yet");
  }
  let tick = lower(&q.req("ticker")?);
  let script = unhex(&q.req("pkscript")?).ok_or_else(|| error("bad request: invalid pkscript"))?;
  let Some(t) = rd.token(&tick)? else { return fail("bad request: no balance found") };
  let start = key_history(&script, &tick, 0);
  let end = key_history(&script, &tick, h);
  let mut found = None;
  rd.db
    .visit(&rd.r, Bound::Included(&start), Bound::Excluded(&end), true, &mut |_, v| {
      found = Some(balance_load(v));
      Ok(false)
    })
    .map_err(internal)?;
  let Some((a, r)) = found else { return fail("bad request: no balance found") };
  Ok(json!({"overall_balance": scaled(a + r, t.dec), "available_balance": scaled(a, t.dec)}))
}

fn events_at(rd: &Rd, p: Plugin, h: u32) -> Result<Vec<Value>, RpcErr> {
  let mut out = Vec::new();
  rd.visit_prefix(&p.key(b'e', &[&be32(h)]), &mut |_, v| {
    out.push(serde_json::from_slice(v).map_err(|e| e.to_string())?);
    Ok(true)
  })?;
  Ok(out)
}

fn activity_on_block(rd: &Rd, q: &Q, p: Plugin) -> Res {
  let Some(h) = q.u32("block_height")? else { return fail("bad request: missing block_height") };
  if h > rd.tip {
    return fail("bad request: block not indexed yet");
  }
  let v = events_at(rd, p, h)?;
  if v.len() > MAX_ROWS {
    return fail("response too large");
  }
  Ok(Value::Array(v))
}

fn events_of(rd: &Rd, p: Plugin, id: &str) -> Result<Vec<Value>, RpcErr> {
  let Some(seq) = rd.seq_of(id)? else { return Ok(Vec::new()) };
  let mut keys = Vec::new();
  rd.visit_prefix(&p.key(b'i', &[&be32(seq)]), &mut |k, _| {
    keys.push((u32_at(k, 6), u32_at(k, 10)));
    Ok(keys.len() <= MAX_ROWS)
  })?;
  if keys.len() > MAX_ROWS {
    return fail("response too large");
  }
  let mut out = Vec::new();
  for (h, i) in keys {
    if let Some(v) = rd.json::<Value>(&p.key_event(h, i))? {
      out.push(v);
    }
  }
  Ok(out)
}

fn id_list(q: &Q) -> Result<Vec<String>, RpcErr> {
  let Some(Value::Array(a)) = q.m.get("inscription_ids") else { return fail("bad request: inscription_ids must be an array") };
  if a.is_empty() || a.len() > 500 {
    return fail("bad request: inscription_ids must hold 1 to 500 ids");
  }
  a.iter()
    .map(|x| match x.as_str().and_then(parse_id) {
      Some(id) => Ok(id.to_string()),
      None => fail("bad request: invalid inscription id"),
    })
    .collect()
}

fn events_by_inscriptions(rd: &Rd, q: &Q) -> Res {
  let mut total = 0;
  let mut out = Vec::new();
  for id in id_list(q)? {
    let ev = events_of(rd, Plugin::Ltc20, &id)?;
    total += ev.len();
    if total > MAX_ROWS {
      return fail("response too large");
    }
    out.push(json!({"inscription_id": id, "events": ev}));
  }
  Ok(json!({"block_height": rd.tip, "inscriptions": out}))
}

fn holders(rd: &Rd, q: &Q) -> Res {
  let tick = lower(&q.req("ticker")?);
  let dec = rd.token(&tick)?.map(|t| t.dec).unwrap_or(18);
  let mut rows = Vec::new();
  let mut any = false;
  rd.visit_prefix(&k(&[b"tB", tick.as_bytes(), &[0]]), &mut |_, v| {
    any = true;
    let (a, r) = balance_load(v);
    if a + r > 0 {
      rows.push((a + r, a, v[32..].to_vec()));
    }
    Ok(true)
  })?;
  if !any {
    return fail("bad request: no unused tx found");
  }
  if rows.len() > MAX_ROWS {
    return fail("response too large");
  }
  rows.sort_by(|x, y| y.0.cmp(&x.0).then_with(|| hex(&x.2).cmp(&hex(&y.2))));
  let list: Vec<Value> = rows
    .into_iter()
    .map(|(o, a, s)| json!({"overall_balance": scaled(o, dec), "available_balance": scaled(a, dec), "pkscript": hex(&s), "wallet": wallet(&s)}))
    .collect();
  Ok(json!({"unused_txes": list, "block_height": rd.tip}))
}

fn reservations(rd: &Rd, pre: &[u8]) -> Result<Vec<Reservation>, RpcErr> {
  let mut seqs = Vec::new();
  rd.visit_prefix(pre, &mut |key, _| {
    seqs.push(u32_at(key, key.len() - 4));
    Ok(seqs.len() <= MAX_ROWS)
  })?;
  if seqs.len() > MAX_ROWS {
    return fail("response too large");
  }
  let mut out = Vec::new();
  for s in seqs {
    if let Some(r) = rd.json::<Reservation>(&key_reservation(s))? {
      out.push(r);
    }
  }
  Ok(out)
}

fn dec_of(rd: &Rd, tick: &str) -> Result<u8, RpcErr> {
  Ok(rd.token(tick)?.map(|t| t.dec).unwrap_or(18))
}

fn notes_of_wallet(rd: &Rd, q: &Q) -> Res {
  let Some(script) = q.script()? else { return fail("bad request: address or pkscript required") };
  let mut res = reservations(rd, &k(&[b"tn", &lscript(&script)]))?;
  if res.is_empty() {
    return fail("bad request: no unused tx found");
  }
  res.sort_by(|a, b| hex(a.ticker.as_bytes()).cmp(&hex(b.ticker.as_bytes())).then_with(|| a.insc.id.cmp(&b.insc.id)));
  let mut rows = Vec::new();
  for r in res {
    let d = dec_of(rd, &r.ticker)?;
    rows.push(json!({"tick": r.ticker, "inscription_id": r.insc.id, "amount": scaled(r.amount, d), "genesis_height": r.insc.height}));
  }
  Ok(json!({"unused_txes": rows, "block_height": rd.tip}))
}

fn notes_of_ticker(rd: &Rd, q: &Q) -> Res {
  let tick = lower(&q.req("ticker")?);
  let mut res = reservations(rd, &k(&[b"tN", tick.as_bytes(), &[0]]))?;
  if res.is_empty() {
    return fail("bad request: no unused tx found");
  }
  res.sort_by(|a, b| a.sender.cmp(&b.sender).then_with(|| a.insc.id.cmp(&b.insc.id)));
  let d = dec_of(rd, &tick)?;
  let rows: Vec<Value> = res
    .into_iter()
    .map(|r| {
      let w = unhex(&r.sender).map(|s| wallet(&s)).unwrap_or_default();
      json!({"inscription_id": r.insc.id, "amount": scaled(r.amount, d), "genesis_height": r.insc.height,
        "current_holder_pkscript": r.sender, "current_holder_wallet": w})
    })
    .collect();
  Ok(json!({"unused_txes": rows, "block_height": rd.tip}))
}

fn info_of_sns(rd: &Rd, q: &Q) -> Res {
  let name = q.req("name")?;
  let Some(reg) = rd.json::<Registration>(&key_name(&name))? else { return fail("bad request: sns name not found") };
  Ok(json!({"inscription_id": reg.id, "inscription_number": reg.number, "domain": domain(&reg.name), "sns_name": reg.name}))
}

fn inscriptions_of_domain(rd: &Rd, q: &Q) -> Res {
  let d = q.req("domain")?;
  let mut v: Vec<Registration> = state::names(&rd.r, rd.db).map_err(internal)?.into_iter().filter(|r| domain(&r.name) == d).collect();
  if v.len() > MAX_ROWS {
    return fail("response too large");
  }
  v.sort_by_key(|r| r.number);
  Ok(Value::Array(v.into_iter().map(|r| json!({"inscription_id": r.id, "inscription_number": r.number, "sns_name": r.name})).collect()))
}

fn namespaces(rd: &Rd) -> Res {
  let mut v = state::namespaces(&rd.r, rd.db).map_err(internal)?;
  if v.len() > MAX_ROWS {
    return fail("response too large");
  }
  v.sort_by_key(|n| n.number);
  Ok(Value::Array(v.into_iter().map(|n| json!({"namespace": n.namespace, "inscription_id": n.id, "inscription_number": n.number})).collect()))
}

fn bitmap(rd: &Rd, q: &Q) -> Res {
  let text = q.req("bitmap_number")?;
  let n = q.u32("bitmap_number").map_err(|_| error("bad request: bitmap not found"))?.unwrap_or(0);
  let Some(reg) = rd.json::<Registration>(&key_claim(n))? else { return fail("bad request: bitmap not found") };
  Ok(json!({"inscription_id": reg.id, "bitmap_number": text}))
}

fn name_view(reg: &Registration) -> Value {
  json!({"inscription_id": reg.id, "inscription_number": reg.number, "block_height": reg.height, "name": reg.name,
    "namespace": domain(&reg.name)})
}

fn map_view(reg: &Registration) -> Value {
  json!({"inscription_id": reg.id, "inscription_number": reg.number, "block_height": reg.height,
    "litemap_number": reg.claimed_height})
}

fn by_inscription(rd: &Rd, p: Plugin, id: &str) -> Result<Option<Value>, RpcErr> {
  if id.is_empty() || id.len() > 128 || id.contains('\0') {
    return fail("bad request: invalid inscription_id");
  }
  let Some(seq) = rd.seq_of(id)? else { return Ok(None) };
  match p {
    Plugin::Names => {
      let Some(name) = rd.db.get(&rd.r, &key_name_asset(seq)).map_err(internal)? else { return Ok(None) };
      let reg: Option<Registration> = rd.json(&key_name(&String::from_utf8_lossy(&name)))?;
      Ok(reg.as_ref().map(name_view))
    }
    _ => {
      let Some(h) = rd.db.get(&rd.r, &key_map_asset(seq)).map_err(internal)? else { return Ok(None) };
      let reg: Option<Registration> = rd.json(&key_claim(u32_at(&h, 0)))?;
      Ok(reg.as_ref().map(map_view))
    }
  }
}

fn by_inscriptions(rd: &Rd, q: &Q) -> Res {
  let mut out = Vec::new();
  for id in id_list(q)? {
    out.push(json!({"inscription_id": id, "name": by_inscription(rd, Plugin::Names, &id)?}));
  }
  Ok(json!({"block_height": rd.tip, "names": out}))
}

fn checkpoint(rd: &Rd) -> Checkpoint {
  Checkpoint {
    height: rd.tip,
    hash: rd.hash_of(rd.tip).unwrap_or_default(),
    previous_hash: rd.tip.checked_sub(1).and_then(|h| rd.hash_of(h)).unwrap_or_default(),
    timestamp: rd.chain.block_time(rd.tip).unwrap_or(0),
  }
}

fn state_hashes(rd: &Rd, q: &Q, plugin: Option<Plugin>) -> Res {
  rd.at_tip(q, "height", CHANGED)?;
  let cfg = rd.sink.config();
  let mut plugins = Vec::new();
  for p in PLUGINS {
    if plugin.is_none_or(|x| x == p) {
      let (h, n) = state::plugin_hash(&rd.r, rd.db, cfg, p).map_err(internal)?;
      plugins.push((p, h, n));
    }
  }
  let engine = if plugin.is_none() {
    let ord_done = {
      use chaind_core::sink::BlockSink;
      rd.sink.ord().done(&rd.r).map_err(internal)?
    };
    if ord_done != rd.tip {
      return fail("query unavailable: the protocols are still catching up with the Ordinals index, retry later");
    }
    let anchor = rd.hash_of(cfg.start.saturating_sub(1)).unwrap_or_default();
    let get = |h: u32| rd.chain.block(h);
    let mut blocks = Blocks::new(&get);
    Some(state::engine_hash(&rd.r, rd.db, rd.ord, cfg, &mut blocks, &anchor).map_err(internal)?)
  } else {
    None
  };
  state::report(cfg, &checkpoint(rd), engine, &plugins).map_err(internal)
}

/// A cursor: (height, index) of the last row, bound to the filter and the checkpoint
fn cursor_make(filter: &str, tip: u32, h: u32, i: u32) -> String {
  let mut v = be32(h).to_vec();
  v.extend(be32(i));
  v.extend(&sha256(format!("{filter}|{tip}").as_bytes())[..8]);
  hex(&v)
}

fn cursor_read(c: &str, filter: &str, tip: u32) -> Result<(u32, u32), RpcErr> {
  let v = unhex(c).filter(|v| v.len() == 16).ok_or_else(|| error("bad request: invalid cursor"))?;
  if v[8..] != sha256(format!("{filter}|{tip}").as_bytes())[..8] {
    return fail("bad request: the cursor belongs to another query or checkpoint");
  }
  Ok((u32_at(&v, 0), u32_at(&v, 4)))
}

fn activity_query(rd: &Rd, q: &Q, p: Plugin) -> Res {
  if q.opt("address").is_some() && q.opt("pkscript").is_some() {
    return fail("bad request: give address or pkscript, not both");
  }
  let script = q.script()?;
  let ticker = match q.text("ticker")? {
    Some(_) if p != Plugin::Ltc20 => return fail("bad request: ticker is only for ltc20"),
    Some(t) if t.is_empty() || t.len() > 16 => return fail("bad request: invalid ticker"),
    Some(t) => Some(lower(&t)),
    None => None,
  };
  if script.is_none() && ticker.is_none() {
    return fail("bad request: address or pkscript required");
  }
  let from = q.u32("from_height")?.unwrap_or(rd.sink.config().start);
  let to = q.u32("to_height")?.unwrap_or(rd.tip).min(rd.tip);
  let desc = match q.text("order")?.as_deref() {
    None | Some("desc") => true,
    Some("asc") => false,
    Some(_) => return fail("bad request: order must be asc or desc"),
  };
  let limit = q.range("limit", 1, 200, 50)? as usize;
  let action = q.text("action")?;
  if let Some(a) = &action {
    let ok: &[&str] = if p == Plugin::Ltc20 { &["deploy", "mint", "transfer-inscribe", "transfer-settle"] } else { &["register", "move", "namespace-register"] };
    if !ok.contains(&a.as_str()) {
      return fail("bad request: invalid action");
    }
  }
  let cursor = q.text("cursor")?;
  let page = match q.opt("page") {
    Some(_) if cursor.is_some() => return fail("bad request: page cannot be used with a cursor"),
    Some(_) => q.range("page", 1, 100_000, 1)?,
    None => 1,
  };
  let filter = format!("{}|{:?}|{:?}|{from}|{to}|{desc}|{limit}|{:?}", p.id(), script.as_deref().map(hex), ticker, action);
  let after = cursor.as_deref().map(|c| cursor_read(c, &filter, rd.tip)).transpose()?;
  let base = match (&script, &ticker) {
    (Some(s), _) => p.key(b'A', &[&lscript(s)]),
    (None, Some(t)) => k(&[b"tY", t.as_bytes(), &[0]]),
    (None, None) => unreachable!(),
  };
  let at = |h: u32, i: u32| k(&[&base, &be32(h), &be32(i)]);
  let lo = at(from, 0);
  let hi = at(to, u32::MAX);
  let (lower_b, upper_b) = match (after, desc) {
    (Some((h, i)), false) => (Bound::Excluded(at(h, i)), Bound::Included(hi)),
    (Some((h, i)), true) => (Bound::Included(lo), Bound::Excluded(at(h, i))),
    (None, _) => (Bound::Included(lo), Bound::Included(hi)),
  };
  let mut skip = (page as usize - 1) * limit;
  let mut rows: Vec<(u32, u32, Value)> = Vec::new();
  let mut more = false;
  let mut err = None;
  let lb = match &lower_b {
    Bound::Included(x) => Bound::Included(x.as_slice()),
    Bound::Excluded(x) => Bound::Excluded(x.as_slice()),
    Bound::Unbounded => Bound::Unbounded,
  };
  let ub = match &upper_b {
    Bound::Included(x) => Bound::Included(x.as_slice()),
    Bound::Excluded(x) => Bound::Excluded(x.as_slice()),
    Bound::Unbounded => Bound::Unbounded,
  };
  let mut scanned = 0usize;
  rd.db
    .visit(&rd.r, lb, ub, desc, &mut |key, _| {
      scanned += 1;
      if scanned > 1_000_000 {
        err = Some("search budget exhausted; narrow the query".to_string());
        return Ok(false);
      }
      let n = key.len();
      let (h, i) = (u32_at(key, n - 8), u32_at(key, n - 4));
      let entry: Value = match rd.db.get_json(&rd.r, &p.key_activity(h, i))? {
        Some(v) => v,
        None => return Ok(true),
      };
      if action.as_deref().is_some_and(|a| entry["action"] != a) || ticker.as_deref().is_some_and(|t| entry["ticker"] != t) {
        return Ok(true);
      }
      if skip > 0 {
        skip -= 1;
        return Ok(true);
      }
      if rows.len() == limit {
        more = true;
        return Ok(false);
      }
      rows.push((h, i, entry));
      Ok(true)
    })
    .map_err(internal)?;
  if let Some(e) = err {
    return fail(e);
  }
  let next = if more { rows.last().map(|(h, i, _)| cursor_make(&filter, rd.tip, *h, *i)) } else { None };
  let data: Vec<Value> = rows
    .into_iter()
    .map(|(h, _, mut e)| {
      e["block_hash"] = json!(rd.hash_of(h));
      e["timestamp"] = json!(rd.chain.block_time(h));
      e
    })
    .collect();
  Ok(json!({"indexed_tip": rd.tip, "checkpoint": {"height": rd.tip, "block_hash": rd.hash_of(rd.tip)},
    "coverage": {"from_height": from, "through_height": to, "complete_for_requested_range": true, "accepted_activity_only": true},
    "data": data, "next_cursor": next}))
}

fn claim(rd: &Rd, q: &Q, p: Plugin) -> Res {
  let key = q.req("key")?;
  let reg: Option<Registration> = match p {
    Plugin::Names => {
      // Bitcoin: a name as OPI's SNS reads it (any one-dot name); Litecoin: a .ltc name
      let name = match crate::chain() {
        crate::Chain::Bitcoin => match crate::opi_sns::parse(key.as_bytes()) {
          Some(crate::opi_sns::SnsOp::Name { name, .. }) => Some(name),
          _ => None,
        },
        crate::Chain::Litecoin => name_of(&key),
      };
      let Some(name) = name else {
        return fail(if crate::chain() == crate::Chain::Bitcoin { "bad request: invalid name" } else { "bad request: invalid .ltc name" });
      };
      rd.json(&key_name(&name))?
    }
    _ => {
      let Some(n) = (!key.is_empty() && key.len() <= 10 && key.bytes().all(|b| b.is_ascii_digit())).then(|| key.parse::<u32>().ok()).flatten() else {
        return fail("bad request: invalid litemap number");
      };
      rd.json(&key_claim(n))?
    }
  };
  let Some(reg) = reg else { return fail("record not found at the indexed tip") };
  let insc = rd.tracked(reg.seq)?;
  Ok(json!({"indexed_tip": rd.tip, "data": record(&reg, &insc), "next_cursor": null}))
}

fn search(rd: &Rd, q: &Q, p: Plugin) -> Res {
  let limit = q.range("limit", 1, 500, 100)? as usize;
  let after = q.text("after")?;
  if p == Plugin::Names {
    let prefix = lower(&q.text("prefix")?.unwrap_or_default());
    let alt = prefix.strip_suffix('ς').map(|x| format!("{x}σ"));
    let ns = q.text("namespace")?;
    let mut hits: Vec<Registration> = Vec::new();
    let mut more = false;
    for pre in std::iter::once(prefix.clone()).chain(alt) {
      let start = &pre.as_bytes()[..pre.len().min(crate::store::KEY_TEXT_MAX)];
      rd.visit_prefix(&k(&[b"nR", start]), &mut |_, v| {
        let reg: Registration = serde_json::from_slice(v).map_err(|e| e.to_string())?;
        if !reg.name.starts_with(pre.as_str()) || after.as_deref().is_some_and(|a| reg.name.as_str() <= a) || ns.as_deref().is_some_and(|n| domain(&reg.name) != n) {
          return Ok(true);
        }
        hits.push(reg);
        Ok(hits.len() <= limit * 2 + 1)
      })?;
    }
    hits.sort_by(|a, b| a.name.as_bytes().cmp(b.name.as_bytes()));
    hits.dedup_by(|a, b| a.name == b.name);
    if hits.len() > limit {
      more = true;
      hits.truncate(limit);
    }
    let next = if more { hits.last().map(|r| r.name.clone()) } else { None };
    return Ok(json!({"prefix": prefix, "namespace": ns, "limit": limit, "has_more": more, "next_after": next,
      "names": hits.iter().map(name_view).collect::<Vec<_>>()}));
  }
  let prefix = q.req("prefix")?;
  if prefix.is_empty() || prefix.len() > 10 || !prefix.bytes().all(|b| b.is_ascii_digit()) {
    return fail("bad request: prefix must be 1 to 10 digits");
  }
  let cap = u64::from(rd.tip).min((1 << 31) - 1);
  let after: Option<u64> = match after {
    Some(a) => Some(a.parse().map_err(|_| error("bad request: invalid after"))?),
    None => None,
  };
  let mut hits = Vec::new();
  let mut more = false;
  if prefix == "0" || !prefix.starts_with('0') {
    let pn: u64 = prefix.parse().unwrap_or(0);
    let mut lo = pn;
    let mut hi = pn;
    'outer: while lo <= cap {
      let a = lo.max(after.map_or(0, |x| x + 1));
      let b = hi.min(cap);
      if a <= b {
        let mut stop = false;
        rd.db
          .visit(&rd.r, Bound::Included(&key_claim(a as u32)), Bound::Included(&key_claim(b as u32)), false, &mut |_, v| {
            if hits.len() == limit {
              more = true;
              stop = true;
              return Ok(false);
            }
            hits.push(serde_json::from_slice::<Registration>(v).map_err(|e| e.to_string())?);
            Ok(true)
          })
          .map_err(internal)?;
        if stop {
          break 'outer;
        }
      }
      if pn == 0 {
        break;
      }
      lo *= 10;
      hi = hi * 10 + 9;
    }
  }
  let next = if more { hits.last().and_then(|r| r.claimed_height).map(|h| h.to_string()) } else { None };
  Ok(json!({"prefix": prefix, "limit": limit, "has_more": more, "next_after": next,
    (Plugin::Litemaps.id()): hits.iter().map(map_view).collect::<Vec<_>>()}))
}

fn ticker_view(t: &Token, tip: u32, prog_holders: u64) -> Value {
  json!({"tick": t.ticker, "original_tick": t.original, "decimals": 18, "ticker_decimals": t.dec,
    "max_supply": scaled(t.max, t.dec), "minted_supply": scaled(t.minted, t.dec), "remaining_supply": scaled(t.max - t.minted, t.dec),
    "burned_supply": scaled(t.burned, t.dec), "limit_per_mint": scaled(t.lim, t.dec), "is_self_mint": t.self_mint,
    "deploy_inscription_id": t.deployment, "deploy_block_height": t.deploy_height, "holders": t.holders, "prog_holders": prog_holders,
    "prog_contract_address": null, "block_height": tip})
}

fn ticker(rd: &Rd, q: &Q) -> Res {
  let tick = lower(&q.req("ticker")?);
  match rd.token(&tick)? {
    Some(t) => Ok(ticker_view(&t, rd.tip, rd.prog_holders(&t.ticker)?)),
    None => fail("not found: ticker not found"),
  }
}

fn page_of<T>(v: Vec<T>, offset: usize, limit: usize) -> (Vec<T>, bool) {
  let more = v.len() > offset + limit;
  (v.into_iter().skip(offset).take(limit).collect(), more)
}

fn tickers(rd: &Rd, q: &Q) -> Res {
  let sort = q.text("sort")?.unwrap_or_else(|| "holders".into());
  let order = q.text("order")?.unwrap_or_else(|| "desc".into());
  if !["holders", "prog_holders", "max_supply", "mint_progress", "deploy_height"].contains(&sort.as_str()) {
    return fail("bad request: invalid sort");
  }
  if order != "asc" && order != "desc" {
    return fail("bad request: order must be asc or desc");
  }
  let offset = q.range("offset", 0, 1_000_000_000, 0)? as usize;
  let limit = q.range("limit", 1, 500, 100)? as usize;
  let search = q.text("search")?.map(|s| lower(&s));
  let mut v: Vec<Token> = state::tokens(&rd.r, rd.db).map_err(internal)?;
  if let Some(s) = &search {
    v.retain(|t| t.ticker.starts_with(s.as_str()));
  }
  // BRC2.0 holders per ticker (0 on Litecoin), read once
  let mut prog_h = std::collections::HashMap::new();
  for t in &v {
    prog_h.insert(t.ticker.clone(), rd.prog_holders(&t.ticker)?);
  }
  let ph = |t: &str| prog_h.get(t).copied().unwrap_or(0);
  let key_cmp = |a: &Token, b: &Token| -> std::cmp::Ordering {
    match sort.as_str() {
      "holders" => a.holders.cmp(&b.holders),
      "prog_holders" => ph(&a.ticker).cmp(&ph(&b.ticker)),
      "max_supply" => scaled_u128(a.max, a.dec).cmp(&scaled_u128(b.max, b.dec)),
      "mint_progress" => {
        // minted/max exactly: a.minted * b.max vs b.minted * a.max (in u256 via two u128 halves)
        mul_cmp(a.minted, b.max, b.minted, a.max)
      }
      _ => a.deploy_height.cmp(&b.deploy_height),
    }
  };
  v.sort_by(|a, b| {
    let o = key_cmp(a, b);
    let o = if order == "desc" { o.reverse() } else { o };
    o.then_with(|| a.ticker.cmp(&b.ticker))
  });
  let (list, more) = page_of(v, offset, limit);
  Ok(json!({"sort": sort, "order": order, "block_height": rd.tip, "tickers": list.iter().map(|t| Ok(ticker_view(t, rd.tip, rd.prog_holders(&t.ticker)?))).collect::<Result<Vec<_>, RpcErr>>()?,
    "offset": offset, "limit": limit, "has_more": more}))
}

/// Compare a*b with c*d exactly
fn mul_cmp(a: u128, b: u128, c: u128, d: u128) -> std::cmp::Ordering {
  fn wide(x: u128, y: u128) -> (u128, u128) {
    let (xh, xl) = (x >> 64, x & u128::from(u64::MAX));
    let (yh, yl) = (y >> 64, y & u128::from(u64::MAX));
    let ll = xl * yl;
    let lh = xl * yh;
    let hl = xh * yl;
    let hh = xh * yh;
    let mid = (ll >> 64) + (lh & u128::from(u64::MAX)) + (hl & u128::from(u64::MAX));
    let lo = (ll & u128::from(u64::MAX)) | (mid << 64);
    let hi = hh + (lh >> 64) + (hl >> 64) + (mid >> 64);
    (hi, lo)
  }
  wide(a, b).cmp(&wide(c, d))
}

fn ticker_holders(rd: &Rd, q: &Q) -> Res {
  let tick = lower(&q.req("ticker")?);
  let Some(t) = rd.token(&tick)? else { return fail("not found: ticker not found") };
  let offset = q.range("offset", 0, 1_000_000_000, 0)? as usize;
  let limit = q.range("limit", 1, 500, 100)? as usize;
  let mut rows = Vec::new();
  rd.visit_prefix(&k(&[b"tB", tick.as_bytes(), &[0]]), &mut |_, v| {
    let (a, r) = balance_load(v);
    // BRC-20: the module script is no holder (brc20-spec B22), as in the holders count
    let module = crate::chain() == crate::Chain::Bitcoin && hex(&v[32..]) == crate::prog::MODULE_SCRIPT;
    if a + r > 0 && !module {
      let s = v[32..].to_vec();
      let sortkey = standard_address(&s).unwrap_or_else(|| hex(&s));
      rows.push((a + r, a, s, sortkey));
    }
    Ok(true)
  })?;
  rows.sort_by(|x, y| y.0.cmp(&x.0).then_with(|| x.3.cmp(&y.3)));
  let (list, more) = page_of(rows, offset, limit);
  let holders: Vec<Value> = list
    .into_iter()
    .map(|(o, a, s, _)| {
      json!({"address": standard_address(&s), "pkscript": hex(&s), "evm_address": null, "balance": scaled(o, t.dec),
        "available_balance": scaled(a, t.dec), "prog_balance": rd.prog_balance(&s, &t.ticker), "total_balance": scaled(o, t.dec)})
    })
    .collect();
  Ok(json!({"ticker": t.ticker, "decimals": 18, "ticker_decimals": t.dec, "block_height": rd.tip, "holders": holders,
    "offset": offset, "limit": limit, "has_more": more}))
}

fn address_balances(rd: &Rd, q: &Q) -> Res {
  let address = q.req("address")?;
  let offset = q.range("offset", 0, 1_000_000_000, 0)? as usize;
  let limit = q.range("limit", 1, 500, 100)? as usize;
  let lowered = address.to_ascii_lowercase();
  if lowered.starts_with("0x") && lowered.len() == 42 && unhex(&lowered[2..]).is_some() {
    return Ok(json!({"address": address, "evm_address": lowered, "block_height": rd.tip, "balances": [], "offset": offset,
      "limit": limit, "has_more": false}));
  }
  let Some(script) = script_of_address(&address) else { return fail("bad request: invalid address") };
  let mut ticks = Vec::new();
  rd.visit_prefix(&k(&[b"tW", &lscript(&script)]), &mut |key, _| {
    ticks.push(String::from_utf8_lossy(&key[2 + lscript(&script).len()..]).to_string());
    Ok(true)
  })?;
  ticks.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
  let mut rows = Vec::new();
  for tick in ticks {
    let Some(t) = rd.token(&tick)? else { continue };
    let (a, r) = rd.db.get(&rd.r, &key_balance(&tick, &script)).map_err(internal)?.map(|v| balance_load(&v)).unwrap_or((0, 0));
    if a + r == 0 {
      continue;
    }
    rows.push(json!({"tick": tick, "decimals": 18, "ticker_decimals": t.dec, "balance": scaled(a + r, t.dec),
      "available_balance": scaled(a, t.dec), "prog_balance": rd.prog_balance(&script, &tick), "total_balance": scaled(a + r, t.dec)}));
  }
  let (list, more) = page_of(rows, offset, limit);
  Ok(json!({"address": address, "evm_address": null, "block_height": rd.tip, "balances": list, "offset": offset,
    "limit": limit, "has_more": more}))
}

fn statistics_view(t: &Token) -> Value {
  json!({"ticker": t.ticker, "deploy_inscription": t.deployment, "deploy_inscription_num": null,
    "deployment_order": format!("{}/{}", t.deploy_height, t.deploy_event), "supply": stripped(t.max, t.dec),
    "supply_minted": stripped(t.minted, t.dec), "limit_mint": stripped(t.lim, t.dec), "decimals": t.dec,
    "holders": t.holders, "transactions": t.transactions, "mint_start_id": t.mint_start, "mint_end_id": t.mint_end,
    "inscription_mint_start": null, "inscription_mint_end": null})
}

fn ticker_statistics(rd: &Rd, q: &Q) -> Res {
  let tick = lower(&q.req("ticker")?);
  let Some(t) = rd.token(&tick)? else { return fail("not found: ticker not found") };
  Ok(json!({"indexed_tip": rd.tip, "data": statistics_view(&t), "total": 1, "page": 1, "limit": 1, "next_cursor": null}))
}

fn tickers_statistics(rd: &Rd, q: &Q) -> Res {
  let sort = q.text("sort")?.unwrap_or_else(|| "id".into());
  let page = q.range("page", 1, 100_000, 1)? as usize;
  let limit = q.range("limit", 1, 200, 24)? as usize;
  let mut v = state::tokens(&rd.r, rd.db).map_err(internal)?;
  match sort.as_str() {
    "id" => v.sort_by_key(|t| (t.deploy_height, t.deploy_event)),
    "holders" => v.sort_by(|a, b| b.holders.cmp(&a.holders).then_with(|| (a.deploy_height, a.deploy_event).cmp(&(b.deploy_height, b.deploy_event)))),
    "transactions" => v.sort_by(|a, b| b.transactions.cmp(&a.transactions).then_with(|| (a.deploy_height, a.deploy_event).cmp(&(b.deploy_height, b.deploy_event)))),
    _ => return fail("bad request: invalid sort"),
  }
  let total = v.len();
  let (list, _) = page_of(v, (page - 1) * limit, limit);
  Ok(json!({"indexed_tip": rd.tip, "data": list.iter().map(statistics_view).collect::<Vec<_>>(), "total": total, "page": page,
    "limit": limit, "next_cursor": null}))
}

fn address_transfers(rd: &Rd, q: &Q) -> Res {
  let address = q.req("address")?;
  let tick = lower(&q.req("ticker")?);
  let page = q.range("page", 1, 100_000, 1)? as usize;
  let limit = q.range("limit", 1, 200, 24)? as usize;
  let Some(script) = script_of_address(&address) else { return fail("bad request: invalid address") };
  let mut res: Vec<Reservation> = reservations(rd, &k(&[b"tn", &lscript(&script)]))?.into_iter().filter(|r| r.ticker == tick).collect();
  res.sort_by(|a, b| a.insc.seq.cmp(&b.insc.seq).then_with(|| a.insc.id.cmp(&b.insc.id)));
  let total = res.len();
  let dec = dec_of(rd, &tick)?;
  let (list, _) = page_of(res, (page - 1) * limit, limit);
  let data: Vec<Value> = list
    .into_iter()
    .map(|r| {
      json!({"inscription_id": r.insc.id, "ticker": r.ticker, "amount": stripped(scaled_u128(r.amount, dec), 18),
        "genesis_address": address, "height": r.insc.height, "timestamp": rd.chain.block_time(r.insc.height),
        "inscription_num": r.insc.number, "inscription_number": r.insc.number, "action": "transfer", "valid": true, "spent": false})
    })
    .collect();
  Ok(json!({"indexed_tip": rd.tip, "data": data, "total": total, "page": page, "limit": limit, "next_cursor": null}))
}

fn inscription_transaction(rd: &Rd, q: &Q) -> Res {
  let t = q.req("transaction")?;
  if t.len() != 64 || unhex(&t).is_none() {
    return fail("bad request: invalid transaction");
  }
  let id = rd.db.get(&rd.r, &crate::ltc20::key_reveal(&t.to_ascii_lowercase())).map_err(internal)?.map(|v| String::from_utf8_lossy(&v).to_string());
  Ok(json!({"indexed_tip": rd.tip, "data": id, "next_cursor": null}))
}

fn status(sink: &ProtocolsSink, chain: &dyn ProtoChain, r: &RoTxn, db: &Db, done: Option<u32>) -> Res {
  let cfg = sink.config();
  let start = cfg.start;
  let indexed = done.filter(|&d| d >= start);
  let source_tip = chain.source_tip();
  let ts = indexed.and_then(|h| chain.block_time(h));
  let time = ts.map(rfc3339);
  let anchor = chain.block_hash(start.saturating_sub(1));
  let lag = indexed.map_or(source_tip.saturating_sub(start.saturating_sub(1)), |h| source_tip.saturating_sub(h));
  let phase = if lag == 0 { "tip" } else { "indexing" };
  let rows = db.rows(r).map_err(internal)?;
  let bytes = sink.db().ok().map(|(e, _)| e.size_on_disk()).unwrap_or(0);
  let indexed_blocks = indexed.map_or(0, |h| u64::from(h - start + 1));
  let total = u64::from(source_tip.saturating_sub(start) + 1);
  let remaining = total.saturating_sub(indexed_blocks);
  let percent = if total == 0 { 100.0 } else { (indexed_blocks as f64 * 100.0 / total as f64).min(100.0) };
  let identity_ = json!({"chain": crate::chain().name(), "network": cfg.network_report, "start_height": start, "ruleset": state::ruleset()});
  Ok(json!({
    "app": "ord-metaprotocols", "version": APP_VERSION, "chain": crate::chain().name(), "anchor": anchor, "anchor_kind": "predecessor",
    "indexed_block_timestamp": ts, "indexed_block_time": time,
    "index": {
      "manifest": {"storage": "chaind-protocols", "table": sink_table(sink)}, "identity": identity_, "indexed_tip": indexed,
      "anchor": anchor, "anchor_kind": "predecessor", "timestamps": {"indexed_block": ts},
      "undo_blocks": 0, "undo_bytes": 0, "database_bytes": bytes,
      "database_rows": {"state": rows, "blocks": 0, "undo": 0, "metadata": 0, "owners": 0, "owner_ids": 0,
        "activity_events": 0, "activity_lookups": 0, "total": rows},
      "storage_format": "chaind-lmdb",
      "activity": {"version": 1, "live_from_height": start, "token_backfill_complete": true, "completed_token_plugins": [Plugin::Ltc20.id()]},
      "initial_sync": null,
    },
    "runtime": {"phase": phase, "source_tip": source_tip, "source_online": true, "last_error": null, "last_reorg_depth": 0},
    "lag_blocks": lag,
    "progress": {"start_height": start, "indexed_height": indexed, "indexed_block_timestamp": ts, "indexed_block_time": time,
      "source_tip": source_tip, "indexed_blocks": indexed_blocks, "total_blocks": total, "remaining_blocks": remaining,
      "progress_percent": percent, "phase": phase, "initial_sync": null},
  }))
}

fn sink_table(sink: &ProtocolsSink) -> &'static str {
  use chaind_core::sink::BlockSink;
  sink.name()
}

/// Seconds since 1970 as RFC 3339 UTC
pub fn rfc3339(t: u32) -> String {
  let secs = i64::from(t);
  let days = secs.div_euclid(86_400);
  let rem = secs.rem_euclid(86_400);
  // civil from days (Howard Hinnant)
  let z = days + 719_468;
  let era = z.div_euclid(146_097);
  let doe = z.rem_euclid(146_097);
  let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
  let y = yoe + era * 400;
  let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
  let mp = (5 * doy + 2) / 153;
  let d = doy - (153 * mp + 2) / 5 + 1;
  let m = if mp < 10 { mp + 3 } else { mp - 9 };
  let y = if m <= 2 { y + 1 } else { y };
  format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

#[allow(dead_code)]
fn first(s: &str) -> Option<String> {
  first_word(s)
}

#[allow(dead_code)]
fn tracked_key(seq: u32) -> Vec<u8> {
  key_tracked(seq)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn error_mapping() {
    assert_eq!(error("bad request: no balance found"), (-8, "no balance found".into()));
    assert_eq!(error("not found: ticker not found"), (-5, "ticker not found".into()));
    assert_eq!(error("sns name not found").0, -5);
    assert_eq!(error("OPI database version is not declared for this profile").0, -1);
    assert_eq!(error("checkpoint changed; block hash differs").0, -1);
    assert_eq!(error("limit must be between 1 and 200").0, -8);
    assert_eq!(error("something else").0, -32603);
  }

  #[test]
  fn time_and_ids() {
    assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
    assert_eq!(rfc3339(1_700_000_000), "2023-11-14T22:13:20Z");
    assert!(parse_id(&format!("{}i0", "A".repeat(64))).is_some());
    assert!(parse_id(&format!("{}i4294967296", "a".repeat(64))).is_none());
    assert!(parse_id(&format!("{}i", "a".repeat(64))).is_none());
    assert_eq!(mul_cmp(u128::MAX, 2, u128::MAX, 1), std::cmp::Ordering::Greater);
  }
}
