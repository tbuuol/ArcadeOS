//! arcadeos-admin – Einrichtung der Arcade auf ArcadeOS.
//!
//! Der Betreiber hat ein Konto, dessen Schluessel nur in seinem Browser liegen (12 Woerter, wie in den
//! Arcade-Wallets). Diese Box kennt davon nur den oeffentlichen Schluessel und die Adresse. Sie
//!   * nimmt den Betreiber einmal an (Beweis: Signatur ueber eine Zufallszahl der Box),
//!   * beobachtet seine Adresse im Pepecoin-Testnet-Knoten (watch-only),
//!   * fuehrt den @name-Index aus der eigenen Chain (Regeln wie die Arcades: dogecoin-arcade tags.py,
//!     state.py _tag, tx.py determine_sender; ab Block 1.496.133),
//!   * baut die unsignierte Claim-Transaktion und sendet nur genau diese, wenn sie signiert zurueckkommt,
//!   * nimmt den signierten Besitz-Nachweis (owner.py) an und legt fuer meshd about.json ab.
//!
//! HTTP nur auf 127.0.0.1 (Caddy reicht /admin/api/ nur aus dem LAN weiter). Laeuft als Nutzer des Knotens
//! (liest dessen RPC-Cookie). Keine privaten Schluessel, kein Signieren auf der Box.

use std::collections::{BTreeMap, HashMap};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;

mod public;
mod utxo;
mod msgs;
mod share;
mod borrow;
mod fees;
mod apps;
mod appindex;
mod explorer;
mod content;
mod r;
mod pagestore;
mod rt;
mod viewer;
mod sendreq;
mod trade;
mod chain;
mod wallets;
mod omni;
mod arc;
mod appnets;
mod arcpay;
mod arcblob;
mod arcgit;
mod arcl;
mod arcwrite;
mod home;
mod names;
use k256::ecdsa::{RecoveryId, Signature, VerifyingKey};
use ripemd::Ripemd160;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

// ------------------------------------------------------------------ Pepecoin-Testnet und Arcade-Regeln
/// Adress-Versionen, Signier-Praefix, Gebuehr der Heimat-Chain (home.rs; bisher feste Pepecoin-Testnet-Konstanten)
fn pkh() -> u8 {
    home::home().pkh
}
fn p2sh() -> u8 {
    home::home().p2sh
}
/// Pepecoin Testnet: ab hier lesen die Arcade-Indexe (dogecoin-arcade config.py TESTNET.activation_height)
const ACTIVATION: u64 = 1_496_133;
const MARKER: &[u8] = b"arcd"; // config.py MARKER (Class C: OP_RETURN marker || payload)
const ANYDATA: u16 = 200; // payload.py AnyData (Omni-Kopf: version u16 BE, type u16 BE)
const INSC: &[u8] = b"INSC"; // inscriptions.py MAGIC, VERSION 1
const KIND_CLAIM: u8 = 3;
const KIND_TRANSFER: u8 = 4;
const COIN: u64 = 100_000_000;
fn min_fee_per_kb() -> u64 {
    home::home().fee_per_kb
}
fn dust() -> u64 {
    home::home().dust
}
fn sig_magic() -> &'static str {
    home::home().sig_magic
}
const OWNER_MOST_DAYS: u64 = 400; // owner.py MOST_DAYS
const RESERVED: &[&str] = &[
    "admin", "administrator", "arcade", "dogecoinarcade", "support", "help", "official", "system", "root",
    "moderator", "mod", "staff", "team", "pepecoin", "dogecoin", "null", "none", "anonymous", "me", "you",
];

struct Cfg {
    listen: String,
    rpc: String,
    cookie: PathBuf,
    state: PathBuf,
    meshd_status: PathBuf,
    release: PathBuf,
}

fn env(k: &str, d: &str) -> String {
    std::env::var(k).unwrap_or_else(|_| d.to_string())
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn log(msg: &str) {
    eprintln!("arcadeos-admin: {msg}");
}

// ------------------------------------------------------------------ Hashes, Adressen, Signaturen
fn sha256(b: &[u8]) -> [u8; 32] {
    Sha256::digest(b).into()
}
fn dsha(b: &[u8]) -> [u8; 32] {
    sha256(&sha256(b))
}
fn hash160(b: &[u8]) -> [u8; 20] {
    Ripemd160::digest(sha256(b)).into()
}
fn b58check(version: u8, payload: &[u8]) -> String {
    let mut v = vec![version];
    v.extend_from_slice(payload);
    let c = dsha(&v);
    v.extend_from_slice(&c[..4]);
    bs58::encode(v).into_string()
}
fn p2pkh_script(h: &[u8; 20]) -> String {
    format!("76a914{}88ac", hex::encode(h))
}
/// Adresse aus einem Ausgabe-Skript (nur P2PKH und P2SH, wie die Arcades als Absender zulassen)
fn script_address(spk: &[u8]) -> Option<String> {
    if spk.len() == 25 && spk[0] == 0x76 && spk[1] == 0xa9 && spk[2] == 0x14 && spk[23] == 0x88 && spk[24] == 0xac {
        return Some(b58check(pkh(), &spk[3..23]));
    }
    if spk.len() == 23 && spk[0] == 0xa9 && spk[1] == 0x14 && spk[22] == 0x87 {
        return Some(b58check(p2sh(), &spk[2..22]));
    }
    None
}
fn varint(n: usize) -> Vec<u8> {
    if n < 0xfd {
        vec![n as u8]
    } else {
        let mut v = vec![0xfd];
        v.extend_from_slice(&(n as u16).to_le_bytes());
        v
    }
}
/// Core "verifymessage": stimmt die base64-Signatur ueber `message` zur Adresse?
fn verify_message(sig_b64: &str, message: &str, address: &str) -> bool {
    let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(sig_b64.trim()) else { return false };
    if raw.len() != 65 || raw[0] < 27 || raw[0] > 34 {
        return false;
    }
    let head = raw[0] - 27;
    let compressed = head >= 4;
    let Some(recid) = RecoveryId::from_byte(head & 3) else { return false };
    let Ok(mut sig) = Signature::from_slice(&raw[1..65]) else { return false };
    let mut recid = recid;
    if let Some(n) = sig.normalize_s() {
        sig = n;
        recid = RecoveryId::new(!recid.is_y_odd(), recid.is_x_reduced());
    }
    let mut m = varint(sig_magic().len());
    m.extend_from_slice(sig_magic().as_bytes());
    m.extend(varint(message.len()));
    m.extend_from_slice(message.as_bytes());
    let Ok(key) = VerifyingKey::recover_from_prehash(&dsha(&m), &sig, recid) else { return false };
    let pt = key.to_encoded_point(compressed);
    // dieselbe Schluessel-Kennung, gleich in welcher Chain-Schreibweise die Adresse kommt (ein Schluessel, eine Person)
    home::key_hash(address) == Some(hash160(pt.as_bytes()))
}

// ------------------------------------------------------------------ @name-Regeln (tags.py)
fn validate_tag(input: &str) -> Result<String, String> {
    let t = input.trim().trim_start_matches('@').to_lowercase();
    if t.len() < 2 {
        return Err("An @name needs at least 2 characters.".into());
    }
    if t.len() > 24 {
        return Err("An @name has at most 24 characters.".into());
    }
    if !t.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_') {
        return Err("Only lowercase letters, digits and _ (no hyphen, no dot).".into());
    }
    if RESERVED.contains(&t.as_str()) {
        return Err(format!("@{t} is reserved (looks official)."));
    }
    Ok(t)
}
/// OP_RETURN-Daten eines Claims: marker || Omni(version 0, type 200) || INSC 1 kind len tag
fn tag_data(tag: &str, kind: u8) -> Vec<u8> {
    let mut d = MARKER.to_vec();
    d.extend_from_slice(&0u16.to_be_bytes());
    d.extend_from_slice(&ANYDATA.to_be_bytes());
    d.extend_from_slice(INSC);
    d.extend_from_slice(&[1, kind, tag.len() as u8]);
    d.extend_from_slice(tag.as_bytes());
    d
}
/// (kind, tag) aus den OP_RETURN-Daten, wenn es ein gueltiger Tag-Eintrag ist
fn parse_tag_data(d: &[u8]) -> Option<(u8, String)> {
    let p = d.strip_prefix(MARKER)?;
    if p.len() < 4 + 7 || u16::from_be_bytes([p[2], p[3]]) != ANYDATA {
        return None;
    }
    let a = &p[4..];
    if &a[..4] != INSC || a[4] != 1 || !(a[5] == KIND_CLAIM || a[5] == KIND_TRANSFER) {
        return None;
    }
    let len = a[6] as usize;
    let raw = a.get(7..7 + len)?;
    let tag = std::str::from_utf8(raw).ok()?;
    match validate_tag(tag) {
        Ok(t) if t == tag => Some((a[5], t)),
        _ => None,
    }
}
/// Daten des ersten Pushes nach OP_RETURN
fn op_return_data(spk: &[u8]) -> Option<Vec<u8>> {
    if spk.first() != Some(&0x6a) || spk.len() < 2 {
        return None;
    }
    let (n, at) = match spk[1] {
        n @ 1..=75 => (n as usize, 2),
        0x4c => (*spk.get(2)? as usize, 3),
        // OP_PUSHDATA2: Kotia leitet OP_RETURN bis 15.000 Byte weiter (App-Index ueber alle Chains, 2026-12-07)
        0x4d => (u16::from_le_bytes(spk.get(2..4)?.try_into().ok()?) as usize, 4),
        _ => return None,
    };
    spk.get(at..at + n).map(|s| s.to_vec())
}

/// Gegenstueck: OP_RETURN mit einem Datenpush. Bis 75 Bytes direkte Laenge, darueber OP_PUSHDATA1 (0x4c) -
/// sonst waere z. B. 0x50 kein Push, sondern OP_RESERVED, und keine Arcade koennte die Daten lesen.
fn op_return_script(d: &[u8]) -> String {
    if d.len() <= 75 {
        format!("6a{:02x}{}", d.len(), hex::encode(d))
    } else {
        format!("6a4c{:02x}{}", d.len(), hex::encode(d))
    }
}

// ------------------------------------------------------------------ RPC zum Pepecoin-Knoten
fn rpc(cfg: &Cfg, method: &str, params: Value) -> Result<Value, String> {
    let v = rpc_post(cfg, &json!({"jsonrpc": "1.0", "id": "admin", "method": method, "params": params}).to_string())?;
    if !v["error"].is_null() {
        return Err(format!("{}", v["error"]["message"].as_str().unwrap_or("RPC error")));
    }
    Ok(v["result"].clone())
}

/// Rohe JSON-RPC-Anfrage (einzeln oder als Batch-Liste)
fn rpc_post(cfg: &Cfg, body: &str) -> Result<Value, String> {
    // Heimat mit eigenem Knoten (home.rs, Kotia): dessen Lese-Port ohne Cookie - Bloecke, Mempool, Coins einer Adresse,
    // Weitergeben fertig signierter Transaktionen; mehr beantwortet er nicht (keine Schluessel, kein Wallet)
    if let Some(port) = home::home().port {
        return node_post(port, body);
    }
    // geliehene Chain: aus der eigenen, geprueften Liste des Blockholers (chain.rs)
    if let Some(net) = chain::borrowed() {
        return chain::post(net, body);
    }
    let cookie = std::fs::read_to_string(&cfg.cookie).map_err(|e| format!("RPC cookie: {e} (is pepecoind running?)"))?;
    let auth = base64::engine::general_purpose::STANDARD.encode(cookie.trim());
    let mut s = TcpStream::connect(&cfg.rpc).map_err(|e| format!("RPC: {e}"))?;
    s.set_read_timeout(Some(Duration::from_secs(120))).ok();
    write!(
        s,
        "POST / HTTP/1.1\r\nHost: {}\r\nAuthorization: Basic {auth}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        cfg.rpc,
        body.len()
    )
    .map_err(|e| format!("RPC: {e}"))?;
    let mut resp = Vec::new();
    s.read_to_end(&mut resp).map_err(|e| format!("RPC: {e}"))?;
    let at = resp.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4).unwrap_or(resp.len());
    serde_json::from_slice(&resp[at..]).map_err(|_| format!("RPC: no answer ({})", String::from_utf8_lossy(&resp[..at.min(80)]).lines().next().unwrap_or("")))
}

/// JSON-RPC an einen Lese-Port ohne Cookie (chaind-ng)
fn node_post(port: &str, body: &str) -> Result<Value, String> {
    let mut s = TcpStream::connect_timeout(&port.parse().map_err(|_| "RPC: port")?, Duration::from_secs(3)).map_err(|e| format!("RPC: {e} (is the node running?)"))?;
    s.set_read_timeout(Some(Duration::from_secs(120))).ok();
    write!(s, "POST / HTTP/1.1\r\nHost: {port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
        .map_err(|e| format!("RPC: {e}"))?;
    let mut resp = Vec::new();
    s.read_to_end(&mut resp).map_err(|e| format!("RPC: {e}"))?;
    let at = resp.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4).unwrap_or(resp.len());
    serde_json::from_slice(&resp[at..]).map_err(|_| format!("RPC: no answer ({})", String::from_utf8_lossy(&resp[..at.min(80)]).lines().next().unwrap_or("")))
}

// ------------------------------------------------------------------ Zustand
#[derive(Default)]
struct Index {
    height: u64,
    hash: String,
    tags: BTreeMap<String, (String, String, u64)>, // tag -> (Adresse, txid, Hoehe)
    by_addr: HashMap<String, String>,
}

impl Index {
    fn load(path: &PathBuf) -> Index {
        let mut ix = Index { height: ACTIVATION - 1, ..Default::default() };
        if let Ok(v) = std::fs::read_to_string(path).map(|s| serde_json::from_str::<Value>(&s).unwrap_or(Value::Null)) {
            if let (Some(h), Some(hash), Some(t)) = (v["height"].as_u64(), v["hash"].as_str(), v["tags"].as_object()) {
                ix.height = h;
                ix.hash = hash.to_string();
                for (tag, e) in t {
                    let (a, tx, ht) = (e[0].as_str().unwrap_or(""), e[1].as_str().unwrap_or(""), e[2].as_u64().unwrap_or(0));
                    ix.tags.insert(tag.clone(), (a.into(), tx.into(), ht));
                    ix.by_addr.insert(a.into(), tag.clone());
                }
            }
        }
        ix
    }
    fn save(&self, path: &PathBuf) {
        let tags: serde_json::Map<String, Value> =
            self.tags.iter().map(|(t, (a, tx, h))| (t.clone(), json!([a, tx, h]))).collect();
        let tmp = path.with_extension("new");
        if std::fs::write(&tmp, json!({"height": self.height, "hash": self.hash, "tags": tags}).to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
    /// Regeln wie dogecoin-arcade state.py _tag
    fn apply(&mut self, kind: u8, tag: &str, sender: &str, reference: Option<&str>, txid: &str, height: u64) {
        let held = self.tags.get(tag).map(|e| e.0.clone());
        if kind == KIND_TRANSFER {
            let Some(to) = reference else { return };
            if held.as_deref() != Some(sender) || to == sender || self.by_addr.contains_key(to) {
                return;
            }
            self.by_addr.remove(sender);
            self.tags.insert(tag.into(), (to.into(), txid.into(), height));
            self.by_addr.insert(to.into(), tag.into());
            return;
        }
        if held.is_some() {
            return; // vergeben (oder schon die eigene)
        }
        if let Some(old) = self.by_addr.remove(sender) {
            self.tags.remove(&old); // neuer Name gibt den alten frei
        }
        self.tags.insert(tag.into(), (sender.into(), txid.into(), height));
        self.by_addr.insert(sender.into(), tag.into());
    }
}

struct App {
    cfg: Cfg,
    index: Mutex<Index>,
    admin: Mutex<Value>, // admin.json: operator, name, pending
    nonces: Mutex<HashMap<String, u64>>,
    offers: Mutex<HashMap<String, (String, Value, String)>>, // offer id -> (tag, unsigned tx, Adresse)
    utxo: Mutex<utxo::Utxo>,
    msgs: Mutex<msgs::Msgs>,
}

impl App {
    fn admin_path(&self) -> PathBuf {
        self.cfg.state.join("admin.json")
    }
    fn save_admin(&self, v: &Value) {
        let p = self.admin_path();
        let tmp = p.with_extension("new");
        if std::fs::write(&tmp, serde_json::to_string_pretty(v).unwrap()).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
    fn node_id(&self) -> Option<String> {
        let s = std::fs::read_to_string(&self.cfg.meshd_status).ok()?;
        let v: Value = serde_json::from_str(&s).ok()?;
        v["node_id"].as_str().filter(|x| x.len() == 64).map(String::from)
    }
    fn version(&self) -> String {
        let r = std::fs::read_to_string(&self.cfg.release).unwrap_or_default();
        let v = r.lines().find_map(|l| l.strip_prefix("VERSION=")).unwrap_or("?");
        format!("ArcadeOS {v}")
    }
    fn operator_addr(&self) -> Option<String> {
        // in der Form der Heimat (derselbe Schluessel, home.rs): admin.json kann noch die Pepecoin-Testnet-Form haben
        self.admin.lock().unwrap()["operator"]["address"].as_str().map(home::norm)
    }
    /// about.json fuer meshd (op/me-Rahmen): @name nur, wenn er dem Betreiber laut Chain gehoert
    fn write_about(&self) {
        let admin = self.admin.lock().unwrap().clone();
        let Some(addr) = admin["operator"]["address"].as_str() else { return };
        let tag = names::tag_of(self, addr).unwrap_or_default();
        let mut about = json!({"tag": tag, "name": admin["name"], "version": self.version()});
        if !admin["owner"].is_null() {
            about["owner"] = admin["owner"].clone();
        }
        let p = self.cfg.state.join("about.json");
        let tmp = p.with_extension("new");
        if std::fs::write(&tmp, about.to_string()).is_ok() {
            // meshd (group of this service) reads about.json for op/me; everything else stays 0600 (umask 077)
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o640));
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}

// ------------------------------------------------------------------ @name-Index aus der Chain
fn index_block(app: &App, height: u64) -> Result<String, String> {
    let cfg = &app.cfg;
    let hash = rpc(cfg, "getblockhash", json!([height]))?.as_str().unwrap_or("").to_string();
    let block = rpc(cfg, "getblock", json!([hash, true]))?;
    let txids: Vec<String> = block["tx"].as_array().cloned().unwrap_or_default().iter().filter_map(|t| t.as_str().map(String::from)).collect();
    for txid in txids.iter().skip(1) {
        let tx = rpc(cfg, "getrawtransaction", json!([txid, 1]))?;
        let vouts = tx["vout"].as_array().cloned().unwrap_or_default();
        let mut found = None;
        for o in &vouts {
            let spk = hex::decode(o["scriptPubKey"]["hex"].as_str().unwrap_or("")).unwrap_or_default();
            if let Some(d) = op_return_data(&spk) {
                if d.starts_with(MARKER) {
                    found = parse_tag_data(&d);
                    break;
                }
            }
        }
        let Some((kind, tag)) = found else { continue };
        // Absender (Class C): Besitzer des ERSTEN Inputs (tx.py determine_sender)
        let vin0 = &tx["vin"][0];
        let prev = rpc(cfg, "getrawtransaction", json!([vin0["txid"], 1]))?;
        let n = vin0["vout"].as_u64().unwrap_or(0) as usize;
        let spk = hex::decode(prev["vout"][n]["scriptPubKey"]["hex"].as_str().unwrap_or("")).unwrap_or_default();
        let Some(sender) = script_address(&spk) else { continue };
        // Empfaenger einer Uebergabe (tx.py determine_reference)
        let addrs: Vec<String> = vouts
            .iter()
            .filter_map(|o| script_address(&hex::decode(o["scriptPubKey"]["hex"].as_str().unwrap_or("")).unwrap_or_default()))
            .collect();
        let reference = match addrs.len() {
            0 => None,
            1 => Some(addrs[0].clone()),
            _ => {
                let mut r = None;
                let mut change_removed = false;
                for a in &addrs {
                    if *a == sender && !change_removed {
                        change_removed = true;
                        continue;
                    }
                    r = Some(a.clone());
                }
                r
            }
        };
        app.index.lock().unwrap().apply(kind, &tag, &sender, reference.as_deref(), txid, height);
        log(&format!("Block {height}: @{tag} {} {sender}", if kind == KIND_CLAIM { "beansprucht von" } else { "uebergeben von" }));
    }
    Ok(hash)
}

fn indexer(app: Arc<App>) {
    let path = app.cfg.state.join("tags.json");
    loop {
        let step = (|| -> Result<(), String> {
            let tip = rpc(&app.cfg, "getblockcount", json!([]))?.as_u64().unwrap_or(0);
            // Umbau der Chain? Dann von vorn (der Index ist klein)
            let (h, stored) = {
                let ix = app.index.lock().unwrap();
                (ix.height, ix.hash.clone())
            };
            if h >= ACTIVATION && !stored.is_empty() {
                let now_hash = rpc(&app.cfg, "getblockhash", json!([h])).ok().and_then(|v| v.as_str().map(String::from));
                if now_hash.as_deref() != Some(stored.as_str()) {
                    log("Chain hat sich umgebaut: Namens-Index neu");
                    *app.index.lock().unwrap() = Index { height: ACTIVATION - 1, ..Default::default() };
                }
            }
            let mut height = app.index.lock().unwrap().height;
            let mut changed = false;
            while height < tip {
                let hash = index_block(&app, height + 1)?;
                height += 1;
                {
                    let mut ix = app.index.lock().unwrap();
                    ix.height = height;
                    ix.hash = hash;
                }
                changed = true;
                if height % 2000 == 0 {
                    app.index.lock().unwrap().save(&path);
                }
            }
            if changed {
                app.index.lock().unwrap().save(&path);
                app.write_about();
            }
            Ok(())
        })();
        if let Err(e) = step {
            log(&format!("Index: {e}"));
        }
        std::thread::sleep(Duration::from_secs(20));
    }
}

/// Claims im Mempool fuer diesen Namen (noch nicht in einem Block)
fn pending_claims(app: &App, tag: &str) -> Vec<String> {
    let mut out = Vec::new();
    // Kotia: Claims gehen auf ARCADE; wartend kennt die Box nur ihre eigenen (arcpay.rs), sonst entscheidet der Block
    // (ein zweiter Claim desselben Namens verliert nach den Regeln)
    if home::is_kot() {
        return arcpay::pending_claims(tag);
    }
    let Ok(ids) = rpc(&app.cfg, "getrawmempool", json!([])) else { return out };
    for id in ids.as_array().cloned().unwrap_or_default().iter().take(300) {
        let Ok(tx) = rpc(&app.cfg, "getrawtransaction", json!([id, 1])) else { continue };
        for o in tx["vout"].as_array().cloned().unwrap_or_default() {
            let spk = hex::decode(o["scriptPubKey"]["hex"].as_str().unwrap_or("")).unwrap_or_default();
            if let Some((KIND_CLAIM, t)) = op_return_data(&spk).and_then(|d| parse_tag_data(&d)) {
                if t == tag {
                    out.push(id.as_str().unwrap_or("").to_string());
                }
            }
        }
    }
    out
}

// ------------------------------------------------------------------ HTTP
type Resp = (u16, Value);

fn err(code: u16, msg: impl Into<String>) -> Resp {
    (code, json!({"error": msg.into()}))
}

fn status(app: &App) -> Resp {
    let admin = app.admin.lock().unwrap().clone();
    let chain = rpc(&app.cfg, "getblockchaininfo", json!([])).ok();
    let tag = app.operator_addr().and_then(|a| names::tag_of(app, &a));
    let mut operator = admin["operator"].clone();
    if let Some(a) = app.operator_addr() {
        operator["address"] = json!(a);
    }
    (200, json!({
        "node_id": app.node_id(),
        "version": app.version(),
        "home": home::describe(),
        "chain": chain.map(|c| json!({"chain": c["chain"], "blocks": c["blocks"], "headers": c["headers"],
                                       "ibd": c["initialblockdownload"]})),
        "names_height": names::height(app),
        "names_ready": names::ready(app),
        "names": names::status(app),
        "operator": operator,
        "name": admin["name"],
        "tag": tag,
        "pending": admin["pending"],
        "owner": admin["owner"],
        "source": chain::status(),
        "arcade": arc::status(),
    }))
}

fn chain_tip(app: &App) -> Option<u64> {
    rpc(&app.cfg, "getblockcount", json!([])).ok()?.as_u64()
}

fn challenge(app: &App) -> Resp {
    let Some(node) = app.node_id() else { return err(503, "meshd is not running (no node id)") };
    let mut b = [0u8; 16];
    getrandom::getrandom(&mut b).ok();
    let nonce = hex::encode(b);
    let mut n = app.nonces.lock().unwrap();
    n.retain(|_, t| now() < *t);
    n.insert(nonce.clone(), now() + 600);
    (200, json!({"nonce": nonce, "message": format!("arcadeos-admin\n{node}\n{nonce}")}))
}

fn setup(app: &App, b: &Value) -> Resp {
    if !app.admin.lock().unwrap()["operator"].is_null() {
        return err(409, "Diese Arcade hat schon einen Betreiber.");
    }
    let (Some(pubkey), Some(address), Some(nonce), Some(sig)) =
        (b["pubkey"].as_str(), b["address"].as_str(), b["nonce"].as_str(), b["sig"].as_str())
    else {
        return err(400, "pubkey, address, nonce, sig fehlen");
    };
    let Ok(pk) = hex::decode(pubkey) else { return err(400, "pubkey ist kein hex") };
    if pk.len() != 33 || home::key_hash(address) != Some(hash160(&pk)) {
        return err(400, "Adresse passt nicht zum Schluessel");
    }
    // der Betreiber in der Form der Heimat (derselbe Schluessel)
    let address = &home::address(&hash160(&pk));
    if app.nonces.lock().unwrap().remove(nonce).is_none() {
        return err(400, "Zufallszahl unbekannt oder abgelaufen, bitte neu laden");
    }
    let Some(node) = app.node_id() else { return err(503, "meshd laeuft nicht") };
    if !verify_message(sig, &format!("arcadeos-admin\n{node}\n{nonce}"), address) {
        return err(400, "Signatur passt nicht");
    }
    let mut admin = app.admin.lock().unwrap();
    admin["operator"] = json!({"pubkey": pubkey, "address": address, "since": now()});
    let name = b["name"].as_str().map(clean_name).unwrap_or_default();
    admin["name"] = json!(name);
    app.save_admin(&admin);
    drop(admin);
    app.write_about();
    log(&format!("Betreiber eingerichtet: {address}"));
    (200, json!({"ok": true}))
}

fn clean_name(s: &str) -> String {
    s.chars().filter(|c| !c.is_control()).take(60).collect::<String>().trim().to_string()
}

fn utxos(app: &App, addr: &str) -> Result<Vec<Value>, String> {
    match home::home().port {
        Some(_) => home_coins(app, addr),
        None => utxo::coins(app, addr),
    }
}

/// Die Coins einer Adresse auf der Heimat mit eigenem Knoten (chaind getaddresscoins, mit Mempool): {txid, vout, sats,
/// confirmations, scriptPubKey}. Unreife Belohnungen (coinbase/coinstake unter der Reife der Chain) fehlen.
fn home_coins(app: &App, addr: &str) -> Result<Vec<Value>, String> {
    let h = home::home();
    let r = rpc(&app.cfg, "getaddresscoins", json!([home::norm(addr)]))?;
    let ripe = h.params.map(|p| p.coinbase_maturity as u64).unwrap_or(0);
    Ok(r["coins"].as_array().cloned().unwrap_or_default().into_iter()
        .filter(|c| !(c["coinbase"] == true && c["confirmations"].as_u64().unwrap_or(0) <= ripe))
        .map(|c| json!({"txid": c["txid"], "vout": c["vout"], "sats": c["sats"], "confirmations": c["confirmations"], "scriptPubKey": c["scriptPubKey"]}))
        .collect())
}

/// Eingaben und Ausgaben einer vom Browser signierten Rohtransaktion: ([(txid, vout)], [(Wert, Skript hex)], Zeitfeld).
/// Auf der Heimat mit eigenem Knoten selbst gelesen (der Lese-Port kennt kein decoderawtransaction), sonst ueber den Knoten.
pub(crate) fn read_raw(cfg: &Cfg, hexs: &str) -> Result<(Vec<(String, u32)>, Vec<(u64, String)>, Option<u32>), String> {
    if let Some(p) = home::home().params {
        let raw = hex::decode(hexs.trim()).map_err(|_| "not hex".to_string())?;
        let t = arcade_chain::Tx::parse_with(&raw, &p.format).map_err(|_| "transaction unreadable".to_string())?;
        if t.raw.len() != raw.len() {
            return Err("transaction unreadable (trailing bytes)".into());
        }
        let ins = t.inputs.iter().map(|i| (i.prevout.txid.to_hex(), i.prevout.vout)).collect();
        let outs = t.outputs.iter().map(|o| (o.value, hex::encode(&o.script_pubkey))).collect();
        return Ok((ins, outs, t.time));
    }
    let dec = rpc(cfg, "decoderawtransaction", json!([hexs]))?;
    let ins = dec["vin"].as_array().into_iter().flatten()
        .map(|a| (a["txid"].as_str().unwrap_or("").to_string(), a["vout"].as_u64().unwrap_or(u64::MAX) as u32)).collect();
    let outs = dec["vout"].as_array().into_iter().flatten()
        .map(|a| (sats(&a["value"]), a["scriptPubKey"]["hex"].as_str().unwrap_or("").to_string())).collect();
    Ok((ins, outs, None))
}

/// Ist die signierte Transaktion genau das Angebot (dieselben Eingaben, Ausgaben und, wo es eines gibt, Zeitfeld)?
pub(crate) fn is_offered(tx: &Value, got: &(Vec<(String, u32)>, Vec<(u64, String)>, Option<u32>)) -> bool {
    let (ins, outs, time) = got;
    let want_in = tx["inputs"].as_array().cloned().unwrap_or_default();
    let want_out = tx["outputs"].as_array().cloned().unwrap_or_default();
    ins.len() == want_in.len()
        && ins.iter().zip(&want_in).all(|((t, v), w)| w["txid"].as_str() == Some(t.as_str()) && w["vout"].as_u64() == Some(*v as u64))
        && outs.len() == want_out.len()
        && outs.iter().zip(&want_out).all(|((v, s), w)| w["value"].as_u64() == Some(*v) && w["script"].as_str() == Some(s.as_str()))
        && tx["time"].as_u64().map(|t| t as u32) == *time
}

fn sats(v: &Value) -> u64 {
    // Betrag in PEP (Gleitkomma von Core) -> Satoshi, gerundet
    (v.as_f64().unwrap_or(0.0) * COIN as f64).round() as u64
}

fn balance(app: &App) -> Resp {
    let Some(addr) = app.operator_addr() else { return err(409, "noch kein Betreiber") };
    match utxos(app, &addr) {
        Ok(u) => {
            let conf: u64 = u.iter().filter(|x| x["confirmations"].as_u64().unwrap_or(0) > 0).map(|x| x["sats"].as_u64().unwrap_or(0)).sum();
            let unconf: u64 = u.iter().filter(|x| x["confirmations"].as_u64().unwrap_or(0) == 0).map(|x| x["sats"].as_u64().unwrap_or(0)).sum();
            (200, json!({"address": addr, "confirmed": conf, "unconfirmed": unconf, "coins": u.len()}))
        }
        Err(e) => err(502, e),
    }
}

fn name_check(app: &App, q: &str) -> Resp {
    let me = app.operator_addr();
    (200, name_check_for(app, q, me.as_deref()))
}

/// Ist der @name frei? `me`: die Adresse, fuer die gefragt wird ("gehoert schon dir")
fn name_check_for(app: &App, q: &str, me: Option<&str>) -> Value {
    let tag = match validate_tag(q) {
        Ok(t) => t,
        Err(e) => return json!({"ok": false, "reason": e}),
    };
    // Heimat, dann ARCADE (names.rs); "dir" heisst: derselbe Schluessel, auf welcher Chain auch immer
    if let Some(hd) = names::holder(app, &tag) {
        let mine = me.is_some_and(|m| names::holds(app, &tag, m));
        let on = if hd.chain == "home" { home::home().name } else { "ARCADE" };
        return json!({"ok": mine, "tag": tag, "taken": !mine, "mine": mine, "by": hd.address, "txid": hd.txid, "height": hd.height,
            "chain": hd.chain, "reason": if mine { format!("already yours (on {on})") } else { format!("taken (on {on})") }});
    }
    let pending = pending_claims(app, &tag);
    if !pending.is_empty() {
        return json!({"ok": false, "tag": tag, "pending": pending, "reason": "being claimed right now (unconfirmed)"});
    }
    let ready = names::ready(app);
    json!({"ok": ready, "tag": tag, "free": true, "reason": if ready { "available" } else { "name index not ready yet" }})
}

fn claim(app: &App, b: &Value) -> Resp {
    let Some(addr) = app.operator_addr() else { return err(409, "noch kein Betreiber") };
    match build_claim(app, &addr, b["tag"].as_str().unwrap_or("")) {
        Ok(v) => (200, v),
        Err((c, e)) => err(c, e),
    }
}

/// Unsignierte Claim-Transaktion fuer `addr`: Inputs nur von dieser Adresse (Absender = erster Input)
fn build_claim(app: &App, addr: &str, want: &str) -> Result<Value, (u16, String)> {
    let tag = validate_tag(want).map_err(|e| (400, e))?;
    // frei auf der Heimat und (E1) auf ARCADE frei oder schon derselbe Schluessel (names.rs)
    names::claim_check(app, &tag, addr).map_err(|e| (409, e))?;
    if !pending_claims(app, &tag).is_empty() {
        return Err((409, "being claimed right now (unconfirmed)".into()));
    }
    if !names::ready(app) {
        return Err((503, "name index not ready yet".into()));
    }
    let data = tag_data(&tag, KIND_CLAIM);
    // Kotia als Heimat: @names leben nur auf ARCADE (Plan names-nur-arcade) - Claim als ARCADE-Transaktion im
    // v1-Format (arcade-ledger tags.rs claim_payload); arcpay setzt "arcd" selbst davor
    if home::is_kot() {
        let mut v = arcpay::fund_claim(app, addr, &data[MARKER.len()..], &tag)?;
        v["tag"] = json!(tag);
        return Ok(v);
    }
    let op_return = op_return_script(&data);
    let mut v = fund(app, addr, vec![(0, op_return)], &tag)?;
    v["tag"] = json!(tag);
    Ok(v)
}

/// Unsignierte Transaktion von `addr`: diese Outputs, Coins nur von `addr` (groesste zuerst), Rest zurueck.
/// Als Angebot gemerkt; `label` ist der @name (Claim) oder "#..." fuer anderes.
fn fund(app: &App, addr: &str, outs: Vec<(u64, String)>, label: &str) -> Result<Value, (u16, String)> {
    let mut coins = utxos(app, addr).map_err(|e| (502, e))?;
    coins.sort_by_key(|c| std::cmp::Reverse(c["sats"].as_u64().unwrap_or(0)));
    let h = home::key_hash(addr).ok_or((400, "P2PKH addresses only".to_string()))?;
    let mine = p2pkh_script(&h);
    let need: u64 = outs.iter().map(|o| o.0).sum();
    let out_size: u64 = outs.iter().map(|o| 8 + varint(o.1.len() / 2).len() as u64 + o.1.len() as u64 / 2).sum();
    let mut inputs = Vec::new();
    let mut total = 0u64;
    let mut fee = 0u64;
    for c in &coins {
        if c["scriptPubKey"].as_str() != Some(mine.as_str()) {
            continue;
        }
        inputs.push(json!({"txid": c["txid"], "vout": c["vout"], "script": mine, "amount": c["sats"].as_u64().unwrap_or(0)}));
        total += c["sats"].as_u64().unwrap_or(0);
        let size = 10 + inputs.len() as u64 * 148 + out_size + 34;
        fee = size.div_ceil(1000) * min_fee_per_kb();
        if total >= need + fee + dust() {
            break;
        }
    }
    if inputs.is_empty() || total < need + fee {
        let u = home::home().unit;
        return Err((400, format!("Not enough {u} on {addr}: {} {u} needed.", fmt_pep((need + fee).max(min_fee_per_kb())))));
    }
    let change = total - need - fee;
    let mut outputs: Vec<Value> = outs.iter().map(|(v, s)| json!({"value": v, "script": s})).collect();
    if change >= dust() {
        outputs.push(json!({"value": change, "script": mine}));
    }
    let tx = json!({"version": 1, "locktime": 0, "inputs": inputs, "outputs": outputs, "fee": total - outputs.iter().map(|o| o["value"].as_u64().unwrap_or(0)).sum::<u64>()});
    let mut tx = tx;
    // Kotia (PPCoin-Art): jede Transaktion traegt ihre Zeit; der Browser signiert sie mit (crypto.js signTx)
    if home::home().params.is_some_and(|p| p.format.tx_time) {
        tx["time"] = json!(now());
    }
    let mut id = [0u8; 8];
    getrandom::getrandom(&mut id).ok();
    let id = hex::encode(id);
    let mut offers = app.offers.lock().unwrap();
    if offers.len() > 200 {
        offers.clear();
    }
    offers.insert(id.clone(), (label.to_string(), tx.clone(), addr.to_string()));
    Ok(json!({"offer": id, "tx": tx}))
}

fn fmt_pep(s: u64) -> String {
    format!("{}.{:08}", s / COIN, s % COIN)
}

fn send(app: &App, b: &Value) -> Resp {
    let Some(addr) = app.operator_addr() else { return err(409, "noch kein Betreiber") };
    match send_offer(app, &addr, b) {
        Ok((txid, tag)) => {
            let mut admin = app.admin.lock().unwrap();
            admin["pending"] = json!({"tag": tag, "txid": txid, "at": now()});
            app.save_admin(&admin);
            (200, json!({"txid": txid, "tag": tag}))
        }
        Err((c, e)) => err(c, e),
    }
}

/// Sendet nur genau die fuer `addr` angebotene Transaktion (gleiche Inputs, gleiche Outputs)
fn send_offer(app: &App, addr: &str, b: &Value) -> Result<(String, String), (u16, String)> {
    let (Some(id), Some(hexs)) = (b["offer"].as_str(), b["hex"].as_str()) else { return Err((400, "offer and hex missing".into())) };
    let Some((tag, tx, owner)) = app.offers.lock().unwrap().get(id).cloned() else { return Err((404, "offer unknown (build it again)".into())) };
    if owner != addr {
        return Err((403, "This offer belongs to another account.".into()));
    }
    // Nachrichten und Ankuendigungen gehen auf ARCADE (arcpay.rs): dort pruefen und einreichen
    if tx["chain"].as_str() == Some(crate::arc::NET) {
        let txid = arcpay::send(&tx, hexs)?;
        app.offers.lock().unwrap().remove(id);
        log(&format!("{tag} auf ARCADE gesendet: {txid}"));
        return Ok((txid, tag));
    }
    let got = read_raw(&app.cfg, hexs).map_err(|e| (400, format!("transaction unreadable: {e}")))?;
    if !is_offered(&tx, &got) {
        return Err((400, "That is not the offered transaction - nothing sent.".into()));
    }
    let txid = rpc(&app.cfg, "sendrawtransaction", json!([hexs])).map_err(|e| (502, format!("the {} node refused it: {e}", home::home().name)))?;
    app.offers.lock().unwrap().remove(id);
    let txid = txid.as_str().unwrap_or("").to_string();
    log(&format!("{} gesendet: {txid}", if tag.starts_with('#') { tag.clone() } else { format!("Claim @{tag}") }));
    Ok((txid, tag))
}

fn owner(app: &App, b: &Value) -> Resp {
    let Some(addr) = app.operator_addr() else { return err(409, "noch kein Betreiber") };
    let Some(node) = app.node_id() else { return err(503, "meshd laeuft nicht") };
    let (Some(expires), Some(sig)) = (b["expires"].as_u64(), b["sig"].as_str()) else { return err(400, "expires und sig fehlen") };
    if expires <= now() || expires > now() + OWNER_MOST_DAYS * 86400 {
        return err(400, format!("Ablauf muss in der Zukunft liegen, hoechstens {OWNER_MOST_DAYS} Tage"));
    }
    // Netz-Wort der Heimat ("kot" auf Kotia, "test" auf Pepecoin Testnet), signiert mit ihrem Praefix
    let words = format!("arcade-owner\n{}\n{node}\n{addr}\n{expires}", home::home().net);
    if !verify_message(sig, &words, &addr) {
        return err(400, "Signatur passt nicht zum Betreiber");
    }
    let mut admin = app.admin.lock().unwrap();
    admin["owner"] = json!({"a": addr, "x": expires, "s": sig});
    if let Some(n) = b["name"].as_str() {
        admin["name"] = json!(clean_name(n));
    }
    app.save_admin(&admin);
    drop(admin);
    app.write_about();
    log("Besitz-Nachweis gespeichert");
    (200, json!({"ok": true}))
}

/// Was der Betreiber fuer eine Aenderung der Freigaben signiert:
/// "arcadeos-chains\n<Knoten>\n<Zufallszahl>\nshare <net>=1|0 ...\nborrow <net> <net> ...|-\npayto <net>=<Adresse>|- ..."
/// (share/payto in der Reihenfolge von share::chains(), also nur die Chains, die hier laufen, fehlende = 0; borrow: NUR die eingeschalteten Chains, deren Regeln wir haben,
/// nach Namen sortiert, "-" wenn keine. So haengt die Nachricht nicht davon ab, welche Chains die Seite gerade zeigt: die
/// Leihen-Liste entsteht aus den Angeboten und aendert sich, Wunsch Nutzer 2026-11-30).
fn chains_message(node: &str, nonce: &str, share: &serde_json::Map<String, Value>, borrow: &serde_json::Map<String, Value>, payto: &serde_json::Map<String, Value>) -> String {
    let on = |m: &serde_json::Map<String, Value>, k: &str| if m.get(k).and_then(Value::as_bool) == Some(true) { 1 } else { 0 };
    let s: Vec<String> = share::chains().into_iter().map(|c| format!("{}={}", c.net, on(share, c.net))).collect();
    let mut b: Vec<&str> = borrow::lendable().iter().filter(|l| on(borrow, l.net) == 1).map(|l| l.net).collect();
    b.sort_unstable();
    let b = if b.is_empty() { vec!["-"] } else { b };
    let p: Vec<String> = share::chains().into_iter().map(|c| format!("{}={}", c.net, payto.get(c.net).and_then(Value::as_str).filter(|a| !a.is_empty()).unwrap_or("-"))).collect();
    format!("arcadeos-chains\n{node}\n{nonce}\nshare {}\nborrow {}\npayto {}", s.join(" "), b.join(" "), p.join(" "))
}

/// Lokaler Zugang zu geliehenen Chains (nur 127.0.0.1, fuer Dienste dieser Box und Tests): POST /<net> mit einem
/// JSON-RPC-Aufruf oder einer Liste davon. Nur fuer freigeschaltete Chains, nur pruefbare Formen (borrow.rs).
fn serve_borrow(listen: String) {
    if !listen.starts_with("127.0.0.1:") {
        log("leihen: Zugang nur auf 127.0.0.1");
        return;
    }
    let Ok(server) = tiny_http::Server::http(&listen) else { return log(&format!("leihen: kann nicht auf {listen} lauschen")) };
    for mut req in server.incoming_requests() {
        let net = req.url().trim_start_matches('/').to_string();
        let mut body = String::new();
        let _ = req.as_reader().take(16 * 1024 * 1024).read_to_string(&mut body);
        let v: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        let single = !v.is_array();
        let list: Vec<Value> = if single { vec![v] } else { v.as_array().cloned().unwrap_or_default() };
        let calls: Vec<(String, Value)> = list.iter().map(|c| (c["method"].as_str().unwrap_or("").to_string(), c["params"].clone().as_array().cloned().map(Value::Array).unwrap_or(json!([])))).collect();
        let out = match borrow::call(&net, &calls) {
            Ok((peer, answers)) => {
                let rows: Vec<Value> = list.iter().zip(answers).map(|(c, a)| match a.get("r") {
                    Some(r) => json!({"result": r, "error": null, "id": c["id"], "from": &peer[..16]}),
                    None => json!({"result": null, "error": {"code": a["e"][0], "message": a["e"][1]}, "id": c["id"]}),
                }).collect();
                if single { rows[0].clone() } else { Value::Array(rows) }
            }
            Err(e) => json!({"result": null, "error": {"code": -1, "message": e}, "id": list.first().map(|c| c["id"].clone())}),
        };
        let _ = req.respond(tiny_http::Response::from_string(out.to_string()).with_header("Content-Type: application/json".parse::<tiny_http::Header>().unwrap()));
    }
}

/// Freigaben aendern: nur mit der Signatur des Betreiber-Kontos (aus seinem Browser) ueber eine frische Zufallszahl
fn set_chains(app: &App, b: &Value) -> Resp {
    let Some(addr) = app.operator_addr() else { return err(409, "noch kein Betreiber") };
    let (Some(share), Some(nonce), Some(sig)) = (b["share"].as_object(), b["nonce"].as_str(), b["sig"].as_str()) else {
        return err(400, "share, nonce, sig fehlen");
    };
    if app.nonces.lock().unwrap().remove(nonce).is_none() {
        return err(400, "Zufallszahl unbekannt oder abgelaufen, bitte neu laden");
    }
    let Some(node) = app.node_id() else { return err(503, "meshd laeuft nicht") };
    let empty = serde_json::Map::new();
    let borrow = b["borrow"].as_object().unwrap_or(&empty);
    let payto = b["payto"].as_object().unwrap_or(&empty);
    if !verify_message(sig, &chains_message(&node, nonce, share, borrow, payto), &addr) {
        return err(403, "Signatur passt nicht zum Betreiber-Konto");
    }
    if let Err(e) = share::set_settings(app, share, borrow, payto) {
        return err(500, &e);
    }
    log(&format!("Freigaben geaendert: {}", chains_message("-", "-", share, borrow, payto).lines().skip(3).collect::<Vec<_>>().join(" / ")));
    (200, share::status())
}

/// Apps umschalten: wie die Freigaben nur mit der Signatur des Betreiber-Kontos ueber eine frische Zufallszahl
fn set_apps(app: &App, b: &Value) -> Resp {
    let Some(addr) = app.operator_addr() else { return err(409, "noch kein Betreiber") };
    let (Some(list), Some(nonce), Some(sig)) = (b["apps"].as_object(), b["nonce"].as_str(), b["sig"].as_str()) else {
        return err(400, "apps, nonce, sig fehlen");
    };
    if app.nonces.lock().unwrap().remove(nonce).is_none() {
        return err(400, "Zufallszahl unbekannt oder abgelaufen, bitte neu laden");
    }
    let Some(node) = app.node_id() else { return err(503, "meshd laeuft nicht") };
    if !verify_message(sig, &apps::message(&node, nonce, list), &addr) {
        return err(403, "Signatur passt nicht zum Betreiber-Konto");
    }
    if let Err(e) = apps::save(app, list) {
        return err(500, &e);
    }
    log(&format!("Apps geaendert: {}", apps::message("-", "-", list).lines().last().unwrap_or("")));
    (200, apps::status(app))
}

fn route(app: &App, method: &str, url: &str, body: &Value) -> Resp {
    let (path, query) = url.split_once('?').unwrap_or((url, ""));
    let path = path.trim_start_matches("/admin/api");
    match (method, path) {
        ("GET", "/status") => status(app),
        ("GET", "/challenge") => challenge(app),
        ("POST", "/setup") => setup(app, body),
        ("GET", "/balance") => balance(app),
        ("GET", "/name") => {
            let q = query.split('&').find_map(|kv| kv.strip_prefix("tag=")).unwrap_or("");
            name_check(app, &q.replace("%40", "@"))
        }
        ("POST", "/claim") => claim(app, body),
        ("POST", "/send") => send(app, body),
        ("POST", "/owner") => owner(app, body),
        ("GET", "/chains") => (200, share::status()),
        ("POST", "/chains") => set_chains(app, body),
        ("GET", "/apps") => (200, apps::status(app)),
        ("POST", "/apps") => set_apps(app, body),
        _ => err(404, "unbekannt"),
    }
}

fn main() {
    let cfg = Cfg {
        listen: env("ADMIN_LISTEN", "127.0.0.1:8090"),
        rpc: env("ADMIN_RPC", "127.0.0.1:44873"),
        cookie: env("ADMIN_COOKIE", "/media/hdd/arcadeos/pepecoin-testnet/testnet3/.cookie").into(),
        state: env("ADMIN_STATE", "/state/arcade").into(),
        meshd_status: env("ADMIN_MESHD", "/run/meshd.json").into(),
        release: env("ADMIN_RELEASE", "/etc/arcadeos-release").into(),
    };
    if std::env::args().nth(1).as_deref() == Some("--selftest") {
        return selftest();
    }
    std::fs::create_dir_all(&cfg.state).ok();
    // Kettenquelle: lokaler Knoten oder geliehen (CHAIN=borrow:<net> in <state>/config)
    chain::init(&cfg.state);
    // Heimat-Chain (home.rs): HOME=kot|test in <state>/config
    home::init(&cfg.state);
    let admin = std::fs::read_to_string(cfg.state.join("admin.json"))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({"operator": null, "name": "", "pending": null, "owner": null}));
    let index = Index::load(&cfg.state.join("tags.json"));
    let app = Arc::new(App { cfg, index: Mutex::new(index), admin: Mutex::new(admin), nonces: Default::default(), offers: Default::default(), utxo: Default::default(), msgs: Default::default() });
    // ADMIN_ONLY=share: nur das Teilen (Tests mit eigener meshd-Instanz; keine Indizes)
    if env("ADMIN_ONLY", "") != "share" {
        app.write_about();
        // Kotia als Heimat (Plan Schritt 8): Pepecoin Testnet wird nicht mehr gelesen - kein Blockholer, kein UTXO- und
        // kein App-Index davon; ihre Dateien bleiben als Sicherung liegen
        let tpep = !home::is_kot();
        // geliehen: EIN Blockholer fuer alle Indexe
        if tpep && chain::borrowed().is_some() {
            let st = app.cfg.state.clone();
            std::thread::spawn(move || chain::run(st));
        }
        // @names: bei Kotia nur auf ARCADE (arcgit.rs, names.rs); der Pepecoin-Testnet-Index laeuft nur als Heimat test
        if !home::is_kot() {
            let a = app.clone();
            std::thread::spawn(move || indexer(a));
        }
        let a = app.clone();
        if tpep {
            std::thread::spawn(move || utxo::run(a));
        }
        let a = app.clone();
        std::thread::spawn(move || msgs::run(a));
        // App-Index aus der Chain (welche Apps es gibt; was Nutzer sehen, schaltet der Betreiber: apps.rs)
        let a = app.clone();
        if tpep {
            std::thread::spawn(move || appindex::run(a));
        }
        // ... und aus allen anderen Chains, eigenen und geliehenen (appnets.rs, 2026-12-07)
        let a = app.clone();
        std::thread::spawn(move || appnets::run(a));
        arcgit::run();
        arcwrite::init(app.clone());
        // Inschriften ausliefern (Sandbox; Caddy: /content/* der Arcade-Seite)
        let a = app.clone();
        let cl = env("ADMIN_CONTENT_LISTEN", "127.0.0.1:8098");
        std::thread::spawn(move || content::serve(a, cl));
    }
    // Teilen der Chain-Knoten mit anderen Arcades (standardmaessig nichts; share.rs)
    let a = app.clone();
    std::thread::spawn(move || share::run(a));
    // ARCADE: den eigenen Knoten (arcnode) beobachten, ob er erreichbar ist und was er warnt (arc.rs)
    std::thread::spawn(arc::run);
    // Raeume fuer App-Fenster (rt.rs; Caddy: /rt/* der Arcade-Seite)
    let a = app.clone();
    let rl = env("ADMIN_RT_LISTEN", "127.0.0.1:8099");
    if rl != "off" {
        std::thread::spawn(move || rt::serve(a, rl));
    }
    // geliehene Chains fuer Dienste dieser Box (standardmaessig aus; borrow.rs)
    let bl = env("ADMIN_BORROW_LISTEN", "127.0.0.1:8095");
    if bl != "off" {
        std::thread::spawn(move || serve_borrow(bl));
    }
    // Oeffentlicher Teil (Konten der Nutzer), eigener Port; Caddy reicht ihn ins Internet
    let a = app.clone();
    let public_listen = env("ADMIN_PUBLIC_LISTEN", "127.0.0.1:8091");
    if public_listen != "off" {
        std::thread::spawn(move || public::serve(a, public_listen));
    }
    let server = match tiny_http::Server::http(&app.cfg.listen) {
        Ok(s) => s,
        Err(e) => {
            log(&format!("kann nicht auf {} lauschen: {e}", app.cfg.listen));
            std::process::exit(1);
        }
    };
    log(&format!("lauscht auf {}", app.cfg.listen));
    for mut req in server.incoming_requests() {
        let mut body = String::new();
        let _ = req.as_reader().take(64 * 1024).read_to_string(&mut body);
        let body: Value = serde_json::from_str(&body).unwrap_or(Value::Null);
        let (code, v) = route(&app, req.method().as_str(), &req.url().to_string(), &body);
        let resp = tiny_http::Response::from_string(v.to_string())
            .with_status_code(code)
            .with_header("Content-Type: application/json; charset=utf-8".parse::<tiny_http::Header>().unwrap())
            .with_header("Cache-Control: no-store".parse::<tiny_http::Header>().unwrap());
        let _ = req.respond(resp);
    }
}

/// Selbsttest gegen die Werte, die Browser-Code und pepecoind bestaetigt haben
fn selftest() {
    let pk = hex::decode("02a7451395735369f2ecdfc829c0f774e88ef1303dfe5b2f04dbaab30a535dfdd6").unwrap();
    let addr = b58check(pkh(), &hash160(&pk));
    assert_eq!(addr, "nZVmfmUtKPmskB9Ds4P9GUJy9eYFqPKHqH");
    let msg = format!("arcade-owner\ntest\n44872a94f3b2ed417c01089d156e31ad4c15888624c56f6c294954b94e8c6cdc\n{addr}\n1800000000");
    let sig = "IJZ1UWHPqyQapX3kfh13ywN0LnwUUKaZaYcAA+wgJvVIbwe/DkqJ92wBCKNAqGydfUebdHF8BWEWOqWigtPN5UA=";
    assert!(verify_message(sig, &msg, &addr));
    assert!(!verify_message(sig, &(msg.clone() + "x"), &addr));
    assert_eq!(hex::encode(tag_data("arcados_box", KIND_CLAIM)), "61726364000000c8494e534301030b61726361646f735f626f78");
    assert_eq!(parse_tag_data(&tag_data("arcados_box", KIND_CLAIM)), Some((KIND_CLAIM, "arcados_box".into())));
    assert!(validate_tag("Admin").is_err() && validate_tag("a-b").is_err() && validate_tag("x").is_err());
    assert_eq!(validate_tag("@LiteWorlds").unwrap(), "liteworlds");
    let mut ix = Index::default();
    ix.apply(KIND_CLAIM, "bob", "A", None, "t1", 1);
    ix.apply(KIND_CLAIM, "bob", "B", None, "t2", 2); // vergeben
    ix.apply(KIND_CLAIM, "bobby", "A", None, "t3", 3); // gibt bob frei
    assert_eq!(ix.tags.get("bobby").unwrap().0, "A");
    assert!(!ix.tags.contains_key("bob"));
    ix.apply(KIND_TRANSFER, "bobby", "A", Some("C"), "t4", 4);
    assert_eq!(ix.by_addr.get("C").map(String::as_str), Some("bobby"));
    println!("selftest ok");
}

/// Eine eingeschriebene Inschrift auf der Heimat (Kotia: appnets.rs, Pepecoin Testnet: appindex.rs)
pub(crate) fn home_inscription(txid: &str) -> Option<appindex::Insc> {
    if home::is_kot() {
        appnets::inscription(txid).filter(|(net, _)| *net == "kot").map(|(_, i)| i)
    } else {
        appindex::inscription(txid)
    }
}

/// P2PKH-Skript (hex) des Schluessels hinter einer Adresse (gleich auf welcher bekannten Chain)
pub(crate) fn key_script(addr: &str) -> Option<String> {
    home::key_hash(addr).map(|h| p2pkh_script(&h))
}

#[cfg(test)]
mod offer_tests {
    use super::*;

    /// Eine Kotia-Transaktion (mit Zeitfeld) ist nur dann das Angebot, wenn Eingaben, Ausgaben UND Zeit stimmen
    #[test]
    fn a_signed_kotia_tx_must_be_exactly_the_offer() {
        let p = &arcade_chain::params::KOTIA_MAIN;
        // version 1, time, 1 Eingabe (leere Signatur), 1 Ausgabe, locktime
        let mut raw = Vec::new();
        raw.extend(1u32.to_le_bytes());
        raw.extend(1_765_000_000u32.to_le_bytes());
        raw.push(1);
        raw.extend([0x11u8; 32]);
        raw.extend(2u32.to_le_bytes());
        raw.push(0);
        raw.extend(0xffff_ffffu32.to_le_bytes());
        raw.push(1);
        raw.extend(5_000_000u64.to_le_bytes());
        raw.push(3);
        raw.extend([0x6a, 0x01, 0x00]);
        raw.extend(0u32.to_le_bytes());
        let t = arcade_chain::Tx::parse_with(&raw, &p.format).unwrap();
        assert_eq!(t.time, Some(1_765_000_000));
        let got = (t.inputs.iter().map(|i| (i.prevout.txid.to_hex(), i.prevout.vout)).collect::<Vec<_>>(),
            t.outputs.iter().map(|o| (o.value, hex::encode(&o.script_pubkey))).collect::<Vec<_>>(), t.time);
        let offer = json!({"inputs": [{"txid": "11".repeat(32), "vout": 2}], "outputs": [{"value": 5_000_000u64, "script": "6a0100"}], "time": 1_765_000_000u64});
        assert!(is_offered(&offer, &got));
        let mut later = offer.clone();
        later["time"] = json!(1_765_000_001u64);
        assert!(!is_offered(&later, &got));
        let mut more = offer.clone();
        more["outputs"][0]["value"] = json!(5_000_001u64);
        assert!(!is_offered(&more, &got));
        let mut no_time = offer;
        no_time.as_object_mut().unwrap().remove("time");
        assert!(!is_offered(&no_time, &got));
    }
}

/// Eine Inschrift der Heimat nach ihrer laufenden Nummer: (txid, Inschrift)
pub(crate) fn home_inscription_by_number(n: u64) -> Option<(String, appindex::Insc)> {
    if home::is_kot() {
        appnets::by_number("kot", n)
    } else {
        appindex::by_number(n)
    }
}

/// Alle Inschriften der Heimat, neueste zuerst
pub(crate) fn home_inscriptions() -> Vec<(String, appindex::Insc)> {
    if home::is_kot() {
        appnets::all_newest_first("kot")
    } else {
        appindex::all_newest_first()
    }
}

/// Bis wohin der Inschriften-Index der Heimat gelesen hat
pub(crate) fn home_index_height() -> u32 {
    if home::is_kot() {
        appnets::height("kot")
    } else {
        appindex::progress().0
    }
}
