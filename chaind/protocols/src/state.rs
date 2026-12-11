//! Current-state ledger hashes (spec 7.2) and logical state hashes (spec 7.3).

use crate::addr::{hex, is_boundary, is_unspendable};
use crate::amount::scaled_u128;
use crate::hash::{canonical_hash, rows_hash, utf16_cmp, StateStream};
use crate::ltc20::{balance_load, Reservation, Token};
use crate::names::{domain, Namespace, Registration};
use crate::store::{u32_at, Db, Insc, Plugin, R};
use crate::Config;
use arcade_chain::Block;
use chaind_ord::index::entry::{key as ordkey, InscriptionEntry, Loc as OrdLoc, Statistic};
use chaind_ord::index::store::Store as OrdStore;
use chaind_ord::index::updater::parse_inscriptions;
use chaind_ord::inscriptions::inscription_id::txid_hex;
use chaind_ord::Charm;
use chaind_core::kv::RoTxn;
use serde_json::{json, Value};
use std::collections::HashMap;

pub const OPI_REVISION: &str = "7933f5d05d978fc226df8126026ed92f8c45d03b";
pub const APP_VERSION: &str = "0.1.1";
pub const RULESET: &str = "litecoin-ord-cf15b1ca/sparse-v2";
/// Bitcoin (user 2026-12-11): the same port of ord, with Bitcoin's parameters
pub const BTC_RULESET: &str = "bitcoin-ord-cf15b1ca/sparse-v2";

/// The ruleset of this thread's chain
pub fn ruleset() -> &'static str {
  match crate::chain() {
    crate::Chain::Litecoin => RULESET,
    crate::Chain::Bitcoin => BTC_RULESET,
  }
}
pub const ENGINE_SCHEMA: &str = "opi-inscription-engine-v1";

/// Plugin identities (spec 9.1): (kind, version, parameters, state schema). Bitcoin (user 2026-12-11): its own tag,
/// ticker bytes, suffixes and Unicode 17 lowercasing (Litecoin unchanged)
pub fn identity(p: Plugin, cfg: &Config) -> (&'static str, &'static str, Value, &'static str) {
  let btc = crate::chain() == crate::Chain::Bitcoin;
  match p {
    Plugin::Litemaps if btc => (
      "maps",
      "opi-numbered-claims-v1",
      json!({"constraint":"canonical_block_height_lte_inscription_height","mime":"opi_text_plain_exact_or_params",
        "opi_revision":OPI_REVISION,"profile":"opi-classic-v2","suffix":".bitmap"}),
      "map-ledger-v1",
    ),
    Plugin::Ltc20 if btc => (
      "tokens",
      "brc20-fixed-point-v1/unicode-17.0.0",
      json!({"max_decimals":18,"network":cfg.network_report,"opi_revision":OPI_REVISION,"profile":"opi-classic-v2",
        "protocol_tag":"brc-20","rules":"fixed-point-v1","ticker_bytes":[4,5,6]}),
      "opi-classic-token-ledger-v1",
    ),
    Plugin::Names if btc => (
      "names",
      "opi-sns-v2/unicode-(17, 0, 0)",
      json!({"all_domains":true,"constraint":"opi_sns","opi_revision":OPI_REVISION,"profile":"opi-classic-v2","suffix":null}),
      "opi-sns-ledger-v1",
    ),
    Plugin::Litemaps => (
      "maps",
      "opi-numbered-claims-v1",
      json!({"constraint":"canonical_block_height_lte_inscription_height","mime":"opi_text_plain_prefix",
        "opi_revision":OPI_REVISION,"profile":"opi-classic-v2","suffix":".litemap"}),
      "map-ledger-v1",
    ),
    Plugin::Ltc20 => (
      "tokens",
      "ltc20-fixed-point-v1/unicode-16.0.0",
      json!({"max_decimals":18,"network":cfg.network_report,"opi_revision":OPI_REVISION,"profile":"opi-classic-v2",
        "protocol_tag":"ltc-20","rules":"fixed-point-v1","ticker_bytes":[4,5]}),
      "opi-classic-token-ledger-v1",
    ),
    Plugin::Names => (
      "names",
      "opi-sns-v2/unicode-(16, 0, 0)",
      json!({"all_domains":false,"constraint":"opi_sns","opi_revision":OPI_REVISION,"profile":"opi-classic-v2","suffix":".ltc"}),
      "opi-sns-ledger-v1",
    ),
  }
}

fn context(cfg: &Config, id: &str, schema: &str, parameters: Value) -> Value {
  json!({"chain":crate::chain().name(),"network":cfg.network,"start_height":cfg.start,"id":id,"schema":schema,"parameters":parameters})
}

/// Every balance (tick, script, available, reserved)
pub fn balances(r: &RoTxn, db: &Db) -> R<Vec<(String, Vec<u8>, u128, u128)>> {
  let mut out = Vec::new();
  db.prefix(r, b"tB", &mut |k, v| {
    let rest = &k[2..];
    let z = rest.iter().position(|&b| b == 0).ok_or("ltc20: balance key unreadable")?;
    let (a, res) = balance_load(v);
    out.push((String::from_utf8_lossy(&rest[..z]).to_string(), v[32..].to_vec(), a, res));
    Ok(true)
  })?;
  Ok(out)
}

pub fn tokens(r: &RoTxn, db: &Db) -> R<Vec<Token>> {
  let mut out = Vec::new();
  db.prefix(r, b"tT", &mut |_, v| {
    out.push(serde_json::from_slice(v).map_err(|e| e.to_string())?);
    Ok(true)
  })?;
  Ok(out)
}

pub fn names(r: &RoTxn, db: &Db) -> R<Vec<Registration>> {
  let mut out = Vec::new();
  db.prefix(r, b"nR", &mut |_, v| {
    out.push(serde_json::from_slice(v).map_err(|e| e.to_string())?);
    Ok(true)
  })?;
  Ok(out)
}

pub fn claims(r: &RoTxn, db: &Db) -> R<Vec<Registration>> {
  let mut out = Vec::new();
  db.prefix(r, b"mR", &mut |_, v| {
    out.push(serde_json::from_slice(v).map_err(|e| e.to_string())?);
    Ok(true)
  })?;
  Ok(out)
}

pub fn namespaces(r: &RoTxn, db: &Db) -> R<Vec<Namespace>> {
  let mut out = Vec::new();
  db.prefix(r, b"nS", &mut |_, v| {
    out.push(serde_json::from_slice(v).map_err(|e| e.to_string())?);
    Ok(true)
  })?;
  Ok(out)
}

pub fn tracked(r: &RoTxn, db: &Db, seq: u32) -> R<Insc> {
  db.get_json(r, &crate::store::key_tracked(seq))?.ok_or_else(|| format!("protocols: tracked inscription {seq} missing"))
}

/// Decimals of every token
fn decimals(r: &RoTxn, db: &Db) -> R<HashMap<String, u8>> {
  Ok(tokens(r, db)?.into_iter().map(|t| (t.ticker, t.dec)).collect())
}

/// current_balances_hash (spec 7.2)
pub fn ledger_ltc20(r: &RoTxn, db: &Db) -> R<String> {
  let dec = decimals(r, db)?;
  let mut rows: Vec<(String, String, String)> = Vec::new();
  for (tick, script, a, res) in balances(r, db)? {
    if a + res == 0 {
      continue;
    }
    let d = *dec.get(&tick).unwrap_or(&18);
    let row = format!("{};{tick};{};{}", hex(&script), scaled_u128(a + res, d), scaled_u128(a, d));
    rows.push((hex(&script), tick, row));
  }
  rows.sort_by(|x, y| utf16_cmp(&x.0, &y.0).then_with(|| utf16_cmp(&x.1, &y.1)));
  let mut out: Vec<String> = rows.into_iter().map(|x| x.2).collect();
  // BRC2.0 (Bitcoin): then `prog;<wallet>;<ticker>;<amount>` of every non-zero EVM balance, wallet then ticker in
  // JavaScript order (OPI api/brc20.rs prog_balance_entries; brc20-spec H4)
  let mut prog = prog_balances(r, db)?;
  prog.sort_by(|x, y| utf16_cmp(&x.0, &y.0).then_with(|| utf16_cmp(&x.1, &y.1)));
  out.extend(prog.into_iter().map(|(w, t, a)| format!("prog;{w};{t};{a}")));
  Ok(rows_hash(&out))
}

/// Every non-zero BRC2.0 balance: (wallet, ticker, amount); empty on Litecoin
pub fn prog_balances(r: &RoTxn, db: &Db) -> R<Vec<(String, String, u128)>> {
  let mut v = Vec::new();
  db.prefix(r, b"tM", &mut |k, val| {
    let rest = &k[2..];
    if rest.len() >= 42 {
      let amount: u128 = std::str::from_utf8(val).ok().and_then(|s| s.parse().ok()).ok_or("brc20prog: balance unreadable")?;
      v.push((String::from_utf8_lossy(&rest[..42]).into_owned(), String::from_utf8_lossy(&rest[42..]).into_owned(), amount));
    }
    Ok(true)
  })?;
  Ok(v)
}

/// The number of wallets with a non-zero BRC2.0 balance of `ticker` (OPI prog_holders)
pub fn prog_holders(r: &RoTxn, db: &Db, ticker: &str) -> R<u64> {
  let mut n = 0u64;
  db.prefix(r, &crate::store::k(&[b"tL", &crate::store::be32(ticker.len() as u32), ticker.as_bytes()]), &mut |_, _| {
    n += 1;
    Ok(true)
  })?;
  Ok(n)
}

/// current_bitmaps_hash
pub fn ledger_maps(r: &RoTxn, db: &Db) -> R<String> {
  let mut c = claims(r, db)?;
  c.sort_by_key(|x| x.claimed_height);
  Ok(rows_hash(&c.iter().map(|x| format!("{};{}", x.claimed_height.unwrap_or(0), x.id)).collect::<Vec<_>>()))
}

/// current_sns_names_hash
pub fn ledger_names(r: &RoTxn, db: &Db) -> R<String> {
  let mut n = names(r, db)?;
  n.sort_by_key(|x| x.number);
  Ok(rows_hash(&n.iter().map(|x| format!("{};{};{};{}", x.name, domain(&x.name), x.id, x.number)).collect::<Vec<_>>()))
}

/// The records of a plugin's logical state, in hash order
pub fn plugin_records(r: &RoTxn, db: &Db, p: Plugin) -> R<Vec<(String, Value)>> {
  let mut out = Vec::new();
  match p {
    Plugin::Ltc20 => {
      let mut toks = tokens(r, db)?;
      toks.sort_by(|a, b| a.ticker.as_bytes().cmp(b.ticker.as_bytes()));
      for t in &toks {
        out.push((
          format!("token/{}", t.ticker),
          json!({"ticker":t.ticker,"deployment":t.deployment,"decimals":t.dec,"maximum":t.max.to_string(),
            "mint_limit":t.lim.to_string(),"minted":t.minted.to_string(),"burned":t.burned.to_string(),
            "unattributed":t.unattributed.to_string(),"holders":t.holders,"self_mint":t.self_mint}),
        ));
      }
      let mut bal: Vec<(String, Value)> = balances(r, db)?
        .into_iter()
        .filter(|x| x.2 + x.3 > 0)
        .map(|(t, s, a, res)| (format!("balance/{t}/{}", hex(&s)), json!({"available":a.to_string(),"reserved":res.to_string()})))
        .collect();
      bal.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
      out.extend(bal);
      let mut tr = Vec::new();
      db.prefix(r, b"tR", &mut |_, v| {
        let res: Reservation = serde_json::from_slice(v).map_err(|e| e.to_string())?;
        if !res.settled {
          tr.push((
            format!("transfer/{}", res.insc.id),
            json!({"ticker":res.ticker,"sender_script":res.sender,"amount":res.amount.to_string(),
              "inscription":res.insc.projection(),"original_ticker":res.original}),
          ));
        }
        Ok(true)
      })?;
      tr.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
      out.extend(tr);
    }
    Plugin::Names => {
      let mut n = Vec::new();
      let mut assets = Vec::new();
      for reg in names(r, db)? {
        let insc = tracked(r, db, reg.seq)?;
        n.push((format!("name/{}", reg.name), json!({"name":reg.name,"claimed_height":null,"inscription":insc.projection()})));
        assets.push((format!("asset/{}", reg.id), json!(format!("name/{}", reg.name))));
      }
      n.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
      assets.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
      let mut ns: Vec<(String, Value)> = namespaces(r, db)?
        .into_iter()
        .map(|x| (format!("namespace/{}", x.namespace), json!({"namespace":x.namespace,"inscription_id":x.id,"inscription_number":x.number})))
        .collect();
      ns.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
      out.extend(n);
      out.extend(assets);
      out.extend(ns);
    }
    Plugin::Litemaps => {
      let mut c = Vec::new();
      let mut assets = Vec::new();
      for reg in claims(r, db)? {
        let insc = tracked(r, db, reg.seq)?;
        let h = reg.claimed_height.unwrap_or(0);
        c.push((format!("claim/{h}"), json!({"name":reg.name,"claimed_height":h,"inscription":insc.projection()})));
        assets.push((format!("asset/{}", reg.id), json!(format!("claim/{h}"))));
      }
      c.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
      assets.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
      out.extend(c);
      out.extend(assets);
    }
  }
  Ok(out)
}

/// (hash, record count) of a plugin
pub fn plugin_hash(r: &RoTxn, db: &Db, cfg: &Config, p: Plugin) -> R<(String, u64)> {
  let (_, _, params, schema) = identity(p, cfg);
  let mut s = StateStream::new(&context(cfg, p.id(), schema, params))?;
  for (k, v) in plugin_records(r, db, p)? {
    s.record(&k, &v)?;
  }
  let n = s.records();
  Ok((s.finish(), n))
}

/// Blocks for the engine records (ids and output values from the raw blocks)
pub struct Blocks<'a> {
  get: &'a dyn Fn(u32) -> Option<Block>,
  cache: HashMap<u32, Block>,
}

impl<'a> Blocks<'a> {
  pub fn new(get: &'a dyn Fn(u32) -> Option<Block>) -> Self {
    Blocks { get, cache: HashMap::new() }
  }

  fn block(&mut self, h: u32) -> R<&Block> {
    if !self.cache.contains_key(&h) {
      if self.cache.len() > 512 {
        self.cache.clear();
      }
      let b = (self.get)(h).ok_or_else(|| format!("protocols: block {h} not readable"))?;
      self.cache.insert(h, b);
    }
    Ok(&self.cache[&h])
  }
}

fn entry(r: &RoTxn, ord: &OrdStore, seq: u32) -> R<InscriptionEntry> {
  let v = ord.get(r, &ordkey::entry(seq))?.ok_or_else(|| format!("protocols: inscription {seq} missing"))?;
  InscriptionEntry::load(&v).ok_or_else(|| format!("protocols: inscription {seq} unreadable"))
}

fn id_of(blocks: &mut Blocks, e: &InscriptionEntry) -> R<String> {
  let b = blocks.block(e.height)?;
  let tx = b.txs.get(e.tx as usize).ok_or("protocols: reveal tx missing")?;
  Ok(format!("{}i{}", txid_hex(&tx.txid.0), e.index))
}

/// The engine record set (spec 7.3), from ord's tables; `anchor` = hash of the block before the start height
pub fn engine_records(r: &RoTxn, db: &Db, ord: &OrdStore, cfg: &Config, blocks: &mut Blocks, anchor: &str) -> R<Vec<(String, Value)>> {
  let mut out = vec![("anchor".to_string(), json!({"height": cfg.start.saturating_sub(1), "hash": anchor}))];
  let stat = |s: Statistic| -> R<u64> {
    Ok(ord.get(r, &ordkey::statistic(s))?.and_then(|v| v.as_slice().try_into().ok()).map(u64::from_be_bytes).unwrap_or(0))
  };
  let next_seq = match ord.prefix_rev(r, b"S", 1)?.into_iter().next() {
    Some((k, _)) => u64::from(u32_at(&k, 1)) + 1,
    None => 0,
  };
  out.push((
    "counters".to_string(),
    json!({"blessed": stat(Statistic::BlessedInscriptions)?.to_string(), "cursed": stat(Statistic::CursedInscriptions)?.to_string(),
      "sequence": next_seq.to_string()}),
  ));
  // unspent outputs with inscriptions, in key order (txid internal bytes, vout big-endian)
  for (k, v) in ord.prefix(r, b"U")? {
    if k.len() != 37 || k[1..33].iter().all(|&b| b == 0) {
      continue;
    }
    let txid_hexs = txid_hex(&k[1..33].try_into().unwrap());
    let vout = u32_at(&k, 33);
    let list = parse_inscriptions(&v)?;
    let Some(&(first, _)) = list.first() else { continue };
    let loc = ord.get(r, &ordkey::satpoint(first))?.and_then(|l| OrdLoc::load(&l)).ok_or("protocols: satpoint missing")?;
    let Some((h, pos)) = loc.tx() else { continue };
    let out_ = blocks.block(h)?.txs.get(pos as usize).and_then(|t| t.outputs.get(vout as usize)).cloned().ok_or("protocols: output missing")?;
    if is_unspendable(&out_.script_pubkey) || is_boundary(&out_.script_pubkey) {
      continue;
    }
    let mut ins = Vec::new();
    for (seq, offset) in list {
      let e = entry(r, ord, seq)?;
      let id = id_of(blocks, &e)?;
      let tracked = db.has(r, &crate::store::key_tracked(seq))?;
      ins.push((
        id.clone(),
        json!({"id": id, "sequence": seq.to_string(), "number": e.inscription_number.to_string(), "offset": offset.to_string(),
          "cursed": e.inscription_number < 0, "vindicated": Charm::Vindicated.is_set(e.charms), "tracked": tracked}),
      ));
    }
    ins.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    out.push((
      format!("output/{txid_hexs}/{vout}"),
      json!({"value": out_.value.to_string(), "inscriptions": ins.into_iter().map(|x| x.1).collect::<Vec<_>>()}),
    ));
  }
  let mut tr = Vec::new();
  db.prefix(r, b"K", &mut |_, v| {
    let i: Insc = serde_json::from_slice(v).map_err(|e| e.to_string())?;
    tr.push((format!("inscription/{}", i.id), i.projection()));
    Ok(true)
  })?;
  tr.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
  out.extend(tr);
  let mut seqs = Vec::new();
  db.prefix(r, b"F", &mut |k, _| {
    seqs.push(u32_at(k, 1));
    Ok(true)
  })?;
  let mut fl = Vec::new();
  for seq in seqs {
    let id = id_of(blocks, &entry(r, ord, seq)?)?;
    fl.push((format!("opi_ordinal/{id}"), json!({"first_spend_pending": true})));
  }
  fl.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
  out.extend(fl);
  Ok(out)
}

pub fn engine_hash(r: &RoTxn, db: &Db, ord: &OrdStore, cfg: &Config, blocks: &mut Blocks, anchor: &str) -> R<(String, u64)> {
  let mut s = StateStream::new(&context(cfg, "engine", ENGINE_SCHEMA, json!({})))?;
  for (k, v) in engine_records(r, db, ord, cfg, blocks, anchor)? {
    s.record(&k, &v)?;
  }
  let n = s.records();
  Ok((s.finish(), n))
}

/// The checkpoint of a report: the tip block
pub struct Checkpoint {
  pub height: u32,
  pub hash: String,
  pub previous_hash: String,
  pub timestamp: u32,
}

/// The hash report (spec 7.3): `plugins` in id order; `engine` = (hash, records) when the engine is included
pub fn report(cfg: &Config, cp: &Checkpoint, engine: Option<(String, u64)>, plugins: &[(Plugin, String, u64)]) -> R<Value> {
  let mut s = StateStream::new(&context(cfg, "combined", "combined-state-v1", json!({})))?;
  if let Some((h, _)) = &engine {
    s.record("engine", &json!({"schema": ENGINE_SCHEMA, "hash": h}))?;
  }
  let mut list = Vec::new();
  for (p, h, n) in plugins {
    let (_, version, params, schema) = identity(*p, cfg);
    s.record(&format!("plugin/{}", p.id()), &json!({"schema": schema, "hash": h}))?;
    list.push(json!({"id": p.id(), "version": version, "parameters": params, "schema": schema, "hash": h, "records": n}));
  }
  let state_hash = s.finish();
  let commitment = canonical_hash(&json!({"domain":"ord-metaprotocol/checkpoint/v1","state_hash":state_hash,
    "height":cp.height,"block_hash":cp.hash}))?;
  Ok(json!({
    "algorithm":"sha256","encoding":"ord-metaprotocol-state-v1","application_version":APP_VERSION,"index_ruleset":ruleset(),
    "context":{"chain":crate::chain().name(),"network":cfg.network_report,"start_height":cfg.start},
    "checkpoint":{"height":cp.height,"hash":cp.hash,"previous_hash":cp.previous_hash,"timestamp":cp.timestamp},
    "engine": engine.map(|(h, n)| json!({"schema": ENGINE_SCHEMA, "hash": h, "records": n})),
    "plugins": list, "state_hash": state_hash, "checkpoint_commitment": commitment,
  }))
}
