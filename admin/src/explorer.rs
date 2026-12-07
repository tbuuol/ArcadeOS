//! Explorer fuer Apps: GET /r/explorer/<name>?args=<JSON-Objekt> (die Page-API von Arcade V1.0, arcade-v1 arcaded
//! explorer.rs page_read, docs/API.md "The explorer for apps"). Die eingeschriebene App "Arcade Explorer" liest damit
//! die Ketten der Arcade, auf der sie laeuft; ohne diese Route blieb sie bei "Waiting for arcaded…" stehen.
//!
//! Antwort wie dort: {"ok": true, "result": ...} oder {"ok": false, "error": ...}; Name /r/explorer/chains = chains.list.
//! Nur oeffentliche Daten der Chains, nur Lesen, ohne Anmeldung (CORS * wie das uebrige /r/).
//!
//! Eigener Code. Quellen:
//!   - Pepecoin-Testnet (Heimat bis 2026-12; mit Kotia als Heimat nicht mehr in der Liste): die Kettenquelle des Admins (rpc(), geliehen und geprueft, chain.rs), Coins aus utxo.rs.
//!   - Kotia, Litecoin, Litecoin-Testnet, Bitcoin, Bitcoin-Testnet: chaind-ng am Lese-Port (nur Lesen, ohne Cookie).
//!
//! Gebaut sind summary, blocks, block, tx, address, mempool, search (und chains). Inschriften, Tokens, Namen, Maps und
//! das Arcade-Ledger nicht: es werden keine Indexe gemeldet, die App blendet diese Seiten dann selbst aus.
//! Grenzen (offen gesagt): chaind hat keinen Index txid -> Block. Eine Transaktion wird gefunden, wenn sie in einem hier
//! schon gelesenen Block oder in den letzten Bloecken steht (Pepecoin-Testnet: immer, die Kettenquelle kennt sie);
//! Wartende zeigt chaind nur mit Groesse und Gebuehr. Adressen: Guthaben aus den unverbrauchten Coins, kein Verlauf.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use arcade_chain::params::ChainParams;
use arcade_chain::{Block, Hash256, Tx};
use serde_json::{json, Value};

use crate::App;

type R = Result<Value, String>;

/// Ketten des Explorers: (Schluessel der App, Netz in wallets.rs, Einheit, Quelle: None = Heimat, sonst chaind-Lese-Port)
const CHAINS: &[(&str, &str, &str, Option<&str>)] = &[
    ("peptest", "test", "tPEP", None),
    ("kot", "kot", "KOT", Some("127.0.0.1:44884")),
    ("ltc", "ltc", "LTC", Some("127.0.0.1:9334")),
    ("ltctest", "ltctest", "tLTC", Some("127.0.0.1:19334")),
    ("btc", "btc", "BTC", Some("127.0.0.1:8334")),
    ("btctest", "btctest", "tBTC", Some("127.0.0.1:48334")),
];

/// Was die App lesen darf (wie PAGE_READS der Referenz, soweit hier gebaut); alles andere: 404
const READS: &[&str] = &["chains", "summary", "blocks", "block", "tx", "address", "mempool", "search"];

/// So viele der letzten Bloecke werden nach einer unbekannten Transaktion durchsucht
const SCAN_BACK: u32 = 12;
/// Transaktionen einer Blockseite (wie die Referenz)
const BLOCK_TXS: usize = 500;
/// gemerkte txid -> Hoehe (je Kette, aus hier gelesenen Bloecken)
const KNOWN_MOST: usize = 400_000;

struct Ctx<'a> {
    app: &'a App,
    key: &'static str,
    unit: &'static str,
    port: Option<&'static str>,
    p: &'static ChainParams,
}

impl Ctx<'_> {
    fn call(&self, method: &str, params: Value) -> R {
        match self.port {
            Some(port) => crate::wallets::share_rpc(port, method, params),
            None => crate::rpc(&self.app.cfg, method, params),
        }
    }
    fn home(&self) -> bool {
        self.port.is_none()
    }
}

fn ctx<'a>(app: &'a App, key: &str) -> Result<Ctx<'a>, String> {
    // Kotia als Heimat (Plan Schritt 8): Pepecoin Testnet ist keine Kette dieser Arcade mehr
    let c = CHAINS.iter().find(|c| c.0 == key && !(c.0 == "peptest" && crate::home::is_kot())).ok_or_else(|| format!("{key} is not a chain on this arcade"))?;
    // Bitcoin testnet4 steht nicht in der allgemeinen Liste (wie wallets.rs params)
    let p = match c.0 {
        "btctest" => &arcade_chain::params::BITCOIN_TEST4,
        k => arcade_chain::params::by_key(k).filter(|p| p.key == k).ok_or("chain parameters missing")?,
    };
    Ok(Ctx { app, key: c.0, unit: c.2, port: c.3, p })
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
        return Ok(chains(app));
    }
    let key = a["chain"].as_str().unwrap_or("peptest");
    let x = ctx(app, key)?;
    let s = |k: &str| a[k].as_str().map(str::to_string).or_else(|| a[k].as_u64().map(|n| n.to_string()));
    match name {
        "summary" => summary(&x),
        "blocks" => {
            let tip = tip(&x)?;
            let before = a["before"].as_u64().map(|b| b.min(tip as u64 + 1) as u32).unwrap_or(tip + 1);
            let n = a["n"].as_u64().or(a["limit"].as_u64()).unwrap_or(20).clamp(1, 100) as u32;
            Ok(json!(blocks(&x, before, n)))
        }
        "block" => block(&x, &s("id").ok_or("give a height or block hash")?),
        "tx" => tx(&x, &s("txid").ok_or("give a txid")?),
        "address" => address(&x, &s("address").ok_or("give an address")?),
        "mempool" => mempool(&x),
        "search" => search(&x, &s("q").ok_or("type something to search for")?),
        _ => Err("unknown read".into()),
    }
}

// ------------------------------------------------------------------ Ketten

fn chains(app: &App) -> Value {
    Value::Array(
        CHAINS
            .iter()
            .filter_map(|c| {
                let x = ctx(app, c.0).ok()?;
                let t = tip(&x).ok();
                // Heimat: die Chain der @names und Apps (Kotia, sonst Pepecoin Testnet)
                let home = if crate::home::is_kot() { x.key == "kot" } else { x.home() };
                Some(json!({"key": x.key, "name": x.p.name, "installed": t.is_some(), "home": home, "borrowed": false,
                    "indexes": [], "tip": t, "mode": if x.home() { "borrowed and checked" } else { "own node" }}))
            })
            .collect(),
    )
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
    (before.saturating_sub(n)..before).rev().filter_map(|h| block_row(x, h)).collect()
}

/// Ein Block, roh gelesen und zerlegt; seine Transaktionen werden gemerkt (txid -> Hoehe)
fn raw_block(x: &Ctx, hash: &str, height: u32) -> Result<Block, String> {
    let hexs = x.call("getblock", json!([hash, 0]))?;
    let raw = hex::decode(hexs.as_str().ok_or("block not available")?).map_err(|_| "block unreadable".to_string())?;
    let b = Block::parse_with(&raw, &x.p.format).map_err(|e| format!("block unreadable: {e}"))?;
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
    let tip_time = hash_at(x, t).ok().and_then(|h| header(x, &h).ok()).map(|h| h.1);
    let (count, bytes) = if x.home() {
        (x.call("getrawmempool", json!([]))?.as_array().map(|a| a.len()).unwrap_or(0), Value::Null)
    } else {
        let m = x.call("getmempoolinfo", json!([]))?;
        (m["size"].as_u64().unwrap_or(0) as usize, m["bytes"].clone())
    };
    Ok(json!({"chain": x.key, "name": x.p.name, "unit": x.unit, "indexes": [], "tip": t, "tip_time": tip_time,
        "mempool": {"count": count, "bytes": bytes}, "blocks": blocks(x, t + 1, 8), "links": 0}))
}

fn block(x: &Ctx, id: &str) -> R {
    let id = id.trim();
    let hash = if id.len() == 64 && id.bytes().all(|c| c.is_ascii_hexdigit()) {
        id.to_ascii_lowercase()
    } else {
        let h: u32 = id.replace(',', "").parse().map_err(|_| format!("{id} is not a height or block hash"))?;
        hash_at(x, h).map_err(|_| format!("no block {h} on {} yet", x.p.name))?
    };
    let (height, _) = header(x, &hash)?;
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
    Ok(json!({"height": height, "hash": hash, "prev": hd.prev.to_hex(), "next": next, "time": hd.time,
        "bits": format!("{:08x}", hd.bits), "nonce": hd.nonce, "version": hd.version, "merkle_root": hd.merkle_root.to_hex(),
        "best": best, "confirmations": if best { t.saturating_sub(height) + 1 } else { 0 },
        "tx_count": b.txs.len(), "size": b.encode().len(), "txs": txs, "inscriptions": null, "unit": x.unit}))
}

// ------------------------------------------------------------------ Transaktionen

/// Eine Transaktion und ihre Hoehe (None: wartet); nur hier gelesene Bloecke, die letzten SCAN_BACK, die Heimatquelle
fn find_tx(x: &Ctx, txid: &Hash256, scan: bool) -> Result<Option<(Tx, Option<u32>)>, String> {
    if x.home() {
        let Ok(v) = x.call("getrawtransaction", json!([txid.to_hex(), true])) else { return Ok(None) };
        let raw = x.call("getrawtransaction", json!([txid.to_hex(), false]))?;
        let raw = hex::decode(raw.as_str().unwrap_or("")).map_err(|_| "transaction unreadable".to_string())?;
        let t = Tx::parse_with(&raw, &x.p.format).map_err(|_| "transaction unreadable".to_string())?;
        let height = match v["blockhash"].as_str() {
            Some(h) => Some(header(x, h)?.0),
            None => None,
        };
        return Ok(Some((t, height)));
    }
    let at = known().lock().unwrap().get(&(x.key, txid.0)).copied();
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

fn tag_of(x: &Ctx, a: &str) -> Option<String> {
    if !x.home() {
        return None;
    }
    crate::names::tag_of(x.app, a)
}

fn tx(x: &Ctx, id: &str) -> R {
    let txid = Hash256::from_hex(id.trim()).map_err(|_| format!("{id} is not a txid"))?;
    let Some((t, height)) = find_tx(x, &txid, true)? else {
        if !x.home() && x.call("getmempoolentry", json!([txid.to_hex()])).is_ok() {
            return Err(format!("{} is waiting in the mempool: this arcade shows its inputs and outputs once it is in a block", txid.to_hex()));
        }
        return Err(format!("no transaction {} found on {} (this arcade finds transactions in blocks it has read here and in the last {SCAN_BACK} blocks)", txid.to_hex(), x.p.name));
    };
    let mut total_in = 0u64;
    let mut all_known = true;
    let inputs: Vec<Value> = t
        .inputs
        .iter()
        .map(|i| {
            if t.is_coinbase() {
                return json!({"coinbase": true});
            }
            // Wert und Adresse aus der Vor-Transaktion, wenn sie hier ohne Suche greifbar ist
            let prev = find_tx(x, &i.prevout.txid, false).ok().flatten().map(|f| f.0);
            let o = prev.as_ref().and_then(|p| p.outputs.get(i.prevout.vout as usize));
            match o {
                Some(o) => total_in += o.value,
                None => all_known = false,
            }
            let a = o.and_then(|o| address_of(x.p, &o.script_pubkey)).or_else(|| input_address(x.p, i));
            json!({"txid": i.prevout.txid.to_hex(), "vout": i.prevout.vout, "value": o.map(|o| o.value), "address": a,
                "tag": a.as_deref().and_then(|a| tag_of(x, a))})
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
                (Some(a), true) if height.is_some() => match unspent(x, a, &tid, k as u32) {
                    Some(false) => json!({"txid": Value::Null, "vin": Value::Null}),
                    _ => Value::Null,
                },
                _ => Value::Null,
            };
            json!({"vout": k, "value": o.value, "address": a, "tag": a.as_deref().and_then(|a| tag_of(x, a)), "op_return": op_return,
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

/// Unverbrauchte Coins einer Adresse: Heimat aus utxo.rs, sonst getaddresscoins am Lese-Port
fn coins(x: &Ctx, a: &str) -> Result<Vec<Value>, String> {
    match x.port {
        None => crate::utxo::coins(x.app, a),
        Some(port) => {
            let r = crate::wallets::share_rpc(port, "getaddresscoins", json!([a]))?;
            Ok(r.as_array().cloned().or_else(|| r["coins"].as_array().cloned()).unwrap_or_default())
        }
    }
}

fn address(x: &Ctx, a: &str) -> R {
    let a = a.trim();
    crate::wallets::script_to(x.p, a).map_err(|_| format!("{a} is not a {} address", x.p.name))?;
    let mut v = json!({"address": a, "tag": tag_of(x, a), "unit": x.unit});
    match coins(x, a) {
        Ok(list) => {
            v["balance"] = json!(list.iter().map(|c| c["sats"].as_u64().unwrap_or(0)).sum::<u64>());
            v["note"] = json!(format!("Balance from the address's {} unspent coin{}. This arcade keeps no history per address.",
                list.len(), if list.len() == 1 { "" } else { "s" }));
        }
        Err(e) => v["note"] = json!(format!("The balance can't be read on {} right now: {e}", x.p.name)),
    }
    Ok(v)
}

fn mempool(x: &Ctx) -> R {
    let txs: Vec<Value> = if x.home() {
        let ids = x.call("getrawmempool", json!([]))?;
        ids.as_array()
            .map(|a| a.iter().take(500).filter_map(|id| id.as_str()).collect::<Vec<_>>())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|id| {
                let raw = x.call("getrawtransaction", json!([id, false])).ok()?;
                let t = Tx::parse_with(&hex::decode(raw.as_str()?).ok()?, &x.p.format).ok()?;
                Some(json!({"txid": id, "size": t.raw.len(), "out": t.outputs.iter().map(|o| o.value).sum::<u64>(), "rbf": false,
                    "kind": if t.outputs.iter().any(|o| o.script_pubkey.first() == Some(&0x6a)) { "data" } else { "payment" }}))
            })
            .collect()
    } else {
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
    let mut v = json!({"count": txs.len(), "txs": txs, "pending_tags": [], "unit": x.unit});
    // die App sagt bei "lender_pool" (gleich welcher Wert): der Mempool kommt von einem Teiler - so ist es nur auf der Heimat
    if x.home() {
        v["lender_pool"] = json!(true);
    }
    Ok(v)
}

fn search(x: &Ctx, q: &str) -> R {
    let q = q.trim();
    let hit = |kind: &str, id: String| Ok(json!({"kind": kind, "id": id}));
    if q.len() == 64 && q.bytes().all(|b| b.is_ascii_hexdigit()) {
        let h = q.to_ascii_lowercase();
        if header(x, &h).is_ok() {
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
        if let Some(a) = crate::names::holder(x.app, &t).map(|h| h.address) {
            if x.home() && !crate::home::is_kot() || crate::home::is_kot() && x.key == "kot" {
                return hit("address", a);
            }
        }
        return Err(format!("@{t}: tags are shown on {} only here", crate::home::home().name));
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
    fn only_the_explorer_reads_are_answered() {
        assert!(READS.contains(&"chains") && !READS.contains(&"page") && !READS.contains(&"ledger_bytes"));
    }
}
