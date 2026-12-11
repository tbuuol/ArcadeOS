//! Die ord-Abfragen ord_* auf dem Stand im Index (Schritt 3, Plan /state/log/ordinals-plan-2026-12-06.md, "Schritt 3:
//! JSON-Methoden", vom Nutzer 2026-12-06 freigegeben). Die Antworten sind die JSON-API von ord 0.29.1 (server.rs mit
//! `Accept: application/json`, Typen aus api.rs, Lese-Logik aus index.rs: status, inscription_info, get_output_info,
//! get_inscriptions_in_block, get_parents_by_sequence_number_paginated, r::content).
//!
//! | Methode | ord |
//! |---|---|
//! | ord_status [] | /status |
//! | ord_inscription [id/Nummer, child?] | /inscription/{q}[/{child}] (fehlt sie: null wie ord's 404-Rumpf) |
//! | ord_inscriptions [page?] | /inscriptions[/{page}] |
//! | ord_inscriptions_block [hoehe, page?] | /inscriptions/block/{h}[/{page}] |
//! | ord_output ["txid:vout"] | /output/{outpoint} |
//! | ord_content [id] | /content/{id} |
//! | ord_block [hoehe/hash] | /block/{q} |
//! | ord_children [id, page?] | /r/children/{id}[/{page}] |
//! | ord_parents [id, page?] | /r/parents/{id}[/{page}] |
//! | ord_runes [page?] | /runes[/{page}] (Schritt 5c) |
//! | ord_rune [name/"block:tx"/nummer] | /rune/{q} (fehlt sie: null wie ord's 404-Rumpf; Schritt 5c) |
//! | ord_sat [sat] | /sat/{sat} (Schritt 7) |
//! | ord_sat_inscriptions [sat, page?] | /r/sat/{sat}[/{page}] (Schritt 7) |
//! | ord_sat_at [sat, index] | /r/sat/{sat}/at/{index} (Schritt 7) |
//! | ord_rare [after?] | /rare.txt, seitenweise zu 1000 (Schritt 7, Nutzer: Abweichung, ord gibt alles in einem Stueck) |
//! | ord_address ["adresse"] | /address/{address} (Schritt 8; Daten: addr-Tabelle von chaind, A1) |
//! | ord_outputs_address ["adresse", typ?, after?] | /outputs/{address}?type=, seitenweise zu 1000 (Schritt 8, A2) |
//!
//! Abweichungen (Nutzer 2026-12-06): A Txs holt ord per txindex; hier aus dem Rohblock ueber den Ort `X`, den der Index
//! fuer jede Tx mit neuen Inscriptions oder mit Ausgaengen, die Inscriptions tragen, fuehrt (auch nach dem Ausgeben).
//! B ord_content: {"content_type", "content_encoding", "body" (hex)} statt roher Bytes per HTTP, ohne Entpacken.
//! C ord_status: started/uptime ab chaind-Start, initial_sync_time 0, unrecoverably_reorged false.
//! D "indexed": der Ausgang steht im UTXO-Index von chaind.
//! Ohne Runes-, Sat- (OrdSink::with_sats) und Adress-Index antwortet es wie ord ohne diese Indizes (null/leer, Flags false).
//! u128-Werte (Runen-Mengen, cap) sind JSON-Zahlen wie bei ord's serde; dafuer hat serde_json das Feature
//! arbitrary_precision. Schluessel-Reihenfolge: serde_json::Map sortiert (ord: Feld-Reihenfolge, meist alphabetisch);
//! anders stehen nur ord_runes (next vor prev) und die Runen-Map in ord_output (nach Namen statt nach Rune) - inhaltlich gleich.

use crate::index::entry::{key, unbound_outpoint, InscriptionEntry, OutPoint, SatPoint, Statistic};
use crate::index::store::Store;
use crate::index::OrdSink;
use crate::inscriptions::inscription_id::{txid_from_hex, txid_hex, Txid};
use crate::inscriptions::{Inscription, InscriptionId};
use crate::properties::{Properties, Trait};
use crate::index::rune_entry::RuneEntry;
use crate::runes::{Network, Pile, Rune, RuneId, SpacedRune, Terms};
use crate::{Charm, Height, Sat};
use arcade_chain::params::ChainParams;
use arcade_chain::{Block, Hash256, Tx};
use chaind_core::sink::BlockSource;
use chaind_core::kv::RoTxn;
use serde_json::{json, Map, Value};
use std::time::{SystemTime, UNIX_EPOCH};

/// (Code, Text) wie ein JSON-RPC-Fehler
pub type RpcErr = (i64, String);
type Res = Result<Value, RpcErr>;

// Fehlercodes (Bitcoin Core rpc/protocol.h, wie chaind-omni); ord's 404 = NOT_FOUND
const MISC_ERROR: i64 = -1;
const NOT_FOUND: i64 = -5;
const INVALID_PARAMETER: i64 = -8;
const INTERNAL_ERROR: i64 = -32603;

/// ord server.rs PAGE_SIZE
const PAGE_SIZE: usize = 100;

/// ord_rare: seltene Sats je Aufruf (Abweichung: ord liefert /rare.txt in einem Stueck)
const RARE_PAGE: usize = 1000;

/// Was die ord-Abfragen von der Kette brauchen (das Ketten-Modul liefert es)
pub trait OrdChain {
  /// Darf geantwortet werden (wie getaddresscoins: erst ab Stufe Live)? Sonst der Fehler.
  fn ready(&self) -> Result<(), RpcErr>;
  /// Der Block, den der Index haelt (ord: block_height)
  fn tip(&self) -> u32;
  /// ord's Chain-Name ("mainnet", "regtest", ...)
  fn chain(&self) -> &'static str;
  /// Blockhash an einer Hoehe der aktiven Kette
  fn block_hash(&self, height: u32) -> Option<Hash256>;
  /// Hoehe eines Blocks der aktiven Kette
  fn height_of(&self, hash: &Hash256) -> Option<u32>;
  /// Der Block an einer Hoehe
  fn block(&self, height: u32) -> Option<Block>;
  /// gettxout mit Mempool: unverbrauchte Muenze (nicht von einer Mempool-Tx ausgegeben) oder Ausgang einer
  /// Mempool-Tx: (Betrag, Skript, Bestaetigungen; 0 im Mempool)
  fn unspent(&self, txid: &Txid, vout: u32) -> Option<(u64, Vec<u8>, u32)>;
  /// Steht der Ausgang im UTXO-Index (Abweichung D: ord's OUTPOINT_TO_UTXO_ENTRY)?
  fn in_index(&self, txid: &Txid, vout: u32) -> bool;
  /// Die Parameter der Kette (Adressen)
  fn params(&self) -> &'static ChainParams;
  /// Fuehrt die Kette einen Adress-Index (Schritt 8, A1: die addr-Tabelle von chaind statt ord's
  /// SCRIPT_PUBKEY_TO_OUTPOINT)?
  fn address_index(&self) -> bool;
  /// Die bestaetigten unverbrauchten Ausgaenge eines Skripts: (txid, vout, Betrag)
  fn address_outputs(&self, script: &[u8]) -> Vec<(Txid, u32, u64)>;
  /// Wann chaind gestartet ist (ord: started)
  fn started(&self) -> SystemTime;
}

/// Alle Methoden (fuer shared() des Ketten-Moduls: lesend, auf dem Teil-Port)
pub const METHODS: &[&str] = &[
  "ord_status",
  "ord_inscription",
  "ord_inscriptions",
  "ord_inscriptions_block",
  "ord_output",
  "ord_content",
  "ord_block",
  "ord_children",
  "ord_parents",
  "ord_runes",
  "ord_rune",
  "ord_sat",
  "ord_sat_inscriptions",
  "ord_sat_at",
  "ord_rare",
  "ord_address",
  "ord_outputs_address",
];

/// Eine ord_*-Methode beantworten; None = keine ord-Methode
pub fn call(sink: &OrdSink, chain: &dyn OrdChain, method: &str, p: &[Value]) -> Option<Res> {
  if !METHODS.contains(&method) {
    return None;
  }
  // die Sats des Netzes der Kette (Litecoin oder, auf tBTC, Bitcoin) fuer alles in diesem Aufruf
  // and one picture of Ord: its RAM layer as it is now, for every read and reference of the call
  Some(crate::sat::with_coin(sink.coin(), || sink.pinned(|| chain.ready().and_then(|_| dispatch(sink, chain, method, p)))))
}

fn dispatch(sink: &OrdSink, chain: &dyn OrdChain, method: &str, p: &[Value]) -> Res {
  let q = Q { sink, chain };
  match method {
    "ord_status" => {
      arity(p, 0, 0, "ord_status")?;
      q.status()
    }
    "ord_inscription" => {
      arity(p, 1, 2, "ord_inscription \"id|number\" ( child )")?;
      let child = match p.get(1) {
        Some(v) => Some(get_usize(v, "child")?),
        None => None,
      };
      q.inscription(&query_str(&p[0])?, child)
    }
    "ord_inscriptions" => {
      arity(p, 0, 1, "ord_inscriptions ( page )")?;
      q.inscriptions(page_u32(p.first())?)
    }
    "ord_inscriptions_block" => {
      arity(p, 1, 2, "ord_inscriptions_block height ( page )")?;
      let height = u32::try_from(get_usize(&p[0], "height")?).map_err(|_| param("height out of range"))?;
      q.inscriptions_block(height, page_u32(p.get(1))?)
    }
    "ord_output" => {
      arity(p, 1, 1, "ord_output \"txid:vout\"")?;
      q.output(parse_outpoint(get_str(&p[0])?)?)
    }
    "ord_content" => {
      arity(p, 1, 1, "ord_content \"id\"")?;
      q.content(parse_id(get_str(&p[0])?)?)
    }
    "ord_block" => {
      arity(p, 1, 1, "ord_block height|\"hash\"")?;
      q.block(&query_str(&p[0])?)
    }
    "ord_children" => {
      arity(p, 1, 2, "ord_children \"id\" ( page )")?;
      let page = match p.get(1) {
        Some(v) => get_usize(v, "page")?,
        None => 0,
      };
      q.children(parse_id(get_str(&p[0])?)?, page)
    }
    "ord_parents" => {
      arity(p, 1, 2, "ord_parents \"id\" ( page )")?;
      let page = match p.get(1) {
        Some(v) => get_usize(v, "page")?,
        None => 0,
      };
      q.parents(parse_id(get_str(&p[0])?)?, page)
    }
    "ord_runes" => {
      arity(p, 0, 1, "ord_runes ( page )")?;
      let page = match p.first() {
        Some(v) => get_usize(v, "page")?,
        None => 0,
      };
      q.runes(page)
    }
    "ord_rune" => {
      arity(p, 1, 1, "ord_rune \"name|block:tx|number\"")?;
      q.rune(parse_rune_query(&query_str(&p[0])?)?)
    }
    "ord_sat" => {
      arity(p, 1, 1, "ord_sat sat")?;
      q.sat(parse_sat(&p[0])?)
    }
    "ord_sat_inscriptions" => {
      arity(p, 1, 2, "ord_sat_inscriptions sat ( page )")?;
      let page = match p.get(1) {
        Some(v) => get_u64(v, "page")?,
        None => 0,
      };
      q.sat_inscriptions(get_u64(&p[0], "sat")?, page)
    }
    "ord_sat_at" => {
      arity(p, 2, 2, "ord_sat_at sat index")?;
      q.sat_at(parse_sat(&p[0])?, get_isize(&p[1], "index")?)
    }
    "ord_rare" => {
      arity(p, 0, 1, "ord_rare ( after )")?;
      let after = match p.first() {
        Some(Value::Null) | None => None,
        Some(v) => Some(parse_sat(v)?),
      };
      q.rare(after)
    }
    "ord_address" => {
      arity(p, 1, 1, "ord_address \"address\"")?;
      q.address(get_str(&p[0])?)
    }
    "ord_outputs_address" => {
      arity(p, 1, 3, "ord_outputs_address \"address\" ( \"type\" \"after\" )")?;
      let ty = match p.get(1) {
        Some(Value::Null) | None => None,
        Some(v) => Some(get_str(v)?),
      };
      let after = match p.get(2) {
        Some(Value::Null) | None => None,
        Some(v) => Some(parse_outpoint(get_str(v)?)?),
      };
      q.outputs_address(get_str(&p[0])?, ty, after)
    }
    _ => Err((MISC_ERROR, format!("unknown method {method}"))),
  }
}

// ------------------------------------------------------------------ Parameter

fn param(msg: impl Into<String>) -> RpcErr {
  (INVALID_PARAMETER, msg.into())
}

fn not_found(what: impl std::fmt::Display) -> RpcErr {
  (NOT_FOUND, format!("{what} not found"))
}

fn internal(e: String) -> RpcErr {
  (INTERNAL_ERROR, e)
}

fn arity(p: &[Value], min: usize, max: usize, usage: &str) -> Result<(), RpcErr> {
  if p.len() < min || p.len() > max {
    return Err((MISC_ERROR, usage.to_string()));
  }
  Ok(())
}

fn get_str(v: &Value) -> Result<&str, RpcErr> {
  v.as_str().ok_or_else(|| param("expected a string"))
}

fn get_usize(v: &Value, name: &str) -> Result<usize, RpcErr> {
  match v {
    Value::Number(n) => n.as_u64().and_then(|n| usize::try_from(n).ok()),
    Value::String(s) => s.parse().ok(),
    _ => None,
  }
  .ok_or_else(|| param(format!("{name}: expected an unsigned integer")))
}

fn page_u32(v: Option<&Value>) -> Result<u32, RpcErr> {
  match v {
    Some(v) => u32::try_from(get_usize(v, "page")?).map_err(|_| param("page out of range")),
    None => Ok(0),
  }
}

/// Ein Pfad-Teil wie bei ord: Zahl oder Text
fn query_str(v: &Value) -> Result<String, RpcErr> {
  match v {
    Value::String(s) => Ok(s.clone()),
    Value::Number(n) => Ok(n.to_string()),
    _ => Err(param("expected a string or a number")),
  }
}

fn parse_id(s: &str) -> Result<InscriptionId, RpcErr> {
  s.parse::<InscriptionId>().map_err(|e| param(format!("invalid inscription id {s}: {e:?}")))
}

/// OutPoint::from_str (rust-bitcoin): "txid:vout"
fn parse_outpoint(s: &str) -> Result<OutPoint, RpcErr> {
  let (t, v) = s.split_once(':').ok_or_else(|| param(format!("invalid outpoint {s}")))?;
  let txid = txid_from_hex(t).map_err(|e| param(format!("invalid outpoint {s}: {e}")))?;
  let vout = v.parse::<u32>().map_err(|e| param(format!("invalid outpoint {s}: {e}")))?;
  Ok(OutPoint { txid, vout })
}

/// query::Inscription (re::INSCRIPTION_ID / INSCRIPTION_NUMBER / SAT_NAME, ganze Zeichenkette)
enum InscriptionQuery {
  Id(InscriptionId),
  Number(i32),
  Sat(Sat),
}

fn parse_inscription_query(s: &str) -> Result<InscriptionQuery, RpcErr> {
  let is_id = s.len() > 65
    && s.as_bytes()[..64].iter().all(u8::is_ascii_hexdigit)
    && s.as_bytes()[64] == b'i'
    && s.as_bytes()[65..].iter().all(u8::is_ascii_digit);
  let digits = s.strip_prefix('-').unwrap_or(s);
  let is_number = (1..=63).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit());
  let is_sat_name = (1..=12).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase());
  if is_id {
    Ok(InscriptionQuery::Id(parse_id(s)?))
  } else if is_number {
    Ok(InscriptionQuery::Number(s.parse().map_err(|e| param(format!("{e}")))?))
  } else if is_sat_name {
    Ok(InscriptionQuery::Sat(s.parse::<Sat>().map_err(|e| param(format!("{e}")))?))
  } else {
    Err(param(format!("bad inscription query {s}")))
  }
}


/// query::Rune: mit ':' eine RuneId, auf re::RUNE_NUMBER (`-?[0-9]+`, ganze Zeichenkette) eine Nummer, sonst SpacedRune
enum RuneQuery {
  Spaced(SpacedRune),
  Id(RuneId),
  Number(u64),
}

fn parse_rune_query(s: &str) -> Result<RuneQuery, RpcErr> {
  let digits = s.strip_prefix('-').unwrap_or(s);
  if s.contains(':') {
    Ok(RuneQuery::Id(s.parse().map_err(|e| param(format!("{e}")))?))
  } else if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
    Ok(RuneQuery::Number(s.parse().map_err(|e| param(format!("{e}")))?))
  } else {
    Ok(RuneQuery::Spaced(s.parse().map_err(|e| param(format!("{e}")))?))
  }
}

/// Chain::network von ord's Chain-Namen
fn network(chain: &str) -> Network {
  match chain {
    "mainnet" => Network::Bitcoin,
    "testnet" => Network::Testnet,
    "testnet4" => Network::Testnet4,
    "signet" => Network::Signet,
    _ => Network::Regtest,
  }
}
// ------------------------------------------------------------------ Darstellungen wie ord (serde)

fn hex(b: &[u8]) -> String {
  b.iter().map(|x| format!("{x:02x}")).collect()
}

fn outpoint_str(o: &OutPoint) -> String {
  format!("{}:{}", txid_hex(&o.txid), o.vout)
}

fn satpoint_str(s: &SatPoint) -> String {
  format!("{}:{}", outpoint_str(&s.outpoint), s.offset)
}

fn ids(v: &[InscriptionId]) -> Value {
  Value::Array(v.iter().map(|id| Value::String(id.to_string())).collect())
}

/// Address::from_script(..).to_string() (rust-bitcoin mit ord-litecoin's Praefixen)
fn address(params: &ChainParams, script: &[u8]) -> Value {
  match chaind_core::addr::address_of(params, script) {
    Some((_, a)) => Value::String(a),
    None => Value::Null,
  }
}

/// Properties (serde): gallery [{id, attributes}], attributes {title, traits}; txids und index uebersprungen
fn properties_json(p: &Properties) -> Value {
  fn attributes(a: &crate::properties::Attributes) -> Value {
    let mut traits = Map::new();
    for (name, value) in &a.traits.items {
      traits.insert(
        name.clone(),
        match value {
          Trait::Bool(b) => json!(b),
          Trait::Integer(i) => json!(i),
          Trait::Null => Value::Null,
          Trait::String(s) => json!(s),
        },
      );
    }
    json!({"title": a.title, "traits": traits})
  }
  json!({
    "gallery": p.gallery.iter().map(|item| json!({
      "id": item.id.map(|id| id.to_string()),
      "attributes": attributes(&item.attributes),
    })).collect::<Vec<_>>(),
    "attributes": attributes(&p.attributes),
  })
}

/// bitcoin::Transaction (serde, rust-bitcoin 0.32): version, lock_time, input, output
fn tx_json(tx: &Tx) -> Value {
  json!({
    "version": tx.version,
    "lock_time": tx.lock_time,
    "input": tx.inputs.iter().map(|i| json!({
      "previous_output": format!("{}:{}", i.prevout.txid.to_hex(), i.prevout.vout),
      "script_sig": hex(&i.script_sig),
      "sequence": i.sequence,
      "witness": i.witness.iter().map(|w| hex(w)).collect::<Vec<_>>(),
    })).collect::<Vec<_>>(),
    "output": tx.outputs.iter().map(|o| json!({
      "value": o.value,
      "script_pubkey": hex(&o.script_pubkey),
    })).collect::<Vec<_>>(),
  })
}

/// target_as_block_hash(header.target()): Target::from_compact (rust-bitcoin 0.32, Schieben modulo 256 wie U256's
/// wrapping_shl), als BlockHash angezeigt = das Ziel big-endian in hex
fn target_hex(bits: u32) -> String {
  let unshifted_expt = bits >> 24;
  let (mant, expt) = if unshifted_expt <= 3 {
    ((bits & 0xFF_FFFF) >> (8 * (3 - unshifted_expt)), 0)
  } else {
    (bits & 0xFF_FFFF, 8 * (unshifted_expt - 3))
  };
  let mut be = [0u8; 32];
  if mant <= 0x7F_FFFF {
    // U256 << expt, nur das Schieben modulo 256 Bit
    let shift = expt & 0xff;
    let v = u128::from(mant);
    for bit in 0..24u32 {
      if v >> bit & 1 == 1 {
        let pos = bit + shift;
        if pos < 256 {
          be[31 - (pos / 8) as usize] |= 1 << (pos % 8);
        }
      }
    }
  }
  hex(&be)
}

/// chrono DateTime<Utc> serde (to_rfc3339_opts(SecondsFormat::AutoSi, true))
fn rfc3339(t: SystemTime) -> String {
  let d = t.duration_since(UNIX_EPOCH).unwrap_or_default();
  let secs = d.as_secs() as i64;
  let nanos = d.subsec_nanos();
  let days = secs.div_euclid(86_400);
  let rem = secs.rem_euclid(86_400);
  // civil_from_days (H. Hinnant)
  let z = days + 719_468;
  let era = z.div_euclid(146_097);
  let doe = z - era * 146_097;
  let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
  let y = yoe + era * 400;
  let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
  let mp = (5 * doy + 2) / 153;
  let day = doy - (153 * mp + 2) / 5 + 1;
  let month = if mp < 10 { mp + 3 } else { mp - 9 };
  let year = if month <= 2 { y + 1 } else { y };
  let frac = if nanos == 0 {
    String::new()
  } else if nanos % 1_000_000 == 0 {
    format!(".{:03}", nanos / 1_000_000)
  } else if nanos % 1_000 == 0 {
    format!(".{:06}", nanos / 1_000)
  } else {
    format!(".{nanos:09}")
  };
  format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}{frac}Z", rem / 3600, rem / 60 % 60, rem % 60)
}

/// Option<char> serde: Zeichen als Text oder null
fn symbol_json(symbol: Option<char>) -> Value {
  symbol.map(|c| Value::String(c.to_string())).unwrap_or(Value::Null)
}

/// Terms (serde derive; die Tupel (Option, Option) als Array)
fn terms_json(t: &Terms) -> Value {
  json!({
    "amount": t.amount,
    "cap": t.cap,
    "height": [t.height.0, t.height.1],
    "offset": [t.offset.0, t.offset.1],
  })
}

/// RuneEntry (serde derive; etching als Txid-Text, spaced_rune als Anzeige)
fn rune_entry_json(e: &RuneEntry) -> Value {
  json!({
    "block": e.block,
    "burned": e.burned,
    "divisibility": e.divisibility,
    "etching": txid_hex(&e.etching),
    "mints": e.mints,
    "number": e.number,
    "premine": e.premine,
    "spaced_rune": e.spaced_rune.to_string(),
    "symbol": symbol_json(e.symbol),
    "terms": e.terms.as_ref().map(terms_json),
    "timestamp": e.timestamp,
    "turbo": e.turbo,
  })
}

/// Pile (serde derive)
fn pile_json(p: &Pile) -> Value {
  json!({"amount": p.amount, "divisibility": p.divisibility, "symbol": symbol_json(p.symbol)})
}

/// std::time::Duration serde
fn duration_json(d: std::time::Duration) -> Value {
  json!({"secs": d.as_secs(), "nanos": d.subsec_nanos()})
}

/// HeaderValue::from_str: sichtbare Zeichen (>= 32, nicht 127) oder Tab
fn header_value_ok(s: &str) -> bool {
  s.bytes().all(|b| (b >= 32 && b != 127) || b == b'\t')
}

// ------------------------------------------------------------------ Abfragen

struct Q<'a> {
  sink: &'a OrdSink,
  chain: &'a dyn OrdChain,
}

struct Blocks<'a>(&'a dyn OrdChain);

impl BlockSource for Blocks<'_> {
  fn block(&self, height: u32) -> Option<Block> {
    self.0.block(height)
  }
}

fn be_u32(v: &[u8]) -> Result<u32, String> {
  v.try_into().map(u32::from_be_bytes).map_err(|_| "ord: Zahl unlesbar".to_string())
}

fn entry_at(r: &RoTxn, s: &Store, sequence_number: u32) -> Result<InscriptionEntry, String> {
  let v = s.get(r, &key::entry(sequence_number))?.ok_or_else(|| format!("ord: Inscription {sequence_number} fehlt"))?;
  InscriptionEntry::load(&v).ok_or_else(|| format!("ord: Inscription {sequence_number} unlesbar"))
}

impl Q<'_> {
  /// chain.genesis_block().coinbase() wie ord (fest, nicht aus dem Blockspeicher)
  fn genesis_coinbase(&self) -> Option<Tx> {
    crate::index::updater::genesis_block().txs.into_iter().next()
  }

  /// get_transaction (+ Hoehe) fuer die Tx eines Ausgangs: Genesis-Coinbase, sonst ueber die Verweise des Ord-Index
  /// (Inscriptions oder seltene Sats auf dem Ausgang, OrdSink::locate; Nutzer 2026-12-07, statt Tabelle X)
  fn transaction(&self, outpoint: &OutPoint) -> Result<Option<(Tx, u32)>, RpcErr> {
    let txid = &outpoint.txid;
    if let Some(g) = self.genesis_coinbase() {
      if &g.txid.0 == txid {
        return Ok(Some((g, 0)));
      }
    }
    let Some((height, position)) = self.sink.locate(*outpoint).map_err(internal)? else {
      return Ok(None);
    };
    let Some(block) = self.chain.block(height) else {
      return Ok(None);
    };
    let Some(tx) = block.txs.into_iter().nth(position as usize) else {
      return Ok(None);
    };
    if &tx.txid.0 != txid {
      return Err(internal(format!("ord: Tx {height}/{position} ist nicht die erwartete")));
    }
    Ok(Some((tx, height)))
  }

  fn get_inscription_by_id(&self, id: InscriptionId) -> Result<Option<Inscription>, RpcErr> {
    self.sink.get_inscription_by_id(id, &Blocks(self.chain)).map_err(internal)
  }

  /// Index::status
  fn status(&self) -> Res {
    let stat = |s: Statistic| self.sink.statistic(s).map_err(internal);
    let blessed = stat(Statistic::BlessedInscriptions)?;
    let cursed = stat(Statistic::CursedInscriptions)?;
    let started = self.chain.started();
    let uptime = SystemTime::now().duration_since(started).unwrap_or_default();
    Ok(json!({
      "address_index": self.chain.address_index(),
      "blessed_inscriptions": blessed,
      "chain": self.chain.chain(),
      "cursed_inscriptions": cursed,
      "height": self.chain.tip(),
      "initial_sync_time": duration_json(std::time::Duration::ZERO),
      "inscription_index": true,
      "inscriptions": blessed + cursed,
      "json_api": true,
      "lost_sats": stat(Statistic::LostSats)?,
      "minimum_rune_for_next_block": Rune::minimum_at_height(network(self.chain.chain()), Height(self.chain.tip() + 1)).to_string(),
      "rune_index": self.sink.has_rune_index(),
      "runes": stat(Statistic::Runes)?,
      "sat_index": self.sink.has_sat_index(),
      "started": rfc3339(started),
      "transaction_index": false,
      "unrecoverably_reorged": false,
      "uptime": duration_json(uptime),
    }))
  }

  /// Index::inscription_info (api::Inscription); fehlt sie: null
  fn inscription(&self, q: &str, child: Option<usize>) -> Res {
    let query = match parse_inscription_query(q)? {
      InscriptionQuery::Sat(_) if !self.sink.has_sat_index() => return Err(not_found("sat index required: inscription")),
      query => query,
    };

    // die Tabellen in einem Lesevorgang (wie ord's rtx)
    let found = self
      .sink
      .read(|r, s| {
        let sequence_number = match query {
          InscriptionQuery::Id(id) => s.get(r, &key::id(&id))?.map(|v| be_u32(&v)).transpose()?,
          InscriptionQuery::Number(n) => s.get(r, &key::number(n))?.map(|v| be_u32(&v)).transpose()?,
          InscriptionQuery::Sat(sat) => s.prefix(r, &key::sat_sequence(sat.n(), 0)[..9])?.first().map(|(k, _)| be_u32(&k[9..13])).transpose()?,
        };
        let Some(sequence_number) = sequence_number else {
          return Ok(None);
        };

        let sequence_number = if let Some(child) = child {
          let children = s.prefix(r, &key::child(sequence_number, 0)[..5])?;
          let Some((k, _)) = children.into_iter().nth(child) else {
            return Ok(None);
          };
          be_u32(&k[5..9])?
        } else {
          sequence_number
        };

        let entry = entry_at(r, s, sequence_number)?;
        let satpoint = s
          .get(r, &key::satpoint(sequence_number))?
          .map(|v| self.sink.satpoint_of(&v))
          .transpose()?
          .ok_or_else(|| format!("ord: SatPoint {sequence_number} fehlt"))?;

        let previous = match sequence_number.checked_sub(1) {
          Some(n) => Some(self.sink.id_of(&entry_at(r, s, n)?)?),
          None => None,
        };
        let next = match sequence_number.checked_add(1) {
          Some(n) => s.get(r, &key::entry(n))?.and_then(|v| InscriptionEntry::load(&v)).map(|e| self.sink.id_of(&e)).transpose()?,
          None => None,
        };

        let all_children = s.prefix(r, &key::child(sequence_number, 0)[..5])?;
        let child_count = all_children.len() as u64;
        let children = all_children
          .iter()
          .take(4)
          .map(|(k, _)| self.sink.id_of(&entry_at(r, s, be_u32(&k[5..9])?)?))
          .collect::<Result<Vec<InscriptionId>, String>>()?;

        let parents = entry
          .parents
          .iter()
          .take(4)
          .map(|parent| self.sink.id_of(&entry_at(r, s, *parent)?))
          .collect::<Result<Vec<InscriptionId>, String>>()?;

        Ok(Some((sequence_number, entry, satpoint, previous, next, child_count, children, parents)))
      })
      .map_err(internal)?;

    let Some((sequence_number, entry, satpoint, previous, next, child_count, children, parents)) = found else {
      return Ok(Value::Null);
    };

    let rune = self.sink.rune_of_sequence(sequence_number).map_err(internal)?;

    let id = self.sink.id_of(&entry).map_err(internal)?;

    let Some(inscription) = self.get_inscription_by_id(id)? else {
      return Ok(Value::Null);
    };

    let output = if satpoint.outpoint == unbound_outpoint() || satpoint.outpoint == OutPoint::null() {
      None
    } else {
      let Some((transaction, _)) = self.transaction(&satpoint.outpoint)? else {
        return Ok(Value::Null);
      };
      transaction.outputs.into_iter().nth(satpoint.outpoint.vout as usize)
    };

    let mut charms = entry.charms;

    if satpoint.outpoint == OutPoint::null() {
      Charm::Lost.set(&mut charms);
    }

    let effective_mime_type = if let Some(delegate_id) = inscription.delegate() {
      match self.get_inscription_by_id(delegate_id) {
        Ok(Some(delegate)) => delegate.content_type().map(str::to_string),
        _ => inscription.content_type().map(str::to_string),
      }
    } else {
      inscription.content_type().map(str::to_string)
    };

    Ok(json!({
      "address": output.as_ref().map(|o| address(self.chain.params(), &o.script_pubkey)).unwrap_or(Value::Null),
      "charms": Charm::charms(charms).iter().map(|c| c.to_string()).collect::<Vec<_>>(),
      "child_count": child_count,
      "children": ids(&children),
      "content_length": inscription.content_length(),
      "content_type": inscription.content_type(),
      "effective_content_type": effective_mime_type,
      "fee": entry.fee,
      "height": entry.height,
      "id": id.to_string(),
      "metaprotocol": inscription.metaprotocol(),
      "next": next.map(|id| id.to_string()),
      "number": entry.inscription_number,
      "parents": ids(&parents),
      "previous": previous.map(|id| id.to_string()),
      "properties": properties_json(&inscription.properties()),
      "rune": rune.map(|r| r.to_string()),
      "sat": entry.sat.map(|sat| sat.n()),
      "satpoint": satpoint_str(&satpoint),
      "timestamp": i64::from(entry.timestamp),
      "value": output.as_ref().map(|o| o.value),
    }))
  }

  /// /inscriptions/{page}: get_inscriptions_paginated(100, page)
  fn inscriptions(&self, page_index: u32) -> Res {
    let (inscriptions, more) = self.sink.get_inscriptions_paginated(PAGE_SIZE as u32, page_index).map_err(internal)?;
    Ok(json!({"ids": ids(&inscriptions), "more": more, "page_index": page_index}))
  }

  /// /inscriptions/block/{height}/{page}: get_inscriptions_in_block, Seiten zu 100
  fn inscriptions_block(&self, block_height: u32, page_index: u32) -> Res {
    let all = self
      .sink
      .read(|r, s| {
        let Some(newest_sequence_number) = s.get(r, &key::height_last(block_height))?.map(|v| be_u32(&v)).transpose()? else {
          return Ok(Vec::new());
        };
        let oldest_sequence_number = s
          .get(r, &key::height_last(block_height.saturating_sub(1)))?
          .map(|v| be_u32(&v))
          .transpose()?
          .unwrap_or(0);
        (oldest_sequence_number..newest_sequence_number)
          .map(|num| {
            s.get(r, &key::entry(num))?
              .and_then(|v| InscriptionEntry::load(&v))
              .ok_or_else(|| format!("could not find inscription for inscription number {num}"))
              .and_then(|e| self.sink.id_of(&e))
          })
          .collect::<Result<Vec<InscriptionId>, String>>()
      })
      .map_err(internal)?;

    let mut inscriptions = all
      .into_iter()
      .skip((page_index as usize).saturating_mul(PAGE_SIZE))
      .take(PAGE_SIZE.saturating_add(1))
      .collect::<Vec<InscriptionId>>();

    let more = inscriptions.len() > PAGE_SIZE;

    if more {
      inscriptions.pop();
    }

    Ok(json!({"ids": ids(&inscriptions), "more": more, "page_index": page_index}))
  }

  /// Index::get_output_info (api::Output)
  fn output(&self, outpoint: OutPoint) -> Res {
    let confirmations;
    let indexed;
    let spent;
    let value;
    let script_pubkey: Vec<u8>;

    // Index::list (Schritt 7): ein Ausgang ohne gespeicherte Sats steht in ord's Tabelle, wenn er unverbraucht ist
    let special = outpoint == OutPoint::null() || outpoint == unbound_outpoint();
    let sat_ranges = self
      .sink
      .list(outpoint, !special && self.chain.in_index(&outpoint.txid, outpoint.vout))
      .map_err(internal)?;

    if special {
      confirmations = 0;
      indexed = true;
      spent = false;
      value = sat_ranges.iter().flatten().map(|(start, end)| end - start).sum();
      script_pubkey = Vec::new();
    } else {
      indexed = self.chain.in_index(&outpoint.txid, outpoint.vout);

      if let Some((v, script, c)) = self.unspent_or_unconfirmed(&outpoint) {
        confirmations = c;
        spent = false;
        value = v;
        script_pubkey = script;
      } else {
        let Some((transaction, height)) = self.transaction(&outpoint)? else {
          return Err(not_found(format!("output {}", outpoint_str(&outpoint))));
        };
        let Some(output) = transaction.outputs.into_iter().nth(outpoint.vout as usize) else {
          return Err(not_found(format!("output {}", outpoint_str(&outpoint))));
        };
        // getrawtransaction verbose: Bestaetigungen der Tx
        confirmations = self.chain.tip().saturating_sub(height) + 1;
        spent = true;
        value = output.value;
        script_pubkey = output.script_pubkey;
      }
    }

    let inscriptions = self.sink.get_inscriptions_for_output(outpoint).map_err(internal)?;

    let runes = self.sink.get_rune_balances_for_output(outpoint).map_err(internal)?;

    Ok(json!({
      "address": address(self.chain.params(), &script_pubkey),
      "confirmations": confirmations,
      "indexed": indexed,
      "inscriptions": inscriptions.map(|v| ids(&v)),
      "outpoint": outpoint_str(&outpoint),
      "runes": runes.map(|m| m.iter().map(|(r, p)| (r.to_string(), pile_json(p))).collect::<Map<_, _>>()),
      "sat_ranges": sat_ranges.map(|r| r.iter().map(|(s, e)| json!([s, e])).collect::<Vec<_>>()),
      "script_pubkey": hex(&script_pubkey),
      "spent": spent,
      "transaction": txid_hex(&outpoint.txid),
      "value": value,
    }))
  }

  /// get_unspent_or_unconfirmed_output: Genesis-Coinbase, sonst gettxout mit Mempool
  fn unspent_or_unconfirmed(&self, outpoint: &OutPoint) -> Option<(u64, Vec<u8>, u32)> {
    if let Some(g) = self.genesis_coinbase() {
      if g.txid.0 == outpoint.txid {
        let o = g.outputs.into_iter().nth(outpoint.vout as usize)?;
        // block_count = Hoehe + 1
        return Some((o.value, o.script_pubkey, self.chain.tip() + 1));
      }
    }
    self.chain.unspent(&outpoint.txid, outpoint.vout)
  }

  /// r::content (Abweichung B): Delegate aufgeloest, Inhalt roh als hex
  fn content(&self, inscription_id: InscriptionId) -> Res {
    let Some(mut inscription) = self.get_inscription_by_id(inscription_id)? else {
      return Err(not_found(format!("inscription {inscription_id}")));
    };

    if let Some(delegate) = inscription.delegate() {
      inscription = self.get_inscription_by_id(delegate)?.ok_or_else(|| not_found(format!("delegate {inscription_id}")))?;
    }

    let content_type = inscription
      .content_type()
      .filter(|t| header_value_ok(t))
      .unwrap_or("application/octet-stream")
      .to_string();

    // Inscription::content_encoding: HeaderValue aus UTF-8 (sonst leer)
    let content_encoding = inscription.content_encoding.as_ref().and_then(|e| {
      let s = std::str::from_utf8(e).unwrap_or_default();
      header_value_ok(s).then(|| s.to_string())
    });

    let Some(body) = inscription.body() else {
      return Err(not_found(format!("inscription {inscription_id} content")));
    };

    Ok(json!({"content_type": content_type, "content_encoding": content_encoding, "body": hex(body)}))
  }

  /// /block/{query} (api::Block)
  fn block(&self, q: &str) -> Res {
    let height = if q.len() == 64 {
      let hash = Hash256::from_hex(q).map_err(|e| param(format!("invalid block hash {q}: {e}")))?;
      self.chain.height_of(&hash).ok_or_else(|| not_found(format!("block {q}")))?
    } else {
      q.parse::<u32>().map_err(|e| param(format!("invalid block height {q}: {e}")))?
    };
    let block = self.chain.block(height).ok_or_else(|| not_found(format!("block {q}")))?;
    let hash = self.chain.block_hash(height).ok_or_else(|| not_found(format!("block {q}")))?;

    let inscriptions = self.inscriptions_in_block_all(height)?;

    let runes = self.sink.get_runes_in_block(u64::from(height)).map_err(internal)?;

    Ok(json!({
      "best_height": self.chain.tip(),
      "hash": hash.to_hex(),
      "height": height,
      "inscriptions": ids(&inscriptions),
      "runes": runes.iter().map(|r| r.to_string()).collect::<Vec<_>>(),
      "target": target_hex(block.header.bits),
      "transactions": block.txs.iter().map(tx_json).collect::<Vec<_>>(),
    }))
  }

  /// /runes/{page} (api::Runes): runes_paginated(50, page)
  fn runes(&self, page_index: usize) -> Res {
    let (entries, more) = self.sink.runes_paginated(50, page_index).map_err(internal)?;
    let prev = page_index.checked_sub(1);
    let next = more.then_some(page_index + 1);
    Ok(json!({
      "entries": entries.iter().map(|(id, entry)| json!([id.to_string(), rune_entry_json(entry)])).collect::<Vec<_>>(),
      "more": more,
      "prev": prev,
      "next": next,
    }))
  }

  /// /rune/{query} (api::Rune); fehlt die Rune: null wie ord's 404-Rumpf
  fn rune(&self, query: RuneQuery) -> Res {
    if !self.sink.has_rune_index() {
      return Err(not_found("this server has no rune index"));
    }

    let rune = match query {
      RuneQuery::Spaced(spaced_rune) => spaced_rune.rune,
      RuneQuery::Id(rune_id) => {
        self.sink.get_rune_by_id(rune_id).map_err(internal)?.ok_or_else(|| not_found(format!("rune {rune_id}")))?
      }
      RuneQuery::Number(number) => self
        .sink
        .get_rune_by_number(usize::try_from(number).map_err(|_| param("rune number out of range"))?)
        .map_err(internal)?
        .ok_or_else(|| not_found(format!("rune number {number}")))?,
    };

    let Some((id, entry, parent)) = self.sink.rune(rune).map_err(internal)? else {
      return Ok(Value::Null);
    };

    let mintable = entry.mintable(u64::from(self.chain.tip()) + 1).is_ok();

    Ok(json!({
      "entry": rune_entry_json(&entry),
      "id": id.to_string(),
      "mintable": mintable,
      "parent": parent.map(|p| p.to_string()),
    }))
  }

  fn inscriptions_in_block_all(&self, block_height: u32) -> Result<Vec<InscriptionId>, RpcErr> {
    let mut all = Vec::new();
    let mut page = 0;
    loop {
      let v = self.inscriptions_block(block_height, page)?;
      for id in v["ids"].as_array().into_iter().flatten() {
        all.push(parse_id(id.as_str().unwrap_or_default())?);
      }
      if v["more"] != Value::Bool(true) {
        return Ok(all);
      }
      page += 1;
    }
  }

  /// r::children_paginated (api::Children)
  fn children(&self, parent: InscriptionId, page: usize) -> Res {
    let Some(parent_entry) = self.sink.get_inscription_entry(parent).map_err(internal)? else {
      return Err(not_found(format!("inscription {parent}")));
    };
    let (children, more) =
      self.sink.get_children_by_sequence_number_paginated(parent_entry.sequence_number, 100, page).map_err(internal)?;
    Ok(json!({"ids": ids(&children), "more": more, "page": page}))
  }

  /// r::parents_paginated (api::Inscriptions)
  fn parents(&self, inscription_id: InscriptionId, page: usize) -> Res {
    let Some(child) = self.sink.get_inscription_entry(inscription_id).map_err(internal)? else {
      return Err(not_found(format!("inscription {inscription_id}")));
    };

    // get_parents_by_sequence_number_paginated
    let page_size = 100usize;
    let mut parents = self
      .sink
      .read(|r, s| {
        child
          .parents
          .iter()
          .skip(page * page_size)
          .take(page_size.saturating_add(1))
          .map(|sequence_number| self.sink.id_of(&entry_at(r, s, *sequence_number)?))
          .collect::<Result<Vec<InscriptionId>, String>>()
      })
      .map_err(internal)?;

    let more = parents.len() > page_size;

    if more {
      parents.pop();
    }

    let page_index = u32::try_from(page).map_err(|_| (MISC_ERROR, format!("page index {page} out of range")))?;

    Ok(json!({"ids": ids(&parents), "more": more, "page_index": page_index}))
  }
}

// ------------------------------------------------------------------ Adress-Index (Schritt 8)

/// ord_outputs_address: Ausgaenge je Aufruf (Nutzer A2; ord liefert alles in einem Stueck)
const OUTPUTS_PAGE: usize = 1000;

/// OutputType (serde lowercase)
#[derive(Clone, Copy, PartialEq)]
enum OutputType {
  Any,
  Cardinal,
  Inscribed,
  Runic,
}

/// Decimal (SerializeDisplay): ganze Zahl, Bruchteil ohne Nullen am Ende
fn decimal_str(value: u128, scale: u8) -> String {
  let magnitude = 10u128.pow(scale.into());
  let integer = value / magnitude;
  let mut fraction = value % magnitude;
  let mut s = integer.to_string();
  if fraction > 0 {
    let mut width = usize::from(scale);
    while fraction % 10 == 0 {
      fraction /= 10;
      width -= 1;
    }
    s.push_str(&format!(".{fraction:0>width$}"));
  }
  s
}

/// SCRIPT_PUBKEY_TO_OUTPOINT-Reihenfolge (Multimap nach OutPointValue: txid-Bytes, dann vout LE)
fn multimap_order(o: &OutPoint) -> ([u8; 32], [u8; 4]) {
  (o.txid, o.vout.to_le_bytes())
}

impl Q<'_> {
  /// Address::require_network: eine Adresse dieses Netzes, sonst 400
  fn address_script(&self, a: &str) -> Result<Vec<u8>, RpcErr> {
    chaind_core::addr::script_of(self.chain.params(), a).ok_or_else(|| param(format!("invalid address {a}")))
  }

  /// Index::get_address_info
  fn address_outpoints(&self, script: &[u8]) -> Vec<(OutPoint, u64)> {
    self
      .chain
      .address_outputs(script)
      .into_iter()
      .map(|(txid, vout, value)| (OutPoint { txid, vout }, value))
      .collect()
  }

  /// /address/{address} (api::AddressInfo)
  fn address(&self, a: &str) -> Res {
    let script = self.address_script(a)?;

    if !self.chain.address_index() {
      return Err((NOT_FOUND, "this server has no address index".to_string()));
    }

    let mut outputs = self.address_outpoints(&script);

    // outputs.sort(): OutPoint::cmp (txid, vout)
    outputs.sort_by_key(|(o, _)| (o.txid, o.vout));

    // get_sat_balances_for_outputs: total_value je Ausgang
    let sat_balance: u64 = outputs.iter().map(|(_, value)| value).sum();

    // get_inscriptions_for_outputs
    let mut inscriptions = Some(Vec::new());
    for (outpoint, _) in &outputs {
      match self.sink.get_inscriptions_for_output(*outpoint).map_err(internal)? {
        Some(ids) => inscriptions.as_mut().unwrap().extend(ids),
        None => {
          inscriptions = None;
          break;
        }
      }
    }

    // get_aggregated_rune_balances_for_outputs
    let mut runes: Option<std::collections::BTreeMap<SpacedRune, (u128, u8, Option<char>)>> = Some(Default::default());
    for (outpoint, _) in &outputs {
      let Some(balances) = self.sink.get_rune_balances_for_output(*outpoint).map_err(internal)? else {
        runes = None;
        break;
      };
      for (spaced_rune, pile) in balances {
        let entry = runes.as_mut().unwrap().entry(spaced_rune).or_insert((0, pile.divisibility, pile.symbol));
        if entry.1 != pile.divisibility {
          return Err(internal(format!("ord: Rune {spaced_rune}: Teilbarkeit {} != {}", entry.1, pile.divisibility)));
        }
        entry.0 += pile.amount;
      }
    }

    Ok(json!({
      "outputs": outputs.iter().map(|(o, _)| outpoint_str(o)).collect::<Vec<_>>(),
      "inscriptions": inscriptions.map(|v| ids(&v)),
      "sat_balance": sat_balance,
      "runes_balances": runes.map(|m| m
        .into_iter()
        .map(|(spaced_rune, (value, scale, symbol))| json!([spaced_rune.to_string(), decimal_str(value, scale), symbol_json(symbol)]))
        .collect::<Vec<_>>()),
    }))
  }

  /// /outputs/{address}?type=..., seitenweise (A2): ab dem Ausgang nach `after`, hoechstens OUTPUTS_PAGE passende
  fn outputs_address(&self, a: &str, ty: Option<&str>, after: Option<OutPoint>) -> Res {
    if !self.chain.address_index() {
      return Err((NOT_FOUND, "this server has no address index".to_string()));
    }

    let output_type = match ty {
      None | Some("any") => OutputType::Any,
      Some("cardinal") => OutputType::Cardinal,
      Some("inscribed") => OutputType::Inscribed,
      Some("runic") => OutputType::Runic,
      Some(t) => return Err(param(format!("unknown output type {t}"))),
    };

    if output_type != OutputType::Any && !self.sink.has_rune_index() {
      return Err(param("this server has no runes index"));
    }

    let script = self.address_script(a)?;

    let mut outputs: Vec<OutPoint> = self.address_outpoints(&script).into_iter().map(|(o, _)| o).collect();
    outputs.sort_by_key(multimap_order);
    if let Some(after) = after {
      let after = multimap_order(&after);
      outputs.retain(|o| multimap_order(o) > after);
    }

    let mut response = Vec::new();
    let mut more = false;
    let mut last = None;
    for output in outputs {
      let include = match output_type {
        OutputType::Any => true,
        OutputType::Cardinal => {
          self.sink.get_inscriptions_for_output(output).map_err(internal)?.unwrap_or_default().is_empty()
            && self.sink.get_rune_balances_for_output(output).map_err(internal)?.unwrap_or_default().is_empty()
        }
        OutputType::Inscribed => !self.sink.get_inscriptions_for_output(output).map_err(internal)?.unwrap_or_default().is_empty(),
        OutputType::Runic => !self.sink.get_rune_balances_for_output(output).map_err(internal)?.unwrap_or_default().is_empty(),
      };

      if include {
        if response.len() == OUTPUTS_PAGE {
          more = true;
          break;
        }
        response.push(self.output(output)?);
        last = Some(output);
      }
    }

    Ok(json!({
      "outputs": response,
      "more": more,
      "next": if more { last.map(|o| outpoint_str(&o)) } else { None },
    }))
  }
}

// ------------------------------------------------------------------ Sat-Index (Schritt 7)

impl Q<'_> {
  /// Index::block_time: Kopfzeit bis zur Index-Hoehe, darueber geschaetzt (150 s je Block; Regtest ab Zeit 0)
  fn block_time(&self, height: u32) -> Result<i64, RpcErr> {
    let current = self.chain.tip();
    if height <= current {
      let time = if height == 0 {
        match self.chain.block(0) {
          Some(b) => b.header.time,
          None => crate::index::updater::genesis_block().header.time,
        }
      } else {
        self.chain.block(height).ok_or_else(|| internal(format!("ord: Block {height} fehlt")))?.header.time
      };
      return Ok(i64::from(time));
    }
    let base = if self.chain.chain() == "regtest" {
      0
    } else {
      SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs() as i64
    };
    Ok(base + 150 * i64::from(height - current))
  }

  /// Das Skript am Ort eines Sats (ord: index.get_transaction(..).output[vout])
  fn satpoint_script(&self, satpoint: &SatPoint) -> Result<Vec<u8>, RpcErr> {
    if let Some((_, script, _)) = self.chain.unspent(&satpoint.outpoint.txid, satpoint.outpoint.vout) {
      return Ok(script);
    }
    let (tx, _) = self
      .transaction(&satpoint.outpoint)?
      .ok_or_else(|| internal("could not get transaction for sat".to_string()))?;
    tx.outputs
      .into_iter()
      .nth(satpoint.outpoint.vout as usize)
      .map(|o| o.script_pubkey)
      .ok_or_else(|| internal("could not get vout for sat".to_string()))
  }

  /// /sat/{sat} (api::Sat); geht auch ohne Sat-Index (dann ohne satpoint/inscriptions, wie ord)
  fn sat(&self, sat: Sat) -> Res {
    let inscriptions = self.sink.get_inscription_ids_by_sat(sat).map_err(internal)?;

    let satpoint = match self.sink.rare_sat_satpoint(sat).map_err(internal)? {
      Some(satpoint) => Some(satpoint),
      None => match inscriptions.first() {
        Some(&first_inscription_id) => self.sink.get_inscription_satpoint_by_id(first_inscription_id).ok().flatten(),
        None => None,
      },
    };

    let timestamp = self.block_time(sat.height().0)?;

    let address = match satpoint {
      Some(satpoint) if satpoint.outpoint != unbound_outpoint() => address(self.chain.params(), &self.satpoint_script(&satpoint)?),
      _ => Value::Null,
    };

    Ok(json!({
      "address": address,
      "block": sat.height().0,
      "charms": Charm::charms(sat.charms()).iter().map(|c| c.to_string()).collect::<Vec<_>>(),
      "cycle": sat.cycle(),
      "decimal": sat.decimal().to_string(),
      "degree": sat.degree().to_string(),
      "epoch": sat.epoch().0,
      "inscriptions": ids(&inscriptions),
      "name": sat.name(),
      "number": sat.n(),
      "offset": sat.third(),
      "percentile": sat.percentile(),
      "period": sat.period(),
      "rarity": sat.rarity().to_string(),
      "satpoint": satpoint.map(|s| satpoint_str(&s)),
      "timestamp": timestamp,
    }))
  }

  /// /rare.txt seitenweise (Nutzer 2026-12-06): ord liefert alle seltenen Sats als Text ("sat<TAB>satpoint" je Zeile),
  /// auf Mainnet ~3,2 Mio. Zeilen; hier je Aufruf hoechstens RARE_PAGE nach Sat, weiter mit `next` als `after`
  fn rare(&self, after: Option<Sat>) -> Res {
    let (rows, more) = self.sink.rare_sat_satpoints_after(after, RARE_PAGE).map_err(internal)?;
    let next = if more { rows.last().map(|(sat, _)| sat.n()) } else { None };
    Ok(json!({
      "rare": rows.iter().map(|(sat, satpoint)| json!({"sat": sat.n(), "satpoint": satpoint_str(satpoint)})).collect::<Vec<_>>(),
      "more": more,
      "next": next,
    }))
  }

  /// /r/sat/{sat}[/{page}] (api::SatInscriptions)
  fn sat_inscriptions(&self, sat: u64, page: u64) -> Res {
    if !self.sink.has_sat_index() {
      return Err((NOT_FOUND, "this server has no sat index".to_string()));
    }
    let (inscriptions, more) =
      self.sink.get_inscription_ids_by_sat_paginated(Sat(sat), PAGE_SIZE as u64, page).map_err(internal)?;
    Ok(json!({"ids": ids(&inscriptions), "more": more, "page": page}))
  }

  /// /r/sat/{sat}/at/{index} (api::SatInscription)
  fn sat_at(&self, sat: Sat, inscription_index: isize) -> Res {
    if !self.sink.has_sat_index() {
      return Err((NOT_FOUND, "this server has no sat index".to_string()));
    }
    let id = self.sink.get_inscription_id_by_sat_indexed(sat, inscription_index).map_err(internal)?;
    Ok(json!({"id": id.map(|id| id.to_string())}))
  }
}

/// DeserializeFromStr<Sat>: Zahl, Name, Grad, Dezimal oder Perzentil
fn parse_sat(v: &Value) -> Result<Sat, RpcErr> {
  let s = query_str(v)?;
  s.parse::<Sat>().map_err(|e| param(format!("invalid sat {s}: {e}")))
}

fn get_u64(v: &Value, name: &str) -> Result<u64, RpcErr> {
  match v {
    Value::Number(n) => n.as_u64(),
    Value::String(s) => s.parse().ok(),
    _ => None,
  }
  .ok_or_else(|| param(format!("{name}: expected an unsigned integer")))
}

fn get_isize(v: &Value, name: &str) -> Result<isize, RpcErr> {
  match v {
    Value::Number(n) => n.as_i64().and_then(|n| isize::try_from(n).ok()),
    Value::String(s) => s.parse().ok(),
    _ => None,
  }
  .ok_or_else(|| param(format!("{name}: expected an integer")))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn target_like_rust_bitcoin() {
    // Regtest 0x207fffff: 7fffff << 232
    assert_eq!(target_hex(0x207f_ffff), format!("7fffff{}", "0".repeat(58)));
    // Genesis-Bits 0x1d00ffff
    assert_eq!(target_hex(0x1d00_ffff), format!("00000000ffff{}", "0".repeat(52)));
    // negativ: Null
    assert_eq!(target_hex(0x0480_0001), "0".repeat(64));
    // Exponent <= 3
    assert_eq!(target_hex(0x0212_3456), format!("{}1234", "0".repeat(60)));
  }

  #[test]
  fn rfc3339_like_chrono() {
    let t = |s: u64, n: u32| rfc3339(UNIX_EPOCH + std::time::Duration::new(s, n));
    assert_eq!(t(0, 0), "1970-01-01T00:00:00Z");
    assert_eq!(t(1_733_443_200, 0), "2024-12-06T00:00:00Z");
    assert_eq!(t(951_782_400 + 3661, 5_000_000), "2000-02-29T01:01:01.005Z");
    assert_eq!(t(1, 1_000), "1970-01-01T00:00:01.000001Z");
    assert_eq!(t(1, 1), "1970-01-01T00:00:01.000000001Z");
  }

  #[test]
  fn inscription_queries() {
    let id = format!("{}i0", "ab".repeat(32));
    assert!(matches!(parse_inscription_query(&id), Ok(InscriptionQuery::Id(_))));
    assert!(matches!(parse_inscription_query("-7"), Ok(InscriptionQuery::Number(-7))));
    assert!(matches!(parse_inscription_query("nvtdijuwxlp"), Ok(InscriptionQuery::Sat(_))));
    assert!(parse_inscription_query("Foo").is_err());
    assert!(parse_inscription_query("").is_err());
  }
}
