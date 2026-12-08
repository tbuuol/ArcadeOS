//! ARCADE Testnet (arctest, ArcadeCoin) vom eigenen Knoten (Plan /state/log/arcade-knoten-plan-2026-12-08.md, Schritt 9;
//! K2: kein Rueckfall aufs Leihen).
//!
//! arcnode (eigenes Programm, eigene Nutzer-ID) folgt der Kette ueber das Mesh, prueft jeden Block voll nach den Regeln
//! aus arcade-arc und beantwortet Fragen nur auf 127.0.0.1 (ADMIN_ARCNODE, Standard 127.0.0.1:47710). Dieser Admin
//! liest und sendet arctest nur dort: Bloecke, Kennungen, Coins, Blobs, Transaktionen. Geliehen wird arctest nicht mehr.
//!
//! Hier bleiben die Regeln der Kette, die der Admin selbst braucht (Adressen, Format, Block 0, Ledger-Snapshot, Blob-
//! Kennungen), und ein kleiner Stand des Knotens (alle EVERY gefragt), damit Leser nie auf ihn warten.

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use arcade_arc::block::Block;
use arcade_arc::chain::Genesis;
use arcade_arc::merkle::Hash;
use arcade_arc::params::{Net, TESTNET};
use arcade_chain::params::ChainParams;
use arcade_chain::Hash256;
use serde_json::{json, Value};

/// Der Name im Mesh
pub const NET: &str = "arctest";
const EVERY: Duration = Duration::from_secs(5);
/// Groesste Antwort des Knotens (ein Blob hat hoechstens 4 MB, als Hex das Doppelte)
const MAX_ANSWER: u64 = 64 << 20;

/// Die Kette, wie arcade-v1 sie eingebaut hat (crates/arcaded/arctest.json; dieselbe Datei hat arcnode)
const SETTINGS: &str = include_str!("arctest.json");

struct Def {
    net: Net,
    genesis: Genesis,
    zero: Hash256,
    params: &'static ChainParams,
}

fn hash32(v: &Value) -> Result<Hash, String> {
    hex::decode(v.as_str().ok_or("missing")?).ok().and_then(|b| b.try_into().ok()).ok_or_else(|| "not 64 hex".to_string())
}

fn parse_settings(text: &str) -> Result<Def, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let net = TESTNET;
    if v["net"] != net.key {
        return Err("arctest.json: wrong net".into());
    }
    let g = &v["genesis"];
    let opt = |k: &str| -> Result<Option<Hash>, String> { if g[k].is_string() { hash32(&g[k]).map(Some) } else { Ok(None) } };
    let genesis = Genesis {
        time: g["time"].as_u64().ok_or("genesis.time")?,
        closed_list: hash32(&g["closed_list"])?,
        final_list: hash32(&g["final_list"])?,
        beacon_1: hash32(&g["beacon_1"])?,
        beacon_2: hash32(&g["beacon_2"])?,
        difficulty: g["difficulty"].as_str().and_then(|d| d.parse().ok()).filter(|d| *d >= 1).ok_or("genesis.difficulty")?,
        code: opt("code")?,
        ledger: opt("ledger")?,
    };
    let zero = genesis.id(&net);
    let params = arcade_arc::store::chain_params(&net, &zero);
    Ok(Def { net, genesis, zero, params })
}

fn def() -> &'static Def {
    static D: OnceLock<Def> = OnceLock::new();
    D.get_or_init(|| parse_settings(SETTINGS).expect("eingebaute arctest.json"))
}

/// Die Regeln fuer den Speicher-Teil (Adressen, Format) der Kette
pub fn params() -> &'static ChainParams {
    def().params
}

/// Die Regeln der Kette (arcgit.rs: ab wann die Basis eines Push geprueft wird)
pub fn net() -> &'static Net {
    &def().net
}

/// Der Ledger-Snapshot, den Block 0 nennt (§15 Schritt 19: @tags, Tokens, Guthaben der Heimat-Chain), sein SHA-256
pub fn ledger_hash() -> Option<Hash> {
    def().genesis.ledger
}

/// Block 0 dieser Kette
pub fn block0_hex() -> String {
    def().zero.to_hex()
}

// ------------------------------------------------------------------ der Knoten

fn addr() -> String {
    std::env::var("ADMIN_ARCNODE").ok().filter(|a| !a.is_empty()).unwrap_or_else(|| "127.0.0.1:47710".into())
}

fn post(body: &[u8], wait: Duration) -> Result<Vec<u8>, String> {
    let a = addr();
    let sa = a.parse().map_err(|_| format!("ADMIN_ARCNODE {a}: not an address"))?;
    let mut s = TcpStream::connect_timeout(&sa, Duration::from_secs(3)).map_err(|e| format!("ARCADE node ({a}): {e}"))?;
    s.set_read_timeout(Some(wait)).ok();
    s.set_write_timeout(Some(Duration::from_secs(30))).ok();
    write!(s, "POST / HTTP/1.0\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n", body.len()).map_err(|e| e.to_string())?;
    s.write_all(body).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    s.take(MAX_ANSWER).read_to_end(&mut out).map_err(|e| format!("ARCADE node: {e}"))?;
    let at = out.windows(4).position(|w| w == b"\r\n\r\n").ok_or("ARCADE node: no HTTP answer")? + 4;
    Ok(out[at..].to_vec())
}

/// Aufrufe [(method, params)] am Knoten: je Aufruf {"r": ...} oder {"e": [code, message]}, in Reihenfolge (dieselbe
/// Form wie borrow::call, damit Wallet, App-Index und Senden unveraendert fragen)
pub fn call(calls: &[(String, Value)]) -> Result<Vec<Value>, String> {
    let wait = if calls.iter().any(|(m, p)| m == "getblob" && p.get(1) == Some(&json!(true))) { Duration::from_secs(90) } else { Duration::from_secs(60) };
    let batch: Vec<Value> = calls.iter().enumerate().map(|(i, (m, p))| json!({"jsonrpc": "1.0", "id": i, "method": m, "params": p})).collect();
    let raw = post(Value::Array(batch).to_string().as_bytes(), wait)?;
    let got: Value = serde_json::from_slice(&raw).map_err(|_| "ARCADE node: the answer is not JSON".to_string())?;
    let arr = got.as_array().ok_or("ARCADE node: the answer is not a list")?;
    let mut by_id: std::collections::HashMap<u64, &Value> = std::collections::HashMap::new();
    for a in arr {
        if let Some(i) = a["id"].as_u64() {
            by_id.insert(i, a);
        }
    }
    Ok((0..calls.len() as u64)
        .map(|i| match by_id.get(&i) {
            Some(a) if a["error"].is_null() => json!({"r": a["result"]}),
            Some(a) => json!({"e": [a["error"]["code"], a["error"]["message"]]}),
            None => json!({"e": [-32603, "no answer"]}),
        })
        .collect())
}

/// Ein Aufruf: das Ergebnis oder der Fehler als Text
pub fn one(method: &str, params: Value) -> Result<Value, String> {
    let a = call(&[(method.to_string(), params)])?;
    let a = a.into_iter().next().ok_or("ARCADE node: no answer")?;
    match a.get("r") {
        Some(r) => Ok(r.clone()),
        None => Err(a["e"][1].as_str().map(str::to_string).unwrap_or_else(|| a["e"].to_string())),
    }
}

/// Die Kennung des Blocks an `height` auf dem besten Zweig des Knotens
pub fn id_at(height: u64) -> Option<Hash256> {
    one("getblockhash", json!([height])).ok()?.as_str().and_then(|s| Hash256::from_hex(s).ok())
}

#[derive(Default)]
struct St {
    node: Option<Value>,
    error: Option<String>,
    at: u64,
}

fn st() -> &'static Mutex<St> {
    static S: OnceLock<Mutex<St>> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// Stand des Knotens fuer Admin-Oberflaeche, Ledger und Wallet. "headers" ist seine Hoehe (jeder Block bis dahin voll
/// geprueft); None, solange er nicht antwortet.
pub fn status() -> Value {
    let g = st().lock().unwrap();
    let n = g.node.clone().unwrap_or(Value::Null);
    json!({
        "net": NET,
        "block0": def().zero.to_hex(),
        "headers": n["height"],
        "node": n,
        "error": g.error,
        "at": g.at,
    })
}

/// Eine angekuendigte, hier unbekannte Regel-Version (fuer das Banner): {version, from_block, blocks_left}
pub fn rules_update() -> Option<Value> {
    st().lock().unwrap().node.as_ref().map(|n| n["rules"]["update"].clone()).filter(|u| !u.is_null())
}

/// Alle EVERY: den Knoten fragen; Wechsel (erreichbar/nicht, Regel-Warnung) ins Log
pub fn run() {
    let mut last_err: Option<String> = None;
    let mut last_update = Value::Null;
    loop {
        let r = one("status", json!([]));
        let mut g = st().lock().unwrap();
        g.at = crate::now();
        match r {
            Ok(n) => {
                if last_err.take().is_some() {
                    crate::log(&format!("arctest: eigener Knoten antwortet wieder, Hoehe {}", n["height"]));
                }
                let u = n["rules"]["update"].clone();
                if !u.is_null() && u != last_update {
                    crate::log(&format!("ARCADE: Regel-Version {} ab Block {} angekuendigt, unser Knoten kennt bis {}: Update noetig", u["version"], u["from_block"], n["rules"]["known"]));
                }
                last_update = u;
                g.node = Some(n);
                g.error = None;
            }
            Err(e) => {
                if last_err.as_deref() != Some(e.as_str()) {
                    crate::log(&format!("arctest: eigener Knoten: {e}"));
                    last_err = Some(e.clone());
                }
                g.node = None;
                g.error = Some(e);
            }
        }
        drop(g);
        std::thread::sleep(EVERY);
    }
}

// ------------------------------------------------------------------ Bloecke und Blobs lesen

/// Ein (vom Knoten voll geprueft) roher Block in der Form der anderen Ketten: Kopf mit Vorgaenger und Zeit, die
/// Transaktionen wie sie sind (arcade_arc::store::stored_block)
pub fn stored(raw: &[u8]) -> Result<arcade_chain::Block, String> {
    Block::decode(raw).map(|b| arcade_arc::store::stored_block(&b)).map_err(|e| e.to_string())
}

/// Ein Blob, den ein Block mitbringt (arcade_arc::blob): Kennung, Bytes wie gespeichert, und was sein Eintrag in der
/// Transaktion sagt (Typ, Kodierung 0 roh / 1 gzip, Klasse 0 dauerhaft / 1 Release / 2 befristet / 3 Boost)
pub struct BlobOut {
    pub id: [u8; 32],
    pub bytes: Vec<u8>,
    pub kind: String,
    pub encoding: u8,
    pub class: u8,
}

/// Wie `stored`, dazu die Blobs des Blocks, deren Bytes er mitbringt (Kennung aus den Bytes, wie die Kette sie bildet)
pub fn stored_with_blobs(raw: &[u8]) -> Result<(arcade_chain::Block, Vec<BlobOut>), String> {
    let b = Block::decode(raw).map_err(|e| e.to_string())?.with_blob_ids(&def().net);
    let mut records = std::collections::HashMap::new();
    for t in &b.txs {
        for o in &t.outputs {
            if let Some(r) = arcade_arc::blob::Record::parse(&o.script_pubkey) {
                records.insert(r.id(&def().net), r);
            }
        }
    }
    let blobs = b.blob_ids.iter().zip(&b.blobs).filter(|(_, bytes)| !bytes.is_empty()).map(|(id, bytes)| {
        let r = records.get(id);
        BlobOut { id: *id, bytes: bytes.clone(), kind: r.map(|r| r.kind.clone()).unwrap_or_default(),
            encoding: r.map(|r| r.encoding as u8).unwrap_or(0), class: r.map(|r| r.class as u8).unwrap_or(0) }
    }).collect();
    Ok((arcade_arc::store::stored_block(&b), blobs))
}

/// Die Kennung eines Blobs aus seinen Bytes (so wie gespeichert, gzip oder nicht), wie die Kette sie bildet
pub fn blob_id(bytes: &[u8]) -> Hash {
    arcade_arc::blob::id_of_bytes(&def().net, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_built_in_settings_read_and_give_block_0() {
        let d = def();
        assert_eq!(d.net.key, "arctest");
        assert_eq!(d.genesis.time, 1794719880);
        assert_eq!(d.params.p2pkh_version, 0x53);
        assert_eq!(d.params.chain_no, 1001);
        assert_eq!(block0_hex(), arcade_arc::chain::Entry::block_0(&d.net, &d.genesis).id.to_hex());
    }

    #[test]
    fn node_answers_are_put_in_call_order_and_without_a_node_calls_fail() {
        // ein kleiner Knoten zum Schein: antwortet in umgekehrter Reihenfolge
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let a = l.local_addr().unwrap().to_string();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            // die ganze Frage lesen (sonst setzt das Schliessen die Verbindung zurueck)
            let (mut got, mut buf) = (Vec::new(), [0u8; 4096]);
            while !got.ends_with(b"]") {
                match s.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => got.extend_from_slice(&buf[..n]),
                }
            }
            let body = r#"[{"id":1,"result":null,"error":{"code":-5,"message":"nope"}},{"id":0,"result":7,"error":null}]"#;
            let _ = write!(s, "HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        });
        std::env::set_var("ADMIN_ARCNODE", &a);
        let got = call(&[("getblockcount".into(), json!([])), ("getblob".into(), json!(["00"]))]).unwrap();
        std::env::remove_var("ADMIN_ARCNODE");
        assert_eq!(got[0], json!({"r": 7}));
        assert_eq!(got[1]["e"][1], "nope");
        // ohne Knoten: Fehler, kein Stand
        std::env::set_var("ADMIN_ARCNODE", "127.0.0.1:9");
        assert!(call(&[("getblockcount".into(), json!([]))]).is_err());
        assert!(id_at(0).is_none());
        assert!(status()["headers"].is_null());
        assert!(rules_update().is_none());
    }
}
