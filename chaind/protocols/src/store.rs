//! The table of the protocols (one table in the index's database, name = the sink's table name) and its keys.
//!
//! | key | value |
//! |---|---|
//! | `done` | last block processed (u32 BE) |
//! | `K` seq | current state of a tracked inscription (`Insc`, JSON) |
//! | `F` seq | "first spend pending" flag (spec 1.3) |
//! | `X` seq | not followed any more (1 = landed on an MWEB boundary script, D2; 2 = D1 case) |
//! | p `h` height | block event hash, cumulative hash, event count of plugin p (32 + 32 + 4 bytes) |
//! | p `e` height idx | event JSON (spec 6.4) |
//! | p `i` seq height idx | the events of an inscription |
//! | p `a` height idx | activity entry (spec 6.6) |
//! | p `A` len script height idx | activity by participant script |
//! | `tT` tick | token | `tB` tick 0 script | balance (available, reserved u128 BE) |
//! | `tW` len script tick | the tickers a script ever held | `tR` seq | transfer reservation |
//! | `tn` len script seq / `tN` tick 0 seq | unsettled reservations by sender / by ticker |
//! | `tH` len script tick 0 height | balance after the last change in that block |
//! | `tY` tick 0 height idx | activity by ticker | `tX` txid | first inscription of a reveal with an LTC-20 event |
//! | `nR` name / `nI` seq / `nS` namespace | names | `mR` height / `mI` seq | maps |
//!
//! p = `m` (litemaps), `t` (ltc20), `n` (ltc_names). len = u16 BE length of the script.

use crate::addr::{address_of, hex, unhex};
use chaind_core::kv::{self, Env, RoTxn, RwTxn, Table};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::ops::Bound;

pub type R<T> = Result<T, String>;

fn e(x: kv::Error) -> String {
  x.to_string()
}

/// The longest key stored (the keys below were laid out for it)
pub const MAX_KEY: usize = 511;

pub struct Db {
  kv: Table,
}

impl Db {
  pub fn open(env: &Env, w: &mut RwTxn, name: &str) -> R<Db> {
    Ok(Db { kv: env.create_table(w, name).map_err(e)? })
  }

  /// A key longer than that (a query with a long text) cannot be stored, so it is not there
  pub fn get(&self, r: &RoTxn, k: &[u8]) -> R<Option<Vec<u8>>> {
    if k.len() > MAX_KEY {
      return Ok(None);
    }
    self.kv.get(r, k).map_err(e)
  }

  pub fn has(&self, r: &RoTxn, k: &[u8]) -> R<bool> {
    Ok(self.get(r, k)?.is_some())
  }

  pub fn put(&self, w: &mut RwTxn, k: &[u8], v: &[u8]) -> R<()> {
    self.kv.put(w, k, v).map_err(e)
  }

  pub fn del(&self, w: &mut RwTxn, k: &[u8]) -> R<()> {
    self.kv.delete(w, k).map_err(e)?;
    Ok(())
  }

  pub fn get_json<T: for<'a> Deserialize<'a>>(&self, r: &RoTxn, k: &[u8]) -> R<Option<T>> {
    match self.get(r, k)? {
      Some(v) => Ok(Some(serde_json::from_slice(&v).map_err(|x| format!("protocols: record unreadable: {x}"))?)),
      None => Ok(None),
    }
  }

  pub fn put_json<T: Serialize>(&self, w: &mut RwTxn, k: &[u8], v: &T) -> R<()> {
    self.put(w, k, &serde_json::to_vec(v).map_err(|x| x.to_string())?)
  }

  /// Entries from `lower` (inclusive) up to `upper`, forward or backward; the visitor ends with false
  pub fn visit(&self, r: &RoTxn, lower: Bound<&[u8]>, upper: Bound<&[u8]>, rev: bool, f: &mut dyn FnMut(&[u8], &[u8]) -> R<bool>) -> R<()> {
    let long = |x: &Bound<&[u8]>| matches!(x, Bound::Included(k) | Bound::Excluded(k) if k.len() > MAX_KEY);
    if long(&lower) || long(&upper) {
      // only query texts get this long; no stored key starts with them
      return Ok(());
    }
    let b = (lower, upper);
    if rev {
      for x in self.kv.rev_range(r, b).map_err(e)? {
        let (k, v) = x.map_err(e)?;
        if !f(&k, &v)? {
          break;
        }
      }
    } else {
      for x in self.kv.range(r, b).map_err(e)? {
        let (k, v) = x.map_err(e)?;
        if !f(&k, &v)? {
          break;
        }
      }
    }
    Ok(())
  }

  /// All entries with this prefix
  pub fn prefix(&self, r: &RoTxn, pre: &[u8], f: &mut dyn FnMut(&[u8], &[u8]) -> R<bool>) -> R<()> {
    if pre.len() > MAX_KEY {
      return Ok(());
    }
    for x in self.kv.prefix_iter(r, pre).map_err(e)? {
      let (k, v) = x.map_err(e)?;
      if !f(&k, &v)? {
        break;
      }
    }
    Ok(())
  }

  /// Entries with this prefix, backwards
  pub fn prefix_rev(&self, r: &RoTxn, pre: &[u8], f: &mut dyn FnMut(&[u8], &[u8]) -> R<bool>) -> R<()> {
    if pre.len() > MAX_KEY {
      return Ok(());
    }
    for x in self.kv.rev_prefix_iter(r, pre).map_err(e)? {
      let (k, v) = x.map_err(e)?;
      if !f(&k, &v)? {
        break;
      }
    }
    Ok(())
  }

  /// Every entry, in key order (tests compare tables with it)
  pub fn dump(&self, r: &RoTxn) -> R<Vec<(Vec<u8>, Vec<u8>)>> {
    let mut out = Vec::new();
    for x in self.kv.iter(r).map_err(e)? {
      let (k, v) = x.map_err(e)?;
      out.push((k, v));
    }
    Ok(out)
  }

  /// Drop everything (a reset: the next catch-up replays from the start height)
  pub fn clear(&self, w: &mut RwTxn) -> R<()> {
    self.kv.clear(w).map_err(e)
  }
}

/// Key from parts
pub fn k(parts: &[&[u8]]) -> Vec<u8> {
  let mut v = Vec::with_capacity(parts.iter().map(|p| p.len()).sum());
  for p in parts {
    v.extend_from_slice(p);
  }
  v
}

/// Scripts longer than this are keyed by their SHA-256 (MAX_KEY)
pub const KEY_SCRIPT_MAX: usize = 256;

/// A script as a key part: its length in front (so a shorter script is not a prefix of a longer one's key); a
/// script longer than KEY_SCRIPT_MAX becomes 0xFFFF + its SHA-256 (the script itself is kept in the value where a
/// reader needs it)
pub fn lscript(s: &[u8]) -> Vec<u8> {
  if s.len() > KEY_SCRIPT_MAX {
    let mut v = vec![0xff, 0xff];
    v.extend_from_slice(&crate::hash::sha256(s));
    return v;
  }
  let mut v = (s.len() as u16).to_be_bytes().to_vec();
  v.extend_from_slice(s);
  v
}

/// Texts (names, namespaces: up to 2048 bytes) longer than this are keyed by their first KEY_TEXT_MAX bytes and
/// the SHA-256 of the whole text; a shorter text is its own key, so prefix scans still find every text by its start
pub const KEY_TEXT_MAX: usize = 400;

pub fn ktext(t: &str) -> Vec<u8> {
  let b = t.as_bytes();
  if b.len() > KEY_TEXT_MAX {
    let mut v = b[..KEY_TEXT_MAX].to_vec();
    v.extend_from_slice(&crate::hash::sha256(b));
    return v;
  }
  b.to_vec()
}

pub fn be32(n: u32) -> [u8; 4] {
  n.to_be_bytes()
}

pub fn u32_at(b: &[u8], at: usize) -> u32 {
  u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
}

pub const DONE: &[u8] = b"done";

/// Where an inscription is (spec 6.1)
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum Loc {
  Output { txid: String, vout: u32, offset: u64 },
  Burned,
  Lost,
  Unbound,
  Untrackable,
}

impl Loc {
  /// {"Output":{"outpoint","offset"}} or "Burned" / "Lost" / "Unbound" / "Untrackable"
  pub fn json(&self) -> Value {
    match self {
      Loc::Output { txid, vout, offset } => json!({"Output": {"outpoint": format!("{txid}:{vout}"), "offset": offset}}),
      Loc::Burned => json!("Burned"),
      Loc::Lost => json!("Lost"),
      Loc::Unbound => json!("Unbound"),
      Loc::Untrackable => json!("Untrackable"),
    }
  }

  /// ["output", txid, vout, "offset"] / ["burned"] / ... (spec 7.3)
  pub fn projection(&self) -> Value {
    match self {
      Loc::Output { txid, vout, offset } => json!(["output", txid, vout, offset.to_string()]),
      Loc::Burned => json!(["burned"]),
      Loc::Lost => json!(["lost"]),
      Loc::Unbound => json!(["unbound"]),
      Loc::Untrackable => json!(["untrackable"]),
    }
  }
}

/// An inscription as the protocols see it: identity and current place
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Insc {
  pub id: String,
  pub seq: u32,
  pub number: i32,
  /// genesis height, transaction index, envelope index
  pub height: u32,
  pub tx: u32,
  pub index: u32,
  pub vindicated: bool,
  /// owner script (hex), only for location Output
  pub owner: Option<String>,
  pub loc: Loc,
}

impl Insc {
  pub fn cursed(&self) -> bool {
    self.number < 0
  }

  pub fn owner_bytes(&self) -> Option<Vec<u8>> {
    self.owner.as_deref().and_then(unhex)
  }

  /// The inscription record of a registration (spec 6.1)
  pub fn json(&self) -> Value {
    let owner = self.owner.as_ref().map(|s| {
      let address = unhex(s).and_then(|b| address_of(&b));
      json!({"script": s, "address": address})
    });
    json!({
      "id": self.id, "sequence": self.seq, "number": self.number, "genesis_height": self.height,
      "transaction_index": self.tx, "envelope_index": self.index, "cursed": self.cursed(),
      "vindicated": self.vindicated, "owner": owner, "location": self.loc.json(),
    })
  }

  /// The inscription projection of the state hashes (spec 7.3)
  pub fn projection(&self) -> Value {
    json!({
      "id": self.id, "sequence": self.seq.to_string(), "number": self.number.to_string(), "height": self.height,
      "transaction_index": self.tx, "envelope_index": self.index, "cursed": self.cursed(), "vindicated": self.vindicated,
      "owner_script": self.owner, "location": self.loc.projection(),
    })
  }
}

pub fn key_tracked(seq: u32) -> Vec<u8> {
  k(&[b"K", &be32(seq)])
}

pub fn key_flag(seq: u32) -> Vec<u8> {
  k(&[b"F", &be32(seq)])
}

pub fn key_ignored(seq: u32) -> Vec<u8> {
  k(&[b"X", &be32(seq)])
}

/// Per-plugin keys
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Plugin {
  Litemaps,
  Ltc20,
  Names,
}

pub const PLUGINS: [Plugin; 3] = [Plugin::Litemaps, Plugin::Ltc20, Plugin::Names];

impl Plugin {
  pub fn byte(self) -> u8 {
    match self {
      Plugin::Litemaps => b'm',
      Plugin::Ltc20 => b't',
      Plugin::Names => b'n',
    }
  }

  /// The plugin's name in entries, event ids and state output. Bitcoin (user 2026-12-11): brc20 / sns / bitmap, as its
  /// RPC prefixes; Litecoin unchanged
  pub fn id(self) -> &'static str {
    match (crate::chain(), self) {
      (crate::Chain::Bitcoin, Plugin::Litemaps) => "bitmap",
      (crate::Chain::Bitcoin, Plugin::Ltc20) => "brc20",
      (crate::Chain::Bitcoin, Plugin::Names) => "sns",
      (_, Plugin::Litemaps) => "litemaps",
      (_, Plugin::Ltc20) => "ltc20",
      (_, Plugin::Names) => "ltc_names",
    }
  }

  /// A plugin by name: this chain's names, and on Bitcoin also the Litecoin ones (asked before the rename)
  pub fn by_id(id: &str) -> Option<Plugin> {
    match (crate::chain(), id) {
      (crate::Chain::Bitcoin, "bitmap") => Some(Plugin::Litemaps),
      (crate::Chain::Bitcoin, "brc20") => Some(Plugin::Ltc20),
      (crate::Chain::Bitcoin, "sns") => Some(Plugin::Names),
      (_, "litemaps") => Some(Plugin::Litemaps),
      (_, "ltc20") => Some(Plugin::Ltc20),
      (_, "ltc_names" | "ltc-names") => Some(Plugin::Names),
      _ => None,
    }
  }

  pub fn key(self, kind: u8, rest: &[&[u8]]) -> Vec<u8> {
    let mut v = vec![self.byte(), kind];
    for p in rest {
      v.extend_from_slice(p);
    }
    v
  }

  pub fn key_hash(self, h: u32) -> Vec<u8> {
    self.key(b'h', &[&be32(h)])
  }
  pub fn key_event(self, h: u32, idx: u32) -> Vec<u8> {
    self.key(b'e', &[&be32(h), &be32(idx)])
  }
  pub fn key_ins_event(self, seq: u32, h: u32, idx: u32) -> Vec<u8> {
    self.key(b'i', &[&be32(seq), &be32(h), &be32(idx)])
  }
  pub fn key_activity(self, h: u32, idx: u32) -> Vec<u8> {
    self.key(b'a', &[&be32(h), &be32(idx)])
  }
  pub fn key_activity_by(self, script: &[u8], h: u32, idx: u32) -> Vec<u8> {
    self.key(b'A', &[&lscript(script), &be32(h), &be32(idx)])
  }
}

/// The per-block hash record of a plugin
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockHash {
  pub block: String,
  pub cumulative: String,
  pub count: u32,
}

impl BlockHash {
  pub fn store(&self) -> Vec<u8> {
    let mut v = unhex(&self.block).unwrap_or_default();
    v.extend(unhex(&self.cumulative).unwrap_or_default());
    v.extend(self.count.to_be_bytes());
    v
  }

  pub fn load(v: &[u8]) -> Option<BlockHash> {
    if v.len() != 68 {
      return None;
    }
    Some(BlockHash { block: hex(&v[..32]), cumulative: hex(&v[32..64]), count: u32_at(v, 64) })
  }
}

impl Db {
  /// Number of entries for status reports (a large table: an estimate)
  pub fn rows(&self, r: &RoTxn) -> R<u64> {
    self.kv.rows(r).map_err(e)
  }
}
