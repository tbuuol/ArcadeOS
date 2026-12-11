//! BRC-20 on Bitcoin testnet4 as OPI indexes it (user 2026-12-11; rules /state/log/brc20-spec-2026-12-11.md, every
//! activation height 0): the LTC-20 machinery with the tag "brc-20", tickers of 4, 5 (self-mint) and 6 bytes (after a
//! predeploy), ord's parents, and BRC2.0: "brc20-prog" deploy/call/transact inscriptions and "brc20-module"
//! withdraws, run in the embedded EVM (`Prog`) when they are sent to the module script.
//!
//! Order of the checks per creation as OPI's brc20_indexer.rs: fee-created out, then "p", "op", the brc20-prog
//! branch, predeploy, "tick" (NUL, length), the brc20-module branch, deploy / mint / transfer.

use crate::addr::{hex, unhex, wallet};
use crate::amount::{decimal, dotted, maxu, scaled, scaled_u128};
use crate::engine::{text_or_json, Created, Ctx, Moved};
use crate::hash::sha256;
use crate::ltc20::{activity, amount_field, change, deploy_decimals, get_token, note_reveal, participant, payload, put_token, Token};
use crate::prog::{BlockInfo, Prog, ProgEvent, MODULE_SCRIPT, ZERO_ADDRESS};
use crate::store::{be32, k, Plugin, R};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

const P: Plugin = Plugin::Ltc20;
/// OPI PREDEPLOY_BLOCK_HEIGHT_DELAY: a 6-byte deploy comes at least 3 blocks after its predeploy
pub const PREDEPLOY_DELAY: u32 = 3;

/// A predeploy (one per inscription)
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Predeploy {
  pub pkscript: String,
  pub hash: String,
  pub height: u32,
}

/// A BRC2.0 inscription waiting for its first move
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum ProgKind {
  Deploy,
  Call { contract: String, inscription: String, has_c: bool, has_i: bool, c_str: Option<String>, i_str: Option<String> },
  Transact,
  Withdraw { ticker: String, original: String, amount: u128, dec: u8 },
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ProgNote {
  pub kind: ProgKind,
  pub source: String,
  pub data: Option<String>,
  pub base64: Option<String>,
  pub byte_len: u64,
  pub used: bool,
}

pub fn key_predeploy(id: &str) -> Vec<u8> {
  k(&[b"tP", id.as_bytes()])
}
pub fn key_prog(seq: u32) -> Vec<u8> {
  k(&[b"tG", &be32(seq)])
}

fn prog<'a>(ctx: &Ctx<'a, '_>) -> R<(&'a dyn Prog, BlockInfo)> {
  let p = ctx.prog.ok_or_else(|| format!("brc20: block {}: no EVM", ctx.h))?;
  let b = ctx.block.clone().ok_or_else(|| format!("brc20: block {}: no time and hash", ctx.h))?;
  Ok((p, b))
}

/// The ticker lowercased as OPI does (Rust's to_lowercase, Unicode 17; brc20-spec B5)
pub fn lower_ticker(s: &str) -> String {
  s.to_lowercase()
}

/// Byte length 4 or 5, or 6 when the lowercased ticker is ASCII letters, digits and '-' (brc20-spec B4)
pub fn ticker_ok(original: &str, lowered: &str) -> bool {
  match original.len() {
    4 | 5 => true,
    6 => lowered.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'),
    _ => false,
  }
}

fn str_of<'a>(o: &'a Map<String, Value>, f: &str) -> Option<&'a str> {
  o.get(f).and_then(Value::as_str)
}

pub fn created(ctx: &mut Ctx, ev: &Created) -> R<()> {
  if ev.sent_as_fee || !text_or_json(ev.content_type.as_deref()) {
    return Ok(());
  }
  let Some(body) = ev.body.as_deref() else { return Ok(()) };
  // brc20-spec B2: the escape text \u0000 anywhere in the body disqualifies it
  if body.windows(6).any(|w| w == b"\\u0000") {
    return Ok(());
  }
  if std::str::from_utf8(body).is_err() {
    return Ok(());
  }
  let Some(Value::Object(o)) = crate::json::strict(body) else { return Ok(()) };
  if ev.cursed() || ev.insc.vindicated || ev.unbound {
    return Ok(());
  }
  let Some(owner) = ev.owner_or_destination() else { return Ok(()) };
  let Some(p) = str_of(&o, "p") else { return Ok(()) };
  if !matches!(p, "brc-20" | "brc20-prog" | "brc20-module") {
    return Ok(());
  }
  // brc20-module is fed only with "module":"BRC20PROG" (opi-core brc20.rs)
  if p == "brc20-module" && str_of(&o, "module") != Some("BRC20PROG") {
    return Ok(());
  }
  let Some(op) = str_of(&o, "op") else { return Ok(()) };
  if p == "brc20-prog" {
    return prog_inscribe(ctx, ev, &o, op, &owner);
  }
  if op == "predeploy" {
    return predeploy(ctx, ev, &o, &owner);
  }
  let Some(original) = str_of(&o, "tick").map(str::to_string) else { return Ok(()) };
  let tick = lower_ticker(&original);
  if tick.contains('\0') || original.contains('\0') || !ticker_ok(&original, &tick) {
    return Ok(());
  }
  if p == "brc20-module" {
    return withdraw_inscribe(ctx, ev, &o, op, &owner, tick, original);
  }
  match op {
    "deploy" => deploy(ctx, ev, &o, &owner, tick, original),
    "mint" => crate::ltc20::mint(ctx, ev, &o, &owner, tick, original),
    "transfer" => crate::ltc20::transfer(ctx, ev, &o, &owner, tick, original),
    _ => Ok(()),
  }
}

/// OPI's deploy with self-mint for 5 bytes and the predeploy proof for 6 bytes (brc20-spec B8-B19)
fn deploy(ctx: &mut Ctx, ev: &Created, o: &Map<String, Value>, owner: &[u8], tick: String, original: String) -> R<()> {
  if get_token(ctx, &tick)?.is_some() {
    return Ok(());
  }
  let Some(dec) = deploy_decimals(o.get("dec")) else { return Ok(()) };
  let Some(mut max) = amount_field(o, "max", dec).filter(|&m| m <= maxu(dec)) else { return Ok(()) };
  let mut lim = match amount_field(o, "lim", dec).filter(|&l| l > 0 && l <= maxu(dec)) {
    Some(l) => l,
    None if !o.contains_key("lim") => max,
    None => return Ok(()),
  };
  let mut self_mint = false;
  if original.len() == 5 {
    if str_of(o, "self_mint") != Some("true") {
      return Ok(());
    }
    self_mint = true;
  } else if original.len() == 6 {
    let Some(salt) = str_of(o, "salt") else { return Ok(()) };
    let Some(parent) = ev.parent.as_deref() else { return Ok(()) };
    let Some(pre) = ctx.db.get_json::<Predeploy>(ctx.w, &key_predeploy(parent))? else { return Ok(()) };
    if pre.height + PREDEPLOY_DELAY > ctx.h {
      return Ok(());
    }
    let Some(salt) = hex_decode(salt) else { return Ok(()) };
    let Some(pk) = hex_decode(&pre.pkscript) else { return Ok(()) };
    let inner = hex(&sha256(&[original.as_bytes(), &salt, &pk].concat()));
    let outer = hex(&sha256(&hex_decode(&inner).unwrap_or_default()));
    if pre.hash != outer {
      return Ok(());
    }
    self_mint = str_of(o, "self_mint") == Some("true");
  }
  if self_mint && max == 0 {
    max = maxu(dec);
    if lim == 0 {
      lim = maxu(dec);
    }
  }
  if max == 0 {
    return Ok(());
  }
  let row = format!("deploy-inscribe;{};{};{tick};{original};{};{dec};{};{self_mint}", ev.insc.id, hex(owner), dotted(max, dec), dotted(lim, dec));
  let event = json!({"event_type": "deploy-inscribe", "inscription_id": ev.insc.id, "deployer_pkScript": hex(owner),
    "deployer_wallet": wallet(owner), "tick": tick, "original_tick": original, "max_supply": scaled(max, dec),
    "decimals": dec.to_string(), "limit_per_mint": scaled(lim, dec), "is_self_mint": self_mint.to_string()});
  let idx = ctx.emit(P, row, &event, ev.insc.seq)?;
  let t = Token {
    ticker: tick,
    original,
    deployment: ev.insc.id.clone(),
    deploy_height: ctx.h,
    deploy_event: idx,
    dec,
    max,
    lim,
    minted: 0,
    burned: 0,
    unattributed: 0,
    holders: 0,
    self_mint,
    transactions: 1,
    mint_start: None,
    mint_end: None,
  };
  put_token(ctx, &t)?;
  note_reveal(ctx, ev)?;
  let data = json!({"operation": "deploy", "ticker": t.ticker, "payload": payload(o), "valid": true});
  activity(ctx, &t, (&ev.txid, &ev.insc.id, "deploy"), max, false, vec![participant(owner, &["actor"], 0, 0)], data)
}

/// hex::decode as OPI uses it: even length, either case
fn hex_decode(s: &str) -> Option<Vec<u8>> {
  if s.len() % 2 != 0 || !s.is_ascii() {
    return None;
  }
  unhex(&s.to_ascii_lowercase())
}

/// A predeploy (brc20-spec B18, B20): "hash" a JSON string, the predeployer the creation's script
fn predeploy(ctx: &mut Ctx, ev: &Created, o: &Map<String, Value>, owner: &[u8]) -> R<()> {
  let Some(hash) = str_of(o, "hash") else { return Ok(()) };
  let pre = Predeploy { pkscript: hex(owner), hash: hash.to_string(), height: ctx.h };
  let row = format!("predeploy-inscribe;{};{};{};{}", ev.insc.id, pre.pkscript, pre.hash, pre.height);
  let event = json!({"event_type": "predeploy-inscribe", "inscription_id": ev.insc.id, "predeployer_pkScript": pre.pkscript,
    "predeployer_wallet": wallet(owner), "hash": pre.hash, "block_height": pre.height.to_string()});
  ctx.emit(P, row, &event, ev.insc.seq)?;
  ctx.db.put_json(ctx.w, &key_predeploy(&ev.insc.id), &pre)
}

/// A brc20-prog creation (brc20-spec P1, P2): exactly one of "d" / "b" as a string
fn prog_inscribe(ctx: &mut Ctx, ev: &Created, o: &Map<String, Value>, op: &str, owner: &[u8]) -> R<()> {
  let (d, b) = (str_of(o, "d").map(str::to_string), str_of(o, "b").map(str::to_string));
  if d.is_some() == b.is_some() {
    return Ok(());
  }
  let src = hex(owner);
  let (kind, row, extra) = match op {
    "deploy" | "d" => (ProgKind::Deploy, format!("brc20prog-deploy-inscribe;{};{src};{};{}", ev.insc.id, d.clone().unwrap_or_default(), b.clone().unwrap_or_default()), json!({})),
    "call" | "c" => {
      if !o.contains_key("c") && !o.contains_key("i") {
        return Ok(());
      }
      let (c, i) = (str_of(o, "c").unwrap_or("").to_string(), str_of(o, "i").unwrap_or("").to_string());
      let row = format!("brc20prog-call-inscribe;{};{src};{c};{i};{};{}", ev.insc.id, d.clone().unwrap_or_default(), b.clone().unwrap_or_default());
      let extra = json!({"contract_address": c, "contract_inscription_id": i});
      let kind = ProgKind::Call {
        contract: c,
        inscription: i,
        has_c: o.contains_key("c"),
        has_i: o.contains_key("i"),
        c_str: str_of(o, "c").map(str::to_string),
        i_str: str_of(o, "i").map(str::to_string),
      };
      (kind, row, extra)
    }
    "transact" | "t" => (ProgKind::Transact, format!("brc20prog-transact-inscribe;{};{src};{};{}", ev.insc.id, d.clone().unwrap_or_default(), b.clone().unwrap_or_default()), json!({})),
    _ => return Ok(()),
  };
  let name = row.split(';').next().unwrap_or("").to_string();
  let mut event = json!({"event_type": name, "inscription_id": ev.insc.id, "source_pkScript": src, "source_wallet": wallet(owner),
    "data": d, "base64_data": b});
  if let (Value::Object(e), Value::Object(x)) = (&mut event, extra) {
    e.extend(x);
  }
  ctx.emit(P, row, &event, ev.insc.seq)?;
  let note = ProgNote { kind, source: src, data: d, base64: b, byte_len: ev.byte_len, used: false };
  ctx.db.put_json(ctx.w, &key_prog(ev.insc.seq), &note)?;
  ctx.track(&ev.insc)
}

/// A brc20-module withdraw creation (brc20-spec P4): token deployed, amount valid and not 0; no balance check
fn withdraw_inscribe(ctx: &mut Ctx, ev: &Created, o: &Map<String, Value>, op: &str, owner: &[u8], tick: String, original: String) -> R<()> {
  let Some(t) = get_token(ctx, &tick)? else { return Ok(()) };
  if op != "withdraw" {
    return Ok(());
  }
  let Some(amt) = str_of(o, "amt").and_then(|s| decimal(s, t.dec)).filter(|&a| a > 0 && a <= maxu(t.dec)) else { return Ok(()) };
  let src = hex(owner);
  let row = format!("brc20prog-withdraw-inscribe;{};{src};{tick};{original};{}", ev.insc.id, dotted(amt, t.dec));
  let event = json!({"event_type": "brc20prog-withdraw-inscribe", "inscription_id": ev.insc.id, "source_pkScript": src,
    "source_wallet": wallet(owner), "tick": tick, "original_tick": original, "amount": scaled(amt, t.dec)});
  ctx.emit(P, row, &event, ev.insc.seq)?;
  let note = ProgNote { kind: ProgKind::Withdraw { ticker: tick, original, amount: amt, dec: t.dec }, source: src, data: None, base64: None, byte_len: ev.byte_len, used: false };
  ctx.db.put_json(ctx.w, &key_prog(ev.insc.seq), &note)?;
  ctx.track(&ev.insc)
}

/// The first event of a BRC2.0 inscription (brc20-spec P3, P5, X1); true when it was one (handled here)
pub fn moved(ctx: &mut Ctx, ev: &Moved) -> R<bool> {
  let seq = ev.before.seq;
  let Some(mut note) = ctx.db.get_json::<ProgNote>(ctx.w, &key_prog(seq))? else { return Ok(false) };
  if note.used {
    return Ok(true);
  }
  // only the first move counts (OPI feeds the first transfer only)
  note.used = true;
  ctx.db.put_json(ctx.w, &key_prog(seq), &note)?;
  let id = ev.before.id.clone();
  // a fee spend has no spent script (OPI: refund to the source)
  let spent: Option<String> = if ev.fee || ev.destination.is_none() { None } else { ev.destination.as_deref().map(hex) };
  match note.kind.clone() {
    ProgKind::Withdraw { ticker, original, amount, dec } => withdraw_moved(ctx, ev, &note, &id, spent, &ticker, &original, amount, dec)?,
    kind => {
      if spent.as_deref() != Some(MODULE_SCRIPT) {
        return Ok(true);
      }
      let (d, b, len, txid) = (note.data.clone().unwrap_or_default(), note.base64.clone().unwrap_or_default(), note.byte_len, ev.txid.clone());
      let src = note.source.clone();
      let swallet = unhex(&src).map(|s| wallet(&s)).unwrap_or_default();
      let (row, event) = match &kind {
        ProgKind::Deploy => (
          format!("brc20prog-deploy-transfer;{id};{src};{MODULE_SCRIPT};{d};{b};{len};{txid}"),
          json!({"event_type": "brc20prog-deploy-transfer"}),
        ),
        ProgKind::Call { contract, inscription, .. } => (
          format!("brc20prog-call-transfer;{id};{src};{MODULE_SCRIPT};{contract};{inscription};{d};{b};{len};{txid}"),
          json!({"event_type": "brc20prog-call-transfer", "contract_address": contract, "contract_inscription_id": inscription}),
        ),
        _ => (format!("brc20prog-transact-transfer;{id};{src};{MODULE_SCRIPT};{d};{b};{len};{txid}"), json!({"event_type": "brc20prog-transact-transfer"})),
      };
      let mut event = event;
      if let Value::Object(e) = &mut event {
        e.extend(
          json!({"inscription_id": id, "source_pkScript": src, "source_wallet": swallet, "spent_pkScript": MODULE_SCRIPT,
            "data": note.data, "base64_data": note.base64, "byte_len": len, "btc_txId": txid})
          .as_object()
          .cloned()
          .unwrap_or_default(),
        );
      }
      ctx.emit(P, row, &event, seq)?;
      let (p, blk) = prog(ctx)?;
      let n = match &kind {
        ProgKind::Deploy => p.deploy(&src, note.data.as_deref(), note.base64.as_deref(), &blk, ctx.tx_idx, &id, len, &txid).map(|_| 1)?,
        ProgKind::Call { c_str, i_str, .. } => {
          p.call(&src, c_str.as_deref(), i_str.as_deref(), note.data.as_deref(), note.base64.as_deref(), &blk, ctx.tx_idx, &id, len, &txid).map(|_| 1)?
        }
        _ => p.transact(note.data.as_deref(), note.base64.as_deref(), &blk, ctx.tx_idx, &id, len, &txid)?,
      };
      ctx.tx_idx += n;
    }
  }
  Ok(true)
}

/// OPI brc20_prog_withdraw_transfer: the row always; onto an OP_RETURN script nothing else; otherwise the EVM decides,
/// and only when it took the withdraw the module script pays the target (spent script, or the source for a fee spend)
#[allow(clippy::too_many_arguments)]
fn withdraw_moved(ctx: &mut Ctx, ev: &Moved, note: &ProgNote, id: &str, spent: Option<String>, ticker: &str, original: &str, amount: u128, dec: u8) -> R<()> {
  let row = format!("brc20prog-withdraw-transfer;{id};{};{};{ticker};{original};{}", note.source, spent.clone().unwrap_or_default(), dotted(amount, dec));
  let swallet = unhex(&note.source).map(|s| wallet(&s)).unwrap_or_default();
  let event = json!({"event_type": "brc20prog-withdraw-transfer", "inscription_id": id, "source_pkScript": note.source,
    "source_wallet": swallet, "spent_pkScript": spent, "spent_wallet": spent.as_deref().and_then(unhex).map(|s| wallet(&s)),
    "tick": ticker, "original_tick": original, "amount": scaled(amount, dec)});
  ctx.emit(P, row, &event, ev.before.seq)?;
  if spent.as_deref().is_some_and(|s| s.starts_with("6a")) {
    return Ok(());
  }
  let (p, blk) = prog(ctx)?;
  let ok = p.withdraw(&note.source, ticker, scaled_u128(amount, dec), &blk, ctx.tx_idx, id)?;
  ctx.tx_idx += 1;
  if !ok {
    return Ok(());
  }
  let mut t = get_token(ctx, ticker)?.ok_or_else(|| format!("brc20: token {ticker} of a withdraw missing"))?;
  let module = unhex(MODULE_SCRIPT).unwrap_or_default();
  let target = unhex(spent.as_deref().unwrap_or(&note.source)).ok_or("brc20: withdraw target unreadable")?;
  let a = amount as i128;
  change(ctx, &mut t, &module, -a, 0)?;
  change(ctx, &mut t, &target, a, 0)?;
  t.transactions += 1;
  put_token(ctx, &t)?;
  let parts = vec![participant(&module, &["sender"], -a, 0), participant(&target, &["receiver"], a, 0)];
  let data = json!({"ticker": ticker, "amount": amount.to_string(), "receiver": hex(&target)});
  activity(ctx, &t, (&ev.txid, id, "withdraw"), amount, ev.fee, parts, data)
}

/// A BRC-20 transfer settled onto the module script: the tokens into the EVM for the sender (OPI brc20_deposit)
pub fn deposit(ctx: &mut Ctx, sender: &str, ticker: &str, amount18: u128, id: &str) -> R<()> {
  let (p, blk) = prog(ctx)?;
  p.deposit(sender, ticker, amount18, &blk, ctx.tx_idx, id)?;
  ctx.tx_idx += 1;
  Ok(())
}

/// BRC2.0 token contract -> ticker (its name())
pub fn key_prog_contract(contract: &str) -> Vec<u8> {
  k(&[b"tC", contract.as_bytes()])
}
/// A wallet's BRC2.0 balance: wallet (42 bytes) then ticker
pub fn key_prog_balance(wallet: &str, ticker: &str) -> Vec<u8> {
  k(&[b"tM", wallet.as_bytes(), ticker.as_bytes()])
}
/// The same by ticker (holders): ticker length, ticker, wallet
pub fn key_prog_holder(ticker: &str, wallet: &str) -> Vec<u8> {
  k(&[b"tL", &be32(ticker.len() as u32), ticker.as_bytes(), wallet.as_bytes()])
}
pub fn key_trace(h: u32) -> Vec<u8> {
  k(&[b"tE", &be32(h)])
}

/// A block's EVM trace hashes (OPI brc20_cumulative_event_hashes block_trace_hash, cumulative_trace_hash)
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
pub struct Trace {
  pub block: String,
  pub cumulative: String,
}

fn prog_balance(ctx: &Ctx, wallet: &str, ticker: &str) -> R<u128> {
  Ok(ctx.db.get(ctx.w, &key_prog_balance(wallet, ticker))?.and_then(|v| String::from_utf8(v).ok()).and_then(|s| s.parse().ok()).unwrap_or(0))
}

fn set_prog_balance(ctx: &mut Ctx, wallet: &str, ticker: &str, v: u128) -> R<()> {
  let (a, b) = (key_prog_balance(wallet, ticker), key_prog_holder(ticker, wallet));
  if v == 0 {
    ctx.db.del(ctx.w, &a)?;
    ctx.db.del(ctx.w, &b)
  } else {
    ctx.db.put(ctx.w, &a, v.to_string().as_bytes())?;
    ctx.db.put(ctx.w, &b, v.to_string().as_bytes())
  }
}

/// After the block's finalise: OPI's trace hash record and BRC2.0 balances (prog_balances.rs apply) of the EVM block
/// OPI reads (`opi_read_block`)
pub fn block_end(ctx: &mut Ctx, p: &dyn Prog) -> R<()> {
  let h = ctx.h;
  let (block, events) = p.block_extras(crate::prog::opi_read_block(h))?;
  let prev = match h.checked_sub(1) {
    Some(ph) => ctx.db.get_json::<Trace>(ctx.w, &key_trace(ph))?.map(|t| t.cumulative),
    None => None,
  };
  // brc20_database.rs set_block_hashes: an empty block trace hash gives an empty cumulative one
  let cumulative = if block.is_empty() { String::new() } else { hex(&sha256(format!("{}{block}", prev.unwrap_or_default()).as_bytes())) };
  ctx.db.put_json(ctx.w, &key_trace(h), &Trace { block, cumulative })?;
  for ev in events {
    match ev {
      ProgEvent::Created { ticker, contract } => {
        // a contract registered twice keeps its first ticker
        if ctx.db.get(ctx.w, &key_prog_contract(&contract))?.is_none() {
          ctx.db.put(ctx.w, &key_prog_contract(&contract), ticker.as_bytes())?;
        }
      }
      ProgEvent::Transfer { contract, transfer } => {
        let Some(ticker) = ctx.db.get(ctx.w, &key_prog_contract(&contract))?.map(|v| String::from_utf8_lossy(&v).into_owned()) else { continue };
        let (from, to, amount) = transfer.map_err(|e| format!("brc20prog: {contract} ({ticker}): {e}"))?;
        if amount == 0 {
          continue;
        }
        if from != ZERO_ADDRESS {
          let v = prog_balance(ctx, &from, &ticker)?.checked_sub(amount).ok_or_else(|| format!("brc20prog: {ticker}: {from} has less than {amount}"))?;
          set_prog_balance(ctx, &from, &ticker, v)?;
        }
        if from == ZERO_ADDRESS || to != ZERO_ADDRESS {
          let v = prog_balance(ctx, &to, &ticker)?.checked_add(amount).ok_or_else(|| format!("brc20prog: {ticker}: {to} overflows"))?;
          set_prog_balance(ctx, &to, &ticker, v)?;
        }
      }
    }
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn tickers() {
    assert!(ticker_ok("ordi", "ordi"));
    assert!(ticker_ok("pizza", "pizza"));
    assert!(ticker_ok("ab-c12", "ab-c12"));
    assert!(!ticker_ok("ab_c12", "ab_c12"));
    assert!(!ticker_ok("abc", "abc"));
    assert!(!ticker_ok("abcdefg", "abcdefg"));
    // brc20-spec X11: the Kelvin sign is 3 bytes, lowercases to ASCII k
    let k6 = "\u{212A}abc";
    assert_eq!(k6.len(), 6);
    assert_eq!(lower_ticker(k6), "kabc");
    assert!(ticker_ok(k6, &lower_ticker(k6)));
  }

  #[test]
  fn predeploy_hash_formula() {
    // hex(sha256(bytes(hex(sha256(ticker || salt || pkscript)))))
    let inner = hex(&sha256(&[b"abcdef".as_slice(), &[1, 2], &[0x51, 0x20]].concat()));
    let outer = hex(&sha256(&unhex(&inner).unwrap()));
    assert_eq!(outer.len(), 64);
    assert_eq!(hex_decode("0A0b"), Some(vec![10, 11]));
    assert_eq!(hex_decode("abc"), None);
    assert_eq!(hex_decode(""), Some(vec![]));
  }
}
