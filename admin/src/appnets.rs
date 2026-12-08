//! App-Index ueber alle Chains (Nutzer 2026-12-07: "Bau bitte ein das wir Apps von allen chains beziehen, eigene und
//! geliehene Knoten"; Plan /state/log/app-index-all-chains-2026-12-07.md). Pepecoin Testnet bleibt der bisherige Index
//! (appindex.rs, appindex.json); hier jede andere Chain mit denselben Leseregeln (Stuecke, Manifest, sha256, Karten,
//! Uebertragungen), mit ihren eigenen Adressen. Auf JEDER Chain gelesen - auch dort, wo die Referenz keine
//! Arcade-Transaktionen liest (Litecoin, Kotia: Nutzer "ist deren Problem").
//!
//! Quellen: eigene chaind-Knoten (Lese-Port ohne Cookie), geliehene Chains (borrow.rs prueft jeden Block: Kennung,
//! Inhalt, Arbeit, Kotia-Signatur), ARCADE Testnet (Kennungen aus den Koepfen, denen arc.rs folgt). Jede Chain ab
//! ChainParams.index_start, Block fuer Block, an den vorigen angeschlossen (sonst Reorg: ein Stueck zurueck).
//! Stand: <state>/appindex-<net>.json; fertige Inhalte als Datei <state>/appcontent/<net>/<txid> (fuer /content).

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use arcade_chain::params::ChainParams;
use arcade_chain::{Block, Hash256};
use serde_json::{json, Value};

use crate::insc::{Card, Idx, Insc};
use crate::{log, App};

/// Bloecke je Schritt: eigener Knoten / geliehen (ueber das Mesh)
const BATCH_OWN: u32 = 100;
const BATCH_BORROWED: u32 = 20;

/// Eigene chaind-Knoten: (Netz, Name, Lese-Port). Wie wallets.rs OWN, dazu Bitcoin Mainnet (btcmain, 2026-12-07)
const OWN: &[(&str, &str, &str)] = &[
    ("kot", "Kotia", "127.0.0.1:44884"),
    ("ltc", "Litecoin", "127.0.0.1:9334"),
    ("ltctest", "Litecoin Testnet", "127.0.0.1:19334"),
    ("btctest", "Bitcoin Testnet", "127.0.0.1:48334"),
    ("btc", "Bitcoin", "127.0.0.1:8334"),
];

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Src {
    Own(&'static str),
    Borrowed,
    Arc,
}

#[derive(Clone)]
pub struct Net {
    pub net: &'static str,
    pub name: &'static str,
    pub params: &'static ChainParams,
    pub src: Src,
}

fn params_of(net: &str) -> Option<&'static ChainParams> {
    if net == "btc" {
        return Some(&arcade_chain::params::BITCOIN_MAIN);
    }
    crate::wallets::params(net)
}

/// Die Chains, die jetzt gelesen werden: alle eigenen Knoten, ARCADE Testnet vom eigenen Knoten (arcnode), dazu jede
/// geliehene (Leihen an), die kein eigener Knoten ist. Pepecoin Testnet nicht: es bleibt leihbar (Wallet), seine Apps
/// liest die Arcade nicht mehr (Heimat ARCADE, Plan arcade-heimat).
pub fn nets() -> Vec<Net> {
    let mut v: Vec<Net> = OWN.iter().filter_map(|(n, name, port)| Some(Net { net: n, name, params: params_of(n)?, src: Src::Own(port) })).collect();
    v.push(Net { net: crate::arc::NET, name: "ARCADE Testnet", params: crate::arc::params(), src: Src::Arc });
    for l in crate::borrow::lendable() {
        if l.net == "test" || OWN.iter().any(|o| o.0 == l.net) || !crate::wallets::borrow_on(l.net) {
            continue;
        }
        v.push(Net { net: l.net, name: l.name, params: l.params, src: Src::Borrowed });
    }
    v
}

/// Je Chain: der Index und was die Seite ueber ihn sagt
struct One {
    ix: Mutex<Idx>,
    tip: Mutex<Option<u32>>,
    error: Mutex<String>,
}

fn all() -> &'static Mutex<BTreeMap<&'static str, Arc<One>>> {
    static A: OnceLock<Mutex<BTreeMap<&'static str, Arc<One>>>> = OnceLock::new();
    A.get_or_init(Default::default)
}

fn state_dir() -> &'static OnceLock<PathBuf> {
    static S: OnceLock<PathBuf> = OnceLock::new();
    &S
}

fn path_of(net: &str) -> PathBuf {
    state_dir().get().cloned().unwrap_or_default().join(format!("appindex-{net}.json"))
}

fn content_dir(net: &str) -> PathBuf {
    state_dir().get().cloned().unwrap_or_default().join("appcontent").join(net)
}

/// Der Index einer Chain, beim ersten Mal aus der Datei (oder neu ab index_start)
fn one(n: &Net) -> Arc<One> {
    let mut a = all().lock().unwrap();
    if let Some(o) = a.get(n.net) {
        return o.clone();
    }
    let fresh = Idx::for_chain(n.params.index_start, crate::msgs::Ver { pkh: n.params.p2pkh_version, p2sh: n.params.p2sh_version }, content_dir(n.net));
    let (ix, _) = Idx::load_into(&path_of(n.net), fresh);
    let o = Arc::new(One { ix: Mutex::new(ix), tip: Mutex::new(None), error: Mutex::new(String::new()) });
    a.insert(n.net, o.clone());
    o
}

// ------------------------------------------------------------------ Quellen

/// Mehrere Aufrufe am Lese-Port eines eigenen Knotens (JSON-RPC-Batch, ohne Cookie)
pub(crate) fn own_batch(port: &str, calls: &[(String, Value)]) -> Result<Vec<Value>, String> {
    let body = Value::Array(calls.iter().enumerate().map(|(i, (m, p))| json!({"jsonrpc": "1.0", "id": i, "method": m, "params": p})).collect()).to_string();
    let mut s = TcpStream::connect_timeout(&port.parse().map_err(|_| "Port")?, Duration::from_secs(3)).map_err(|_| "node off".to_string())?;
    s.set_read_timeout(Some(Duration::from_secs(60))).ok();
    write!(s, "POST / HTTP/1.1\r\nHost: {port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
        .map_err(|e| e.to_string())?;
    let mut resp = Vec::new();
    s.read_to_end(&mut resp).map_err(|e| e.to_string())?;
    let at = resp.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4).unwrap_or(resp.len());
    let v: Value = serde_json::from_slice(&resp[at..]).map_err(|_| "no answer".to_string())?;
    let mut rows = v.as_array().cloned().ok_or("no list")?;
    rows.sort_by_key(|r| r["id"].as_u64().unwrap_or(0));
    rows.into_iter().map(|r| if r["error"].is_null() { Ok(r["result"].clone()) } else { Err(r["error"]["message"].as_str().unwrap_or("error").to_string()) }).collect()
}

/// Aufrufe an der Quelle der Chain: Antworten in Reihenfolge (geliehen: von borrow.rs geprueft)
fn ask(n: &Net, calls: &[(String, Value)]) -> Result<Vec<Value>, String> {
    match n.src {
        Src::Own(port) => own_batch(port, calls),
        Src::Borrowed | Src::Arc => {
            let (_, answers) = crate::borrow::call(n.net, calls)?;
            answers.into_iter().map(|a| a.get("r").cloned().ok_or_else(|| a["e"][1].as_str().unwrap_or("error at the sharer").to_string())).collect()
        }
    }
}

fn tip_of(n: &Net) -> Result<u32, String> {
    if n.src == Src::Arc {
        // die Hoehe des eigenen Knotens (jeder Block bis dahin voll geprueft)
        return crate::arc::status()["headers"].as_u64().map(|h| h as u32).ok_or_else(|| "ARCADE: no headers yet".into());
    }
    ask(n, &[("getblockcount".into(), json!([]))])?.first().and_then(Value::as_u64).map(|h| h as u32).ok_or_else(|| "getblockcount".into())
}

/// Die Bloecke `from..=to` als geparste Bloecke
fn blocks(n: &Net, from: u32, to: u32) -> Result<Vec<Block>, String> {
    let ids: Vec<String> = {
        let calls: Vec<(String, Value)> = (from..=to).map(|h| ("getblockhash".to_string(), json!([h]))).collect();
        ask(n, &calls)?.into_iter().map(|v| v.as_str().map(String::from).ok_or_else(|| "getblockhash".to_string())).collect::<Result<_, _>>()?
    };
    let calls: Vec<(String, Value)> = ids.iter().map(|id| ("getblock".to_string(), json!([id, false]))).collect();
    let raws = ask(n, &calls)?;
    let mut out = Vec::with_capacity(raws.len());
    for (id, r) in ids.iter().zip(raws) {
        let raw = r.as_str().and_then(|s| hex::decode(s).ok()).ok_or("getblock: no hex")?;
        // ARCADE: der eigene Knoten (arcnode) hat den Block voll geprueft; er liegt auf seinem besten Zweig
        let b = if n.src == Src::Arc {
            // dazu die Blobs (Arcade Git: Manifeste und Git-Packs liegen dort), jeder als Datei
            let (b, blobs) = crate::arc::stored_with_blobs(&raw)?;
            for x in blobs {
                save_blob(&x)?;
            }
            b
        } else {
            Block::parse_with(&raw, &n.params.format).map_err(|e| format!("block {id}: {e}"))?
        };
        if n.src != Src::Arc && b.id.to_hex() != *id {
            return Err(format!("block {id}: another block came"));
        }
        out.push(b);
    }
    Ok(out)
}

fn blob_dir() -> PathBuf {
    state_dir().get().cloned().unwrap_or_default().join("arcblobs")
}

/// Ein Blob der ARCADE-Chain als Datei <state>/arcblobs/<id>, daneben <id>.json mit Typ, Kodierung, Klasse, Laenge.
/// Die Kennung ist die aus den Bytes (arc::stored_with_blobs): eine Datei ist immer derselbe Inhalt.
pub(crate) fn save_blob(x: &crate::arc::BlobOut) -> Result<(), String> {
    let dir = blob_dir();
    let id = hex::encode(x.id);
    let path = dir.join(&id);
    if path.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("blobs: {e}"))?;
    let meta = json!({"type": x.kind, "encoding": x.encoding, "class": x.class, "len": x.bytes.len()}).to_string();
    std::fs::write(dir.join(format!("{id}.json")), meta).map_err(|e| format!("blobs: {e}"))?;
    let tmp = dir.join(format!("{id}.new"));
    std::fs::write(&tmp, &x.bytes).and_then(|_| std::fs::rename(&tmp, &path)).map_err(|e| format!("blobs: {e}"))
}

/// Ein Blob der ARCADE-Chain fuer /r/git/blob/<id>: (Typ, Kodierung, Bytes wie gespeichert)
pub fn blob(id: &str) -> Option<(String, u8, Vec<u8>)> {
    if id.len() != 64 || !id.bytes().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()) {
        return None;
    }
    let bytes = std::fs::read(blob_dir().join(id)).ok()?;
    let meta: Value = std::fs::read_to_string(blob_dir().join(format!("{id}.json"))).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
    Some((meta["type"].as_str().unwrap_or("").to_string(), meta["encoding"].as_u64().unwrap_or(0) as u8, bytes))
}

/// Ein Block in der Form, die appindex.rs liest (Inputs: Vorgaenger + scriptSig; Ausgaben: Betrag + Skript)
pub(crate) fn txs_of(b: &Block) -> Vec<crate::txread::Tx<'_>> {
    b.txs.iter().map(|t| crate::txread::Tx {
        txid: t.txid.0,
        ins: t.inputs.iter().map(|i| crate::txread::TxIn { prev: (i.prevout.txid.0, i.prevout.vout), sig: &i.script_sig }).collect(),
        outs: t.outputs.iter().map(|o| (o.value, &o.script_pubkey[..])).collect(),
    }).collect()
}

// ------------------------------------------------------------------ Ablauf

/// Ein Stueck weiterlesen; Ok(true) = es gibt noch mehr
fn step(n: &Net, o: &One, marker: &[u8]) -> Result<bool, String> {
    let tip = tip_of(n)?;
    *o.tip.lock().unwrap() = Some(tip);
    let height = o.ix.lock().unwrap().height;
    if tip < n.params.index_start {
        // die Quelle ist noch nicht beim ersten Block, ab dem gelesen wird (btcmain laedt noch): warten
        return Ok(false);
    }
    if tip < height {
        // ARCADE vom eigenen Knoten: er synchronisiert noch (z.B. nach einem Neustart) -> warten, nicht zuruecknehmen
        if n.src == Src::Arc {
            return Ok(false);
        }
        // die Quelle steht tiefer (Reorg oder anderer Teiler): ein Stueck zurueck und neu anschliessen
        let back = tip.saturating_sub(10).max(n.params.index_start.saturating_sub(1));
        let mut g = o.ix.lock().unwrap();
        g.cut(back);
        g.hash = [0; 32];
        return Ok(true);
    }
    if tip == height {
        return Ok(false);
    }
    // ohne Hash des Blocks, auf dem der Index steht (Neuanfang, nach einem Reorg): ihn holen, damit der naechste Block
    // daran anschliessen muss (nicht beim allerersten Block, da steht nichts davor)
    if height >= n.params.index_start && o.ix.lock().unwrap().hash == [0; 32] {
        let id = if n.src == Src::Arc {
            crate::arc::id_at(height as u64).ok_or("ARCADE: no header")?
        } else {
            let v = ask(n, &[("getblockhash".into(), json!([height]))])?;
            Hash256::from_hex(v.first().and_then(Value::as_str).ok_or("getblockhash")?).map_err(|e| e.to_string())?
        };
        o.ix.lock().unwrap().hash = id.0;
    }
    let batch = if matches!(n.src, Src::Own(_)) { BATCH_OWN } else { BATCH_BORROWED };
    let to = tip.min(height + batch);
    let got = blocks(n, height + 1, to)?;
    let mut g = o.ix.lock().unwrap();
    if g.height != height {
        return Ok(true);
    }
    let before = g.cards.len();
    for (i, b) in got.iter().enumerate() {
        let h = height + 1 + i as u32;
        // angeschlossen an den vorigen? (der erste Block nach dem Anfang hat nichts davor, gegen das er stehen muss)
        // ARCADE: jeder Block ist der des besten Zweigs des eigenen Knotens an seiner Hoehe
        if n.src != Src::Arc && g.hash != [0; 32] && b.header.prev.0 != g.hash {
            log(&format!("App-Index {}: Reorg bei Block {h}, lese ein Stueck neu", n.net));
            let back = h.saturating_sub(20).max(n.params.index_start.saturating_sub(1));
            g.cut(back);
            g.hash = [0; 32];
            break;
        }
        for (pos, tx) in txs_of(b).iter().enumerate() {
            g.apply(tx, marker, h, pos as u32, &mut |_, _| None);
        }
        g.height = h;
        g.hash = b.id.0;
    }
    if g.cards.len() != before || g.height == tip || g.height % 2_000 < batch {
        g.save(&path_of(n.net));
    }
    Ok(g.height < tip)
}

fn running() -> &'static Mutex<std::collections::HashSet<&'static str>> {
    static R: OnceLock<Mutex<std::collections::HashSet<&'static str>>> = OnceLock::new();
    R.get_or_init(Default::default)
}

/// Ein Faden je Chain (keine wartet auf eine andere, auch nicht auf einen langsamen Teiler); er endet, wenn die Chain
/// nicht mehr gelesen wird (Leihen aus)
fn follow(n: Net) {
    let marker = crate::msgs::marker();
    let o = one(&n);
    loop {
        if !nets().iter().any(|x| x.net == n.net) {
            running().lock().unwrap().remove(n.net);
            return;
        }
        match step(&n, &o, &marker) {
            Ok(more) => {
                o.error.lock().unwrap().clear();
                if !more {
                    std::thread::sleep(Duration::from_secs(20));
                }
            }
            Err(e) => {
                {
                    let mut err = o.error.lock().unwrap();
                    if *err != e {
                        log(&format!("App-Index {}: {e}", n.net));
                    }
                    *err = e;
                }
                std::thread::sleep(Duration::from_secs(30));
            }
        }
    }
}

pub fn run(app: Arc<App>) {
    let _ = state_dir().set(app.cfg.state.clone());
    loop {
        for n in nets() {
            if running().lock().unwrap().insert(n.net) {
                std::thread::spawn(move || follow(n));
            }
        }
        std::thread::sleep(Duration::from_secs(30));
    }
}

// ------------------------------------------------------------------ fuer apps.rs und content.rs

/// Die aktuellen Karten aller anderen Chains: (Netz, Karte)
pub fn cards() -> Vec<(&'static str, Card)> {
    let a: Vec<(&'static str, Arc<One>)> = all().lock().unwrap().iter().map(|(k, v)| (*k, v.clone())).collect();
    let mut out = Vec::new();
    for (net, o) in a {
        for c in crate::insc::newest(&o.ix.lock().unwrap().cards) {
            out.push((net, c));
        }
    }
    out
}

/// Eine Inschrift einer anderen Chain: (Netz, Inschrift)
pub fn inscription(txid: &str) -> Option<(&'static str, Insc)> {
    let a: Vec<(&'static str, Arc<One>)> = all().lock().unwrap().iter().map(|(k, v)| (*k, v.clone())).collect();
    a.into_iter().find_map(|(net, o)| o.ix.lock().unwrap().insc.get(txid).cloned().map(|i| (net, i)))
}

/// Eine Inschrift einer Chain nach ihrer laufenden Nummer: (txid, Inschrift)
pub fn by_number(net: &str, n: u64) -> Option<(String, Insc)> {
    let o = all().lock().unwrap().iter().find(|(k, _)| **k == net).map(|(_, v)| v.clone())?;
    let ix = o.ix.lock().unwrap();
    ix.insc.iter().find(|(_, i)| i.number == n).map(|(t, i)| (t.clone(), i.clone()))
}

/// Alle Inschriften einer Chain, neueste zuerst: (txid, Inschrift)
pub fn all_newest_first(net: &str) -> Vec<(String, Insc)> {
    let Some(o) = all().lock().unwrap().iter().find(|(k, _)| **k == net).map(|(_, v)| v.clone()) else { return Vec::new() };
    let ix = o.ix.lock().unwrap();
    let mut v: Vec<(String, Insc)> = ix.insc.iter().map(|(t, i)| (t.clone(), i.clone())).collect();
    v.sort_by(|a, b| b.1.number.cmp(&a.1.number));
    v
}

/// Bis zu welchem Block der Index einer Chain gelesen hat (0: noch keiner)
pub fn height(net: &str) -> u32 {
    all().lock().unwrap().iter().find(|(k, _)| **k == net).map(|(_, o)| o.ix.lock().unwrap().height).unwrap_or(0)
}

/// Inhalt einer Inschrift einer anderen Chain (geprueft beim Zusammensetzen, hier noch einmal gegen den sha256)
pub fn content(txid: &str) -> Option<(Insc, Vec<u8>)> {
    if txid.len() != 64 || !txid.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let (net, i) = inscription(txid)?;
    let body = std::fs::read(content_dir(net).join(txid)).ok()?;
    use sha2::Digest;
    (<[u8; 32]>::from(sha2::Sha256::digest(&body)) == i.sha).then_some((i, body))
}

/// Fuer die Admin-Seite: Stand je Chain
pub fn status() -> Vec<Value> {
    let mut out = Vec::new();
    for n in nets() {
        let o = one(&n);
        let g = o.ix.lock().unwrap();
        out.push(json!({"chain": n.net, "name": n.name,
            "source": match n.src { Src::Own(_) => "own", Src::Borrowed => "borrowed", Src::Arc => "borrowed" },
            "from": n.params.index_start, "height": g.height, "tip": *o.tip.lock().unwrap(), "inscriptions": g.inscriptions,
            "apps": crate::insc::newest(&g.cards).len(), "error": o.error.lock().unwrap().clone()}));
    }
    out
}

pub fn name_of(net: &str) -> &'static str {
    OWN.iter().find(|o| o.0 == net).map(|o| o.1).or_else(|| crate::borrow::lendable().iter().find(|l| l.net == net).map(|l| l.name)).unwrap_or("?")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Eine Inschrift in zwei Stuecken auf Kotia (Class C, grosser OP_RETURN mit OP_PUSHDATA2), mit Kotia-Adressen
    #[test]
    fn a_kotia_inscription_in_big_op_returns_is_read_with_kotia_addresses() {
        let p = &arcade_chain::params::KOTIA_MAIN;
        let ver = crate::msgs::Ver { pkh: p.p2pkh_version, p2sh: p.p2sh_version };
        let content: Vec<u8> = b"<html>".iter().copied().chain(std::iter::repeat(b'x').take(2_000)).chain(b"</html>".iter().copied()).collect();
        let js = r#"{"app":{"name":"Kotia Hello"}}"#;
        use sha2::Digest;
        let mut man = (content.len() as u32).to_be_bytes().to_vec();
        man.extend_from_slice(&sha2::Sha256::digest(&content));
        man.push(9);
        man.extend_from_slice(b"text/html");
        man.extend_from_slice(&(js.len() as u16).to_be_bytes());
        man.extend_from_slice(js.as_bytes());
        let mut first = man.clone();
        first.extend_from_slice(&content[..1_000]);
        let piece = |countdown: u16, body: &[u8]| -> Vec<u8> {
            let mut d = crate::MARKER.to_vec();
            d.extend_from_slice(&[0, 0, 0, 0xc8]);
            d.extend_from_slice(b"INSC\x01\x01");
            d.extend_from_slice(&[5; 8]);
            d.extend_from_slice(&countdown.to_be_bytes());
            d.extend_from_slice(&(body.len() as u16).to_be_bytes());
            d.extend_from_slice(body);
            // OP_RETURN OP_PUSHDATA2 <len> <data>
            let mut s = vec![0x6a, 0x4d];
            s.extend_from_slice(&(d.len() as u16).to_le_bytes());
            s.extend_from_slice(&d);
            s
        };
        let pk = [2u8; 33];
        let mut sig = vec![71u8];
        sig.extend_from_slice(&[0x30; 71]);
        sig.push(33);
        sig.extend_from_slice(&pk);
        let dir = std::env::temp_dir().join(format!("appnets-test-{}", std::process::id()));
        let mut ix = Idx::for_chain(1_530_000, ver, dir.clone());
        let marker = crate::msgs::marker();
        let s1 = piece(1, &first);
        let s0 = piece(0, &content[1_000..]);
        for (n, s) in [(1u8, &s1), (2u8, &s0)] {
            let tx = crate::txread::Tx { txid: [n; 32], ins: vec![crate::txread::TxIn { prev: ([9; 32], 0), sig: &sig }], outs: vec![(0, &s[..])] };
            ix.apply(&tx, &marker, 1_600_000, 1, &mut |_, _| None);
        }
        assert_eq!(ix.cards.len(), 1);
        let c = &ix.cards[0];
        assert_eq!(c.game["name"], "Kotia Hello");
        // der Ersteller ist eine Kotia-Adresse ("K..."), nicht eine des Pepecoin Testnet
        assert!(c.creator.starts_with('K'), "{}", c.creator);
        assert_eq!(c.creator, crate::b58check(p.p2pkh_version, &crate::hash160(&pk)));
        // der Inhalt liegt als Datei, mit dem sha256 des Manifests
        let body = std::fs::read(dir.join(&c.txid)).unwrap();
        assert_eq!(body, content);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Das Zustands-Verzeichnis gleich beim Start setzen (swaps.rs liest es, bevor run() laeuft)
pub(crate) fn set_state_dir(p: &std::path::Path) {
    let _ = state_dir().set(p.to_path_buf());
}

/// Eine Datei im Zustands-Verzeichnis der Admin (arcgit.rs)
pub(crate) fn state_path(name: &str) -> PathBuf {
    state_dir().get().cloned().unwrap_or_default().join(name)
}

/// Ob die ARCADE-Chain gelesen wird (geliehen und eingeschaltet)
pub(crate) fn arc_on() -> bool {
    nets().iter().any(|n| n.src == Src::Arc)
}

/// Die ARCADE-Bloecke `from..=to` (geprueft wie fuer den App-Index, ihre Blobs gespeichert) fuer arcgit.rs
pub(crate) fn arc_blocks(from: u32, to: u32) -> Result<Vec<Block>, String> {
    let n = nets().into_iter().find(|n| n.src == Src::Arc).ok_or("ARCADE is not borrowed")?;
    blocks(&n, from, to)
}

/// Ob das Zustands-Verzeichnis gesetzt ist (arcgit.rs wartet darauf)
pub(crate) fn state_ready() -> bool {
    state_dir().get().is_some()
}
