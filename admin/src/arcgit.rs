//! Repositories der ARCADE-Chain (Arcade Git), aus den geliehenen und selbst geprueften ARCADE-Bloecken: ein
//! eigener Ledger fuer @tags (mit dem Ablauf der ARCADE-Chain) und Repositories, nach den Regeln von arcade-v1
//! (arcl/: tags.rs, repos.rs, extract.rs, payload.rs unveraendert; der Ablauf ueber Bloecke wie engine.rs dort:
//! connect, tag_sweep/settle/touch/release/reveal, activity, repo, EngineTags, EngineRepos - gleiche Tabellen und
//! Schluessel, nur ohne Chain-Nummer davor).
//!
//! Lese-Schnittstelle fuer Apps wie arcade-v1 (arcgit.rs page_read):
//!   GET /r/git/repos?owner=   GET /r/git/repo?name=@o/n   GET /r/git/items?repo=@o/n[&number=]
//! Antwort {ok, result} oder {ok:false, error}.
//!
//! Absender einer Arcade-Transaktion ist die Adresse ihres ersten Inputs (Class C) bzw. die mit dem meisten Wert
//! (Class B) - aus den Ausgaben, die sie ausgibt. Dafuer fuehrt der Ledger die unverbrauchten Ausgaben der Kette mit.
//! Reorgs: je Block ein Journal der Aenderungen (die letzten KEEP Bloecke); tiefer -> neu von Block 0.

use std::collections::{BTreeMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use arcade_chain::params::ChainParams;
use arcade_chain::Block;
use serde_json::{json, Value};

use crate::arcl::{extract, payload, repos, tags};

/// Die Chain-Nummer fuer die Regel-Schalter in arcl (eine Kette hier)
const C: u16 = 0;
/// Bloecke, die rueckgaengig gemacht werden koennen
const KEEP: usize = 300;
/// Bloecke je Abruf beim Leiher
const BATCH: u32 = 20;

// Tabellen (engine.rs)
const META: &str = "meta";
const TAG: &str = "tag";
const TAG_BY_ADDRESS: &str = "tag_by_address";
const TAG_SEEN: &str = "tag_seen";
const TAG_DUE: &str = "tag_due";
const TAG_REL: &str = "tag_released";
const TAG_COMMIT: &str = "tag_commit";
const TAG_PEND: &str = "tag_pending";
const TAG_WIN: &str = "tag_window";
const REPO: &str = "repo";
const REPO_MAINT: &str = "repo_maintainer";
const REPO_LOG: &str = "repo_log";
const REPO_ITEM: &str = "repo_item";
const REPO_EVENT: &str = "repo_event";
/// A:// op 7 (engine.rs A_WALLET): Autor|00|coin|00|Adresse -> {h, txid}; Autor|01 -> {set}
const A_WALLET: &str = "a_wallet";
/// unverbrauchte Ausgaben: txid(32)|vout u32 -> Wert u64 | Skript
const UTXO: &str = "utxo";
/// Atomic Swaps: txid des Angebots -> Zeile (swap()); Adresse|00|txid -> leer (Maker und Annehmer)
const SWAP: &str = "swap";
const SWAP_BY: &str = "swap_by";

type Changes = Vec<(Vec<u8>, Option<Vec<u8>>)>;

#[derive(Default)]
struct Led {
    kv: BTreeMap<Vec<u8>, Vec<u8>>,
    /// Hoehe des letzten verarbeiteten Blocks; None = noch keiner
    height: Option<u32>,
    /// Kennungen der letzten Bloecke (Reorg-Erkennung)
    ids: BTreeMap<u32, [u8; 32]>,
    /// je Block die alten Werte, die er geaendert hat
    undo: VecDeque<(u32, Changes)>,
    journal: Option<Changes>,
    /// Ausgaben, die nicht gefunden wurden (sollte 0 bleiben)
    missing: u64,
}

fn tk(table: &str, k: &[u8]) -> Vec<u8> {
    let mut v = table.as_bytes().to_vec();
    v.push(0);
    v.extend_from_slice(k);
    v
}

/// Schluessel wie engine.rs k(c): zwei Bytes Chain-Nummer davor (damit die Versaetze in den Tabellen dieselben sind)
fn k() -> Vec<u8> {
    C.to_be_bytes().to_vec()
}

fn be_u64(b: &[u8], at: usize) -> u64 {
    b.get(at..at + 8).and_then(|x| x.try_into().ok()).map(u64::from_be_bytes).unwrap_or(0)
}

impl Led {
    fn get(&self, t: &str, key: &[u8]) -> Option<Vec<u8>> {
        self.kv.get(&tk(t, key)).cloned()
    }
    fn note(&mut self, full: &[u8]) {
        if let Some(j) = self.journal.as_mut() {
            let old = self.kv.get(full).cloned();
            j.push((full.to_vec(), old));
        }
    }
    fn put(&mut self, t: &str, key: &[u8], v: &[u8]) {
        let f = tk(t, key);
        self.note(&f);
        self.kv.insert(f, v.to_vec());
    }
    fn del(&mut self, t: &str, key: &[u8]) {
        let f = tk(t, key);
        if self.kv.contains_key(&f) {
            self.note(&f);
            self.kv.remove(&f);
        }
    }
    /// (Schluessel ohne Tabelle, Wert) aller Eintraege mit diesem Anfang
    fn scan(&self, t: &str, prefix: &[u8]) -> Vec<(Vec<u8>, Vec<u8>)> {
        let start = tk(t, prefix);
        let skip = t.len() + 1;
        self.kv.range(start.clone()..).take_while(|(key, _)| key.starts_with(&start)).map(|(key, v)| (key[skip..].to_vec(), v.clone())).collect()
    }
    fn jget(&self, t: &str, key: &[u8]) -> Option<Value> {
        self.get(t, key).and_then(|v| serde_json::from_slice(&v).ok())
    }
    fn jput(&mut self, t: &str, key: &[u8], v: &Value) {
        self.put(t, key, v.to_string().as_bytes())
    }
    fn meta_u64(&self, name: &str) -> Option<u64> {
        self.get(META, &[k(), name.as_bytes().to_vec()].concat()).map(|v| be_u64(&v, 0))
    }
    fn meta_set(&mut self, name: &str, v: u64) {
        self.put(META, &[k(), name.as_bytes().to_vec()].concat(), &v.to_be_bytes())
    }
    fn tkey(t: &str) -> Vec<u8> {
        [k(), t.as_bytes().to_vec()].concat()
    }

    /// Einen Block zuruecknehmen (den obersten)
    fn undo_top(&mut self) -> bool {
        let Some((h, ch)) = self.undo.pop_back() else { return false };
        for (key, old) in ch.into_iter().rev() {
            match old {
                Some(v) => self.kv.insert(key, v),
                None => self.kv.remove(&key),
            };
        }
        self.ids.remove(&h);
        self.height = if h > start() { Some(h - 1) } else { None };
        true
    }
}

// ------------------------------------------------------------------ Tabellen-Zugriffe (EngineTags, EngineRepos)

struct Tags<'a> {
    l: &'a mut Led,
}

impl tags::TagStore for Tags<'_> {
    type E = std::convert::Infallible;
    fn tag(&self, t: &str) -> Result<Option<tags::TagRow>, Self::E> {
        Ok(self.l.jget(TAG, &Led::tkey(t)).map(|v| tags::TagRow {
            address: v["a"].as_str().unwrap_or("").into(),
            claimed_txid: v["t"].as_str().unwrap_or("").into(),
            block_height: v["h"].as_u64().unwrap_or(0) as u32,
            position: v["p"].as_u64().unwrap_or(0) as u32,
        }))
    }
    fn tag_of(&self, a: &str) -> Result<Option<String>, Self::E> {
        Ok(self.l.get(TAG_BY_ADDRESS, &Led::tkey(a)).map(|v| String::from_utf8_lossy(&v).into_owned()))
    }
    fn set(&mut self, t: &str, r: tags::TagRow) -> Result<(), Self::E> {
        self.l.jput(TAG, &Led::tkey(t), &json!({"a": r.address, "t": r.claimed_txid, "h": r.block_height, "p": r.position}));
        self.l.put(TAG_BY_ADDRESS, &Led::tkey(&r.address), t.as_bytes());
        Ok(())
    }
    fn remove(&mut self, t: &str, a: &str) -> Result<(), Self::E> {
        self.l.del(TAG, &Led::tkey(t));
        self.l.del(TAG_BY_ADDRESS, &Led::tkey(a));
        Ok(())
    }
}

fn tag_of(l: &mut Led, a: &str) -> Option<String> {
    let s = Tags { l };
    match tags::TagStore::tag_of(&s, a) {
        Ok(v) => v,
        Err(never) => match never {},
    }
}

fn tag_row(l: &mut Led, t: &str) -> Option<tags::TagRow> {
    let s = Tags { l };
    match tags::TagStore::tag(&s, t) {
        Ok(v) => v,
        Err(never) => match never {},
    }
}

fn tag_apply(l: &mut Led, op: &tags::TagOp, sender: &str, reference: Option<&str>, txid: &str, h: u32, pos: u32) -> Result<(), &'static str> {
    let mut s = Tags { l };
    match tags::apply(&mut s, op, sender, reference, txid, h, pos) {
        Ok(r) => r,
        Err(never) => match never {},
    }
}

struct Repos<'a> {
    l: &'a mut Led,
    h: u32,
    pos: u32,
    txid: String,
}

impl repos::RepoStore for Repos<'_> {
    type E = std::convert::Infallible;
    fn next_number(&mut self, f: &str) -> Result<u32, Self::E> {
        let key = [k(), b"repo_items:".to_vec(), f.as_bytes().to_vec()].concat();
        let n = self.l.get(META, &key).map(|v| be_u64(&v, 0)).unwrap_or(0) + 1;
        self.l.put(META, &key, &n.to_be_bytes());
        Ok(n as u32)
    }
    fn item(&self, f: &str, n: u32) -> Result<Option<repos::Item>, Self::E> {
        Ok(self.l.jget(REPO_ITEM, &item_key(f, n)).and_then(|v| {
            Some(repos::Item {
                kind: v["k"].as_u64()? as u8,
                by: v["by"].as_str()?.into(),
                state: v["s"].as_u64()? as u8,
                body: hex::decode(v["b"].as_str()?).ok()?.try_into().ok()?,
            })
        }))
    }
    fn set_item(&mut self, f: &str, n: u32, it: &repos::Item) -> Result<(), Self::E> {
        let key = item_key(f, n);
        let (h, txid) = match self.l.jget(REPO_ITEM, &key) {
            Some(old) => (old["h"].clone(), old["txid"].clone()),
            None => (json!(self.h), json!(self.txid)),
        };
        self.l.jput(REPO_ITEM, &key, &json!({"k": it.kind, "by": it.by, "s": it.state, "b": hex::encode(it.body), "h": h, "txid": txid}));
        Ok(())
    }
    fn event(&mut self, f: &str, n: u32, by: &str, what: &str, verdict: u8, hash: &[u8; 32]) -> Result<(), Self::E> {
        let key = [item_key(f, n), self.h.to_be_bytes().to_vec(), self.pos.to_be_bytes().to_vec()].concat();
        self.l.jput(REPO_EVENT, &key, &json!({"by": by, "w": what, "v": verdict, "b": hex::encode(hash), "txid": self.txid}));
        Ok(())
    }
    fn repo(&self, f: &str) -> Result<Option<repos::Repo>, Self::E> {
        Ok(self.l.jget(REPO, &Led::tkey(f)).and_then(|v| {
            Some(repos::Repo {
                manifest: hex::decode(v["m"].as_str()?).ok()?.try_into().ok()?,
                fork: v["fork"].as_str().map(String::from),
                pushes: v["n"].as_u64().unwrap_or(0),
            })
        }))
    }
    fn set_repo(&mut self, f: &str, r: &repos::Repo, by: &str) -> Result<(), Self::E> {
        let m = hex::encode(r.manifest);
        self.l.jput(REPO, &Led::tkey(f), &json!({"m": m, "fork": r.fork, "n": r.pushes, "h": self.h, "txid": self.txid, "by": by}));
        let key = [repo_pre(f), self.h.to_be_bytes().to_vec(), self.pos.to_be_bytes().to_vec()].concat();
        self.l.jput(REPO_LOG, &key, &json!({"m": m, "by": by, "txid": self.txid}));
        Ok(())
    }
    fn is_maintainer(&self, f: &str, t: &str) -> Result<bool, Self::E> {
        Ok(self.l.get(REPO_MAINT, &[repo_pre(f), t.as_bytes().to_vec()].concat()).is_some())
    }
    fn set_maintainer(&mut self, f: &str, t: &str, on: bool) -> Result<(), Self::E> {
        let key = [repo_pre(f), t.as_bytes().to_vec()].concat();
        if on {
            self.l.put(REPO_MAINT, &key, b"");
        } else {
            self.l.del(REPO_MAINT, &key);
        }
        Ok(())
    }
}

/// C|owner/name|00
fn repo_pre(f: &str) -> Vec<u8> {
    [k(), f.as_bytes().to_vec(), vec![0]].concat()
}

/// C|owner/name|00|number
fn item_key(f: &str, n: u32) -> Vec<u8> {
    [repo_pre(f), n.to_be_bytes().to_vec()].concat()
}

// ------------------------------------------------------------------ Ablauf eines Blocks (engine.rs connect)

struct Rtx<'t> {
    tx: &'t arcade_chain::Tx,
    pos: u32,
    atx: extract::ArcadeTx,
    prev: Vec<extract::Prevout>,
    txid: String,
}

struct Ctx {
    h: u32,
    time: u64,
    x: tags::Expiry,
}

fn tag_touch(l: &mut Led, c: &Ctx, tag: &str, time: u64) {
    if let Some(old) = l.jget(TAG_SEEN, &Led::tkey(tag)) {
        let t = old["t"].as_u64().unwrap_or(0);
        if t >= time {
            return;
        }
        l.del(TAG_DUE, &[k(), c.x.due(t).to_be_bytes().to_vec(), tag.as_bytes().to_vec()].concat());
    }
    l.jput(TAG_SEEN, &Led::tkey(tag), &json!({"t": time, "h": c.h}));
    l.put(TAG_DUE, &[k(), c.x.due(time).to_be_bytes().to_vec(), tag.as_bytes().to_vec()].concat(), b"");
}

fn tag_forget(l: &mut Led, c: &Ctx, tag: &str) {
    if let Some(old) = l.jget(TAG_SEEN, &Led::tkey(tag)) {
        l.del(TAG_DUE, &[k(), c.x.due(old["t"].as_u64().unwrap_or(0)).to_be_bytes().to_vec(), tag.as_bytes().to_vec()].concat());
        l.del(TAG_SEEN, &Led::tkey(tag));
    }
}

fn tag_sweep(l: &mut Led, c: &Ctx, time: u64) {
    let from = match l.meta_u64("tag_swept") {
        Some(t) => t + 1,
        None => time,
    };
    let mut due: Vec<String> = Vec::new();
    if time >= from && time - from > 1_000_000 {
        for (key, _) in l.scan(TAG_DUE, &k()) {
            if be_u64(&key, 2) <= time {
                due.push(String::from_utf8_lossy(&key[10..]).into_owned());
            }
        }
    } else {
        for sec in from..=time {
            for (key, _) in l.scan(TAG_DUE, &[k(), sec.to_be_bytes().to_vec()].concat()) {
                due.push(String::from_utf8_lossy(&key[10..]).into_owned());
            }
        }
    }
    for tag in due {
        tag_release(l, c, &tag, time);
    }
    l.meta_set("tag_swept", time.max(from.saturating_sub(1)));
}

fn tag_release(l: &mut Led, c: &Ctx, tag: &str, time: u64) {
    tag_forget(l, c, tag);
    let Some(row) = tag_row(l, tag) else { return };
    let mut s = Tags { l };
    let _ = tags::TagStore::remove(&mut s, tag, &row.address);
    l.jput(TAG_REL, &Led::tkey(tag), &json!({"h": c.h, "t": time, "a": row.address}));
    l.put(TAG_WIN, &[k(), (c.h + c.x.reveal_blocks).to_be_bytes().to_vec(), tag.as_bytes().to_vec()].concat(), b"");
}

fn tag_settle(l: &mut Led, c: &Ctx, time: u64) {
    for (key, _) in l.scan(TAG_WIN, &[k(), c.h.to_be_bytes().to_vec()].concat()) {
        l.del(TAG_WIN, &key);
        let tag = String::from_utf8_lossy(&key[6..]).into_owned();
        let Some(p) = l.jget(TAG_PEND, &Led::tkey(&tag)) else { continue };
        l.del(TAG_PEND, &Led::tkey(&tag));
        let sender = p["a"].as_str().unwrap_or("").to_string();
        let old = tag_of(l, &sender);
        let txid = p["txid"].as_str().unwrap_or("").to_string();
        if tag_apply(l, &tags::TagOp::Claim(tag.clone()), &sender, None, &txid, c.h, p["p"].as_u64().unwrap_or(0) as u32).is_ok() {
            if let Some(o) = old.filter(|o| *o != tag) {
                tag_forget(l, c, &o);
            }
            tag_touch(l, c, &tag, time);
        }
    }
}

fn fee_of(r: &Rtx) -> u64 {
    let ins: u64 = r.prev.iter().map(|p| p.value).sum();
    let outs: u64 = r.tx.outputs.iter().map(|o| o.value).sum();
    ins.saturating_sub(outs)
}

fn tag_expiry_op(l: &mut Led, c: &Ctx, r: &Rtx, op: tags::ExpiryOp) -> Result<(), String> {
    match op {
        tags::ExpiryOp::Commit(cm) => {
            let key = [k(), cm.to_vec()].concat();
            if l.get(TAG_COMMIT, &key).is_some() {
                return Err("that commitment is already on the chain".into());
            }
            l.jput(TAG_COMMIT, &key, &json!({"h": c.h, "p": r.pos}));
            Ok(())
        }
        tags::ExpiryOp::CheckIn(t) => {
            match tag_row(l, &t) {
                Some(row) if row.address == r.atx.sender => {}
                _ => return Err("a check-in is for your own tag".into()),
            }
            if fee_of(r) < c.x.checkin_fee {
                return Err(format!("a check-in pays at least {} in fees", c.x.checkin_fee));
            }
            tag_touch(l, c, &t, c.time);
            Ok(())
        }
    }
}

fn tag_reveal(l: &mut Led, c: &Ctx, r: &Rtx, tag: &str) -> Option<Result<(), String>> {
    let rel = l.jget(TAG_REL, &Led::tkey(tag))?;
    let rel_h = rel["h"].as_u64().unwrap_or(0) as u32;
    if c.h >= rel_h + c.x.reveal_blocks {
        return None;
    }
    let Some(salt) = tags::claim_salt(&r.atx.payload) else {
        return Some(Err(format!("@{tag} was released at block {rel_h}: until block {} a claim needs a commitment made ahead", rel_h + c.x.reveal_blocks)));
    };
    let Some(cm) = l.jget(TAG_COMMIT, &[k(), tags::commitment(tag, &r.atx.sender, &salt).to_vec()].concat()) else {
        return Some(Err("no commitment on the chain for this claim".into()));
    };
    let (ch, cp) = (cm["h"].as_u64().unwrap_or(0), cm["p"].as_u64().unwrap_or(0));
    if ch >= c.h as u64 {
        return Some(Err("the commitment must be in an earlier block than the claim".into()));
    }
    if let Some(best) = l.jget(TAG_PEND, &Led::tkey(tag)) {
        if (best["ch"].as_u64().unwrap_or(0), best["cp"].as_u64().unwrap_or(0)) <= (ch, cp) {
            return Some(Err("an earlier commitment claims it".into()));
        }
    }
    l.jput(TAG_PEND, &Led::tkey(tag), &json!({"ch": ch, "cp": cp, "a": r.atx.sender, "txid": r.txid, "h": c.h, "p": r.pos}));
    Some(Ok(()))
}

fn activity(l: &mut Led, c: &Ctx, r: &Rtx) {
    if let Some(t) = tag_of(l, &r.atx.sender) {
        tag_touch(l, c, &t, c.time);
    }
}

fn repo(l: &mut Led, c: &Ctx, r: &Rtx) -> Result<(), String> {
    let op = match repos::parse(&r.atx.payload) {
        Some(Ok(op)) => op,
        Some(Err(e)) => return Err(format!("malformed repository record: {e}")),
        None => return Err("malformed repository record".into()),
    };
    let v4 = repos::base_checked(C, c.h as u64);
    if !v4 && matches!(op, repos::RepoOp::PushOnto { .. }) {
        return Err("malformed repository record: unknown repository op".into());
    }
    let me = tag_of(l, &r.atx.sender);
    let mut st = Repos { l, h: c.h, pos: r.pos, txid: r.txid.clone() };
    match repos::apply_at(&mut st, &op, me.as_deref(), v4) {
        Ok(res) => res.map_err(String::from),
        Err(never) => match never {},
    }
}

fn tag(l: &mut Led, c: &Ctx, r: &Rtx) -> Result<(), String> {
    let p = &r.atx.payload;
    let d = &p[4..];
    if d.len() < 7 {
        return Err("malformed tag: not a tag payload".into());
    }
    if d[4] != 1 {
        return Err(format!("malformed tag: tag version {} is not readable here", d[4]));
    }
    match tags::parse_expiry_op(p) {
        Some(Ok(op)) => return tag_expiry_op(l, c, r, op),
        Some(Err(e)) => return Err(format!("that tag record is not valid: {e}")),
        None => {}
    }
    let op = match tags::parse(p) {
        Some(Ok(op)) => op,
        Some(Err(e)) => return Err(format!("that tag cannot be claimed: {e}")),
        None => return Err("malformed tag: unknown tag kind".into()),
    };
    if let tags::TagOp::Claim(t) = &op {
        if let Some(res) = tag_reveal(l, c, r, t) {
            return res;
        }
    }
    let had = tag_of(l, &r.atx.sender);
    let res = tag_apply(l, &op, &r.atx.sender, r.atx.reference.as_deref(), &r.txid, c.h, r.pos);
    if res.is_ok() {
        let t = match &op {
            tags::TagOp::Claim(t) | tags::TagOp::Transfer(t) => t,
        };
        if let Some(o) = had.filter(|o| o != t) {
            if matches!(op, tags::TagOp::Claim(_)) {
                tag_forget(l, c, &o);
            }
        }
        tag_forget(l, c, t);
        tag_touch(l, c, t, c.time);
    }
    res.map_err(String::from)
}

/// engine.rs any_data, beschraenkt auf das, was dieser Ledger fuehrt (A:// und Inschriften liest er nicht)
fn any_data(l: &mut Led, c: &Ctx, r: &Rtx, data: &[u8]) -> Result<(), String> {
    if data.len() >= 5 && &data[..4] == b"A://" {
        return wallets(l, c, r, data);
    }
    if data.len() >= 6 && &data[..4] == crate::swaps::MAGIC {
        return swap(l, c, r, data);
    }
    if data.len() >= 6 && &data[..4] == repos::MARKER {
        return repo(l, c, r);
    }
    if !(data.len() >= 6 && &data[..4] == b"INSC") {
        return Ok(());
    }
    if data[5] == 3 || data[5] == 4 || data[5] == tags::KIND_CHECKIN || data[5] == tags::KIND_COMMIT {
        return tag(l, c, r);
    }
    Ok(())
}

/// A:// op 7 wie engine.rs aproto (AOp::Wallets): unter der Hoehe von known_from unbekannt; jeder Beweis muss stimmen;
/// ein hoeherer Satz ersetzt die Beweise des Autors, derselbe ergaenzt, ein niedrigerer aendert nichts
fn wallets(l: &mut Led, c: &Ctx, r: &Rtx, data: &[u8]) -> Result<(), String> {
    use crate::arcl::aproto;
    let Some(rec) = aproto::parse_wallets(data) else { return Ok(()) };
    if !aproto::known_from(crate::arc::NET).is_some_and(|f| c.h as u64 >= f) {
        return Ok(());
    }
    let (set, proofs) = rec.map_err(str::to_string)?;
    let me = r.atx.sender.clone();
    if proofs.iter().any(|w| !aproto::wallet_proof_ok(&me, w)) {
        return Ok(());
    }
    let pre = [k(), me.as_bytes().to_vec(), vec![0]].concat();
    let set_key = [k(), me.as_bytes().to_vec(), vec![1]].concat();
    match l.jget(A_WALLET, &set_key).and_then(|v| v["set"].as_u64()) {
        Some(n) if set < n => return Ok(()),
        Some(n) if set == n => {}
        _ => {
            for (key, _) in l.scan(A_WALLET, &pre) {
                l.del(A_WALLET, &key);
            }
            l.jput(A_WALLET, &set_key, &json!({"set": set}));
        }
    }
    for w in proofs {
        let key = [pre.clone(), w.coin.as_bytes().to_vec(), vec![0], w.address.as_bytes().to_vec()].concat();
        l.jput(A_WALLET, &key, &json!({"h": c.h, "txid": r.txid}));
    }
    Ok(())
}


/// Atomic Swaps (Testnet, swaps.rs): "SWAP" 01 01 Angebot / 02 Annahme / 03 Rueckzug.
/// Ein Angebot braucht einen @tag; je Maker hoechstens EIN offenes, nicht abgelaufenes Angebot (Phase 1).
/// Annehmen: offen, nicht abgelaufen, nicht der Maker selbst, Annehmer mit @tag, Frist d >= dmin.
fn swap(l: &mut Led, c: &Ctx, r: &Rtx, data: &[u8]) -> Result<(), String> {
    use crate::swaps::{offer_ok, parse, take_ok, Rec};
    let Some(rec) = parse(data) else { return Ok(()) };
    let me = r.atx.sender.clone();
    if tag_of(l, &me).is_none() {
        return Err("a swap needs an @name".into());
    }
    match rec {
        Rec::Offer { x, n, y, m, dmin, pubk, exp } => {
            if !offer_ok(x, n, y, m, dmin, &pubk, exp, c.h) {
                return Err("swap offer out of bounds".into());
            }
            let by = [k(), me.as_bytes().to_vec(), vec![0]].concat();
            for (key, _) in l.scan(SWAP_BY, &by) {
                let id = &key[by.len()..];
                if let Some(o) = l.jget(SWAP, &[k(), id.to_vec()].concat()) {
                    if o["state"] == "open" && o["exp"].as_u64().unwrap_or(0) > c.h as u64 {
                        return Err("one open swap offer per maker".into());
                    }
                }
            }
            let id = r.txid.clone();
            l.jput(SWAP, &[k(), id.as_bytes().to_vec()].concat(), &json!({
                "id": id, "maker": me, "x": x, "n": n, "y": y, "m": m, "dmin": dmin, "pub": hex::encode(pubk),
                "exp": exp, "state": "open", "h": c.h, "time": c.time}));
            l.put(SWAP_BY, &[by, id.as_bytes().to_vec()].concat(), &[]);
        }
        Rec::Take { offer, h, d, pubk, lock, vout, t } => {
            let id = hex::encode(offer);
            let key = [k(), id.as_bytes().to_vec()].concat();
            let Some(mut o) = l.jget(SWAP, &key) else { return Err("no such swap offer".into()) };
            if o["state"] != "open" || o["exp"].as_u64().unwrap_or(0) < c.h as u64 {
                return Err("swap offer not open".into());
            }
            if o["maker"] == me.as_str() {
                return Err("the maker cannot take their own offer".into());
            }
            if !take_ok(d, o["dmin"].as_u64().unwrap_or(u64::MAX) as u16, &pubk) {
                return Err("swap take out of bounds".into());
            }
            o["state"] = json!("taken");
            o["take"] = json!({"taker": me, "H": hex::encode(h), "d": d, "pub": hex::encode(pubk),
                "lock": hex::encode(lock), "vout": vout, "T": t, "t": c.time, "h": c.h, "txid": r.txid});
            l.jput(SWAP, &key, &o);
            l.put(SWAP_BY, &[k(), me.as_bytes().to_vec(), vec![0], id.as_bytes().to_vec()].concat(), &[]);
        }
        Rec::Cancel { offer } => {
            let id = hex::encode(offer);
            let key = [k(), id.as_bytes().to_vec()].concat();
            let Some(mut o) = l.jget(SWAP, &key) else { return Err("no such swap offer".into()) };
            if o["maker"] != me.as_str() || o["state"] != "open" {
                return Err("only the maker can withdraw an open offer".into());
            }
            o["state"] = json!("cancelled");
            o["cancel"] = json!({"h": c.h, "txid": r.txid});
            l.jput(SWAP, &key, &o);
        }
    }
    Ok(())
}

/// Alle SWAP-Angebote des Ledgers (Zeilen wie swap() sie schreibt; "id" = txid des Angebots)
pub fn swap_rows() -> Vec<Value> {
    let l = led().lock().unwrap();
    l.scan(SWAP, &k()).into_iter().filter_map(|(_, v)| serde_json::from_slice(&v).ok()).collect()
}

/// Ein SWAP-Angebot nach txid
pub fn swap_row(id: &str) -> Option<Value> {
    led().lock().unwrap().jget(SWAP, &[k(), id.to_ascii_lowercase().as_bytes().to_vec()].concat())
}
fn utxo_key(txid: &[u8; 32], vout: u32) -> Vec<u8> {
    [txid.to_vec(), vout.to_be_bytes().to_vec()].concat()
}

/// Ein Block (engine.rs connect, dazu die unverbrauchten Ausgaben)
fn connect(l: &mut Led, p: &ChainParams, x: tags::Expiry, h: u32, b: &Block) {
    l.journal = Some(Vec::new());
    let c = Ctx { h, time: b.header.time as u64, x };
    tag_sweep(l, &c, c.time);
    tag_settle(l, &c, c.time);
    let marker = extract::class_b_marker(p);
    for (pos, tx) in b.txs.iter().enumerate() {
        // was der Eingang ausgibt (vor dem Verbrauchen), dann die Ausgaben dieses Eingangs dazu
        let mut prev = Vec::new();
        if !tx.is_coinbase() {
            for i in &tx.inputs {
                let key = utxo_key(&i.prevout.txid.0, i.prevout.vout);
                match l.get(UTXO, &key) {
                    Some(v) => {
                        prev.push(extract::Prevout { value: be_u64(&v, 0), script: v[8..].to_vec() });
                        l.del(UTXO, &key);
                    }
                    None => l.missing += 1,
                }
            }
        }
        for (n, o) in tx.outputs.iter().enumerate() {
            if o.script_pubkey.first() == Some(&0x6a) {
                continue; // OP_RETURN wird nie ausgegeben
            }
            let mut v = o.value.to_be_bytes().to_vec();
            v.extend_from_slice(&o.script_pubkey);
            l.put(UTXO, &utxo_key(&tx.txid.0, n as u32), &v);
        }
        if extract::detect_class(tx, &marker, p).is_none() {
            continue;
        }
        let Some(Ok(atx)) = extract::extract(tx, &prev, p) else { continue };
        let r = Rtx { tx, pos: pos as u32, txid: tx.txid.to_hex(), atx, prev };
        let Ok(d) = payload::decode(&r.atx.payload) else { continue };
        if let payload::Msg::AnyData(data) = &d.msg {
            let _ = any_data(l, &c, &r, data);
        }
        activity(l, &c, &r);
    }
    let ch = l.journal.take().unwrap_or_default();
    l.undo.push_back((h, ch));
    while l.undo.len() > KEEP {
        l.undo.pop_front();
    }
    l.ids.insert(h, b.id.0);
    while l.ids.len() > KEEP + 1 {
        let first = *l.ids.keys().next().unwrap();
        l.ids.remove(&first);
    }
    l.height = Some(h);
}

// ------------------------------------------------------------------ Regeln der Kette, Zustand, Speichern

fn start() -> u32 {
    crate::arc::params().index_start
}

/// Ablauf der @tags (arcade-v1 arcsvc.rs, Standardwerte; arctest.json setzt keine eigenen)
fn expiry() -> tags::Expiry {
    use arcade_arc::params::{BLOCK_SECONDS, COIN};
    tags::Expiry { idle: 365 * 86_400, grace: 30 * 86_400, reveal_blocks: (86_400 / BLOCK_SECONDS) as u32, checkin_fee: COIN / 10, warn: 90 * 86_400 }
}

fn led() -> &'static Mutex<Led> {
    static L: OnceLock<Mutex<Led>> = OnceLock::new();
    L.get_or_init(Default::default)
}

fn file() -> PathBuf {
    crate::appnets::state_path("arcgit.bin")
}

fn w32(o: &mut Vec<u8>, n: usize) {
    o.extend_from_slice(&(n as u32).to_le_bytes());
}

fn save(l: &Led) {
    let mut o = b"ARCGIT2\n".to_vec();
    o.extend_from_slice(&l.height.unwrap_or(u32::MAX).to_le_bytes());
    w32(&mut o, l.ids.len());
    for (h, id) in &l.ids {
        o.extend_from_slice(&h.to_le_bytes());
        o.extend_from_slice(id);
    }
    w32(&mut o, l.kv.len());
    for (key, v) in &l.kv {
        w32(&mut o, key.len());
        o.extend_from_slice(key);
        w32(&mut o, v.len());
        o.extend_from_slice(v);
    }
    w32(&mut o, l.undo.len());
    for (h, ch) in &l.undo {
        o.extend_from_slice(&h.to_le_bytes());
        w32(&mut o, ch.len());
        for (key, old) in ch {
            w32(&mut o, key.len());
            o.extend_from_slice(key);
            match old {
                Some(v) => {
                    o.push(1);
                    w32(&mut o, v.len());
                    o.extend_from_slice(v);
                }
                None => o.push(0),
            }
        }
    }
    let f = file();
    let tmp = f.with_extension("new");
    if std::fs::write(&tmp, &o).and_then(|_| std::fs::rename(&tmp, &f)).is_err() {
        crate::log("arcgit: kann den Ledger nicht speichern");
    }
}

fn load() -> Option<Led> {
    let b = std::fs::read(file()).ok()?;
    let mut i = 0usize;
    let mut take = |n: usize| -> Option<&[u8]> {
        let s = b.get(i..i + n)?;
        i += n;
        Some(s)
    };
    if take(8)? != b"ARCGIT2\n" {
        return None;
    }
    let mut l = Led::default();
    let h = u32::from_le_bytes(take(4)?.try_into().ok()?);
    l.height = (h != u32::MAX).then_some(h);
    let n = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
    for _ in 0..n {
        let h = u32::from_le_bytes(take(4)?.try_into().ok()?);
        l.ids.insert(h, take(32)?.try_into().ok()?);
    }
    let n = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
    for _ in 0..n {
        let kl = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
        let key = take(kl)?.to_vec();
        let vl = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
        l.kv.insert(key, take(vl)?.to_vec());
    }
    let n = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
    for _ in 0..n {
        let h = u32::from_le_bytes(take(4)?.try_into().ok()?);
        let m = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
        let mut ch = Vec::with_capacity(m);
        for _ in 0..m {
            let kl = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
            let key = take(kl)?.to_vec();
            let old = if take(1)?[0] == 1 {
                let vl = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
                Some(take(vl)?.to_vec())
            } else {
                None
            };
            ch.push((key, old));
        }
        l.undo.push_back((h, ch));
    }
    Some(l)
}

/// Ein Schritt: Reorg erkennen, die naechsten Bloecke verarbeiten. Ok(true) = es gibt noch mehr
fn step() -> Result<bool, String> {
    let tip = crate::arc::status()["headers"].as_u64().ok_or("ARCADE: no headers yet")? as u32;
    // Reorg: der oberste Block ist nicht mehr der der gefolgten Koepfe -> zuruecknehmen, bis er es ist
    loop {
        let mut l = led().lock().unwrap();
        let Some(h) = l.height else { break };
        let mine = l.ids.get(&h).copied();
        // der eigene Knoten ist noch nicht so weit (er synchronisiert, z.B. nach einem Neustart) oder antwortet nicht:
        // warten, nichts zuruecknehmen (sonst liest der Ledger jedes Mal von vorn)
        if h > tip {
            return Ok(false);
        }
        let now = Some(crate::arc::id_at(h as u64).ok_or("ARCADE node: no block id")?.0);
        if mine.is_some() && mine == now {
            break;
        }
        if !l.undo_top() {
            crate::log("arcgit: Reorg tiefer als das Journal, lese ARCADE neu von vorn");
            *l = Led::default();
            break;
        }
    }
    // Block 0 ist nur Zahlen (chain.rs Genesis), ohne Transaktionen, und wird nicht verliehen: er steht fuer sich
    {
        let mut l = led().lock().unwrap();
        if l.height.is_none() {
            let id = crate::arc::id_at(start() as u64).ok_or("ARCADE: no block 0")?;
            let n = carry_in(&mut l)?;
            crate::log(&format!("arcgit: Ledger-Snapshot aus Block 0 uebernommen: {n} @tags"));
            l.ids.insert(start(), id.0);
            l.height = Some(start());
        }
    }
    let height = led().lock().unwrap().height;
    let from = height.map(|h| h + 1).unwrap_or(start());
    if from > tip {
        return Ok(false);
    }
    let to = tip.min(from + BATCH - 1);
    let got = crate::appnets::arc_blocks(from, to)?;
    let p = crate::arc::params();
    let x = expiry();
    let mut l = led().lock().unwrap();
    if l.height != height {
        return Ok(true);
    }
    for (i, b) in got.iter().enumerate() {
        let h = from + i as u32;
        // jeder Block muss an den vorigen anschliessen
        if let Some(prev) = h.checked_sub(1).and_then(|p| l.ids.get(&p)) {
            if b.header.prev.0 != *prev {
                return Ok(true); // der naechste Schritt nimmt zurueck
            }
        }
        connect(&mut l, p, x, h, b);
    }
    let done = l.height.unwrap_or(0) >= tip;
    if done || l.height.unwrap_or(0) % 500 < BATCH {
        save(&l);
        crate::log(&format!("arcgit: Block {} von {tip}, fehlende Ausgaben {}", l.height.unwrap_or(0), l.missing));
    }
    Ok(!done)
}

/// Folgt der ARCADE-Chain, solange sie geliehen wird
pub fn run() {
    tags::set_expiry(C, Some(expiry()));
    repos::set_base_check_from(C, arcade_arc::params::rules_v4_from(&crate::arc::net()));
    std::thread::spawn(|| {
    // erst wenn appnets.rs das Zustands-Verzeichnis kennt
    while !crate::appnets::state_ready() {
        std::thread::sleep(Duration::from_secs(1));
    }
    if let Some(l) = load() {
        crate::log(&format!("arcgit: Ledger bis Block {:?} geladen", l.height));
        *led().lock().unwrap() = l;
    }
    loop {
        if !crate::appnets::arc_on() {
            std::thread::sleep(Duration::from_secs(30));
            continue;
        }
        match step() {
            Ok(true) => {}
            Ok(false) => std::thread::sleep(Duration::from_secs(15)),
            Err(e) => {
                crate::log(&format!("arcgit: {e}"));
                std::thread::sleep(Duration::from_secs(30));
            }
        }
    }
    });
}

// ------------------------------------------------------------------ Lesen (arcade-v1 arcledger.rs repo/repos/items)

/// Der Ledger-Snapshot der Heimat-Chain, den Block 0 nennt (arcade-v1 crates/arcaded/arctest-ledger.json; geprueft
/// gegen den Hash in Block 0): seine @tags vor Block 1, unter den Adress-Versionen der ARCADE-Chain (arcade-ledger
/// snapshot.rs import, nur die @tags: Tokens und Guthaben fuehrt dieser Ledger nicht). Ohne Ablauf-Uhr: die beginnt
/// mit der ersten Aktivitaet, wie dort.
const SNAPSHOT: &[u8] = include_bytes!("arctest-ledger.json");

fn carry_in(l: &mut Led) -> Result<usize, String> {
    use sha2::{Digest, Sha256};
    let want = crate::arc::ledger_hash().ok_or("ARCADE: block 0 names no ledger snapshot")?;
    if <[u8; 32]>::from(Sha256::digest(SNAPSHOT)) != want {
        return Err("ARCADE: the ledger snapshot here is not the one block 0 names".into());
    }
    let snap: Value = serde_json::from_slice(SNAPSHOT).map_err(|e| format!("snapshot: {e}"))?;
    let p = crate::arc::params();
    let mut n = 0;
    for (i, t) in snap["tags"].as_array().into_iter().flatten().enumerate() {
        let (Some(tag), Some(kind), Some(h)) = (t[0].as_str(), t[1].as_u64(), t[2].as_str()) else { continue };
        let Some(h) = hex::decode(h).ok().filter(|h| h.len() == 20) else { continue };
        let a = crate::arcl::address::base58check(if kind == 0 { p.p2pkh_version } else { p.p2sh_version }, &h);
        if l.get(TAG, &Led::tkey(tag)).is_some() || l.get(TAG_BY_ADDRESS, &Led::tkey(&a)).is_some() {
            continue;
        }
        l.jput(TAG, &Led::tkey(tag), &json!({"a": a, "t": "snapshot", "h": 0, "p": i}));
        l.put(TAG_BY_ADDRESS, &Led::tkey(&a), tag.as_bytes());
        n += 1;
    }
    Ok(n)
}

fn ready(l: &Led) -> Result<(), String> {
    match l.height {
        Some(_) => Ok(()),
        None => Err("this arcade is still reading the ARCADE chain".into()),
    }
}

fn repo_full(name: &str) -> Result<String, String> {
    repos::full_name(name, None).map_err(|e| format!("{name}: {e}"))
}

pub fn repos_of(owner: Option<&str>) -> Result<Value, String> {
    let l = led().lock().unwrap();
    ready(&l)?;
    let mut pre = k();
    if let Some(o) = owner {
        pre.extend_from_slice(format!("{}/", o.trim_start_matches('@').to_lowercase()).as_bytes());
    }
    let list: Vec<Value> = l.scan(REPO, &pre).into_iter().filter_map(|(key, v)| {
        let v: Value = serde_json::from_slice(&v).ok()?;
        Some(json!({"repo": format!("@{}", String::from_utf8_lossy(&key[2..])), "manifest": v["m"], "fork": v["fork"], "pushes": v["n"]}))
    }).collect();
    Ok(json!({"repos": list}))
}

pub fn repo_of(name: &str) -> Result<Value, String> {
    let full = repo_full(name)?;
    let l = led().lock().unwrap();
    ready(&l)?;
    let row = l.jget(REPO, &Led::tkey(&full)).ok_or_else(|| format!("no repository @{full} on the ARCADE chain"))?;
    let pre = repo_pre(&full);
    let maint: Vec<String> = l.scan(REPO_MAINT, &pre).into_iter().map(|(key, _)| String::from_utf8_lossy(&key[pre.len()..]).into_owned()).collect();
    let log: Vec<Value> = l.scan(REPO_LOG, &pre).into_iter().filter_map(|(key, v)| {
        let mut e: Value = serde_json::from_slice(&v).ok()?;
        e["height"] = json!(u32::from_be_bytes(key.get(pre.len()..pre.len() + 4)?.try_into().ok()?));
        Some(e)
    }).collect();
    Ok(json!({"repo": format!("@{full}"), "manifest": row["m"], "fork": row["fork"], "pushes": row["n"], "by": row["by"], "height": row["h"], "maintainers": maint, "log": log}))
}

/// Der Text eines Eintrags: sein Blob als JSON (fehlt er hier, wird er von den verbundenen Arcades geholt)
fn body_of(hash: &str) -> Value {
    let get = || crate::appnets::blob(hash).map(|x| x.2);
    let b = get().or_else(|| crate::arcblob::fetch(hash).ok().and_then(|_| get()));
    b.and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null)
}

pub fn items_of(repo: &str, only: Option<u32>) -> Result<Value, String> {
    let full = repo_full(repo)?;
    // erst die Zeilen (unter der Sperre), dann die Texte (die ein Holen ueber das Mesh brauchen koennen)
    let rows: Vec<(u32, Value, Vec<Value>)> = {
        let l = led().lock().unwrap();
        ready(&l)?;
        let pre = repo_pre(&full);
        let mut out = Vec::new();
        for (key, v) in l.scan(REPO_ITEM, &pre) {
            let Some(n) = key.get(pre.len()..pre.len() + 4).and_then(|b| b.try_into().ok()).map(u32::from_be_bytes) else { continue };
            if only.is_some_and(|o| o != n) {
                continue;
            }
            let v: Value = serde_json::from_slice(&v).unwrap_or(Value::Null);
            let epre = item_key(&full, n);
            let events: Vec<Value> = l.scan(REPO_EVENT, &epre).into_iter().filter_map(|(ek, ev)| {
                let mut e: Value = serde_json::from_slice(&ev).ok()?;
                e["height"] = json!(u32::from_be_bytes(ek.get(epre.len()..epre.len() + 4)?.try_into().ok()?));
                Some(e)
            }).collect();
            out.push((n, v, events));
        }
        out
    };
    let mut items = Vec::new();
    for (n, v, mut events) in rows {
        for e in events.iter_mut() {
            if matches!(e["w"].as_str(), Some("comment" | "review" | "open")) {
                e["text"] = body_of(e["b"].as_str().unwrap_or(""));
            }
        }
        let state = ["", "open", "closed", "merged"].get(v["s"].as_u64().unwrap_or(0) as usize).copied().unwrap_or("");
        items.push(json!({"number": n, "kind": if v["k"] == 2 { "pull" } else { "issue" }, "by": v["by"], "state": state,
                          "height": v["h"], "txid": v["txid"], "text": body_of(v["b"].as_str().unwrap_or("")), "events": events}));
    }
    Ok(json!({"repo": format!("@{full}"), "items": items}))
}

fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => match u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16) {
                Ok(v) => {
                    out.push(v);
                    i += 3;
                    continue;
                }
                Err(_) => out.push(b'%'),
            },
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// GET /r/git/<repos|repo|items>: (Status, Antwort). None fuer jeden anderen Pfad.
pub fn page_read(path: &str, query: &str) -> Option<(u16, Value)> {
    let rest = path.strip_prefix("/r/git/")?;
    let s = |key: &str| query.split('&').find_map(|kv| kv.strip_prefix(key).and_then(|r| r.strip_prefix('='))).map(decode).filter(|v| !v.is_empty());
    let r = match rest {
        "repos" => repos_of(s("owner").as_deref()),
        "repo" => match s("name") {
            Some(n) => repo_of(&n),
            None => Err("name required (@owner/name)".into()),
        },
        "items" => match s("repo") {
            Some(r) => items_of(&r, s("number").and_then(|n| n.parse().ok())),
            None => Err("repo required (@owner/name)".into()),
        },
        _ => return Some((404, json!({"ok": false, "error": "no such git read"}))),
    };
    Some(match r {
        Ok(v) => (200, json!({"ok": true, "result": v})),
        Err(e) => (if e.contains("no repository") { 404 } else { 400 }, json!({"ok": false, "error": e})),
    })
}

// ------------------------------------------------------------------ git clone (Gits einfaches HTTP-Protokoll)

/// Die Bytes eines Blobs, ungepackt: hier gespeichert oder von den verbundenen Arcades geholt; eine Datei aus mehreren
/// Blobs (Datei-Manifest {"arcade": "file", "parts": [[id, Laenge], ...]}, arcade-v1 arcblob.rs) zusammengesetzt
fn blob_bytes(id: &str, depth: u8) -> Result<Vec<u8>, String> {
    let get = || crate::appnets::blob(id);
    let (_, enc, bytes) = get().or_else(|| crate::arcblob::fetch(id).ok().and_then(|_| get())).ok_or_else(|| format!("blob {id} isn't here nor at the arcades linked to this one"))?;
    if enc != 0 {
        return Err(format!("blob {id} is compressed, which this arcade can't serve to git yet"));
    }
    if depth == 0 && bytes.first() == Some(&b'{') {
        if let Ok(m) = serde_json::from_slice::<Value>(&bytes) {
            if m["arcade"] == "file" {
                let mut out = Vec::new();
                for p in m["parts"].as_array().into_iter().flatten() {
                    out.extend(blob_bytes(p[0].as_str().unwrap_or(""), 1)?);
                    if out.len() > 256 << 20 {
                        return Err("file too large".into());
                    }
                }
                return Ok(out);
            }
        }
    }
    Ok(bytes)
}

/// GET /git/@owner/name/<info/refs | HEAD | objects/info/packs | objects/pack/pack-<sha>.(pack|idx)>:
/// (Status, Typ, Bytes). Wie arcade-v1 arcgit.rs: jedes git klont damit, ohne etwas auf der Arcade ausser Dateien.
pub fn git_http(path: &str) -> Option<(u16, &'static str, Vec<u8>)> {
    let rest = path.strip_prefix("/git/@")?;
    let mut it = rest.splitn(3, '/');
    let (owner, name, file) = (it.next()?, it.next()?, it.next().unwrap_or(""));
    let text = |code: u16, s: String| Some((code, "text/plain; charset=utf-8", s.into_bytes()));
    let Ok(full) = repo_full(&format!("{owner}/{name}")) else { return text(404, "no such repository\n".into()) };
    let Some((mid, _)) = repo_info(&full) else { return text(404, format!("no repository @{full} on the ARCADE chain\n")) };
    let m: Value = match blob_bytes(&mid, 1).and_then(|b| serde_json::from_slice::<Value>(&b).map_err(|e| e.to_string())) {
        Ok(m) if m["git"] == "manifest" => m,
        Ok(_) => return text(502, "the repository's manifest isn't a git manifest\n".into()),
        Err(e) => return text(502, format!("{e}\n")),
    };
    match file {
        "info/refs" => {
            let mut out = String::new();
            let refs = m["refs"].as_object().cloned().unwrap_or_default();
            for (r, sha) in refs.iter().filter(|(r, _)| r.as_str() != "HEAD") {
                out.push_str(&format!("{}\t{r}\n", sha.as_str().unwrap_or("")));
            }
            text(200, out)
        }
        "HEAD" => text(200, format!("ref: {}\n", m["head"].as_str().unwrap_or("refs/heads/main"))),
        "objects/info/packs" => {
            let mut out = String::new();
            for p in m["packs"].as_array().into_iter().flatten() {
                out.push_str(&format!("P pack-{}.pack\n", p["name"].as_str().unwrap_or("")));
            }
            out.push('\n');
            text(200, out)
        }
        f => {
            let Some(p) = f.strip_prefix("objects/pack/pack-") else { return text(404, "not found\n".into()) };
            let (sha, kind) = if let Some(s) = p.strip_suffix(".pack") { (s, "pack") } else if let Some(s) = p.strip_suffix(".idx") { (s, "idx") } else { return text(404, "not found\n".into()) };
            let Some(entry) = m["packs"].as_array().into_iter().flatten().find(|x| x["name"].as_str() == Some(sha)) else { return text(404, "not found\n".into()) };
            match blob_bytes(entry[kind].as_str().unwrap_or(""), 0) {
                Ok(b) => Some((200, "application/octet-stream", b)),
                Err(e) => text(502, format!("{e}\n")),
            }
        }
    }
}

// ------------------------------------------------------------------ fuer das Schreiben (arcwrite.rs)

/// Hoehe des zuletzt verarbeiteten Blocks (None: noch keiner)
pub fn height() -> Option<u32> {
    led().lock().unwrap().height
}

/// Steht der Ledger auf dem letzten bekannten ARCADE-Block? (fuer names.rs: @names leben bei Kotia nur hier)
pub fn caught_up() -> bool {
    let Some(tip) = crate::arc::status()["headers"].as_u64() else { return false };
    height().is_some_and(|h| h as u64 >= tip)
}

/// Der @tag einer ARCADE-Adresse
pub fn tag_of_address(a: &str) -> Option<String> {
    tag_of(&mut led().lock().unwrap(), a)
}

/// Wer den @tag auf ARCADE haelt: (ARCADE-Adresse, Hoehe des Claims); fuer names.rs (Kotia -> ARCADE)
pub fn tag_holder(tag: &str) -> Option<(String, u32)> {
    tag_row(&mut led().lock().unwrap(), tag).map(|r| (r.address, r.block_height))
}

/// Die Wallet-Beweise, die die Kette fuer `owner` (ARCADE-Adresse) haelt: (coin, Adresse, Block) - walletproofs.rs proven
pub fn proven(owner: &str) -> Vec<(String, String, u64)> {
    let l = led().lock().unwrap();
    let pre = [k(), owner.as_bytes().to_vec(), vec![0]].concat();
    l.scan(A_WALLET, &pre).into_iter().filter_map(|(key, v)| {
        let rest = key.get(pre.len()..)?;
        let i = rest.iter().position(|b| *b == 0)?;
        let coin = String::from_utf8(rest[..i].to_vec()).ok()?;
        let address = String::from_utf8(rest[i + 1..].to_vec()).ok()?;
        let h = serde_json::from_slice::<Value>(&v).ok()?["h"].as_u64().unwrap_or(0);
        Some((coin, address, h))
    }).collect()
}

/// Der zuletzt gueltige Satz von `owner` (0: keiner)
pub fn proof_set(owner: &str) -> u64 {
    led().lock().unwrap().jget(A_WALLET, &[k(), owner.as_bytes().to_vec(), vec![1]].concat()).and_then(|v| v["set"].as_u64()).unwrap_or(0)
}

/// Die neueste Adresse, die `owner` auf `coin` bewiesen hat - walletproofs.rs proven_on
pub fn proven_on(owner: &str, coin: &str) -> Option<String> {
    proven(owner).into_iter().filter(|(k, ..)| k == coin).max_by_key(|(.., h)| *h).map(|(_, a, _)| a)
}

/// Alle @tags auf ARCADE: (tag, ARCADE-Adresse) - fuer Listen, die viele Namen auf einmal brauchen
pub fn all_tags() -> Vec<(String, String)> {
    let l = led().lock().unwrap();
    let pre = k();
    l.scan(TAG, &pre).into_iter().filter_map(|(key, v)| {
        let v: Value = serde_json::from_slice(&v).ok()?;
        Some((String::from_utf8_lossy(key.get(pre.len()..)?).into_owned(), v["a"].as_str()?.to_string()))
    }).collect()
}

/// Ein Repository: (Manifest als hex, Maintainer); None, wenn es keins gibt
pub fn repo_info(full: &str) -> Option<(String, Vec<String>)> {
    let l = led().lock().unwrap();
    let row = l.jget(REPO, &Led::tkey(full))?;
    let pre = repo_pre(full);
    let maint = l.scan(REPO_MAINT, &pre).into_iter().map(|(key, _)| String::from_utf8_lossy(&key[pre.len()..]).into_owned()).collect();
    Some((row["m"].as_str().unwrap_or("").to_string(), maint))
}

/// Die unverbrauchten Ausgaben mit genau diesem Skript, aus den selbst geprueften Bloecken: (txid wie angezeigt, vout, Wert)
pub fn coins_of(script: &[u8]) -> Vec<(String, u32, u64)> {
    let l = led().lock().unwrap();
    l.scan(UTXO, &[]).into_iter().filter(|(key, v)| key.len() == 36 && v.len() >= 8 && &v[8..] == script).map(|(key, v)| {
        let mut t = [0u8; 32];
        t.copy_from_slice(&key[..32]);
        (arcade_chain::Hash256(t).to_hex(), u32::from_be_bytes(key[32..36].try_into().unwrap()), be_u64(&v, 0))
    }).collect()
}

/// Ist diese Ausgabe in einem Block und noch unverbraucht? (txid wie angezeigt)
pub fn unspent(txid: &str, vout: u32) -> bool {
    let Ok(h) = arcade_chain::Hash256::from_hex(txid) else { return false };
    led().lock().unwrap().get(UTXO, &utxo_key(&h.0, vout)).is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tx_c(inputs: Vec<([u8; 32], u32)>, outs: Vec<(u64, Vec<u8>)>) -> arcade_chain::Tx {
        let mut t = arcade_chain::Tx {
            version: 1,
            time: None,
            inputs: inputs.into_iter().map(|(t, v)| arcade_chain::tx::TxIn {
                prevout: arcade_chain::tx::OutPoint { txid: arcade_chain::Hash256(t), vout: v },
                script_sig: vec![],
                sequence: 0xffff_ffff,
                witness: vec![],
            }).collect(),
            outputs: outs.into_iter().map(|(value, script_pubkey)| arcade_chain::tx::TxOut { value, script_pubkey }).collect(),
            lock_time: 0,
            txid: arcade_chain::Hash256([0; 32]),
            raw: vec![],
            hogex: false,
        };
        t.txid = arcade_chain::Hash256(rand_id(&t));
        t
    }

    fn rand_id(t: &arcade_chain::Tx) -> [u8; 32] {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        for i in &t.inputs {
            h.update(i.prevout.txid.0);
            h.update(i.prevout.vout.to_le_bytes());
        }
        for o in &t.outputs {
            h.update(o.value.to_le_bytes());
            h.update(&o.script_pubkey);
        }
        h.finalize().into()
    }

    fn p2pkh(n: u8) -> Vec<u8> {
        let mut s = vec![0x76, 0xa9, 0x14];
        s.extend([n; 20]);
        s.extend([0x88, 0xac]);
        s
    }

    fn opret(payload: &[u8]) -> Vec<u8> {
        let mut d = b"arcd".to_vec();
        d.extend_from_slice(payload);
        let mut s = vec![0x6a];
        if d.len() < 76 {
            s.push(d.len() as u8);
        } else {
            s.push(0x4c);
            s.push(d.len() as u8);
        }
        s.extend(d);
        s
    }

    #[test]
    fn a_tag_claims_and_pushes_a_repository_and_a_reorg_takes_it_back() {
        let p = crate::arc::params();
        tags::set_expiry(C, Some(expiry()));
        let x = expiry();
        let mut l = Led::default();
        // Block 0: Muenzen fuer Adresse 1
        let cb = tx_c(vec![], vec![(10 * 100_000_000, p2pkh(1))]);
        let mut b0 = Block { id: arcade_chain::Hash256([1; 32]), header: arcade_chain::Header { version: 1, prev: arcade_chain::Hash256([0; 32]), merkle_root: arcade_chain::Hash256([0; 32]), time: 1_794_800_000, bits: 0, nonce: 0 }, auxpow: None, txs: vec![cb.clone()], sig: None, extra: vec![] };
        connect(&mut l, p, x, 0, &b0);
        // Block 1: @alice beanspruchen, dann alice/demo pushen
        let claim = tx_c(vec![(cb.txid.0, 0)], vec![(0, opret(&tags::claim_payload("alice"))), (9 * 100_000_000, p2pkh(1))]);
        let push = tx_c(vec![(claim.txid.0, 1)], vec![(0, opret(&repos::push_payload("demo", &[7; 32]))), (8 * 100_000_000, p2pkh(1))]);
        b0.id = arcade_chain::Hash256([2; 32]);
        b0.header.prev = arcade_chain::Hash256([1; 32]);
        b0.header.time += 150;
        b0.txs = vec![claim, push];
        connect(&mut l, p, x, 1, &b0);
        assert_eq!(l.missing, 0);
        let addr = extract::extract(&b0.txs[0], &[extract::Prevout { value: 10 * 100_000_000, script: p2pkh(1) }], p).unwrap().unwrap().sender;
        assert_eq!(tag_of(&mut l, &addr).as_deref(), Some("alice"));
        assert!(l.jget(REPO, &Led::tkey("alice/demo")).is_some());
        // Reorg: Block 1 zurueck
        assert!(l.undo_top());
        assert_eq!(l.height, Some(0));
        assert_eq!(tag_of(&mut l, &addr), None);
        assert!(l.jget(REPO, &Led::tkey("alice/demo")).is_none());
        assert!(l.get(UTXO, &utxo_key(&cb.txid.0, 0)).is_some());
    }


    #[test]
    fn swap_offers_one_per_maker_take_and_reorg() {
        use crate::swaps::{encode, Rec};
        let p = crate::arc::params();
        tags::set_expiry(C, Some(expiry()));
        let x = expiry();
        let mut l = Led::default();
        let pk = |n: u8| -> [u8; 33] {
            let sk = k256::ecdsa::SigningKey::from_slice(&[n; 32]).unwrap();
            sk.verifying_key().to_encoded_point(true).as_bytes().try_into().unwrap()
        };
        let any = |r: &Rec| crate::msgs::anydata_bytes(&encode(r));
        let cb = tx_c(vec![], vec![(10 * 100_000_000, p2pkh(1)), (10 * 100_000_000, p2pkh(2)), (10 * 100_000_000, p2pkh(3))]);
        let mut b = Block { id: arcade_chain::Hash256([1; 32]), header: arcade_chain::Header { version: 1, prev: arcade_chain::Hash256([0; 32]), merkle_root: arcade_chain::Hash256([0; 32]), time: 1_794_800_000, bits: 0, nonce: 0 }, auxpow: None, txs: vec![cb.clone()], sig: None, extra: vec![] };
        connect(&mut l, p, x, 0, &b);
        let mut next = |l: &mut Led, b: &mut Block, h: u32, txs: Vec<arcade_chain::Tx>| {
            b.header.prev = b.id;
            b.id = arcade_chain::Hash256([h as u8 + 1; 32]);
            b.header.time += 150;
            b.txs = txs;
            connect(l, p, x, h, b);
        };
        // Block 1: @alice (1) und @bob (2); 3 bleibt ohne Namen
        let ca = tx_c(vec![(cb.txid.0, 0)], vec![(0, opret(&tags::claim_payload("alice"))), (9 * 100_000_000, p2pkh(1))]);
        let cbob = tx_c(vec![(cb.txid.0, 1)], vec![(0, opret(&tags::claim_payload("bobby"))), (9 * 100_000_000, p2pkh(2))]);
        next(&mut l, &mut b, 1, vec![ca.clone(), cbob.clone()]);
        // Block 2: Angebot von alice, ein zweites von alice (abgelehnt), eins von 3 ohne Namen (abgelehnt)
        let offer = Rec::Offer { x: 1, n: 5_000_000, y: 2, m: 100_000, dmin: 6, pubk: pk(1), exp: 500 };
        let o1 = tx_c(vec![(ca.txid.0, 1)], vec![(0, opret(&any(&offer))), (8 * 100_000_000, p2pkh(1))]);
        let o2 = tx_c(vec![(o1.txid.0, 1)], vec![(0, opret(&any(&offer))), (7 * 100_000_000, p2pkh(1))]);
        let o3 = tx_c(vec![(cb.txid.0, 2)], vec![(0, opret(&any(&offer))), (9 * 100_000_000, p2pkh(3))]);
        next(&mut l, &mut b, 2, vec![o1.clone(), o2.clone(), o3.clone()]);
        let id = o1.txid.to_hex();
        assert_eq!(swap_rows_of(&l).len(), 1);
        assert_eq!(l.jget(SWAP, &[k(), id.as_bytes().to_vec()].concat()).unwrap()["state"], "open");
        // Block 3: bob nimmt an (d 4 < dmin 6: abgelehnt, dann d 8), alice selbst darf nicht
        let raw_id = hex::decode(&id).unwrap();
        let offer_b: [u8; 32] = raw_id.try_into().unwrap();
        let take = |d: u16| Rec::Take { offer: offer_b, h: [9; 32], d, pubk: pk(2), lock: [4; 32], vout: 0, t: 2_900_000 };
        let t_low = tx_c(vec![(cbob.txid.0, 1)], vec![(0, opret(&any(&take(4)))), (8 * 100_000_000, p2pkh(2))]);
        let t_self = tx_c(vec![(o2.txid.0, 1)], vec![(0, opret(&any(&take(8)))), (6 * 100_000_000, p2pkh(1))]);
        let t_ok = tx_c(vec![(t_low.txid.0, 1)], vec![(0, opret(&any(&take(8)))), (7 * 100_000_000, p2pkh(2))]);
        next(&mut l, &mut b, 3, vec![t_low, t_self, t_ok.clone()]);
        let row = l.jget(SWAP, &[k(), id.as_bytes().to_vec()].concat()).unwrap();
        assert_eq!(row["state"], "taken");
        assert_eq!(row["take"]["d"], 8);
        assert_eq!(row["take"]["txid"], t_ok.txid.to_hex());
        assert_eq!(row["take"]["H"], hex::encode([9u8; 32]));
        // Block 4: Rueckzug nach der Annahme aendert nichts
        let cancel = tx_c(vec![(o1.txid.0, 1)], vec![(0, opret(&any(&Rec::Cancel { offer: offer_b }))), (7 * 100_000_000, p2pkh(1))]);
        next(&mut l, &mut b, 4, vec![cancel]);
        assert_eq!(l.jget(SWAP, &[k(), id.as_bytes().to_vec()].concat()).unwrap()["state"], "taken");
        // Reorg: Block 4 und 3 zurueck -> wieder offen
        assert!(l.undo_top());
        assert!(l.undo_top());
        assert_eq!(l.jget(SWAP, &[k(), id.as_bytes().to_vec()].concat()).unwrap()["state"], "open");
    }

    fn swap_rows_of(l: &Led) -> Vec<Value> {
        l.scan(SWAP, &k()).into_iter().filter_map(|(_, v)| serde_json::from_slice(&v).ok()).collect()
    }
    #[test]
    fn query_values_are_decoded() {
        assert_eq!(decode("%40strawberry%2Farcade-v1"), "@strawberry/arcade-v1");
        assert_eq!(decode("a%2"), "a%2");
    }
}

#[cfg(test)]
mod snapshot_tests {
    #[test]
    fn the_snapshot_is_the_one_block_0_names_and_brings_tags() {
        let mut l = super::Led::default();
        let n = super::carry_in(&mut l).unwrap();
        assert!(n > 300, "{n}");
        assert!(super::tag_row(&mut l, "strawberry").is_some());
    }
}
