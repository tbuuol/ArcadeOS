//! One block: the Ordinals movement log of the block mapped to the reference's events (spec 1.2), the transfer ids
//! (spec 1.3), the event order (spec 2) and the per-block event hashes (spec 7.1).

use crate::addr::{hex, is_boundary, is_unspendable};
use crate::hash::{cumulative, rows_hash, rows_hash_trimmed};
use crate::prog::{BlockInfo, Prog};
use crate::store::{be32, k, key_flag, key_ignored, key_tracked, BlockHash, Db, Insc, Loc, Plugin, R, PLUGINS};
use crate::{ltc20, maps, names, Config};
use arcade_chain::Block;
use chaind_ord::index::entry::{key as ordkey, InscriptionEntry, Move, MoveKind, VOUT_NULL, VOUT_UNBOUND};
use chaind_ord::index::store::Store as OrdStore;
use chaind_ord::inscriptions::inscription_id::txid_hex;
use chaind_ord::inscriptions::{InscriptionId, ParsedEnvelope, RawEnvelope};
use chaind_ord::Charm;
use chaind_core::kv::RwTxn;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};

/// What a plugin emitted in this block so far
#[derive(Default)]
pub struct Out {
  pub rows: Vec<String>,
  pub activity: u32,
}

/// The state of one block while it is processed
pub struct Ctx<'a, 't> {
  pub db: &'a Db,
  pub w: &'a mut RwTxn<'t>,
  pub cfg: &'a Config,
  pub h: u32,
  /// Bitcoin with BRC2.0: the EVM, this block, the EVM transactions of the block so far
  pub prog: Option<&'a dyn Prog>,
  pub block: Option<BlockInfo>,
  pub tx_idx: u64,
  out: [Out; 3],
}

fn slot(p: Plugin) -> usize {
  match p {
    Plugin::Litemaps => 0,
    Plugin::Ltc20 => 1,
    Plugin::Names => 2,
  }
}

impl<'a, 't> Ctx<'a, 't> {
  pub fn new(db: &'a Db, w: &'a mut RwTxn<'t>, cfg: &'a Config, h: u32) -> Self {
    Ctx { db, w, cfg, h, prog: None, block: None, tx_idx: 0, out: Default::default() }
  }

  /// An accepted protocol event: its row (for the hash), its JSON (per block and per inscription); returns its index
  pub fn emit(&mut self, p: Plugin, row: String, event: &Value, seq: u32) -> R<u32> {
    let idx = self.out[slot(p)].rows.len() as u32;
    self.out[slot(p)].rows.push(row);
    let (db, h) = (self.db, self.h);
    db.put_json(self.w, &p.key_event(h, idx), event)?;
    db.put(self.w, &p.key_ins_event(seq, h, idx), &[])?;
    Ok(idx)
  }

  /// Next activity index of a plugin in this block
  pub fn activity_index(&self, p: Plugin) -> u32 {
    self.out[slot(p)].activity
  }

  /// An activity entry (spec 6.6): stored per block and per participant script (and per ticker for ltc20)
  pub fn activity(&mut self, p: Plugin, mut entry: Value, scripts: &[Vec<u8>], ticker: Option<&str>) -> R<()> {
    let idx = self.out[slot(p)].activity;
    self.out[slot(p)].activity += 1;
    let (db, h) = (self.db, self.h);
    entry["event_id"] = json!(format!("{}:{h}:{idx}", p.id()));
    entry["height"] = json!(h);
    db.put_json(self.w, &p.key_activity(h, idx), &entry)?;
    let mut seen = HashSet::new();
    for s in scripts {
      if seen.insert(s.clone()) {
        db.put(self.w, &p.key_activity_by(s, h, idx), &[])?;
      }
    }
    if let Some(t) = ticker {
      db.put(self.w, &k(&[b"tY", t.as_bytes(), &[0], &be32(h), &be32(idx)]), &[])?;
    }
    Ok(())
  }

  /// The block's hash records (spec 7.1), from the start height on
  fn finish(self) -> R<()> {
    if self.h < self.cfg.start {
      return Ok(());
    }
    for p in PLUGINS {
      let rows = &self.out[slot(p)].rows;
      // BRC-20 (Bitcoin): OPI trims every trailing '|' of the block string (brc20-spec X10, H1)
      let block = if p == Plugin::Ltc20 && self.cfg.chain == crate::Chain::Bitcoin { rows_hash_trimmed(rows) } else { rows_hash(rows) };
      let cum = if self.h == self.cfg.start {
        block.clone()
      } else {
        let prev = self.db.get(self.w, &p.key_hash(self.h - 1))?.and_then(|v| BlockHash::load(&v));
        let prev = prev.ok_or_else(|| format!("protocols: no hash record for block {}", self.h - 1))?;
        cumulative(&prev.cumulative, &block)
      };
      self.db.put(self.w, &p.key_hash(self.h), &BlockHash { block, cumulative: cum, count: rows.len() as u32 }.store())?;
    }
    Ok(())
  }

  pub fn tracked(&self, seq: u32) -> R<Option<Insc>> {
    self.db.get_json(self.w, &key_tracked(seq))
  }

  /// Track an inscription from now on (transfer reservation, name or map registration)
  pub fn track(&mut self, insc: &Insc) -> R<()> {
    self.db.put_json(self.w, &key_tracked(insc.seq), insc)
  }
}

/// A created event (spec 1.1, 1.2): a new inscription where it landed
pub struct Created {
  pub insc: Insc,
  /// the script of the output it landed in (also for burned/untrackable); none for lost and unbound
  pub destination: Option<Vec<u8>>,
  pub sent_as_fee: bool,
  pub unbound: bool,
  /// the event's transaction (display hex): the reveal
  pub txid: String,
  pub content_type: Option<Vec<u8>>,
  pub body: Option<Vec<u8>>,
  /// the accepted protocol parent (spec 1.1.3, D6); on Bitcoin ord's first parent (brc20-spec B10, E5)
  pub parent: Option<String>,
  /// length of the raw body in bytes (BRC2.0 rows)
  pub byte_len: u64,
}

impl Created {
  pub fn cursed(&self) -> bool {
    self.insc.number < 0
  }

  /// owner if the location is an output, else the destination (spec 3.1 step 7)
  pub fn owner_or_destination(&self) -> Option<Vec<u8>> {
    self.insc.owner_bytes().or_else(|| self.destination.clone())
  }
}

/// A later event of a tracked inscription: a landing (move) or, for LTC-20 only, the fee spend
pub struct Moved {
  pub before: Insc,
  pub after: Insc,
  pub destination: Option<Vec<u8>>,
  /// the fee event at the spending transaction (location unchanged)
  pub fee: bool,
  pub sent_as_fee: bool,
  pub txid: String,
  /// the transfer id ("height:n") of this item, if it has one (spec 1.3)
  pub using: Option<String>,
}

/// Where a log entry landed
#[derive(Clone)]
struct Landing {
  loc: Loc,
  owner: Option<Vec<u8>>,
  destination: Option<Vec<u8>>,
}

/// What a Created entry needs from the reveal
struct NewInfo {
  entry: InscriptionEntry,
  id: InscriptionId,
  content_type: Option<Vec<u8>>,
  body: Option<Vec<u8>>,
  parent_raw: Option<Vec<u8>>,
  unbound: bool,
  textual: bool,
}

/// The reference's "protocol parent" (spec 1.1.3): 32 to 36 bytes, txid in internal order, the 0..4 rest bytes put
/// first into a 4-byte buffer and read big-endian; 33..35 bytes ending in 0 = none
pub fn protocol_parent(v: &[u8]) -> Option<InscriptionId> {
  if !(32..=36).contains(&v.len()) {
    return None;
  }
  let rest = &v[32..];
  if (1..=3).contains(&rest.len()) && rest.last() == Some(&0) {
    return None;
  }
  let mut b = [0u8; 4];
  b[..rest.len()].copy_from_slice(rest);
  Some(InscriptionId { txid: v[..32].try_into().unwrap(), index: u32::from_be_bytes(b) })
}

/// Content type before the first ';' is exactly text/plain or application/json (spec 3.1 step 2, 4.1)
pub fn text_or_json(content_type: Option<&[u8]>) -> bool {
  let Some(ct) = content_type.and_then(|c| std::str::from_utf8(c).ok()) else { return false };
  let main = ct.split(';').next().unwrap_or("");
  main == "text/plain" || main == "application/json"
}

/// The movement log of a block (in ord's order)
pub fn log_of(ord: &OrdStore, w: &RwTxn, h: u32) -> R<Vec<Move>> {
  let pre = &ordkey::moved(h, 0)[..5];
  ord.prefix(w, pre)?.into_iter().map(|(_, v)| Move::load(&v).ok_or_else(|| format!("protocols: log entry of block {h} unreadable"))).collect()
}

/// Is tag 2 there more than once while nothing else makes it unbound (difference D1)?
fn duplicate_pointer_only(raw: &[Vec<u8>]) -> bool {
  let end = raw.iter().enumerate().position(|(i, f)| i % 2 == 0 && f.is_empty()).unwrap_or(raw.len());
  let mut pointers = 0;
  let mut other_even = false;
  for pair in raw[..end].chunks(2) {
    if pair.len() != 2 {
      continue;
    }
    let tag = pair[0].as_slice();
    if tag == [2] {
      pointers += 1;
    } else if ![[1u8], [3], [5], [7], [9], [11], [13]].iter().any(|t| tag == t) && tag.first().is_some_and(|b| b % 2 == 0) {
      other_even = true;
    }
  }
  pointers >= 2 && !other_even
}

fn log(msg: &str) {
  chaind_core::log::log("protocols", msg);
}

/// What a Bitcoin block needs besides its movement log
pub struct Extra<'a> {
  /// the EVM (BRC2.0); with it every block from the start height is finalised
  pub prog: Option<&'a dyn Prog>,
  /// time and hash of the block (needed with `prog`)
  pub info: Option<BlockInfo>,
  /// the txid (display hex) at (height, position) of the current chain, for ord's parents in earlier blocks
  pub txid_at: Option<&'a dyn Fn(u32, u32) -> R<String>>,
}

impl Extra<'_> {
  pub fn none() -> Extra<'static> {
    Extra { prog: None, info: None, txid_at: None }
  }
}

/// Process block `h` (the ord sink has already written its movement log in this transaction)
#[allow(clippy::too_many_arguments)]
pub fn process_block(db: &Db, ord: &OrdStore, w: &mut RwTxn, cfg: &Config, block: Option<&Block>, h: u32, moves: &[Move], extra: &Extra) -> R<()> {
  let mut ctx = Ctx::new(db, w, cfg, h);
  ctx.prog = extra.prog;
  ctx.block = extra.info.clone();
  if h >= cfg.start && !moves.is_empty() {
    let block = block.ok_or_else(|| format!("protocols: block {h} needed"))?;
    Block_::new(block, ord, h, cfg, extra.txid_at)?.run(&mut ctx, moves)?;
  }
  if let (Some(p), true) = (extra.prog, h >= cfg.start) {
    let info = extra.info.as_ref().ok_or_else(|| format!("protocols: block {h}: time and hash for the EVM missing"))?;
    p.finalise(info, ctx.tx_idx)?;
    crate::brc20::block_end(&mut ctx, p)?;
  }
  ctx.finish()
}

struct Block_<'b> {
  block: &'b Block,
  ord: &'b OrdStore,
  h: u32,
  cfg: &'b Config,
  envelopes: HashMap<u32, (Vec<ParsedEnvelope>, Vec<RawEnvelope>)>,
  txid_at: Option<&'b dyn Fn(u32, u32) -> R<String>>,
}

impl<'b> Block_<'b> {
  fn new(block: &'b Block, ord: &'b OrdStore, h: u32, cfg: &'b Config, txid_at: Option<&'b dyn Fn(u32, u32) -> R<String>>) -> R<Self> {
    Ok(Block_ { block, ord, h, cfg, envelopes: HashMap::new(), txid_at })
  }

  /// Bitcoin: ord's first (validated) parent of an inscription, as an inscription id
  fn ord_parent(&self, w: &RwTxn, entry: &InscriptionEntry) -> R<Option<String>> {
    let Some(&pseq) = entry.parents.first() else { return Ok(None) };
    let v = self.ord.get(w, &ordkey::entry(pseq))?.ok_or_else(|| format!("protocols: parent {pseq} missing"))?;
    let pe = InscriptionEntry::load(&v).ok_or_else(|| format!("protocols: parent {pseq} unreadable"))?;
    let txid = if pe.height == self.h {
      self.txid(pe.tx)?
    } else {
      let f = self.txid_at.ok_or("protocols: no txid lookup for parents")?;
      f(pe.height, pe.tx)?
    };
    Ok(Some(format!("{txid}i{}", pe.index)))
  }

  fn txid(&self, pos: u32) -> R<String> {
    Ok(txid_hex(&self.block.txs.get(pos as usize).ok_or_else(|| format!("protocols: block {} has no tx {pos}", self.h))?.txid.0))
  }

  fn script(&self, pos: u32, vout: u32) -> R<&'b [u8]> {
    let tx = self.block.txs.get(pos as usize).ok_or_else(|| format!("protocols: block {} has no tx {pos}", self.h))?;
    Ok(&tx.outputs.get(vout as usize).ok_or_else(|| format!("protocols: tx {pos} of block {} has no output {vout}", self.h))?.script_pubkey)
  }

  /// Location rules 1.1.4 for a landing in output `vout` of tx `pos` (or lost)
  fn landing(&self, pos: u32, vout: u32, offset: u64) -> R<Landing> {
    if vout == VOUT_NULL {
      return Ok(Landing { loc: Loc::Lost, owner: None, destination: None });
    }
    let script = self.script(pos, vout)?;
    let d = Some(script.to_vec());
    Ok(if is_unspendable(script) {
      Landing { loc: Loc::Burned, owner: None, destination: d }
    } else if is_boundary(script) {
      Landing { loc: Loc::Untrackable, owner: None, destination: d }
    } else {
      Landing { loc: Loc::Output { txid: self.txid(pos)?, vout, offset }, owner: d.clone(), destination: d }
    })
  }

  fn envelopes(&mut self, pos: u32) -> R<&(Vec<ParsedEnvelope>, Vec<RawEnvelope>)> {
    if !self.envelopes.contains_key(&pos) {
      let tx = self.block.txs.get(pos as usize).ok_or_else(|| format!("protocols: block {} has no tx {pos}", self.h))?;
      let witnesses: Vec<&[Vec<u8>]> = tx.inputs.iter().map(|i| i.witness.as_slice()).collect();
      let parsed = ParsedEnvelope::from_witnesses(&witnesses);
      let raw = RawEnvelope::from_witnesses(&witnesses);
      self.envelopes.insert(pos, (parsed, raw));
    }
    Ok(&self.envelopes[&pos])
  }

  /// The reveal of a new inscription; with D1 its landing as the reference computes it, if it can be computed
  fn new_info(&mut self, w: &RwTxn, m: &Move) -> R<(NewInfo, Option<Landing>)> {
    let v = self.ord.get(w, &ordkey::entry(m.seq))?.ok_or_else(|| format!("protocols: inscription {} missing", m.seq))?;
    let entry = InscriptionEntry::load(&v).ok_or_else(|| format!("protocols: inscription {} unreadable", m.seq))?;
    if entry.height != self.h {
      return Err(format!("protocols: inscription {} created in block {} is logged in {}", m.seq, entry.height, self.h));
    }
    let txid = self.block.txs.get(entry.tx as usize).ok_or("protocols: reveal tx missing")?.txid.0;
    let id = InscriptionId { txid, index: entry.index };
    let h = self.h;
    let (parsed, raw) = self.envelopes(entry.tx)?;
    let env = parsed.get(entry.index as usize).ok_or_else(|| format!("protocols: envelope {} of {} missing", entry.index, txid_hex(&txid)))?.clone();
    let raw = raw.get(entry.index as usize).map(|r| r.payload.clone()).unwrap_or_default();
    let mut unbound = m.vout == VOUT_UNBOUND;
    let mut d1 = None;
    // D1 is the Litecoin reference's; on Bitcoin OPI follows ord (unbound, brc20-spec E1)
    if unbound && self.cfg.chain == crate::Chain::Litecoin && duplicate_pointer_only(&raw) {
      // D1: ord made it unbound for the extra pointer value; the reference keeps it bound
      let tx = &self.block.txs[entry.tx as usize];
      let total: u64 = tx.outputs.iter().map(|o| o.value).sum();
      let target = env.payload.pointer().filter(|&p| p < total).or((env.input == 0).then_some(0));
      let mut start = 0;
      let mut landed = None;
      if let (Some(t), true) = (target, m.pos != 0) {
        for (vout, o) in tx.outputs.iter().enumerate() {
          if t >= start && t < start + o.value {
            landed = Some((vout as u32, t - start));
            break;
          }
          start += o.value;
        }
      }
      match landed {
        Some((vout, offset)) => {
          log(&format!(
            "D1 (duplicate pointer tag) at {}i{} in block {h}: bound as the reference, landing {vout}:{offset}; later moves cannot be followed",
            txid_hex(&txid),
            entry.index
          ));
          d1 = Some(self.landing(entry.tx, vout, offset)?);
          unbound = false;
        }
        None => log(&format!(
          "D1 (duplicate pointer tag) at {}i{} in block {h}: landing needs input values, left unbound",
          txid_hex(&txid),
          entry.index
        )),
      }
    }
    let content_type = env.payload.content_type.clone();
    let body = env.payload.body.clone();
    let textual = !unbound
      && (text_or_json(content_type.as_deref()) || body.as_deref().is_some_and(|b| crate::json::strict(b).is_some()));
    let parent_raw = env.payload.parents.first().cloned();
    Ok((NewInfo { entry, id, content_type, body, parent_raw, unbound, textual }, d1))
  }

  fn run(mut self, ctx: &mut Ctx, moves: &[Move]) -> R<()> {
    let h = self.h;
    // pass 1: landings, new inscriptions, which entries the reference does not see (D2: not followed after landing on
    // an MWEB boundary script)
    let mut ignored: HashMap<u32, bool> = HashMap::new();
    let mut skip = vec![false; moves.len()];
    let mut landings: Vec<Option<Landing>> = vec![None; moves.len()];
    let mut news: Vec<Option<NewInfo>> = (0..moves.len()).map(|_| None).collect();
    let mut fee_pos: HashMap<u32, u32> = HashMap::new();
    for (i, m) in moves.iter().enumerate() {
      let is_ignored = match ignored.get(&m.seq) {
        Some(&x) => x,
        None => {
          let x = ctx.db.has(ctx.w, &key_ignored(m.seq))?;
          ignored.insert(m.seq, x);
          x
        }
      };
      if m.kind != MoveKind::Created && is_ignored {
        skip[i] = true;
        continue;
      }
      match m.kind {
        MoveKind::Created => {
          let (info, d1) = self.new_info(ctx.w, m)?;
          landings[i] = Some(match d1 {
            Some(l) => {
              ctx.db.put(ctx.w, &key_ignored(m.seq), &[2])?;
              ignored.insert(m.seq, true);
              l
            }
            None if m.vout == VOUT_UNBOUND => Landing { loc: Loc::Unbound, owner: None, destination: None },
            None => self.landing(m.pos, m.vout, m.offset)?,
          });
          news[i] = Some(info);
        }
        MoveKind::Moved => landings[i] = Some(self.landing(m.pos, m.vout, m.offset)?),
        MoveKind::Fee => {
          fee_pos.insert(m.seq, m.pos);
        }
      }
      if let Some(l) = &landings[i] {
        if l.loc == Loc::Untrackable {
          ctx.db.put(ctx.w, &key_ignored(m.seq), &[1])?;
          ignored.insert(m.seq, true);
        }
      }
    }
    // the fee items of each transaction, in the order of their coinbase landings (spec 1.3)
    let mut fee_items: BTreeMap<u32, Vec<u32>> = BTreeMap::new();
    for (i, m) in moves.iter().enumerate() {
      if m.pos != 0 || skip[i] || m.kind == MoveKind::Fee {
        continue;
      }
      let source = match (&news[i], m.kind) {
        (Some(n), _) => n.entry.tx,
        (None, _) => *fee_pos.get(&m.seq).ok_or_else(|| format!("protocols: block {h}: inscription {} lands in the coinbase without a fee entry", m.seq))?,
      };
      fee_items.entry(source).or_default().push(m.seq);
    }

    // pass 2: transfer ids and events, in log order (= the reference's event order)
    let mut counter = 0u32;
    let mut ids: HashMap<u32, String> = HashMap::new();
    let mut next_id = |ids: &mut HashMap<u32, String>, seq: u32| {
      if !ids.contains_key(&seq) {
        counter += 1;
        ids.insert(seq, format!("{h}:{counter}"));
      }
    };
    let mut closed: BTreeMap<u32, bool> = fee_items.keys().map(|&t| (t, false)).collect();
    let close_upto = |closed: &mut BTreeMap<u32, bool>, ids: &mut HashMap<u32, String>, next_id: &mut dyn FnMut(&mut HashMap<u32, String>, u32), upto: u32| {
      for (t, done) in closed.iter_mut() {
        if *t >= upto {
          break;
        }
        if !*done {
          *done = true;
          for &seq in &fee_items[t] {
            next_id(ids, seq);
          }
        }
      }
    };
    for (i, m) in moves.iter().enumerate() {
      if skip[i] {
        continue;
      }
      let upto = match (m.pos, m.kind) {
        (0, _) => u32::MAX,
        (p, MoveKind::Fee) => p + 1,
        (p, _) => p,
      };
      close_upto(&mut closed, &mut ids, &mut next_id, upto);
      match m.kind {
        MoveKind::Created => {
          let info = news[i].take().unwrap();
          let l = landings[i].clone().unwrap();
          if info.textual {
            next_id(&mut ids, m.seq);
            if matches!(l.loc, Loc::Output { .. }) {
              ctx.db.put(ctx.w, &key_flag(m.seq), &[])?;
            }
          }
          let parent = match info.parent_raw.as_deref().and_then(protocol_parent) {
            _ if self.cfg.chain == crate::Chain::Bitcoin => self.ord_parent(ctx.w, &info.entry)?,
            Some(pid) => self.accept_parent(ctx, moves, &skip, pid, info.entry.tx)?,
            None => None,
          };
          let ev = Created {
            insc: Insc {
              id: info.id.to_string(),
              seq: m.seq,
              number: info.entry.inscription_number,
              height: info.entry.height,
              tx: info.entry.tx,
              index: info.entry.index,
              vindicated: Charm::Vindicated.is_set(info.entry.charms),
              owner: l.owner.as_deref().map(hex),
              loc: l.loc,
            },
            destination: l.destination,
            sent_as_fee: m.pos == 0,
            unbound: info.unbound,
            txid: txid_hex(&info.id.txid),
            content_type: info.content_type,
            byte_len: info.body.as_ref().map_or(0, |b| b.len() as u64),
            body: info.body,
            parent,
          };
          maps::created(ctx, &ev)?;
          ltc20::created(ctx, &ev)?;
          names::created(ctx, &ev)?;
        }
        MoveKind::Moved => {
          let l = landings[i].clone().unwrap();
          let flag = key_flag(m.seq);
          if ctx.db.has(ctx.w, &flag)? {
            ctx.db.del(ctx.w, &flag)?;
            next_id(&mut ids, m.seq);
          }
          if let Some(before) = ctx.tracked(m.seq)? {
            let txid = if m.pos == 0 {
              self.txid(*fee_pos.get(&m.seq).ok_or("protocols: coinbase landing without fee entry")?)?
            } else {
              self.txid(m.pos)?
            };
            let after = Insc { owner: l.owner.as_deref().map(hex), loc: l.loc, ..before.clone() };
            ctx.track(&after)?;
            let ev = Moved { before, after, destination: l.destination, fee: false, sent_as_fee: m.pos == 0, txid, using: ids.get(&m.seq).cloned() };
            maps::moved(ctx, &ev)?;
            ltc20::moved(ctx, &ev)?;
            names::moved(ctx, &ev)?;
          }
        }
        MoveKind::Fee => {
          if let Some(before) = ctx.tracked(m.seq)? {
            let ev = Moved {
              after: before.clone(),
              before,
              destination: None,
              fee: true,
              sent_as_fee: true,
              txid: self.txid(m.pos)?,
              using: ids.get(&m.seq).cloned(),
            };
            ltc20::moved(ctx, &ev)?;
          }
        }
      }
    }
    Ok(())
  }

  /// D6: the candidate parent counts when it sat on an input of the reveal (a Moved or Fee entry of it at the
  /// reveal's position in this block; inscriptions of the same transaction do not count)
  fn accept_parent(&self, ctx: &Ctx, moves: &[Move], skip: &[bool], pid: InscriptionId, reveal: u32) -> R<Option<String>> {
    let Some(v) = self.ord.get(ctx.w, &ordkey::id(&pid))? else { return Ok(None) };
    let seq = u32::from_be_bytes(v.as_slice().try_into().map_err(|_| "protocols: sequence number unreadable")?);
    let on_input = moves
      .iter()
      .zip(skip)
      .any(|(m, s)| !s && m.seq == seq && m.pos == reveal && m.pos != 0 && matches!(m.kind, MoveKind::Moved | MoveKind::Fee));
    let _ = self.cfg;
    Ok(on_input.then(|| pid.to_string()))
  }
}
