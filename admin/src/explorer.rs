//! Explorer fuer Apps: GET /r/explorer/<name>?args=<JSON-Objekt> (die Page-API von Arcade V1.0, arcade-v1 arcaded
//! explorer.rs page_read, docs/API.md "The explorer for apps"). Die eingeschriebene App "Arcade Explorer" liest damit
//! die Ketten der Arcade, auf der sie laeuft; ohne diese Route blieb sie bei "Waiting for arcaded…" stehen.
//!
//! Antwort wie dort: {"ok": true, "result": ...} oder {"ok": false, "error": ...}; Name /r/explorer/chains = chains.list.
//! Nur oeffentliche Daten der Chains, nur Lesen, ohne Anmeldung (CORS * wie das uebrige /r/).
//!
//! Eigener Code. Quellen:
//!   - Kotia, Litecoin, Litecoin-Testnet, Bitcoin, Bitcoin-Testnet: chaind-ng am Lese-Port (nur Lesen, ohne Cookie).
//!   - ARCADE Testnet: der eigene Knoten (arcnode); er kennt jede Transaktion und wer sie ausgab.
//!   - jede andere Kette, bei der Leihen an ist (Nutzer 2026-12-09): ueber die Teiler im Mesh (borrow.rs). Bloecke und
//!     Transaktionen werden dort geprueft; unverbraucht und das Guthaben einer Adresse sagt der Teiler. Damit Besucher
//!     die Teiler nicht ueberlasten: Antworten werden kurz gemerkt, wenige Abfragen zugleich, Adressen je Minute begrenzt.
//!
//! Gebaut sind summary, blocks, block, tx, address, mempool, search (und chains). Inschriften, Tokens, Namen, Maps und
//! das Arcade-Ledger nicht: es werden keine Indexe gemeldet, die App blendet diese Seiten dann selbst aus.
//! Grenzen (offen gesagt): chaind hat keinen Index txid -> Block. Eine Transaktion wird gefunden, wenn sie in einem hier
//! schon gelesenen Block oder in den letzten Bloecken steht; Wartende zeigt chaind nur mit Groesse und Gebuehr. Adressen: Guthaben aus den unverbrauchten Coins, kein Verlauf.

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use arcade_chain::params::ChainParams;
use arcade_chain::{Block, Hash256, Tx};
use serde_json::{json, Value};

use crate::App;

type R = Result<Value, String>;

/// Ketten des Explorers: (Schluessel der App, Netz in wallets.rs, Einheit, chaind-Lese-Port)
const CHAINS: &[(&str, &str, &str, &str)] = &[
    ("kot", "kot", "KOT", "127.0.0.1:44884"),
    ("ltc", "ltc", "LTC", "127.0.0.1:9334"),
    ("ltctest", "ltctest", "tLTC", "127.0.0.1:19334"),
    ("btc", "btc", "BTC", "127.0.0.1:8334"),
    ("btctest", "btctest", "tBTC", "127.0.0.1:48334"),
];

/// Was die App lesen darf (wie PAGE_READS der Referenz, soweit hier gebaut); alles andere: 404
const READS: &[&str] = &["chains", "summary", "blocks", "block", "tx", "address", "mempool", "search"];

/// So viele der letzten Bloecke werden nach einer unbekannten Transaktion durchsucht
const SCAN_BACK: u32 = 12;
/// Transaktionen einer Blockseite (wie die Referenz)
const BLOCK_TXS: usize = 500;
/// gemerkte txid -> Hoehe (je Kette, aus hier gelesenen Bloecken)
const KNOWN_MOST: usize = 400_000;

/// Geliehen: so lange gilt eine Antwort (s); eine Adresse laenger
const KEEP: u64 = 20;
const KEEP_ADDRESS: u64 = 120;
/// Geliehen: so viele Abfragen zugleich, und so viele Adressen je Minute
const AT_ONCE: usize = 4;
const ADDRESSES_A_MINUTE: usize = 6;
/// Geliehen und ARCADE: so viele Vor-Transaktionen werden fuer Werte und Gebuehr geholt
const PREVS: usize = 50;

#[derive(Clone, Copy, PartialEq)]
enum Src {
    Own(&'static str),
    Arc,
    Borrowed,
}

struct Ctx {
    /// wie die App die Kette nennt (bei geliehenen der Schluessel von arcade-v1: pep, peptest, doge …)
    key: &'static str,
    net: &'static str,
    unit: &'static str,
    src: Src,
    p: &'static ChainParams,
}

impl Ctx {
    fn call(&self, method: &str, params: Value) -> R {
        match self.src {
            Src::Own(port) => crate::wallets::share_rpc(port, method, params),
            Src::Arc => crate::arc::one(method, params),
            Src::Borrowed => self.many(vec![(method.to_string(), params)])?.pop().ok_or("no answer")?,
        }
    }

    /// Mehrere Aufrufe in einer Anfrage, je Aufruf sein Ergebnis (ARCADE und geliehene Ketten)
    fn many(&self, calls: Vec<(String, Value)>) -> Result<Vec<R>, String> {
        if calls.is_empty() {
            return Ok(Vec::new());
        }
        let a = match self.src {
            Src::Own(_) => return Ok(calls.into_iter().map(|(m, p)| self.call(&m, p)).collect()),
            Src::Arc => crate::arc::call(&calls)?,
            Src::Borrowed => crate::borrow::call(self.net, &calls)?.1,
        };
        Ok(a.into_iter().map(|x| match x.get("r") {
            Some(r) => Ok(r.clone()),
            None => Err(x["e"].as_str().or(x["e"][1].as_str()).or(x["e"]["message"].as_str()).unwrap_or("not found").to_string()),
        }).collect())
    }
}

/// Alle Ketten des Explorers: eigene Knoten, ARCADE, dann jede andere, bei der Leihen an ist
fn all() -> Vec<Ctx> {
    let mut v: Vec<Ctx> = CHAINS.iter().filter_map(|c| {
        // Bitcoin testnet4 steht nicht in der allgemeinen Liste (wie wallets.rs params)
        let p = match c.0 {
            "btctest" => &arcade_chain::params::BITCOIN_TEST4,
            k => arcade_chain::params::by_key(k).filter(|p| p.key == k)?,
        };
        Some(Ctx { key: c.0, net: c.1, unit: c.2, src: Src::Own(c.3), p })
    }).collect();
    v.push(Ctx { key: crate::arc::NET, net: crate::arc::NET, unit: crate::wallets::unit(crate::arc::NET), src: Src::Arc, p: crate::arc::params() });
    for l in crate::borrow::lendable() {
        if v.iter().all(|x| x.net != l.net) && crate::wallets::borrow_on(l.net) {
            v.push(Ctx { key: l.params.key, net: l.net, unit: crate::wallets::unit(l.net), src: Src::Borrowed, p: l.params });
        }
    }
    v
}

fn ctx(key: &str) -> Result<Ctx, String> {
    all().into_iter().find(|x| x.key == key || x.net == key).ok_or_else(|| format!("{key} is not a chain on this arcade"))
}

/// Laufende Abfragen an Teiler; gibt den Platz beim Verlassen wieder frei
struct Slot;
static BUSY: AtomicUsize = AtomicUsize::new(0);
impl Slot {
    fn take() -> Option<Slot> {
        BUSY.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| (n < AT_ONCE).then_some(n + 1)).ok().map(|_| Slot)
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        BUSY.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Eine Antwort einer geliehenen Kette: gemerkt oder (bei freiem Platz) gefragt
fn kept(key: String, keep: u64, ask: impl FnOnce() -> R) -> R {
    static K: OnceLock<Mutex<HashMap<String, (u64, R)>>> = OnceLock::new();
    let k = K.get_or_init(Default::default);
    if let Some((at, r)) = k.lock().unwrap().get(&key) {
        if crate::now().saturating_sub(*at) < keep {
            return r.clone();
        }
    }
    let _slot = Slot::take().ok_or("many are reading borrowed chains right now – try again in a moment")?;
    let r = ask();
    let mut g = k.lock().unwrap();
    if g.len() >= 500 {
        g.clear();
    }
    g.insert(key, (crate::now(), r.clone()));
    r
}

/// Hoechstens ADDRESSES_A_MINUTE neue Adressen je Minute an die Teiler (auch das Wallet fragt sie, und sie begrenzen)
fn address_turn(now: u64) -> bool {
    static T: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    let mut t = T.lock().unwrap();
    t.retain(|x| now.saturating_sub(*x) < 60);
    let ok = t.len() < ADDRESSES_A_MINUTE;
    if ok {
        t.push(now);
    }
    ok
}

/// GET /r/explorer/<name>?args=<json>; None fuer jeden anderen Pfad
pub fn page_read(app: &App, path: &str, query: &str) -> Option<(u16, Value)> {
    let name = path.strip_prefix("/r/explorer/")?;
    if !READS.contains(&name) {
        return Some((404, json!({"ok": false, "error": format!("the explorer has no read called {name} on this arcade")})));
    }
    let args = match query.split('&').find_map(|kv| kv.strip_prefix("args=")) {
        None => json!({}),
        Some(a) => match serde_json::from_str::<Value>(&pct_decode(a)) {
            Ok(v @ Value::Object(_)) => v,
            _ => return Some((400, json!({"ok": false, "error": "args must be a JSON object"}))),
        },
    };
    Some(match answer(app, name, &args) {
        Ok(v) => (200, json!({"ok": true, "result": v})),
        Err(e) => (400, json!({"ok": false, "error": e})),
    })
}

fn pct_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => match std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()).ok_or(()) {
                Ok(x) => {
                    out.push(x);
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

fn answer(app: &App, name: &str, a: &Value) -> R {
    if name == "chains" {
        return Ok(chains());
    }
    let key = a["chain"].as_str().unwrap_or(CHAINS[0].0);
    let x = ctx(key)?;
    if x.src == Src::Borrowed {
        let keep = if name == "address" { KEEP_ADDRESS } else { KEEP };
        return kept(format!("{} {name} {a}", x.net), keep, || read(app, &x, name, a));
    }
    read(app, &x, name, a)
}

fn read(app: &App, x: &Ctx, name: &str, a: &Value) -> R {
    let s = |k: &str| a[k].as_str().map(str::to_string).or_else(|| a[k].as_u64().map(|n| n.to_string()));
    match name {
        "summary" => summary(x),
        "blocks" => {
            let tip = tip(x)?;
            let before = a["before"].as_u64().map(|b| b.min(tip as u64 + 1) as u32).unwrap_or(tip + 1);
            let n = a["n"].as_u64().or(a["limit"].as_u64()).unwrap_or(20).clamp(1, 100) as u32;
            Ok(json!(blocks(x, before, n)))
        }
        "block" => block(x, &s("id").ok_or("give a height or block hash")?),
        "tx" => tx(x, &s("txid").ok_or("give a txid")?),
        "address" => address(x, &s("address").ok_or("give an address")?),
        "mempool" => mempool(x),
        "search" => search(app, x, &s("q").ok_or("type something to search for")?),
        _ => Err("unknown read".into()),
    }
}

// ------------------------------------------------------------------ Ketten

fn chains() -> Value {
    Value::Array(all().iter().map(|x| {
        let borrowed = x.src == Src::Borrowed;
        // geliehen: die Hoehe aus den Angeboten, ohne Anfrage
        let t = if borrowed { crate::borrow::offered_height(x.net) } else { tip(x).ok().map(u64::from) };
        json!({"key": x.key, "name": x.p.name, "installed": !borrowed && t.is_some(), "home": false, "borrowed": borrowed && t.is_some(),
            "indexes": [], "tip": t, "mode": if borrowed { "borrowed" } else { "own node" }})
    }).collect())
}

fn tip(x: &Ctx) -> Result<u32, String> {
    x.call("getblockcount", json!([]))?.as_u64().map(|t| t as u32).ok_or_else(|| "no height".into())
}

fn hash_at(x: &Ctx, h: u32) -> Result<String, String> {
    x.call("getblockhash", json!([h]))?.as_str().map(String::from).ok_or_else(|| format!("no block {h}"))
}

/// Kopf eines Blocks als (Hoehe, Zeit) aus getblockheader
fn header(x: &Ctx, hash: &str) -> Result<(u32, u64), String> {
    let v = x.call("getblockheader", json!([hash, true]))?;
    Ok((v["height"].as_u64().ok_or("unknown block")? as u32, v["time"].as_u64().unwrap_or(0)))
}

fn block_row(x: &Ctx, h: u32) -> Option<Value> {
    let hash = hash_at(x, h).ok()?;
    let (_, time) = header(x, &hash).ok()?;
    Some(json!({"height": h, "hash": hash, "time": time, "inscriptions": null}))
}

fn blocks(x: &Ctx, before: u32, n: u32) -> Vec<Value> {
    if x.src == Src::Borrowed {
        return borrowed_rows(x, before, n).unwrap_or_default();
    }
    (before.saturating_sub(n)..before).rev().filter_map(|h| block_row(x, h)).collect()
}

/// Geliehen: alle Hashes in einer Anfrage, dann alle Koepfe (aufsteigend: jeder wird gegen den darunter geprueft)
fn borrowed_rows(x: &Ctx, before: u32, n: u32) -> Result<Vec<Value>, String> {
    let heights: Vec<u32> = (before.saturating_sub(n)..before).collect();
    let hashes = x.many(heights.iter().map(|h| ("getblockhash".to_string(), json!([h]))).collect())?;
    let have: Vec<(u32, String)> = heights.into_iter().zip(hashes).filter_map(|(h, r)| Some((h, r.ok()?.as_str()?.to_string()))).collect();
    let heads = x.many(have.iter().map(|(_, id)| ("getblockheader".to_string(), json!([id, false]))).collect())?;
    let mut rows: Vec<Value> = have.into_iter().zip(heads).filter_map(|((h, id), r)| {
        Some(json!({"height": h, "hash": id, "time": raw_time(r.ok()?.as_str()?)?, "inscriptions": null}))
    }).collect();
    rows.reverse();
    Ok(rows)
}

/// Die Zeit aus einem rohen Kopf
fn raw_time(hexs: &str) -> Option<u32> {
    let raw = hex::decode(hexs.get(..160)?).ok()?;
    Some(arcade_chain::Header::parse(raw.as_slice().try_into().ok()?).time)
}

/// Die Hoehe eines geliehenen Blocks: genannt, oder aus seiner Coinbase (BIP34)
fn borrowed_height(x: &Ctx, hash: &str) -> Result<u32, String> {
    let raw = x.call("getblock", json!([hash, 0]))?;
    let b = hex::decode(raw.as_str().unwrap_or("")).ok().and_then(|r| Block::parse_with(&r, &x.p.format).ok()).ok_or("block unreadable")?;
    crate::borrow::coinbase_height(x.p, &b).ok_or_else(|| "this block does not say its height – look it up by height".to_string())
}

/// Ein Block, roh gelesen und zerlegt; seine Transaktionen werden gemerkt (txid -> Hoehe)
fn raw_block(x: &Ctx, hash: &str, height: u32) -> Result<Block, String> {
    let hexs = x.call("getblock", json!([hash, 0]))?;
    let raw = hex::decode(hexs.as_str().ok_or("block not available")?).map_err(|_| "block unreadable".to_string())?;
    let b = if x.src == Src::Arc { crate::arc::stored(&raw)? } else { Block::parse_with(&raw, &x.p.format).map_err(|e| format!("block unreadable: {e}"))? };
    remember(x.key, height, &b);
    Ok(b)
}

fn known() -> &'static Mutex<HashMap<(&'static str, [u8; 32]), u32>> {
    static K: OnceLock<Mutex<HashMap<(&'static str, [u8; 32]), u32>>> = OnceLock::new();
    K.get_or_init(Default::default)
}

fn remember(key: &'static str, height: u32, b: &Block) {
    let mut k = known().lock().unwrap();
    if k.len() + b.txs.len() > KNOWN_MOST {
        k.clear();
    }
    for t in &b.txs {
        k.insert((key, t.txid.0), height);
    }
}

fn summary(x: &Ctx) -> R {
    let t = tip(x)?;
    if x.src == Src::Borrowed {
        let rows = borrowed_rows(x, t + 1, 8)?;
        let pool = crate::borrow::pool(x.net);
        let bytes: usize = pool.iter().filter_map(|i| crate::borrow::pool_tx(x.net, &Hash256::from_hex(i).ok()?)).map(|r| r.len()).sum();
        return Ok(json!({"chain": x.key, "name": x.p.name, "unit": x.unit, "indexes": [], "borrowed": true, "tip": t, "tip_time": rows.first().map(|r| r["time"].clone()),
            "mempool": {"count": pool.len(), "bytes": bytes}, "blocks": rows, "links": 0}));
    }
    let tip_time = hash_at(x, t).ok().and_then(|h| header(x, &h).ok()).map(|h| h.1);
    let m = x.call("getmempoolinfo", json!([]))?;
    let (count, bytes) = (m["size"].as_u64().unwrap_or(0) as usize, m["bytes"].clone());
    Ok(json!({"chain": x.key, "name": x.p.name, "unit": x.unit, "indexes": [], "tip": t, "tip_time": tip_time,
        "mempool": {"count": count, "bytes": bytes}, "blocks": blocks(x, t + 1, 8), "links": 0}))
}

fn block(x: &Ctx, id: &str) -> R {
    let id = id.trim();
    let mut asked = None;
    let hash = if id.len() == 64 && id.bytes().all(|c| c.is_ascii_hexdigit()) {
        id.to_ascii_lowercase()
    } else {
        let h: u32 = id.replace(',', "").parse().map_err(|_| format!("{id} is not a height or block hash"))?;
        asked = Some(h);
        hash_at(x, h).map_err(|_| format!("no block {h} on {} yet", x.p.name))?
    };
    let height = match (x.src, asked) {
        (Src::Borrowed, Some(h)) => h,
        (Src::Borrowed, None) => borrowed_height(x, &hash)?,
        _ => header(x, &hash)?.0,
    };
    let t = tip(x)?;
    let b = raw_block(x, &hash, height)?;
    let best = hash_at(x, height).ok().as_deref() == Some(hash.as_str());
    let next = if best && height < t { hash_at(x, height + 1).ok() } else { None };
    let txs: Vec<Value> = b
        .txs
        .iter()
        .take(BLOCK_TXS)
        .map(|tx| {
            json!({"txid": tx.txid.to_hex(), "coinbase": tx.is_coinbase(), "inputs": tx.inputs.len(), "outputs": tx.outputs.len(),
                "out": tx.outputs.iter().map(|o| o.value).sum::<u64>(), "size": tx.raw.len(), "inscription": false})
        })
        .collect();
    let hd = &b.header;
    let mut v = json!({"height": height, "hash": hash, "prev": hd.prev.to_hex(), "next": next, "time": hd.time,
        "bits": format!("{:08x}", hd.bits), "nonce": hd.nonce, "version": hd.version, "merkle_root": hd.merkle_root.to_hex(),
        "best": best, "confirmations": if best { t.saturating_sub(height) + 1 } else { 0 },
        "tx_count": b.txs.len(), "size": b.encode().len(), "txs": txs, "inscriptions": null, "unit": x.unit});
    if x.src == Src::Arc {
        v["size"] = x.call("getblock", json!([hash, 1]))?["size"].clone();
    }
    Ok(v)
}

// ------------------------------------------------------------------ Transaktionen

/// Eine Transaktion und ihre Hoehe (None: wartet); nur hier gelesene Bloecke und die letzten SCAN_BACK
fn find_tx(x: &Ctx, txid: &Hash256, scan: bool) -> Result<Option<(Tx, Option<u32>)>, String> {
    if x.src == Src::Arc {
        // der eigene ARCADE-Knoten kennt jede Transaktion
        let Ok(v) = x.call("getrawtransaction", json!([txid.to_hex(), true])) else { return Ok(None) };
        return Ok(tx_from(x, v["hex"].as_str()).map(|t| (t, v["height"].as_u64().map(|h| h as u32))));
    }
    let mut at = known().lock().unwrap().get(&(x.key, txid.0)).copied();
    if x.src == Src::Borrowed && at.is_none() {
        if let Some(t) = crate::borrow::pool_tx(x.net, txid).and_then(|r| Tx::parse_with(&r, &x.p.format).ok()) {
            return Ok(Some((t, None)));
        }
        at = borrowed_tx_height(x, txid);
    }
    let in_block = |h: u32| -> Result<Option<(Tx, Option<u32>)>, String> {
        let b = raw_block(x, &hash_at(x, h)?, h)?;
        Ok(b.txs.into_iter().find(|t| t.txid == *txid).map(|t| (t, Some(h))))
    };
    if let Some(h) = at {
        if let Some(f) = in_block(h)? {
            return Ok(Some(f));
        }
    }
    if !scan {
        return Ok(None);
    }
    let t = tip(x)?;
    for h in (t.saturating_sub(SCAN_BACK - 1)..=t).rev() {
        if Some(h) == at {
            continue;
        }
        if let Some(f) = in_block(h)? {
            return Ok(Some(f));
        }
    }
    Ok(None)
}

fn tx_from(x: &Ctx, hexs: Option<&str>) -> Option<Tx> {
    Tx::parse_with(&hex::decode(hexs?).ok()?, &x.p.format).ok()
}

/// Geliehen: in welchem Block eine Transaktion steht, aus einer ihrer noch unverbrauchten Ausgaben (gettxout nennt die
/// Bestaetigungen). Ob sie dort wirklich steht, sieht find_tx im geprueften Block nach.
fn borrowed_tx_height(x: &Ctx, txid: &Hash256) -> Option<u32> {
    let mut calls = vec![("getblockcount".to_string(), json!([]))];
    calls.extend((0..20).map(|n| ("gettxout".to_string(), json!([txid.to_hex(), n, false]))));
    let a = x.many(calls).ok()?;
    let tip = a.first()?.as_ref().ok()?.as_u64()?;
    let conf = a[1..].iter().find_map(|r| r.as_ref().ok()?["confirmations"].as_u64().filter(|c| *c > 0))?;
    (tip + 1).checked_sub(conf).map(|h| h as u32)
}

/// Die Vor-Transaktionen der Eingaenge (hoechstens PREVS), in einer Anfrage (ARCADE und geliehene Ketten)
fn prevs(x: &Ctx, t: &Tx) -> HashMap<[u8; 32], Tx> {
    if matches!(x.src, Src::Own(_)) || t.is_coinbase() {
        return HashMap::new();
    }
    let mut ids: Vec<Hash256> = Vec::new();
    for i in &t.inputs {
        if ids.len() < PREVS && !ids.contains(&i.prevout.txid) {
            ids.push(i.prevout.txid);
        }
    }
    x.many(ids.iter().map(|i| ("getrawtransaction".to_string(), json!([i.to_hex()]))).collect()).unwrap_or_default().into_iter()
        .filter_map(|r| tx_from(x, r.ok()?.as_str())).map(|t| (t.txid.0, t)).collect()
}

/// Wer die ersten 20 Ausgaben ausgab: ARCADE sagt es genau; geliehen sagt der Teiler nur, dass es geschah
fn spends(x: &Ctx, t: &Tx) -> Vec<Value> {
    let id = t.txid.to_hex();
    let n = t.outputs.len().min(20);
    let ask = |m: &str, f: &dyn Fn(usize) -> Value| x.many((0..n).map(|k| (m.to_string(), f(k))).collect()).unwrap_or_default();
    match x.src {
        Src::Own(_) => Vec::new(),
        Src::Arc => ask("getspender", &|k| json!([id, k])).into_iter().map(|r| r.unwrap_or(Value::Null)).collect(),
        Src::Borrowed => ask("gettxout", &|k| json!([id, k, true])).into_iter().enumerate()
            .map(|(k, r)| if matches!(r, Ok(Value::Null)) && t.outputs[k].script_pubkey.first() != Some(&0x6a) { json!({"txid": null, "vin": null}) } else { Value::Null }).collect(),
    }
}

/// Adresse eines Ausgabe-Skripts (P2PKH, P2SH; SegWit auf Ketten mit bech32)
fn address_of(p: &ChainParams, s: &[u8]) -> Option<String> {
    if s.len() == 25 && s[0] == 0x76 && s[1] == 0xa9 && s[2] == 20 && s[23] == 0x88 && s[24] == 0xac {
        return Some(crate::b58check(p.p2pkh_version, &s[3..23]));
    }
    if s.len() == 23 && s[0] == 0xa9 && s[1] == 20 && s[22] == 0x87 {
        return Some(crate::b58check(p.p2sh_version, &s[2..22]));
    }
    let hrp = p.bech32_hrp?;
    if s.len() >= 4 && s.len() <= 42 && (s[0] == 0 || (0x51..=0x60).contains(&s[0])) && s[1] as usize == s.len() - 2 {
        let ver = if s[0] == 0 { 0 } else { s[0] - 0x50 };
        return Some(segwit_encode(hrp, ver, &s[2..]));
    }
    None
}

fn segwit_encode(hrp: &str, ver: u8, prog: &[u8]) -> String {
    const BECH: &[u8] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
    let mut d = vec![ver];
    let (mut acc, mut bits) = (0u32, 0u32);
    for b in prog {
        acc = (acc << 8) | *b as u32;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            d.push(((acc >> bits) & 31) as u8);
        }
    }
    if bits > 0 {
        d.push(((acc << (5 - bits)) & 31) as u8);
    }
    let mut v: Vec<u8> = hrp.bytes().map(|c| c >> 5).collect();
    v.push(0);
    v.extend(hrp.bytes().map(|c| c & 31));
    v.extend(&d);
    v.extend([0u8; 6]);
    let m = crate::wallets::polymod(&v) ^ if ver == 0 { 1 } else { 0x2bc830a3 };
    for i in 0..6 {
        d.push(((m >> (5 * (5 - i))) & 31) as u8);
    }
    format!("{hrp}1{}", d.iter().map(|x| BECH[*x as usize] as char).collect::<String>())
}

/// Letzter Push eines Skripts (der Pubkey bei P2PKH, das Redeem-Skript bei P2SH)
fn last_push(s: &[u8]) -> Option<&[u8]> {
    let (mut i, mut last) = (0usize, None);
    while i < s.len() {
        let op = s[i] as usize;
        let (len, skip) = match op {
            1..=75 => (op, 1),
            76 => (*s.get(i + 1)? as usize, 2),
            77 => (u16::from_le_bytes([*s.get(i + 1)?, *s.get(i + 2)?]) as usize, 3),
            _ => return None,
        };
        last = Some(s.get(i + skip..i + skip + len)?);
        i += skip + len;
    }
    last
}

/// Wer eine Eingabe ausgibt, aus ihr selbst (ohne die Vor-Transaktion): P2PKH, P2WPKH, P2SH (auch P2SH-P2WPKH)
fn input_address(p: &ChainParams, i: &arcade_chain::tx::TxIn) -> Option<String> {
    if i.script_sig.is_empty() && i.witness.len() == 2 && i.witness[1].len() == 33 {
        return p.bech32_hrp.map(|hrp| segwit_encode(hrp, 0, &crate::hash160(&i.witness[1])));
    }
    let push = last_push(&i.script_sig)?;
    if (push.len() == 33 && (push[0] == 2 || push[0] == 3)) || (push.len() == 65 && push[0] == 4) {
        // P2PKH nur, wenn davor eine Signatur steht (sonst koennte es ein Redeem-Skript sein)
        if i.script_sig.len() > push.len() + 1 + 8 {
            return Some(crate::b58check(p.p2pkh_version, &crate::hash160(push)));
        }
    }
    Some(crate::b58check(p.p2sh_version, &crate::hash160(push)))
}

/// Ist ein Ausgang noch unverbraucht? Some(bool) nur, wo das hier gewusst wird (Coins der Adresse)
fn unspent(x: &Ctx, addr: &str, txid: &str, vout: u32) -> Option<bool> {
    let coins = coins(x, addr).ok()?;
    Some(coins.iter().any(|c| c["txid"].as_str() == Some(txid) && c["vout"].as_u64() == Some(vout as u64)))
}

fn tx(x: &Ctx, id: &str) -> R {
    let txid = Hash256::from_hex(id.trim()).map_err(|_| format!("{id} is not a txid"))?;
    let Some((t, height)) = find_tx(x, &txid, true)? else {
        if x.call("getmempoolentry", json!([txid.to_hex()])).is_ok() {
            return Err(format!("{} is waiting in the mempool: this arcade shows its inputs and outputs once it is in a block", txid.to_hex()));
        }
        return Err(format!("no transaction {} found on {} (this arcade finds transactions in blocks it has read here and in the last {SCAN_BACK} blocks)", txid.to_hex(), x.p.name));
    };
    let mut total_in = 0u64;
    let mut all_known = true;
    let (before, spent_by) = (prevs(x, &t), spends(x, &t));
    let inputs: Vec<Value> = t
        .inputs
        .iter()
        .map(|i| {
            if t.is_coinbase() {
                return json!({"coinbase": true});
            }
            // Wert und Adresse aus der Vor-Transaktion, wenn sie hier ohne Suche greifbar ist
            let prev = match x.src {
                Src::Own(_) => find_tx(x, &i.prevout.txid, false).ok().flatten().map(|f| f.0),
                _ => before.get(&i.prevout.txid.0).cloned(),
            };
            let o = prev.as_ref().and_then(|p| p.outputs.get(i.prevout.vout as usize));
            match o {
                Some(o) => total_in += o.value,
                None => all_known = false,
            }
            let a = o.and_then(|o| address_of(x.p, &o.script_pubkey)).or_else(|| input_address(x.p, i));
            json!({"txid": i.prevout.txid.to_hex(), "vout": i.prevout.vout, "value": o.map(|o| o.value), "address": a,
                "tag": null})
        })
        .collect();
    let tid = txid.to_hex();
    let outputs: Vec<Value> = t
        .outputs
        .iter()
        .enumerate()
        .map(|(k, o)| {
            let a = address_of(x.p, &o.script_pubkey);
            let op_return = o.script_pubkey.first() == Some(&0x6a);
            // verbraucht: nur wo die Coins der Adresse hier gelesen werden koennen (der Nachfolger ist unbekannt)
            let spent = match (&a, k < 20) {
                _ if !matches!(x.src, Src::Own(_)) => spent_by.get(k).cloned().unwrap_or(Value::Null),
                (Some(a), true) if height.is_some() => match unspent(x, a, &tid, k as u32) {
                    Some(false) => json!({"txid": Value::Null, "vin": Value::Null}),
                    _ => Value::Null,
                },
                _ => Value::Null,
            };
            json!({"vout": k, "value": o.value, "address": a, "tag": null, "op_return": op_return,
                "spent_by": spent, "inscriptions": []})
        })
        .collect();
    let out: u64 = t.outputs.iter().map(|o| o.value).sum();
    let tipn = tip(x)?;
    Ok(json!({"txid": tid, "height": height, "confirmations": height.map(|h| tipn.saturating_sub(h) + 1).unwrap_or(0),
        "coinbase": t.is_coinbase(), "size": t.raw.len(), "rbf": t.inputs.iter().any(|i| i.sequence < 0xffff_fffe),
        "fee": if t.is_coinbase() || !all_known { Value::Null } else { json!(total_in.saturating_sub(out)) },
        "in": if all_known { json!(total_in) } else { Value::Null }, "out": out, "inputs": inputs, "outputs": outputs,
        "genesis": null, "unit": x.unit}))
}

// ------------------------------------------------------------------ Adressen, Mempool, Suche

/// Unverbrauchte Coins einer Adresse: getaddresscoins am Lese-Port
fn coins(x: &Ctx, a: &str) -> Result<Vec<Value>, String> {
    if x.src == Src::Borrowed {
        if !address_turn(crate::now()) {
            return Err("many addresses were asked for just now – try again in a minute".into());
        }
        let r = crate::wallets::coinscan(x.net, &[a.to_string()])?;
        if r["waiting"].as_array().is_some_and(|w| w.iter().any(|x| x == a)) {
            return Err("the sharer is reading this address for the first time – try again in a few minutes".into());
        }
        return Ok(r["coins"][a].as_array().cloned().unwrap_or_default().iter().map(|c| json!({"txid": c[0], "vout": c[1], "sats": c[2], "height": c[3]})).collect());
    }
    let r = x.call("getaddresscoins", json!([a]))?;
    Ok(r.as_array().cloned().or_else(|| r["coins"].as_array().cloned()).unwrap_or_default())
}

fn address(x: &Ctx, a: &str) -> R {
    let a = a.trim();
    crate::wallets::script_to(x.p, a).map_err(|_| format!("{a} is not a {} address", x.p.name))?;
    let mut v = json!({"address": a, "tag": null, "unit": x.unit});
    match coins(x, a) {
        Ok(list) => {
            v["balance"] = json!(list.iter().map(|c| c["sats"].as_u64().or(c["value"].as_u64()).unwrap_or(0)).sum::<u64>());
            v["note"] = json!(format!("Balance from the address's {} unspent coin{}{}. This arcade keeps no history per address.",
                list.len(), if list.len() == 1 { "" } else { "s" }, if x.src == Src::Borrowed { ", as the sharer lists them" } else { "" }));
        }
        Err(e) => v["note"] = json!(format!("The balance can't be read on {} right now: {e}", x.p.name)),
    }
    Ok(v)
}

fn mempool(x: &Ctx) -> R {
    if !matches!(x.src, Src::Own(_)) {
        // ARCADE: der eigene Knoten; geliehen: was die Teiler bisher gemeldet haben (neueste zuletzt)
        let mut ids: Vec<String> = if x.src == Src::Borrowed { crate::borrow::pool(x.net) } else { x.call("getrawmempool", json!([]))?.as_array().into_iter().flatten().filter_map(|i| i.as_str().map(String::from)).collect() };
        ids.reverse();
        let count = ids.len();
        ids.truncate(500);
        let raws: Vec<Option<Tx>> = if x.src == Src::Borrowed {
            ids.iter().map(|i| Tx::parse_with(&crate::borrow::pool_tx(x.net, &Hash256::from_hex(i).ok()?)?, &x.p.format).ok()).collect()
        } else {
            x.many(ids.iter().map(|i| ("getrawtransaction".to_string(), json!([i]))).collect())?.into_iter().map(|r| tx_from(x, r.ok()?.as_str())).collect()
        };
        let txs: Vec<Value> = raws.iter().flatten().map(|t| json!({"txid": t.txid.to_hex(), "seen": null, "size": t.raw.len(),
            "out": t.outputs.iter().map(|o| o.value).sum::<u64>(), "kind": "payment", "rbf": false})).collect();
        return Ok(json!({"count": count, "txs": txs, "pending_tags": [], "unit": x.unit}));
    }
    let txs: Vec<Value> = {
        let m = x.call("getrawmempool", json!([true]))?;
        let mut rows: Vec<(u64, Value)> = m
            .as_object()
            .map(|o| {
                o.iter()
                    .map(|(id, e)| {
                        let fee = (e["fee"].as_f64().unwrap_or(0.0) * 1e8).round() as u64;
                        (e["time"].as_u64().unwrap_or(0), json!({"txid": id, "seen": e["time"], "size": e["size"], "fee": fee, "kind": "payment", "rbf": false}))
                    })
                    .collect()
            })
            .unwrap_or_default();
        rows.sort_by(|p, q| q.0.cmp(&p.0));
        rows.into_iter().take(500).map(|r| r.1).collect()
    };
    let v = json!({"count": txs.len(), "txs": txs, "pending_tags": [], "unit": x.unit});
    Ok(v)
}

fn search(app: &App, x: &Ctx, q: &str) -> R {
    let q = q.trim();
    let hit = |kind: &str, id: String| Ok(json!({"kind": kind, "id": id}));
    if q.len() == 64 && q.bytes().all(|b| b.is_ascii_hexdigit()) {
        let h = q.to_ascii_lowercase();
        let is_block = if x.src == Src::Borrowed { x.call("getblockheader", json!([h, false])).is_ok() } else { header(x, &h).is_ok() };
        if is_block {
            return hit("block", h);
        }
        return hit("tx", h);
    }
    let digits = q.replace(',', "");
    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        return hit("block", digits);
    }
    if crate::wallets::script_to(x.p, q).is_ok() {
        return hit("address", q.to_string());
    }
    if let Some(t) = q.strip_prefix('@') {
        let t = t.to_ascii_lowercase();
        if x.src == Src::Arc {
            return hit("address", crate::names::holder(app, &t).ok_or_else(|| format!("@{t} is not claimed"))?.address);
        }
        return Err(format!("@{t}: tags live on {}, not on this chain", crate::home::home().name));
    }
    Err(format!("nothing matches \"{q}\" (looked in blocks, transactions and addresses)"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_come_apart_as_the_app_sends_them() {
        assert_eq!(pct_decode("%7B%22chain%22%3A%22peptest%22%2C%22id%22%3A%221567902%22%7D"), r#"{"chain":"peptest","id":"1567902"}"#);
        assert_eq!(pct_decode("a%2"), "a%2");
        assert_eq!(pct_decode("%"), "%");
    }

    #[test]
    fn segwit_addresses_round_trip() {
        // BIP173-Beispiel: P2WPKH 751e76e8199196d454941c45d1b3a323f1433bd6
        let prog = hex::decode("751e76e8199196d454941c45d1b3a323f1433bd6").unwrap();
        let mut s = vec![0u8, 20];
        s.extend(&prog);
        let a = address_of(&arcade_chain::params::BITCOIN_MAIN, &s).unwrap();
        assert_eq!(crate::wallets::script_to(&arcade_chain::params::BITCOIN_MAIN, &a).unwrap(), hex::encode(&s));
    }

    #[test]
    fn borrowed_reads_are_kept_and_limited() {
        let n = std::cell::Cell::new(0);
        let ask = || { n.set(n.get() + 1); Ok(json!(n.get())) };
        assert_eq!(kept("t a".into(), 60, ask), Ok(json!(1)));
        assert_eq!(kept("t a".into(), 60, ask), Ok(json!(1)), "kept");
        assert_eq!(kept("t a".into(), 0, ask), Ok(json!(2)), "too old");
        let slots: Vec<_> = (0..AT_ONCE).map(|_| Slot::take().unwrap()).collect();
        assert!(kept("t b".into(), 60, ask).is_err(), "all places taken");
        drop(slots);
        assert!(kept("t b".into(), 60, ask).is_ok(), "that refusal is not kept");
        assert!((0..ADDRESSES_A_MINUTE).all(|_| address_turn(1000)) && !address_turn(1059) && address_turn(1060));
    }

    #[test]
    fn arcade_is_listed_once_and_header_time_is_read() {
        assert_eq!(all().iter().filter(|x| x.src == Src::Arc).count(), 1);
        assert!(ctx("arctest").is_ok() && ctx("kot").is_ok() && ctx("doge").is_err(), "borrowing is off by default");
        let raw = include_str!("testdata/peptest-1570000.hex").trim();
        let b = Block::parse_with(&hex::decode(raw).unwrap(), &arcade_chain::params::PEPECOIN_TEST.format).unwrap();
        assert_eq!(raw_time(raw), Some(b.header.time));
        assert_eq!(crate::borrow::coinbase_height(&arcade_chain::params::PEPECOIN_TEST, &b), Some(1_570_000));
    }

    /// Nur von Hand: gegen den laufenden ARCADE-Knoten (nur lesen)
    #[test]
    #[ignore]
    fn live_arcade() {
        let x = ctx("arctest").unwrap();
        let s = summary(&x).unwrap();
        println!("{s}");
        println!("{}", block(&x, "13929").unwrap());
        let b = block(&x, s["blocks"][0]["hash"].as_str().unwrap()).unwrap();
        assert_eq!(b["best"], true);
        let t = tx(&x, "e3c5d85fa046a5f7e9ce4fe310a662510c4fd5259b1cc79067729d392b387209").unwrap();
        println!("{t}");
        assert!(t["fee"].as_u64().is_some() && t["outputs"][0]["spent_by"]["txid"].is_string());
        println!("{}", address(&x, "abhLmxASuJHdGAAxeAUdMx7wZSfetSzWwg").unwrap());
        println!("{}", mempool(&x).unwrap());
    }

    #[test]
    fn only_the_explorer_reads_are_answered() {
        assert!(READS.contains(&"chains") && !READS.contains(&"page") && !READS.contains(&"ledger_bytes"));
    }
}
