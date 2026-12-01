//! Kettenquelle des Admins: der lokale Knoten (RPC wie bisher) ODER eine geliehene Chain (borrow.rs).
//!
//! Geliehen (Einstellung `CHAIN=borrow:<net>` in <state>/config, oder Umgebung ADMIN_CHAIN; Pepecoin Testnet = test,
//! Entscheidung Betreiber 2026-11-30: der eigene Pepecoin-Knoten ist aus) beantwortet dieses Modul die RPC-Aufrufe, die
//! die Indexe und die Seiten stellen, selbst:
//!
//! * EIN gemeinsamer Blockholer (`run`) folgt der Kette der Teiler: jeder Block wird einmal geholt, von borrow.rs
//!   geprueft (Block-Id, Merkle, Arbeit/AuxPoW, Schwierigkeitssprung) und muss hier an den vorigen anschliessen
//!   (prev = unser Block darunter). So entsteht eine eigene, lueckenlose Hoehe->Block-Liste ab einem Anker (dem Stand
//!   des Namens-Index); getblockhash antwortet daraus, nicht auf das Wort eines Teilers.
//! * Die rohen Bloecke bleiben im Speicher (bis BUDGET), damit alle Indexe (Guthaben, Namen, Nachrichten, Apps)
//!   denselben Block lesen, ohne ihn noch einmal ueber das Mesh zu holen.
//! * Was das Leihen nicht liefert (verbose-Formen, decoderawtransaction), wird aus den rohen Bytes gebaut; Bestaetigungen
//!   aus der eigenen Liste (Tx -> Hoehe). sendtoaddress (Knoten-Wallet) gibt es geliehen nicht: das Startguthaben ist aus.
//! * Bis die Liste das erste Mal beim Stand der Teiler ist, antworten getblockcount/getblockhash (ueber die Spitze) mit
//!   "wird noch geholt": sonst saehe ein Index eine niedrigere Spitze und wuerde Bloecke zuruecknehmen oder seinen
//!   Schnappschuss verwerfen.
//!
//! Rest-Vertrauen (offen gesagt): welche von zwei gueltigen Ketten die laengere ist, sagen die Teiler (borrow.rs vergleicht
//! die Spitzen ab 2 Teilern); unterhalb des Ankers zaehlt ihr Wort fuer die Hoehe (der Block selbst wird geprueft).

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use arcade_chain::{Block, Hash256, Tx};
use serde_json::{json, Value};

/// Speicher fuer rohe Bloecke (alle Indexe lesen daraus; beim Nachholen nach langer Pause reicht das fuer Zehntausende
/// kleine Testnet-Bloecke)
const BUDGET: usize = 512 * 1024 * 1024;
/// Bloecke je Anfrage an einen Teiler
const STEP: u32 = 50;
/// tiefster Umbau, dem der Blockholer folgt (darunter: Fehler im Log, Betreiber schaut)
const MAX_REORG: usize = 200;
const COIN: f64 = 100_000_000.0;

#[derive(Default)]
struct St {
    /// Hoehe der ersten Eintragung in `hashes`
    anchor: u32,
    hashes: Vec<Hash256>,
    /// erstes Mal beim Stand der Teiler angekommen
    synced: bool,
    /// rohe Bloecke (Id -> Bytes) und ihre Reihenfolge zum Verdraengen
    blocks: HashMap<Hash256, Arc<Vec<u8>>>,
    order: VecDeque<Hash256>,
    bytes: usize,
    /// Tx -> Hoehe, fuer alle Bloecke ab dem Anker
    tx_height: HashMap<Hash256, u32>,
    /// wer zuletzt geantwortet hat
    peer: String,
    /// Mempool der Teiler (ihr Wort, nur fuer "unbestaetigt"), mit Zeit
    pool: (HashSet<Hash256>, Option<Instant>),
}

impl St {
    fn tip(&self) -> Option<u32> {
        (!self.hashes.is_empty()).then(|| self.anchor + self.hashes.len() as u32 - 1)
    }
    fn height_of(&self, id: &Hash256) -> Option<u32> {
        // meist sind es die juengsten Bloecke
        self.hashes.iter().rposition(|h| h == id).map(|i| self.anchor + i as u32)
    }
    fn keep(&mut self, id: Hash256, raw: Arc<Vec<u8>>) {
        if self.blocks.contains_key(&id) {
            return;
        }
        self.bytes += raw.len();
        self.blocks.insert(id, raw);
        self.order.push_back(id);
        while self.bytes > BUDGET {
            let Some(old) = self.order.pop_front() else { break };
            if let Some(r) = self.blocks.remove(&old) {
                self.bytes -= r.len();
            }
        }
    }
}

enum Source {
    Local,
    Borrow(&'static str),
}

fn src() -> &'static OnceLock<Source> {
    static S: OnceLock<Source> = OnceLock::new();
    &S
}

fn st() -> &'static Mutex<St> {
    static S: OnceLock<Mutex<St>> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// Kettenquelle aus ADMIN_CHAIN oder <state>/config (CHAIN=borrow:<net>); sonst der lokale Knoten
pub fn init(state: &Path) {
    let conf = std::fs::read_to_string(state.join("config")).unwrap_or_default();
    let want = std::env::var("ADMIN_CHAIN").ok().or_else(|| conf.lines().find_map(|l| l.trim().strip_prefix("CHAIN=")).map(|s| s.trim().to_string())).unwrap_or_default();
    let s = match want.strip_prefix("borrow:") {
        Some(net) => match crate::borrow::lendable().iter().find(|l| l.net == net) {
            Some(l) => {
                crate::log(&format!("Kette: {} wird geliehen (gemeinsamer Blockholer)", l.name));
                Source::Borrow(l.net)
            }
            None => {
                crate::log(&format!("Kette: {net} ist keine leihbare Chain, nehme den lokalen Knoten"));
                Source::Local
            }
        },
        None => Source::Local,
    };
    let _ = src().set(s);
}

/// Die geliehene Chain, wenn der Admin nicht am lokalen Knoten haengt
pub fn borrowed() -> Option<&'static str> {
    match src().get() {
        Some(Source::Borrow(n)) => Some(n),
        _ => None,
    }
}

fn params(net: &str) -> &'static arcade_chain::params::ChainParams {
    crate::borrow::lendable().iter().find(|l| l.net == net).map(|l| l.params).expect("lendable")
}

/// Ein Aufruf beim Teiler (geprueft von borrow.rs): Ergebnis oder Fehlertext
fn ask(net: &str, calls: &[(String, Value)]) -> Result<Vec<Result<Value, String>>, String> {
    let (peer, answers) = crate::borrow::call(net, calls)?;
    if peer.len() >= 16 && !peer.starts_with("local") {
        st().lock().unwrap().peer = peer[..16].to_string();
    }
    Ok(answers.into_iter().map(|a| match a.get("r") {
        Some(r) => Ok(r.clone()),
        None => Err(a["e"][1].as_str().unwrap_or("Fehler beim Teiler").to_string()),
    }).collect())
}

fn ask1(net: &str, m: &str, p: Value) -> Result<Value, String> {
    ask(net, &[(m.to_string(), p)])?.pop().ok_or("keine Antwort")?
}

// ------------------------------------------------------------------ der gemeinsame Blockholer

/// Anker: der Stand des Namens-Index (der niedrigste gespeicherte Index); oder eine fruehere Liste dieses Moduls
fn load(state: &Path, net: &str) -> Option<(u32, Vec<Hash256>)> {
    let p = state.join(format!("chain-{net}.json"));
    if let Some(v) = std::fs::read_to_string(&p).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
        let anchor = v["anchor"].as_u64()? as u32;
        let hashes: Vec<Hash256> = v["hashes"].as_array()?.iter().filter_map(|h| h.as_str().and_then(|s| Hash256::from_hex(s).ok())).collect();
        if !hashes.is_empty() {
            return Some((anchor, hashes));
        }
    }
    let t: Value = serde_json::from_str(&std::fs::read_to_string(state.join("tags.json")).ok()?).ok()?;
    let h = Hash256::from_hex(t["hash"].as_str()?).ok()?;
    Some((t["height"].as_u64()? as u32, vec![h]))
}

fn save(state: &Path, net: &str) {
    let (anchor, hashes) = {
        let g = st().lock().unwrap();
        (g.anchor, g.hashes.iter().map(|h| h.to_hex()).collect::<Vec<_>>())
    };
    let p = state.join(format!("chain-{net}.json"));
    let tmp = p.with_extension("new");
    if std::fs::write(&tmp, json!({"anchor": anchor, "hashes": hashes}).to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

/// Blockholer: folgt der Kette der Teiler, ein Block nach dem anderen, jeder angeschlossen an den vorigen
pub fn run(state: PathBuf) {
    let Some(net) = borrowed() else { return };
    let fmt = &params(net).format;
    // Anker setzen (und gegen den Teiler pruefen: weicht er ab, hat sich die Kette darunter umgebaut)
    loop {
        let Some((anchor, hashes)) = load(&state, net) else {
            crate::log("Kette: kein Anker (tags.json fehlt) - geliehen geht erst mit einem Namens-Index");
            return;
        };
        match ask1(net, "getblockhash", json!([anchor])) {
            Ok(h) => {
                let theirs = h.as_str().and_then(|s| Hash256::from_hex(s).ok());
                let mut g = st().lock().unwrap();
                g.anchor = anchor;
                if theirs == Some(hashes[0]) {
                    g.hashes = hashes;
                } else {
                    crate::log(&format!("Kette: Anker {anchor} weicht beim Teiler ab, nehme seinen Block"));
                    g.hashes = theirs.into_iter().collect();
                }
                if !g.hashes.is_empty() {
                    break;
                }
            }
            Err(e) => crate::log(&format!("Kette: Anker {anchor}: {e}")),
        }
        std::thread::sleep(Duration::from_secs(15));
    }
    let (anchor, tip) = {
        let g = st().lock().unwrap();
        (g.anchor, g.tip().unwrap_or(0))
    };
    crate::log(&format!("Kette: Anker {anchor}, eigene Liste bis {tip}"));
    let mut since_save = 0u32;
    loop {
        match follow(net, fmt) {
            Ok(n) if n > 0 => {
                since_save += n;
                if since_save >= 500 {
                    save(&state, net);
                    since_save = 0;
                }
                continue;
            }
            Ok(_) => {
                let first = !st().lock().unwrap().synced;
                st().lock().unwrap().synced = true;
                if first || since_save > 0 {
                    save(&state, net);
                    since_save = 0;
                    let g = st().lock().unwrap();
                    crate::log(&format!("Kette: beim Stand der Teiler, Block {} ({} Bloecke im Speicher, {} MB)", g.tip().unwrap_or(0), g.blocks.len(), g.bytes >> 20));
                }
            }
            Err(e) => crate::log(&format!("Kette: {e}")),
        }
        std::thread::sleep(Duration::from_secs(10));
    }
}

/// Ein Schritt: bis zu STEP neue Bloecke holen und anschliessen; Umbau zuruecknehmen. Ergebnis: angeschlossene Bloecke.
fn follow(net: &'static str, fmt: &arcade_chain::format::Format) -> Result<u32, String> {
    let their = ask1(net, "getblockcount", json!([]))?.as_u64().ok_or("getblockcount")? as u32;
    let (mine, top) = {
        let g = st().lock().unwrap();
        (g.tip().ok_or("keine Liste")?, *g.hashes.last().unwrap())
    };
    // gleich hoch (oder sie niedriger): steht unsere Spitze noch?
    if their <= mine {
        let at = their.min(mine);
        let h = ask1(net, "getblockhash", json!([at]))?.as_str().and_then(|s| Hash256::from_hex(s).ok()).ok_or("getblockhash")?;
        let ours = { let g = st().lock().unwrap(); g.hashes[(at - g.anchor) as usize] };
        if h != ours || their < mine {
            pop(1);
            return Ok(1);
        }
        return Ok(0);
    }
    let to = their.min(mine + STEP);
    let hcalls: Vec<(String, Value)> = (mine + 1..=to).map(|h| ("getblockhash".to_string(), json!([h]))).collect();
    let ids: Vec<Hash256> = ask(net, &hcalls)?.into_iter().map(|r| r.and_then(|v| v.as_str().and_then(|s| Hash256::from_hex(s).ok()).ok_or("getblockhash".into()))).collect::<Result<_, String>>()?;
    let bcalls: Vec<(String, Value)> = ids.iter().map(|id| ("getblock".to_string(), json!([id.to_hex(), false]))).collect();
    let raws: Vec<Vec<u8>> = ask(net, &bcalls)?.into_iter().map(|r| r.and_then(|v| v.as_str().and_then(|s| hex::decode(s).ok()).ok_or("getblock".into()))).collect::<Result<_, String>>()?;
    let mut prev = top;
    let mut n = 0;
    for (id, raw) in ids.iter().zip(raws) {
        let b = Block::parse_with(&raw, fmt).map_err(|e| format!("Block {id}: {e}"))?;
        if b.header.prev != prev {
            if n == 0 {
                // der erste neue Block passt nicht auf unsere Spitze: die Kette hat sich umgebaut
                crate::log(&format!("Kette: Block {} schliesst nicht an unsere Spitze an, nehme sie zurueck", mine + 1));
                pop(1);
                return Ok(1);
            }
            break; // die Teiler haben waehrenddessen umgebaut: beim naechsten Schritt
        }
        let txids: Vec<Hash256> = b.txs.iter().map(|t| t.txid).collect();
        let mut g = st().lock().unwrap();
        let height = g.anchor + g.hashes.len() as u32;
        g.hashes.push(*id);
        for t in txids {
            g.tx_height.insert(t, height);
        }
        g.keep(*id, Arc::new(raw));
        prev = *id;
        n += 1;
    }
    if n > 0 {
        DEPTH.store(0, Ordering::Relaxed);
    }
    Ok(n)
}

/// Die obersten `k` Bloecke zuruecknehmen (Umbau), hoechstens bis auf den Anker
fn pop(k: usize) {
    let mut g = st().lock().unwrap();
    for _ in 0..k {
        if g.hashes.len() <= 1 || DEPTH.load(Ordering::Relaxed) >= MAX_REORG {
            crate::log("Kette: Umbau tiefer als erlaubt oder bis zum Anker - Liste bleibt stehen");
            return;
        }
        let id = g.hashes.pop().unwrap();
        let below = g.anchor + g.hashes.len() as u32;
        g.tx_height.retain(|_, h| *h < below);
        if let Some(r) = g.blocks.remove(&id) {
            g.bytes -= r.len();
        }
        DEPTH.fetch_add(1, Ordering::Relaxed);
    }
}
/// zurueckgenommene Bloecke in Folge (zurueck auf 0, sobald wieder einer anschliesst)
static DEPTH: AtomicUsize = AtomicUsize::new(0);

// ------------------------------------------------------------------ RPC-Antworten aus der eigenen Liste

/// Rohen Block holen: aus dem Speicher, sonst beim Teiler (geprueft) und merken
fn block_raw(net: &str, id: &Hash256) -> Result<Arc<Vec<u8>>, String> {
    if let Some(r) = st().lock().unwrap().blocks.get(id).cloned() {
        return Ok(r);
    }
    let raw = hex::decode(ask1(net, "getblock", json!([id.to_hex(), false]))?.as_str().ok_or("getblock")?).map_err(|_| "getblock: kein hex")?;
    let raw = Arc::new(raw);
    st().lock().unwrap().keep(*id, raw.clone());
    Ok(raw)
}

/// Rohe Transaktion: aus einem Block der eigenen Liste, sonst beim Teiler (geprueft: Txid)
fn tx_raw(net: &str, txid: &Hash256) -> Result<(Vec<u8>, Option<u32>), String> {
    let at = {
        let g = st().lock().unwrap();
        g.tx_height.get(txid).map(|h| (*h, g.hashes[(h - g.anchor) as usize]))
    };
    if let Some((h, id)) = at {
        let raw = block_raw(net, &id)?;
        let b = Block::parse_with(&raw, &params(net).format).map_err(|e| e.to_string())?;
        if let Some(t) = b.txs.into_iter().find(|t| t.txid == *txid) {
            return Ok((t.raw, Some(h)));
        }
    }
    let r = ask1(net, "getrawtransaction", json!([txid.to_hex(), 0]))?;
    Ok((hex::decode(r.as_str().ok_or("getrawtransaction")?).map_err(|_| "kein hex")?, None))
}

/// Mempool der Teiler (ihr Wort), hoechstens alle 20 s gefragt
fn pool(net: &str) -> HashSet<Hash256> {
    {
        let g = st().lock().unwrap();
        if g.pool.1.is_some_and(|t| t.elapsed() < Duration::from_secs(20)) {
            return g.pool.0.clone();
        }
    }
    let mut s: HashSet<Hash256> = crate::borrow::pool(net).iter().filter_map(|t| Hash256::from_hex(t).ok()).collect();
    if let Ok(v) = ask1(net, "getrawmempool", json!([])) {
        s.extend(v.as_array().into_iter().flatten().filter_map(|t| t.as_str().and_then(|x| Hash256::from_hex(x).ok())));
    }
    st().lock().unwrap().pool = (s.clone(), Some(Instant::now()));
    s
}

/// Wie Core decoderawtransaction / getrawtransaction verbose (nur die Felder, die der Admin liest)
pub fn tx_json(t: &Tx) -> Value {
    let vin: Vec<Value> = t.inputs.iter().map(|i| {
        if i.prevout.is_null() {
            json!({"coinbase": hex::encode(&i.script_sig), "sequence": i.sequence})
        } else {
            json!({"txid": i.prevout.txid.to_hex(), "vout": i.prevout.vout, "scriptSig": {"hex": hex::encode(&i.script_sig)}, "sequence": i.sequence})
        }
    }).collect();
    let vout: Vec<Value> = t.outputs.iter().enumerate().map(|(n, o)| {
        let mut spk = json!({"hex": hex::encode(&o.script_pubkey)});
        if let Some(a) = crate::script_address(&o.script_pubkey) {
            spk["addresses"] = json!([a]);
        }
        json!({"value": o.value as f64 / COIN, "n": n, "scriptPubKey": spk})
    }).collect();
    json!({"txid": t.txid.to_hex(), "hash": t.txid.to_hex(), "version": t.version, "locktime": t.lock_time, "vin": vin, "vout": vout, "hex": hex::encode(&t.raw)})
}

fn not_yet() -> String {
    "die geliehene Kette wird noch geholt".into()
}

/// Ein RPC-Aufruf, beantwortet aus der eigenen Liste und geliehenen, geprueften Bytes
pub fn call(net: &'static str, m: &str, p: &Value) -> Result<Value, String> {
    let fmt = &params(net).format;
    let (tip, synced) = {
        let g = st().lock().unwrap();
        (g.tip(), g.synced)
    };
    let hash_arg = |i: usize| p.get(i).and_then(Value::as_str).and_then(|s| Hash256::from_hex(s).ok()).ok_or(format!("{m}: Hash fehlt"));
    let verbose = |i: usize, dflt: bool| match p.get(i) {
        None | Some(Value::Null) => dflt,
        Some(Value::Bool(b)) => *b,
        Some(v) => v.as_u64().unwrap_or(0) > 0,
    };
    match m {
        "getblockcount" => match (synced, tip) {
            (true, Some(t)) => Ok(json!(t)),
            _ => Err(not_yet()),
        },
        "getbestblockhash" => {
            let top = st().lock().unwrap().hashes.last().copied();
            match (synced, top) {
                (true, Some(h)) => Ok(json!(h.to_hex())),
                _ => Err(not_yet()),
            }
        }
        "getblockhash" => {
            let h = p.get(0).and_then(Value::as_u64).ok_or("getblockhash: Hoehe fehlt")? as u32;
            let g = st().lock().unwrap();
            match g.tip() {
                Some(t) if h >= g.anchor && h <= t => Ok(json!(g.hashes[(h - g.anchor) as usize].to_hex())),
                Some(t) if h > t => Err(if g.synced { "Block height out of range".into() } else { not_yet() }),
                _ => {
                    drop(g);
                    ask1(net, "getblockhash", json!([h])) // unter dem Anker: Wort des Teilers (der Block selbst wird geprueft)
                }
            }
        }
        "getblock" => {
            let id = hash_arg(0)?;
            let raw = block_raw(net, &id)?;
            if !verbose(1, true) {
                return Ok(json!(hex::encode(&*raw)));
            }
            let b = Block::parse_with(&raw, fmt).map_err(|e| e.to_string())?;
            let height = st().lock().unwrap().height_of(&id);
            let conf = match (height, tip) { (Some(h), Some(t)) => json!(t + 1 - h), _ => Value::Null };
            Ok(json!({"hash": id.to_hex(), "height": height, "confirmations": conf, "time": b.header.time, "previousblockhash": b.header.prev.to_hex(),
                "tx": b.txs.iter().map(|t| t.txid.to_hex()).collect::<Vec<_>>()}))
        }
        "getblockheader" => {
            let id = hash_arg(0)?;
            let raw = block_raw(net, &id)?;
            if !verbose(1, true) {
                return Ok(json!(hex::encode(&raw[..80.min(raw.len())])));
            }
            let b = Block::parse_with(&raw, fmt).map_err(|e| e.to_string())?;
            let height = st().lock().unwrap().height_of(&id);
            Ok(json!({"hash": id.to_hex(), "height": height, "time": b.header.time, "bits": format!("{:08x}", b.header.bits), "previousblockhash": b.header.prev.to_hex()}))
        }
        "getrawtransaction" => {
            let id = hash_arg(0)?;
            let (raw, height) = tx_raw(net, &id)?;
            if !verbose(1, false) {
                return Ok(json!(hex::encode(&raw)));
            }
            let t = Tx::parse_with(&raw, fmt).map_err(|_| "Transaktion unlesbar".to_string())?;
            let mut v = tx_json(&t);
            // bestaetigt: in einem Block der eigenen Liste; unbestaetigt: im Mempool der Teiler; sonst aelter als der Anker
            let conf = match (height, tip) {
                (Some(h), Some(t)) => t + 1 - h,
                _ if pool(net).contains(&id) => 0,
                (None, Some(t)) => {
                    let g = st().lock().unwrap();
                    t + 1 - g.anchor // mindestens so viele (vor dem Anker bestaetigt)
                }
                _ => 0,
            };
            v["confirmations"] = json!(conf);
            if let Some(h) = height {
                let g = st().lock().unwrap();
                v["blockhash"] = json!(g.hashes[(h - g.anchor) as usize].to_hex());
            }
            Ok(v)
        }
        "decoderawtransaction" => {
            let raw = hex::decode(p.get(0).and_then(Value::as_str).unwrap_or("")).map_err(|_| "kein hex".to_string())?;
            let t = Tx::parse_with(&raw, fmt).map_err(|_| "Transaktion unlesbar".to_string())?;
            Ok(tx_json(&t))
        }
        "getrawmempool" => Ok(json!(pool(net).iter().map(|h| h.to_hex()).collect::<Vec<_>>())),
        "getblockchaininfo" => {
            let g = st().lock().unwrap();
            let t = g.tip().unwrap_or(0);
            Ok(json!({"chain": "test", "blocks": t, "headers": t, "initialblockdownload": !g.synced, "borrowed": net, "from": g.peer}))
        }
        "sendrawtransaction" => {
            let r = ask1(net, "sendrawtransaction", p.clone())?;
            st().lock().unwrap().pool.1 = None; // naechste Frage nach dem Mempool neu
            Ok(r)
        }
        "sendtoaddress" => Err("Startguthaben ist aus: diese Arcade leiht Pepecoin Testnet und hat keine eigene Knoten-Wallet".into()),
        _ => Err(format!("{m}: ueber die geliehene Kette nicht verfuegbar")),
    }
}

/// Wie ein JSON-RPC-POST an den Knoten (einzeln oder Batch), beantwortet von `call`. Bei einem Batch roher Bloecke
/// werden die fehlenden zuerst in EINER Anfrage geholt.
pub fn post(net: &'static str, body: &str) -> Result<Value, String> {
    let v: Value = serde_json::from_str(body).map_err(|_| "RPC: unlesbare Anfrage")?;
    let one = |c: &Value| -> Value {
        let p = c["params"].clone();
        match call(net, c["method"].as_str().unwrap_or(""), &p) {
            Ok(r) => json!({"result": r, "error": null, "id": c["id"]}),
            Err(e) => json!({"result": null, "error": {"code": -1, "message": e}, "id": c["id"]}),
        }
    };
    match v {
        Value::Array(list) => {
            let missing: Vec<Hash256> = {
                let g = st().lock().unwrap();
                list.iter()
                    .filter(|c| c["method"] == "getblock")
                    .filter_map(|c| c["params"][0].as_str().and_then(|s| Hash256::from_hex(s).ok()))
                    .filter(|id| !g.blocks.contains_key(id))
                    .collect()
            };
            if !missing.is_empty() {
                let calls: Vec<(String, Value)> = missing.iter().map(|id| ("getblock".to_string(), json!([id.to_hex(), false]))).collect();
                if let Ok(rows) = ask(net, &calls) {
                    let mut g = st().lock().unwrap();
                    for (id, r) in missing.iter().zip(rows) {
                        if let Some(raw) = r.ok().and_then(|v| v.as_str().and_then(|s| hex::decode(s).ok())) {
                            g.keep(*id, Arc::new(raw));
                        }
                    }
                }
            }
            Ok(Value::Array(list.iter().map(one).collect()))
        }
        c => Ok(one(&c)),
    }
}

/// Fuer die Statusseite: Stand des Blockholers
pub fn status() -> Value {
    let Some(net) = borrowed() else { return json!({"source": "local"}) };
    let g = st().lock().unwrap();
    json!({"source": "borrow", "net": net, "anchor": g.anchor, "tip": g.tip(), "synced": g.synced, "blocks_kept": g.blocks.len(), "mb_kept": g.bytes >> 20, "from": g.peer})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block() -> (Hash256, Vec<u8>) {
        let raw = hex::decode(include_str!("testdata/peptest-1570000.hex").trim()).unwrap();
        let id = Hash256::from_hex(include_str!("testdata/peptest-1570000.hash").trim()).unwrap();
        (id, raw)
    }

    #[test]
    fn answers_from_the_own_list() {
        let (id, raw) = block();
        let b = Block::parse_with(&raw, &params("test").format).unwrap();
        assert_eq!(b.id, id);
        {
            let mut g = st().lock().unwrap();
            *g = St { anchor: 1_570_000, hashes: vec![id], synced: true, ..Default::default() };
            for t in &b.txs {
                g.tx_height.insert(t.txid, 1_570_000);
            }
            g.keep(id, Arc::new(raw.clone()));
        }
        assert_eq!(call("test", "getblockcount", &json!([])).unwrap(), json!(1_570_000));
        assert_eq!(call("test", "getblockhash", &json!([1_570_000])).unwrap(), json!(id.to_hex()));
        assert_eq!(call("test", "getblockhash", &json!([1_570_001])).unwrap_err(), "Block height out of range");
        assert_eq!(call("test", "getblock", &json!([id.to_hex(), false])).unwrap(), json!(hex::encode(&raw)));
        let v = call("test", "getblock", &json!([id.to_hex(), true])).unwrap();
        assert_eq!(v["height"], 1_570_000);
        let tx0 = include_str!("testdata/peptest-1570000.tx0").trim();
        assert_eq!(v["tx"][0], tx0);
        // Transaktion aus dem Block, verbose mit Bestaetigungen; decoderawtransaction gleich
        let t = call("test", "getrawtransaction", &json!([tx0, 1])).unwrap();
        assert_eq!(t["confirmations"], 1);
        assert_eq!(t["blockhash"], id.to_hex());
        assert_eq!(t["hex"], include_str!("testdata/peptest-1570000.tx0hex").trim());
        let d = call("test", "decoderawtransaction", &json!([t["hex"]])).unwrap();
        assert_eq!(d["txid"], tx0);
        assert!(d["vin"][0]["coinbase"].is_string());
        assert!(d["vout"][0]["value"].as_f64().unwrap() > 0.0);
        // noch nicht beim Stand der Teiler: keine Spitze, die ein Index fuer echt halten koennte
        st().lock().unwrap().synced = false;
        assert!(call("test", "getblockcount", &json!([])).is_err());
        assert_eq!(call("test", "getblockhash", &json!([1_570_001])).unwrap_err(), not_yet());
        assert!(call("test", "sendtoaddress", &json!(["x", 1])).is_err());
        // Batch wie utxo::batch
        st().lock().unwrap().synced = true;
        let r = post("test", &json!([{"id": 0, "method": "getblockhash", "params": [1_570_000]}, {"id": 1, "method": "getblock", "params": [id.to_hex(), false]}]).to_string()).unwrap();
        assert_eq!(r[0]["result"], json!(id.to_hex()));
        assert_eq!(r[1]["result"], json!(hex::encode(&raw)));
        // Speicher-Budget: verdraengt die aeltesten
        let mut g = St::default();
        g.keep(Hash256([1; 32]), Arc::new(vec![0; BUDGET - 10]));
        g.keep(Hash256([2; 32]), Arc::new(vec![0; 20]));
        assert!(!g.blocks.contains_key(&Hash256([1; 32])) && g.blocks.contains_key(&Hash256([2; 32])));
    }
}
