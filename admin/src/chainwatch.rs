//! Block-Waechter fuer Atomic Swaps auf Ketten ohne `getspender`: Pepecoin (geliehen) und Kotia (eigener Knoten).
//! Nutzer 2026-12-09: "Schalte mal PEPE main und KOT main mit dazu."
//!
//! Er liest jeden Block der Reihe nach und merkt sich nur, was beobachtete Swap-Adressen betrifft: wann die Sperre in
//! einem Block steht, und welche Transaktion sie ausgibt (roh, darin steht das Secret).
//!
//! Geliehen heisst: die Bloecke kommen von fremden Arcades, es geht aber um echte Coins. Deshalb zaehlt nur, was sich
//! aus den Bloecken selbst pruefen laesst, nicht das Wort eines Teilers:
//!   - jeder Block ist geprueft (borrow.rs: Kennung, Merkle-Wurzel, AuxPoW) und haengt am vorigen,
//!   - seine Schwierigkeit ist GENAU die der Kette, seine Zeit passt (arcade_chain check_context), seine Coinbase nennt
//!     die Hoehe (BIP34),
//!   - der Anfang (ANCHOR Bloecke unter der Spitze) braucht mindestens zwei Teiler, die denselben Block nennen, und
//!     keinen, der einen anderen nennt,
//!   - ein anderer Zweig gewinnt nur mit mehr Arbeit,
//!   - die Hoehe gilt nur, solange der letzte Block frisch ist: wer Bloecke zurueckhaelt, haelt die Swaps an, kann aber
//!     keine alte Hoehe als neue verkaufen.

use arcade_chain::params::{check_context, ChainParams};
use arcade_chain::{Block, Hash256, Header};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// Ketten, die dieser Waechter liest
pub const NETS: [&str; 2] = ["main", "kot"];
/// so weit unter der Spitze faengt er an
const ANCHOR: u32 = 30;
/// so viele Koepfe merkt er sich (tiefer reicht kein Wechsel des Zweigs)
const KEEP: usize = 400;
/// Bloecke je Runde
const PER_STEP: u32 = 40;
/// ohne beobachtete Adresse und so weit zurueck: neu anfangen statt nachlesen
const SKIP: u32 = 300;
/// eine Sperre, die nie in einen Block kam, wird nach so vielen Bloecken vergessen (laenger als jede Frist)
const FORGET: u32 = 20_000;
/// der letzte Block darf hoechstens so alt sein (Sekunden), sonst gilt die Hoehe nicht
const FRESH: u64 = 3600;

/// Woher die Bloecke kommen
pub trait Source {
    fn best(&self) -> Result<u32, String>;
    fn hash_at(&self, h: u32) -> Result<Hash256, String>;
    fn block(&self, id: &Hash256) -> Result<Block, String>;
    /// der Block an `h`, mit dem angefangen wird
    fn anchor(&self, h: u32) -> Result<Hash256, String>;
    /// fremde Bloecke: Schwierigkeit, Zeit, Hoehe und Arbeit zaehlen
    fn foreign(&self) -> bool;
}

#[derive(Clone)]
struct Row {
    h: u32,
    id: Hash256,
    head: Header,
}

#[derive(Clone, Debug, PartialEq)]
struct Funded {
    script: String,
    value: u64,
    h: u32,
}

#[derive(Clone, Debug, PartialEq)]
struct Spent {
    by: String,
    raw: String,
    h: u32,
}

/// Der Stand einer Kette
#[derive(Default)]
pub struct Watch {
    rows: Vec<Row>,
    /// beobachtete Ausgabe-Skripte (hex) -> Hoehe beim Anmelden
    scripts: BTreeMap<String, u32>,
    /// "txid:vout" -> die Sperre im Block
    funded: BTreeMap<String, Funded>,
    /// "txid:vout" -> wer sie ausgab
    spent: BTreeMap<String, Spent>,
    /// Adressen, deren Swap noch nicht abgeschlossen ist (swaps::unfinished): tidy() vergisst sie nie, auch wenn die
    /// Abholung nach einem langen Ausfall schon tief liegt - darin steht das Secret
    held: BTreeSet<String>,
}

/// Was der Waechter ueber eine Sperre weiss
#[derive(Debug, PartialEq)]
pub enum Seen {
    Pending,
    Locked { confs: u64 },
    Spent { by: String, height: u64 },
}

fn op(txid: &str, vout: u32) -> String {
    format!("{txid}:{vout}")
}

/// Arbeit eines Blocks (2^256 / Ziel), als Gleitkomma: nur zum Vergleich zweier Zweige
fn work(bits: u32) -> f64 {
    let m = f64::from(bits & 0x7f_ffff);
    if m == 0.0 {
        return 0.0;
    }
    2f64.powi(256 - 8 * ((bits >> 24) as i32 - 3)) / m
}

fn bip34(b: &Block) -> Option<u32> {
    let s = &b.txs.first()?.inputs.first()?.script_sig;
    let n = *s.first()? as usize;
    if !(1..=4).contains(&n) || s.len() < 1 + n {
        return None;
    }
    let mut v = [0u8; 4];
    v[..n].copy_from_slice(&s[1..1 + n]);
    Some(u32::from_le_bytes(v))
}

impl Watch {
    pub fn tip(&self) -> Option<(u32, u32)> {
        self.rows.last().map(|r| (r.h, r.head.time))
    }

    /// Ein Skript beobachten, ab dem naechsten Block
    pub fn add(&mut self, script: &str) {
        let h = self.tip().map_or(0, |t| t.0);
        self.scripts.entry(script.to_string()).or_insert(h);
    }

    fn apply(&mut self, b: &Block, h: u32) {
        for t in &b.txs {
            let id = t.txid.to_hex();
            for i in &t.inputs {
                let k = op(&i.prevout.txid.to_hex(), i.prevout.vout);
                if self.funded.contains_key(&k) {
                    self.spent.insert(k, Spent { by: id.clone(), raw: hex::encode(&t.raw), h });
                }
            }
            if self.scripts.is_empty() {
                continue;
            }
            for (v, o) in t.outputs.iter().enumerate() {
                let s = hex::encode(&o.script_pubkey);
                if self.scripts.contains_key(&s) {
                    self.funded.insert(op(&id, v as u32), Funded { script: s, value: o.value, h });
                }
            }
        }
        self.rows.push(Row { h, id: b.id, head: b.header });
        if self.rows.len() > KEEP {
            let n = self.rows.len() - KEEP;
            self.rows.drain(..n);
        }
    }

    /// Alles ueber `h` zuruecknehmen
    fn back_to(&mut self, h: u32) {
        self.rows.retain(|r| r.h <= h);
        self.funded.retain(|_, f| f.h <= h);
        self.spent.retain(|_, s| s.h <= h);
    }

    /// Erledigtes vergessen: ausgegeben und tief vergraben, oder nie in einen Block gekommen
    fn tidy(&mut self) {
        let Some((tip, _)) = self.tip() else { return };
        let deep = |h: u32| h + (KEEP as u32) < tip;
        let gone: Vec<String> = self.funded.iter().filter(|(k, f)| !self.held.contains(&f.script) && self.spent.get(*k).is_some_and(|s| deep(s.h))).map(|(k, _)| k.clone()).collect();
        for k in gone {
            if let Some(f) = self.funded.remove(&k) {
                self.spent.remove(&k);
                if !self.funded.values().any(|x| x.script == f.script) {
                    self.scripts.remove(&f.script);
                }
            }
        }
        let used: Vec<String> = self.funded.values().map(|f| f.script.clone()).collect();
        self.scripts.retain(|s, h| used.contains(s) || *h + FORGET > tip || *h == 0);
    }

    /// Ein fremder Block: Schwierigkeit, Zeit und Hoehe gegen die Bloecke darunter (`below`: der naechste zuerst)
    fn check(p: &ChainParams, b: &Block, h: u32, below: &[Header], now: u64) -> Result<(), String> {
        if bip34(b) != Some(h) {
            return Err(format!("block {h}: its coinbase names another height"));
        }
        check_context(p, &b.header, h, below, now).map_err(|e| format!("block {h}: {e}"))
    }

    /// Eine Runde: hoechstens PER_STEP Bloecke weiter. Ok(true) = an der Spitze
    pub fn step(&mut self, p: &ChainParams, src: &dyn Source, now: u64) -> Result<bool, String> {
        let best = src.best()?;
        if self.rows.is_empty() || (self.scripts.is_empty() && best > self.rows.last().unwrap().h + SKIP) {
            let h = best.saturating_sub(ANCHOR);
            let id = src.anchor(h)?;
            let b = src.block(&id)?;
            if src.foreign() && bip34(&b) != Some(h) {
                return Err(format!("block {h}: its coinbase names another height"));
            }
            self.rows.clear();
            self.apply(&b, h);
        }
        for _ in 0..PER_STEP {
            let top = self.rows.last().unwrap().clone();
            if top.h >= best {
                self.tidy();
                return Ok(true);
            }
            // den naechsten Block holen und, wenn er nicht an unseren passt, seinen Zweig zurueck bis zu einem bekannten
            let mut id = src.hash_at(top.h + 1)?;
            let mut h = top.h + 1;
            let mut branch: Vec<Block> = Vec::new();
            let fork = loop {
                let b = src.block(&id)?;
                if b.id != id {
                    return Err(format!("block {h} is not the one asked for"));
                }
                let prev = b.header.prev;
                branch.push(b);
                if let Some(r) = self.rows.iter().find(|r| r.id == prev) {
                    if r.h + 1 != h {
                        return Err(format!("block {h} hangs on block {}", r.h));
                    }
                    break r.h;
                }
                h -= 1;
                if self.rows.first().is_none_or(|r| h <= r.h) {
                    return Err("another branch, deeper than the blocks kept here".into());
                }
                id = prev;
            };
            branch.reverse();
            if src.foreign() {
                let mut below: Vec<Header> = self.rows.iter().rev().filter(|r| r.h <= fork).map(|r| r.head).collect();
                for (i, b) in branch.iter().enumerate() {
                    Self::check(p, b, fork + 1 + i as u32, &below, now)?;
                    below.insert(0, b.header);
                }
                let ours: f64 = self.rows.iter().filter(|r| r.h > fork).map(|r| work(r.head.bits)).sum();
                let theirs: f64 = branch.iter().map(|b| work(b.header.bits)).sum();
                if theirs <= ours {
                    return Err("another branch with less work".into());
                }
            }
            self.back_to(fork);
            for (i, b) in branch.iter().enumerate() {
                self.apply(b, fork + 1 + i as u32);
            }
        }
        Ok(false)
    }

    /// Eine Sperre: genau diese Ausgabe mit genau diesem Skript und Betrag
    pub fn look(&self, script: &str, txid: &str, vout: u32, value: u64) -> Seen {
        let k = op(txid, vout);
        let Some(f) = self.funded.get(&k).filter(|f| f.script == script && f.value == value) else { return Seen::Pending };
        if let Some(s) = self.spent.get(&k) {
            return Seen::Spent { by: s.by.clone(), height: u64::from(s.h) };
        }
        Seen::Locked { confs: u64::from(self.tip().map_or(0, |t| t.0 + 1 - f.h)) }
    }

    fn forgot(&self, script: &str) -> bool {
        self.tip().is_some() && !self.scripts.contains_key(script)
    }

    fn to_json(&self) -> Value {
        json!({
            "rows": self.rows.iter().map(|r| json!([r.h, hex::encode(r.head.encode())])).collect::<Vec<_>>(),
            "scripts": self.scripts,
            "funded": self.funded.iter().map(|(k, f)| json!([k, f.script, f.value, f.h])).collect::<Vec<_>>(),
            "spent": self.spent.iter().map(|(k, s)| json!([k, s.by, s.raw, s.h])).collect::<Vec<_>>(),
        })
    }

    fn from_json(p: &ChainParams, v: &Value) -> Option<Watch> {
        let mut w = Watch::default();
        for r in v["rows"].as_array()? {
            let raw: [u8; 80] = hex::decode(r[1].as_str()?).ok()?.try_into().ok()?;
            let head = Header::parse(&raw);
            w.rows.push(Row { h: r[0].as_u64()? as u32, id: p.block_id(&head), head });
        }
        for (s, h) in v["scripts"].as_object()? {
            w.scripts.insert(s.clone(), h.as_u64()? as u32);
        }
        for f in v["funded"].as_array()? {
            w.funded.insert(f[0].as_str()?.into(), Funded { script: f[1].as_str()?.into(), value: f[2].as_u64()?, h: f[3].as_u64()? as u32 });
        }
        for s in v["spent"].as_array()? {
            w.spent.insert(s[0].as_str()?.into(), Spent { by: s[1].as_str()?.into(), raw: s[2].as_str()?.into(), h: s[3].as_u64()? as u32 });
        }
        Some(w)
    }
}

// ------------------------------------------------------------------ die zwei Quellen

fn hash_of(v: &Value) -> Result<Hash256, String> {
    v.as_str().and_then(|s| Hash256::from_hex(s).ok()).ok_or_else(|| "no block hash".to_string())
}

/// Kotia: der eigene Knoten (Lese-Port), der jeden Block selbst geprueft hat
struct Own(&'static str, &'static ChainParams);

impl Source for Own {
    fn best(&self) -> Result<u32, String> {
        let s = crate::wallets::share_rpc(self.0, "getchainstage", json!([]))?;
        if s["stage"] != "synchron" {
            return Err("the node is not in sync".into());
        }
        s["indexed"].as_u64().map(|h| h as u32).ok_or_else(|| "no height".into())
    }
    fn hash_at(&self, h: u32) -> Result<Hash256, String> {
        hash_of(&crate::wallets::share_rpc(self.0, "getblockhash", json!([h]))?)
    }
    fn block(&self, id: &Hash256) -> Result<Block, String> {
        let r = crate::wallets::share_rpc(self.0, "getblock", json!([id.to_hex(), 0]))?;
        let raw = r.as_str().and_then(|s| hex::decode(s).ok()).ok_or("block is not hex")?;
        Block::parse_with(&raw, &self.1.format).map_err(|e| e.to_string())
    }
    fn anchor(&self, h: u32) -> Result<Hash256, String> {
        self.hash_at(h)
    }
    fn foreign(&self) -> bool {
        false
    }
}

/// Geliehen: die Teiler im Mesh
struct Lent(&'static str, &'static ChainParams);

impl Lent {
    fn one(&self, m: &str, params: Value) -> Result<Value, String> {
        let (_, a) = crate::borrow::call(self.0, &[(m.to_string(), params)])?;
        let a = a.first().ok_or("no answer")?;
        if let Some(e) = a.get("e").filter(|e| !e.is_null()) {
            return Err(e.as_str().map(String::from).unwrap_or_else(|| e.to_string()));
        }
        Ok(a["r"].clone())
    }
}

impl Source for Lent {
    /// die hoechste Hoehe, die ein Teiler nennt: nur ein Ziel, gezaehlt wird jeder Block einzeln
    fn best(&self) -> Result<u32, String> {
        self.one("getblockcount", json!([]))?.as_u64().map(|h| h as u32).ok_or_else(|| "no height".into())
    }
    fn hash_at(&self, h: u32) -> Result<Hash256, String> {
        hash_of(&self.one("getblockhash", json!([h]))?)
    }
    fn block(&self, id: &Hash256) -> Result<Block, String> {
        let r = self.one("getblock", json!([id.to_hex(), 0]))?;
        let raw = r.as_str().and_then(|s| hex::decode(s).ok()).ok_or("block is not hex")?;
        Block::parse_with(&raw, &self.1.format).map_err(|e| e.to_string())
    }
    fn anchor(&self, h: u32) -> Result<Hash256, String> {
        let votes = crate::borrow::hashes_at(self.0, h);
        agreed(&votes).ok_or_else(|| format!("{} sharers name block {h}: two that agree (and none that differs) are needed", votes.len()))
    }
    fn foreign(&self) -> bool {
        true
    }
}

/// Mindestens zwei Teiler, alle mit demselben Block
fn agreed(votes: &[String]) -> Option<Hash256> {
    let f = votes.first()?;
    (votes.len() >= 2 && votes.iter().all(|v| v == f)).then(|| Hash256::from_hex(f).ok()).flatten()
}

// ------------------------------------------------------------------ Betrieb

#[derive(Default)]
struct All {
    nets: HashMap<&'static str, Watch>,
    why: HashMap<&'static str, String>,
}

fn all() -> std::sync::MutexGuard<'static, All> {
    static A: OnceLock<Mutex<All>> = OnceLock::new();
    A.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

fn file(net: &str) -> std::path::PathBuf {
    crate::appnets::state_path(&format!("swapblocks-{net}.json"))
}

fn save(net: &str, w: &Watch) -> Result<(), String> {
    let p = file(net);
    let tmp = p.with_extension("new");
    std::fs::write(&tmp, w.to_json().to_string()).and_then(|_| std::fs::rename(&tmp, &p)).map_err(|e| format!("{}: {e}", p.display()))
}

pub fn follows(net: &str) -> bool {
    NETS.contains(&net)
}

/// Die geprueft gelesene Hoehe; ein Fehler, solange der Waechter nicht an der Spitze ist oder der letzte Block alt ist
pub fn height(net: &str) -> Result<u64, String> {
    let g = all();
    if let Some(e) = g.why.get(net) {
        return Err(e.clone());
    }
    let (h, t) = g.nets.get(net).and_then(Watch::tip).ok_or("the blocks of this chain are still being read")?;
    if u64::from(t) + FRESH < crate::now() {
        return Err("the last block this arcade could check is too old - waiting for newer ones".into());
    }
    Ok(u64::from(h))
}

/// Eine Swap-Adresse beobachten; VOR dem Senden der Sperre (ohne Platte kein Swap)
pub fn watch(net: &str, script: &str) -> Result<(), String> {
    let mut g = all();
    let w = g.nets.get_mut(net).ok_or("the blocks of this chain are still being read")?;
    w.add(script);
    save(net, w)
}

pub fn look(net: &str, script: &str, txid: &str, vout: u32, value: u64) -> Option<Seen> {
    all().nets.get(net).filter(|w| w.tip().is_some()).map(|w| w.look(script, txid, vout, value))
}

/// Kennt der Waechter diese Adresse nicht mehr? Angemeldet wird sie vor dem Senden der Sperre; tidy() vergisst sie,
/// wenn die Sperre ausgegeben und tief vergraben ist. look() sagt dann wieder Pending.
pub fn forgot(net: &str, script: &str) -> bool {
    all().nets.get(net).is_some_and(|w| w.forgot(script))
}

/// Die Transaktion, die eine beobachtete Sperre ausgab, roh
pub fn spender_raw(net: &str, by: &str) -> Option<Vec<u8>> {
    all().nets.get(net)?.spent.values().find(|s| s.by == by).and_then(|s| hex::decode(&s.raw).ok())
}

/// Ein Faden je Kette, damit ein langsamer Teiler die anderen Swaps nicht aufhaelt
pub fn run(net: &'static str) {
    while !crate::appnets::state_ready() {
        std::thread::sleep(Duration::from_secs(1));
    }
    let Some(p) = crate::wallets::params(net) else { return };
    let src: Box<dyn Source> = match crate::wallets::own_port(net) {
        Some(port) => Box::new(Own(port, p)),
        None => Box::new(Lent(net, p)),
    };
    // eine unlesbare Datei nicht ueberschreiben: darin koennen laufende Sperren stehen
    let loaded = match std::fs::read_to_string(file(net)) {
        Ok(s) => match serde_json::from_str::<Value>(&s).ok().and_then(|v| Watch::from_json(p, &v)) {
            Some(w) => w,
            None => {
                crate::log(&format!("Swap-Waechter {net}: {} ist unlesbar - keine Swaps auf dieser Kette", file(net).display()));
                return;
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Watch::default(),
        Err(e) => {
            crate::log(&format!("Swap-Waechter {net}: {}: {e} - keine Swaps auf dieser Kette", file(net).display()));
            return;
        }
    };
    {
        let mut g = all();
        g.nets.insert(net, loaded);
        g.why.insert(net, "the blocks of this chain are still being read".into());
    }
    let mut told = String::new();
    loop {
        let mut wait = 20;
        if crate::swaps::enabled() {
            // an einer Kopie arbeiten: Netz-Fragen nie unter der Sperre. Neu angemeldete Adressen kommen danach dazu;
            // ihre Sperre wird erst nach dem Anmelden gesendet, siehe merge()
            let mut w = all().nets.get(net).map(Watch::copy).unwrap_or_default();
            w.held = crate::swaps::unfinished(net);
            let before = w.tip();
            let r = w.step(p, src.as_ref(), crate::now());
            let mut g = all();
            let cur = g.nets.entry(net).or_default();
            if merge(cur, w) && cur.tip() != before {
                if let Err(e) = save(net, cur) {
                    crate::log(&format!("Swap-Waechter {net}: {e}"));
                }
            }
            match r {
                Ok(true) => {
                    g.why.remove(net);
                    if !told.is_empty() {
                        crate::log(&format!("Swap-Waechter {net}: wieder an der Spitze"));
                        told.clear();
                    }
                }
                Ok(false) => {
                    g.why.insert(net, "the blocks of this chain are still being read".into());
                    wait = 0;
                }
                // ein einzelner Fehler haelt nichts an: die Hoehe gilt weiter, bis der letzte Block zu alt ist
                Err(e) => {
                    if told != e {
                        crate::log(&format!("Swap-Waechter {net}: {e}"));
                        told = e;
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_secs(wait));
    }
}

impl Watch {
    fn copy(&self) -> Watch {
        Watch { rows: self.rows.clone(), scripts: self.scripts.clone(), funded: self.funded.clone(), spent: self.spent.clone(), held: self.held.clone() }
    }
}

/// Den gelesenen Stand uebernehmen. Kam waehrenddessen eine Adresse dazu, koennte ihre Sperre schon in einem der eben
/// gelesenen Bloecke stehen: dann die Runde verwerfen und die Bloecke mit der neuen Adresse noch einmal lesen.
fn merge(cur: &mut Watch, new: Watch) -> bool {
    if cur.scripts.keys().any(|s| !new.scripts.contains_key(s) && !known_gone(cur, &new, s)) {
        return false;
    }
    *cur = new;
    true
}

/// Hat tidy() die Adresse in dieser Runde vergessen (statt dass sie neu ist)?
fn known_gone(cur: &Watch, new: &Watch, s: &str) -> bool {
    let tip = new.tip().map_or(0, |t| t.0);
    let spent = cur.funded.iter().any(|(k, f)| f.script == s && cur.spent.get(k).is_some_and(|x| x.h + (KEEP as u32) < tip));
    spent || cur.scripts.get(s).is_some_and(|h| *h != 0 && *h + FORGET <= tip)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcade_chain::params::{KOTIA_MAIN, PEPECOIN_MAIN};
    use std::cell::RefCell;

    /// Eine kleine Kette aus selbst gebauten Bloecken (Kotia-Form: ohne Arbeit pruefbar, hier nur Verkettung)
    struct Fake {
        main: RefCell<Vec<Hash256>>,
        blocks: RefCell<HashMap<Hash256, Block>>,
        foreign: bool,
    }
    impl Source for Fake {
        fn best(&self) -> Result<u32, String> {
            Ok(self.main.borrow().len() as u32 - 1)
        }
        fn hash_at(&self, h: u32) -> Result<Hash256, String> {
            self.main.borrow().get(h as usize).copied().ok_or("height".into())
        }
        fn block(&self, id: &Hash256) -> Result<Block, String> {
            self.blocks.borrow().get(id).cloned().ok_or("unknown".into())
        }
        fn anchor(&self, h: u32) -> Result<Hash256, String> {
            self.hash_at(h)
        }
        fn foreign(&self) -> bool {
            self.foreign
        }
    }

    const FORM: fn() -> &'static ChainParams = || &PEPECOIN_MAIN;

    fn tx(prev: [u8; 32], vout: u32, script_sig: &[u8], outs: &[(u64, Vec<u8>)]) -> Vec<u8> {
        let mut o = 1u32.to_le_bytes().to_vec();
        o.push(1);
        o.extend(prev);
        o.extend(vout.to_le_bytes());
        o.push(script_sig.len() as u8);
        o.extend(script_sig);
        o.extend(0xffff_ffffu32.to_le_bytes());
        o.push(outs.len() as u8);
        for (v, s) in outs {
            o.extend(v.to_le_bytes());
            o.push(s.len() as u8);
            o.extend(s);
        }
        o.extend(0u32.to_le_bytes());
        o
    }

    fn txid(raw: &[u8]) -> [u8; 32] {
        crate::dsha(raw)
    }

    impl Fake {
        fn new(n: u32) -> Fake {
            let f = Fake { main: RefCell::new(vec![]), blocks: RefCell::new(HashMap::new()), foreign: false };
            for _ in 0..n {
                f.grow(&[], 0);
            }
            f
        }
        fn grow(&self, txs: &[Vec<u8>], salt: u8) -> u32 {
            let h = self.main.borrow().len() as u32;
            let prev = self.main.borrow().last().copied().unwrap_or(Hash256([0; 32]));
            let mut sig = vec![3];
            sig.extend(&h.to_le_bytes()[..3]);
            sig.push(salt);
            let mut all = vec![tx([0; 32], u32::MAX, &sig, &[(1, vec![0x51])])];
            all.extend(txs.iter().cloned());
            // Merkle-Wurzel fuer hoechstens zwei Transaktionen
            let root = if all.len() == 1 { txid(&all[0]) } else { crate::dsha(&[txid(&all[0]), txid(&all[1])].concat()) };
            let mut raw = 1u32.to_le_bytes().to_vec();
            raw.extend(prev.0);
            raw.extend(root);
            raw.extend((1_700_000_000 + h * 60).to_le_bytes());
            raw.extend(0x1e0f_ffffu32.to_le_bytes());
            raw.extend(u32::from(salt).to_le_bytes());
            raw.push(all.len() as u8);
            for t in &all {
                raw.extend(t);
            }
            let b = Block::parse_with(&raw, &FORM().format).unwrap();
            self.main.borrow_mut().push(b.id);
            self.blocks.borrow_mut().insert(b.id, b);
            h
        }
    }

    const NOW: u64 = 1_800_000_000;

    #[test]
    fn sees_lock_spend_and_reorg() {
        let f = Fake::new(50);
        let mut w = Watch::default();
        assert_eq!(w.step(FORM(), &f, NOW), Ok(true));
        assert_eq!(w.tip().unwrap().0, 49);
        let spk = [vec![0xa9, 0x14], vec![7; 20], vec![0x87]].concat();
        let s = hex::encode(&spk);
        w.add(&s);
        let lock = tx([9; 32], 0, &[], &[(5000, spk.clone())]);
        let id = Hash256(txid(&lock)).to_hex();
        assert_eq!(w.look(&s, &id, 0, 5000), Seen::Pending);
        f.grow(&[lock.clone()], 0);
        f.grow(&[], 0);
        w.step(FORM(), &f, NOW).unwrap();
        assert_eq!(w.look(&s, &id, 0, 5000), Seen::Locked { confs: 2 });
        // anderer Betrag oder anderes Skript: zaehlt nicht
        assert_eq!(w.look(&s, &id, 0, 5001), Seen::Pending);
        assert_eq!(w.look("a914", &id, 0, 5000), Seen::Pending);
        // speichern und laden aendert nichts
        let w2 = Watch::from_json(FORM(), &w.to_json()).unwrap();
        assert_eq!(w2.look(&s, &id, 0, 5000), Seen::Locked { confs: 2 });
        assert_eq!(w2.rows.last().unwrap().id, w.rows.last().unwrap().id);
        // ausgegeben
        let spend = tx(txid(&lock), 0, &[1, 1], &[(4000, vec![0x51])]);
        let at = f.grow(&[spend.clone()], 0);
        w.step(FORM(), &f, NOW).unwrap();
        let by = Hash256(txid(&spend)).to_hex();
        assert_eq!(w.look(&s, &id, 0, 5000), Seen::Spent { by, height: u64::from(at) });
        assert_eq!(w.spent.values().next().unwrap().raw, hex::encode(&spend));
        // ein laengerer Zweig ohne Ausgabe und ohne Sperre: beides ist wieder weg
        f.main.borrow_mut().truncate(50);
        for _ in 0..5 {
            f.grow(&[], 1);
        }
        w.step(FORM(), &f, NOW).unwrap();
        assert_eq!(w.tip().unwrap().0, 54);
        assert_eq!(w.look(&s, &id, 0, 5000), Seen::Pending);
    }

    /// Eine abgeholte Sperre wird nach KEEP Bloecken vergessen; das ist von "noch nicht im Block" zu unterscheiden
    #[test]
    fn a_collected_lock_is_forgotten_not_pending() {
        let f = Fake::new(50);
        let mut w = Watch::default();
        w.step(FORM(), &f, NOW).unwrap();
        let spk = [vec![0xa9, 0x14], vec![6; 20], vec![0x87]].concat();
        let s = hex::encode(&spk);
        w.add(&s);
        assert!(!w.forgot(&s), "sent, not in a block yet");
        let lock = tx([9; 32], 0, &[], &[(5000, spk.clone())]);
        let id = Hash256(txid(&lock)).to_hex();
        f.grow(&[lock.clone()], 0);
        f.grow(&[tx(txid(&lock), 0, &[1, 1], &[(4000, vec![0x51])])], 0);
        while !w.step(FORM(), &f, NOW).unwrap() {}
        assert!(matches!(w.look(&s, &id, 0, 5000), Seen::Spent { .. }) && !w.forgot(&s));
        for _ in 0..=KEEP {
            f.grow(&[], 0);
        }
        while !w.step(FORM(), &f, NOW).unwrap() {}
        w.tidy();
        assert_eq!(w.look(&s, &id, 0, 5000), Seen::Pending);
        assert!(w.forgot(&s));
    }

    /// Die Box war laenger als KEEP Bloecke aus, die Gegenseite hat gleich am Anfang abgeholt: die Abholung mit dem
    /// Secret bleibt lesbar, bis der Swap abgeschlossen ist
    #[test]
    fn a_long_outage_does_not_lose_the_collect() {
        let f = Fake::new(50);
        let mut cur = Watch::default();
        cur.step(FORM(), &f, NOW).unwrap();
        let spk = [vec![0xa9, 0x14], vec![5; 20], vec![0x87]].concat();
        let s = hex::encode(&spk);
        cur.add(&s);
        let lock = tx([9; 32], 0, &[], &[(5000, spk.clone())]);
        let id = Hash256(txid(&lock)).to_hex();
        f.grow(&[lock.clone()], 0);
        cur.step(FORM(), &f, NOW).unwrap();
        // ab hier aus
        let spend = tx(txid(&lock), 0, &[1, 1], &[(4000, vec![0x51])]);
        let at = f.grow(&[spend.clone()], 0);
        for _ in 0..KEEP + 100 {
            f.grow(&[], 0);
        }
        // wieder an, Runde fuer Runde wie in run(), gespeichert und geladen
        let round = |cur: &mut Watch, held: &[&String]| {
            let mut w = cur.copy();
            w.held = held.iter().map(|x| x.to_string()).collect();
            let top = w.step(FORM(), &f, NOW).unwrap();
            assert!(merge(cur, w));
            *cur = Watch::from_json(FORM(), &cur.to_json()).unwrap();
            top
        };
        while !round(&mut cur, &[&s]) {}
        assert_eq!(cur.look(&s, &id, 0, 5000), Seen::Spent { by: Hash256(txid(&spend)).to_hex(), height: u64::from(at) });
        assert_eq!(cur.spent.values().next().unwrap().raw, hex::encode(&spend));
        // abgeschlossen: jetzt darf es weg
        while !round(&mut cur, &[]) {}
        assert!(cur.forgot(&s) && cur.spent.is_empty());
    }

    #[test]
    fn address_added_while_reading_is_not_missed() {
        let f = Fake::new(50);
        let mut cur = Watch::default();
        cur.step(FORM(), &f, NOW).unwrap();
        let mut round = cur.copy();
        let spk = [vec![0xa9, 0x14], vec![8; 20], vec![0x87]].concat();
        cur.add(&hex::encode(&spk));
        let lock = tx([9; 32], 0, &[], &[(5000, spk.clone())]);
        f.grow(&[lock.clone()], 0);
        round.step(FORM(), &f, NOW).unwrap();
        assert!(!merge(&mut cur, round), "the round without the new address is dropped");
        let mut again = cur.copy();
        again.step(FORM(), &f, NOW).unwrap();
        assert!(merge(&mut cur, again));
        assert_eq!(cur.look(&hex::encode(&spk), &Hash256(txid(&lock)).to_hex(), 0, 5000), Seen::Locked { confs: 1 });
    }

    #[test]
    fn foreign_blocks_must_keep_the_rules() {
        let mut f = Fake::new(40);
        f.foreign = true;
        let mut w = Watch::default();
        // Bits bleiben immer gleich: das ist nicht, was Pepecoins Regel verlangt, sobald die Zeiten abweichen
        let r = w.step(FORM(), &f, NOW);
        let want = arcade_chain::pepecoin::next_bits(&PEPECOIN_MAIN, 20, 0x1e0f_ffff, 1_700_000_060, Some(1_700_000_000), 1_700_000_120);
        assert_eq!(r.is_ok(), want == 0x1e0f_ffff, "{r:?}");
        // falsche Hoehe in der Coinbase
        let b = f.block(&f.hash_at(20).unwrap()).unwrap();
        assert!(Watch::check(&PEPECOIN_MAIN, &b, 21, &[], NOW).is_err());
        // Zeit zu weit in der Zukunft
        assert!(Watch::check(&PEPECOIN_MAIN, &b, 20, &[], 1_600_000_000).is_err());
        // ein leichterer Block als verlangt
        let p = f.block(&f.hash_at(19).unwrap()).unwrap().header;
        let g = f.block(&f.hash_at(18).unwrap()).unwrap().header;
        let hard = |mut h: Header| {
            h.bits = 0x1b0f_ffff;
            h
        };
        assert!(Watch::check(&PEPECOIN_MAIN, &b, 20, &[hard(p), hard(g)], NOW).is_err());
    }

    #[test]
    fn a_branch_with_less_or_equal_work_loses() {
        assert!(work(0x1b0f_ffff) > work(0x1e0f_ffff) * 1000.0);
        assert_eq!(work(0), 0.0);
        assert_eq!(agreed(&[]), None);
        let (a, b) = ("11".repeat(32), "22".repeat(32));
        assert_eq!(agreed(&[a.clone()]), None);
        assert!(agreed(&[a.clone(), a.clone()]).is_some());
        assert_eq!(agreed(&[a.clone(), a, b]), None);
    }

    /// Gegen den laufenden Kotia-Knoten (nur lesen): cargo test live_kotia -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_kotia() {
        let src = Own(crate::wallets::own_port("kot").unwrap(), &KOTIA_MAIN);
        // eine echte Ausgabe eines Blocks etwas unter der Spitze beobachten
        let at = src.best().unwrap() - 12;
        let b = src.block(&src.hash_at(at).unwrap()).unwrap();
        let t = b.txs.last().unwrap();
        let (v, o) = t.outputs.iter().enumerate().find(|(_, o)| o.value > 0).unwrap();
        let mut w = Watch::default();
        w.add(&hex::encode(&o.script_pubkey));
        while !w.step(&KOTIA_MAIN, &src, crate::now()).unwrap() {}
        let seen = w.look(&hex::encode(&o.script_pubkey), &t.txid.to_hex(), v as u32, o.value);
        println!("Spitze {:?}, Ausgabe aus Block {at}: {seen:?}", w.tip());
        assert_ne!(seen, Seen::Pending);
    }

    #[test]
    fn kotia_header_survives_saving() {
        let raw = hex::decode(std::fs::read_to_string(format!("{}/src/testdata/kotia-1543000.hex", env!("CARGO_MANIFEST_DIR"))).unwrap().trim()).unwrap();
        let b = Block::parse_with(&raw, &KOTIA_MAIN.format).unwrap();
        let mut w = Watch::default();
        w.apply(&b, 1_543_000);
        let w2 = Watch::from_json(&KOTIA_MAIN, &w.to_json()).unwrap();
        assert_eq!(w2.rows[0].id, b.id);
    }
}
