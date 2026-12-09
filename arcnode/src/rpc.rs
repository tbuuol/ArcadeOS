//! Lokale Schnittstelle (Plan Schritt 7): JSON-RPC (einzeln oder als Liste) nur auf 127.0.0.1, ohne Cookie, mit den
//! Namen wie chaind/arcade-v1, damit der Admin sie wie seine anderen Knoten fragt.
//!
//! Voller Port (nur fuer den Admin): alles unten.
//! Share-Port (fuer das Verleihen an andere Arcades, der Admin schaltet es frei wie bei chaind): nur Lesen der Kette
//! und Weitergeben schon signierter Transaktionen (SHARED).
//!
//! Betraege in Satoshi (ganze Zahlen), ausser estimatefee/estimatesmartfee (Coins wie Core).

use std::io::Read;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use arcade_arc::params;
use arcade_arc::pool::PoolError;
use arcade_chain::{Hash256, OutPoint, Tx};
use serde_json::{json, Value};

use crate::node::{self, ArcChain, State};
use crate::settings::{def, NET};

/// Was der Share-Port beantwortet
const SHARED: &[&str] = &[
    "getblockcount", "getbestblockhash", "getblockhash", "getblock", "getblockheader", "getrawtransaction", "gettxout", "getspender", "sendrawtransaction",
    "getrawmempool", "getmempoolinfo", "estimatefee", "estimatesmartfee", "getblockchaininfo", "arcade_headers", "arcade_coinscan",
];
/// So viele Koepfe auf einmal (wie v1 LENT_HEADERS)
const LENT_HEADERS: usize = 500;
/// So viele Coins nennt arcade_coinscan hoechstens (wie v1 SCAN_COINS)
const SCAN_COINS: usize = 5_000;
const MAX_BODY: u64 = 16 << 20;
const MAX_CALLS: usize = 1_000;

type R = Result<Value, (i64, String)>;

fn err(code: i64, m: impl Into<String>) -> (i64, String) {
    (code, m.into())
}

pub fn serve(addr: String, share: bool) {
    let server = match tiny_http::Server::http(&addr) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("arcnode: rpc {addr}: {e}");
            std::process::exit(1);
        }
    };
    eprintln!("arcnode: rpc on {addr}{}", if share { " (share: reading + relaying only)" } else { "" });
    for mut rq in server.incoming_requests() {
        std::thread::spawn(move || {
            let mut body = Vec::new();
            let _ = rq.as_reader().take(MAX_BODY).read_to_end(&mut body);
            let out = handle(&body, share);
            let h = tiny_http::Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap();
            let _ = rq.respond(tiny_http::Response::from_string(out).with_header(h));
        });
    }
}

pub fn handle(body: &[u8], share: bool) -> String {
    let Ok(v) = serde_json::from_slice::<Value>(body) else {
        return json!({"result": null, "error": {"code": -32700, "message": "Parse error"}, "id": null}).to_string();
    };
    let one = |c: &Value| -> Value {
        let id = c["id"].clone();
        let m = c["method"].as_str().unwrap_or("");
        let p = if c["params"].is_array() { c["params"].clone() } else { json!([]) };
        let r = if share && !SHARED.contains(&m) { Err(err(-32601, format!("Method not found: {m}"))) } else { call(m, &p) };
        match r {
            Ok(r) => json!({"result": r, "error": null, "id": id}),
            Err((code, message)) => json!({"result": null, "error": {"code": code, "message": message}, "id": id}),
        }
    };
    match &v {
        Value::Array(calls) => Value::Array(calls.iter().take(MAX_CALLS).map(one).collect()).to_string(),
        c => one(c).to_string(),
    }
}

fn hash_param(v: &Value) -> Result<Hash256, (i64, String)> {
    v.as_str().and_then(|s| Hash256::from_hex(s).ok()).ok_or_else(|| err(-8, "hash must be 64 hex characters"))
}

fn coins(sats: u64) -> f64 {
    sats as f64 / params::COIN as f64
}

/// Adresse -> Skript (P2PKH, P2SH dieser Kette)
pub fn script_for(address: &str) -> Option<Vec<u8>> {
    let b = bs58::decode(address).into_vec().ok().filter(|b| b.len() == 25)?;
    if arcade_chain::hash::sha256d(&b[..21]).0[..4] != b[21..] {
        return None;
    }
    let p = def().params;
    if b[0] == p.p2pkh_version {
        Some([&[0x76, 0xa9, 0x14][..], &b[1..21], &[0x88, 0xac]].concat())
    } else if b[0] == p.p2sh_version {
        Some([&[0xa9, 0x14][..], &b[1..21], &[0x87]].concat())
    } else {
        None
    }
}

/// Skript -> Adresse (P2PKH, P2SH), sonst None
pub fn address_of(script: &[u8]) -> Option<String> {
    let p = def().params;
    let (v, h) = match script {
        [0x76, 0xa9, 0x14, h @ .., 0x88, 0xac] if h.len() == 20 => (p.p2pkh_version, h),
        [0xa9, 0x14, h @ .., 0x87] if h.len() == 20 => (p.p2sh_version, h),
        _ => return None,
    };
    let body = [&[v][..], h].concat();
    let check = arcade_chain::hash::sha256d(&body).0;
    Some(bs58::encode([&body[..], &check[..4]].concat()).into_string())
}

fn block_json(chain: &ArcChain, id: &Hash256, with_txs: bool) -> R {
    let b = chain.block(id).ok_or_else(|| err(-5, "Block not found"))?;
    let h = b.header.height;
    let on_best = chain.id_at(h) == Some(*id);
    let mut v = json!({
        "hash": id.to_hex(), "height": h, "time": b.header.time, "previousblockhash": b.header.prev.to_hex(),
        "version": b.header.version, "confirmations": if on_best { (chain.tip().height - h + 1) as i64 } else { -1 },
        "nTx": b.txs.len(), "blobs": b.blob_ids.len(), "writer": hex::encode(b.header.writer),
    });
    if let Some(n) = on_best.then(|| chain.id_at(h + 1)).flatten() {
        v["nextblockhash"] = json!(n.to_hex());
    }
    if with_txs {
        v["tx"] = json!(b.txs.iter().map(|t| t.txid.to_hex()).collect::<Vec<_>>());
        v["size"] = json!(b.encode().len());
    }
    Ok(v)
}

/// Eine Transaktion des besten Zweigs oder des Mempools: (Transaktion, Hoehe und Block, wenn in einem Block)
fn find_tx(st: &State, txid: &Hash256) -> Option<(Tx, Option<(u64, Hash256)>)> {
    if let Some((h, bid)) = st.index.tx(txid) {
        let t = st.chain.block(&bid)?.txs.iter().find(|t| t.txid == *txid)?.clone();
        return Some((t, Some((h, bid))));
    }
    st.pool.get(txid).map(|w| (w.tx.clone(), None))
}

/// Die unverbrauchten Coins einer Adresse (Kennung ihres Skripts wie v1: P2PK zaehlt zur P2PKH-Adresse), aus dem Index
fn coins_of(st: &State, script: &[u8]) -> Vec<crate::index::Coin> {
    st.index.coins(script)
}

/// Wer eine Ausgabe ausgab: im besten Zweig {txid, vin, height}, sonst im Mempool {txid, mempool: true}, sonst null
fn spent_by(st: &State, op: &OutPoint) -> Value {
    match st.index.spender(op) {
        Some((t, vin, h)) => json!({"txid": t.to_hex(), "vin": vin, "height": h}),
        None => st.pool.spender(op).map_or(Value::Null, |t| json!({"txid": t.to_hex(), "mempool": true})),
    }
}

fn addresses(p: &Value) -> Result<Vec<String>, (i64, String)> {
    let list: Vec<String> = match p {
        Value::String(s) => vec![s.clone()],
        Value::Array(a) => a.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
        Value::Object(o) => o.get("addresses").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default(),
        _ => Vec::new(),
    };
    if list.is_empty() {
        return Err(err(-8, "addresses required"));
    }
    if list.len() > 100 {
        return Err(err(-8, "at most 100 addresses"));
    }
    Ok(list)
}

pub fn call(method: &str, p: &Value) -> R {
    let param = |i: usize| p.get(i).cloned().unwrap_or(Value::Null);
    match method {
        "status" => Ok(status()),
        "getblockcount" => Ok(json!(node::st().chain.tip().height)),
        "getbestblockhash" => Ok(json!(node::st().chain.tip().id.to_hex())),
        "getblockhash" => {
            let h = param(0).as_u64().ok_or_else(|| err(-8, "height must be a number"))?;
            node::st().chain.id_at(h).map(|id| json!(id.to_hex())).ok_or_else(|| err(-8, "Block height out of range"))
        }
        "getblock" | "getblockheader" => {
            let id = hash_param(&param(0))?;
            let st = node::st();
            let raw = match (method, &param(1)) {
                ("getblock", v) => v.as_u64() == Some(0) || *v == json!(false),
                (_, v) => *v == json!(false),
            };
            if raw {
                // wie arcade-v1: der Block, wie die Kette ihn schreibt (Blobs nur mit Kennung)
                let b = st.chain.block(&id).ok_or_else(|| err(-5, "Block not found"))?;
                return Ok(json!(hex::encode(if method == "getblock" {
                    b.encode()
                } else {
                    let mut o = Vec::new();
                    b.header.encode(&mut o);
                    o
                })));
            }
            block_json(&st.chain, &id, method == "getblock")
        }
        "arcade_headers" => {
            let from = param(0).as_u64().ok_or_else(|| err(-8, "height must be a number"))?;
            let count = param(1).as_u64().unwrap_or(LENT_HEADERS as u64) as usize;
            let st = node::st();
            let top = st.chain.tip().height;
            Ok(json!((from.max(1)..=top)
                .take(count.min(LENT_HEADERS))
                .filter_map(|h| {
                    let mut o = Vec::new();
                    st.chain.block(&st.chain.id_at(h)?)?.header.encode(&mut o);
                    Some(hex::encode(o))
                })
                .collect::<Vec<_>>()))
        }
        "getrawtransaction" => {
            let txid = hash_param(&param(0))?;
            let verbose = param(1).as_bool().unwrap_or(false) || param(1).as_u64().is_some_and(|v| v > 0);
            let st = node::st();
            let (t, at) = find_tx(&st, &txid).ok_or_else(|| err(-5, "No such transaction"))?;
            if !verbose {
                return Ok(json!(hex::encode(&t.raw)));
            }
            // je Ausgabe, wer sie ausgab (im Block: Transaktion, Eingang, Hoehe; sonst im Mempool), wie v1 SPENDS
            let vout: Vec<Value> = t.outputs.iter().enumerate().map(|(n, o)| {
                let op = OutPoint { txid, vout: n as u32 };
                json!({"n": n, "value": o.value, "address": address_of(&o.script_pubkey), "script": hex::encode(&o.script_pubkey), "spent_by": spent_by(&st, &op)})
            }).collect();
            let mut v = json!({"hex": hex::encode(&t.raw), "txid": txid.to_hex(), "size": t.raw.len(), "confirmations": 0, "vout": vout});
            if let Some((h, bid)) = at {
                v["blockhash"] = json!(bid.to_hex());
                v["height"] = json!(h);
                v["confirmations"] = json!(st.chain.tip().height - h + 1);
            }
            Ok(v)
        }
        "gettxout" => {
            // wie Core: null, wenn verbraucht oder unbekannt; mit include_mempool (Standard) auch, wenn im Pool verbraucht
            let txid = hash_param(&param(0))?;
            let vout = param(1).as_u64().and_then(|v| u32::try_from(v).ok()).ok_or_else(|| err(-8, "vout must be a number"))?;
            let mempool = param(2).as_bool().unwrap_or(true);
            let op = OutPoint { txid, vout };
            let st = node::st();
            let tip = st.chain.tip();
            match st.chain.coins().get(&op) {
                Some(_) if mempool && st.pool.spender(&op).is_some() => Ok(Value::Null),
                Some(c) => Ok(json!({"bestblock": tip.id.to_hex(), "confirmations": tip.height - c.height + 1, "value": c.value,
                                     "scriptPubKey": {"hex": hex::encode(&c.script), "address": address_of(&c.script)}, "coinbase": c.coinbase})),
                None => Ok(Value::Null),
            }
        }
        "getspender" => {
            let txid = hash_param(&param(0))?;
            let vout = param(1).as_u64().and_then(|v| u32::try_from(v).ok()).ok_or_else(|| err(-8, "vout must be a number"))?;
            Ok(spent_by(&node::st(), &OutPoint { txid, vout }))
        }
        "gettxheight" => {
            let txid = hash_param(&param(0))?;
            let st = node::st();
            match st.index.tx(&txid) {
                Some((h, bid)) => Ok(json!({"height": h, "blockhash": bid.to_hex(), "confirmations": st.chain.tip().height - h + 1})),
                None if st.pool.contains(&txid) => Ok(json!({"height": null, "mempool": true, "confirmations": 0})),
                None => Ok(Value::Null),
            }
        }
        "getaddresscoins" => {
            let list = addresses(&param(0))?;
            let st = node::st();
            let tip = st.chain.tip().height;
            let mut out = Vec::new();
            for a in list {
                let sc = script_for(&a).ok_or_else(|| err(-5, format!("Invalid address: {a}")))?;
                for c in coins_of(&st, &sc) {
                    let (op, value, h, cb) = (c.out, c.value, c.height, c.coinbase);
                    out.push(json!({"address": a, "txid": op.txid.to_hex(), "vout": op.vout, "value": value, "height": h,
                                    "confirmations": tip - h + 1, "coinbase": cb, "script": hex::encode(&c.script),
                                    "spent_in_mempool": st.pool.spender(&op).map(|t| t.to_hex())}));
                }
            }
            Ok(json!({"height": tip, "coins": out}))
        }
        "getaddresshistory" => {
            let list = addresses(&param(0))?;
            let st = node::st();
            let mut out = Vec::new();
            for a in list {
                let sc = script_for(&a).ok_or_else(|| err(-5, format!("Invalid address: {a}")))?;
                for x in st.index.history(&sc) {
                    out.push(json!({"address": a, "txid": x.txid.to_hex(), "height": x.height, "received": x.received, "spent": x.spent}));
                }
            }
            Ok(json!({"height": st.chain.tip().height, "txs": out}))
        }
        // wie arcade-v1 rpc.rs (ein Leiher liest seine Coins): {"coins": {adresse: [[txid, vout, sats, hoehe]]}, ...}
        "arcade_coinscan" => {
            let list = addresses(&param(0))?;
            let st = node::st();
            let tip = st.chain.tip().height;
            let (mut found, mut heights, mut left) = (serde_json::Map::new(), serde_json::Map::new(), SCAN_COINS);
            for a in list {
                let Some(sc) = script_for(&a) else { continue };
                let mut c = coins_of(&st, &sc);
                c.truncate(left);
                left -= c.len();
                found.insert(a.clone(), json!(c.iter().map(|x| json!([x.out.txid.to_hex(), x.out.vout, x.value, x.height])).collect::<Vec<_>>()));
                heights.insert(a, json!(tip));
            }
            Ok(json!({"coins": found, "height": heights, "waiting": [], "next": 0}))
        }
        "sendrawtransaction" => {
            let raw = param(0).as_str().and_then(|s| hex::decode(s.trim()).ok()).ok_or_else(|| err(-22, "TX decode failed"))?;
            match node::take_tx(&raw) {
                Ok((id, _)) => {
                    eprintln!("arcnode: transaction {} taken into the mempool (relayed to linked arcades)", id.to_hex());
                    Ok(json!(id.to_hex()))
                }
                // schon da: kein Fehler fuer den Absender (wie v1)
                Err(PoolError::Known) => Ok(json!(Tx::parse_with(&raw, &arcade_arc::block::TX_FORMAT).map(|t| t.txid.to_hex()).unwrap_or_default())),
                Err(e) => Err(err(-26, format!("{}: {e}", e.code()))),
            }
        }
        "getrawmempool" => Ok(json!(node::st().pool.iter().map(|w| w.tx.txid.to_hex()).collect::<Vec<_>>())),
        "getmempoolinfo" => {
            let st = node::st();
            Ok(json!({"size": st.pool.len(), "bytes": st.pool.bytes()}))
        }
        "estimatefee" => Ok(json!(coins(2 * params::MIN_FEE_PER_KB))),
        "estimatesmartfee" => Ok(json!({"feerate": coins(2 * params::MIN_FEE_PER_KB), "blocks": 2})),
        "getblockchaininfo" => {
            let s = status();
            Ok(json!({"chain": NET, "blocks": s["height"], "headers": s["net_height"], "bestblockhash": s["tip"],
                      "initialblockdownload": s["stage"] == "init", "verificationprogress": s["percent"].as_f64().unwrap_or(0.0) / 100.0}))
        }
        // ein Blob: [kennung, holen?] -> {id, len, kind, gz, class, height, hex}; mit holen=true von den Arcades geholt,
        // wenn er hier fehlt (bis 60 s)
        "getblob" => {
            let id: arcade_arc::merkle::Hash = param(0).as_str().and_then(|s| hex::decode(s).ok()).and_then(|b| b.try_into().ok()).ok_or_else(|| err(-8, "blob id must be 64 hex characters"))?;
            if !crate::blobs::here(&id) && param(1).as_bool() == Some(true) {
                crate::blobs::fetch(&id).map_err(|e| err(-5, format!("blob not here: {e}")))?;
            }
            let bytes = crate::blobs::get(&id).ok_or_else(|| err(-5, "blob not here"))?;
            let m = crate::blobs::meta(&id).unwrap_or_default();
            Ok(json!({"id": hex::encode(id), "len": bytes.len(), "kind": m["kind"], "gz": m["encoding"].as_u64() == Some(1),
                      "class": m["class"], "height": m["height"], "hex": hex::encode(&bytes)}))
        }
        // ein Blob vor seiner Transaktion ([hex]): wartet hier, geht mit ihr an die Arcades ("bl")
        "putblob" => {
            let bytes = param(0).as_str().and_then(|s| hex::decode(s).ok()).ok_or_else(|| err(-8, "bytes must be hex"))?;
            crate::blobs::hold(bytes).map(|id| json!(hex::encode(id))).ok_or_else(|| err(-1, "empty, too big, or no room for waiting blobs"))
        }
        _ => Err(err(-32601, format!("Method not found: {method}"))),
    }
}

/// Belegung von /state/arcnode, hoechstens jede Minute neu gezaehlt
fn disk_bytes(st: &State) -> u64 {
    static C: Mutex<Option<(Instant, u64)>> = Mutex::new(None);
    let mut c = C.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((t, b)) = *c {
        if t.elapsed() < Duration::from_secs(60) {
            return b;
        }
    }
    let b = st.store.bytes();
    *c = Some((Instant::now(), b));
    b
}

/// Die Phase wie bei chaind (core/src/module.rs Stage): `init` nur beim ersten Sync, bis dieser Knoten zum ersten Mal
/// an der Spitze war (dann bleibt die Datei `live` im Datenverzeichnis, auch ueber Neustarts); danach `live`, solange er
/// Bloecke nachholt (z.B. einen neuen Block, den eine Arcade gerade angekuendigt hat), und `synchron` an der Spitze.
/// Einen eigenen Index-Lauf gibt es hier nicht: jeder Block wird beim Annehmen eingetragen, Spitze = Index fertig.
pub fn stage_of(live: bool, synced: bool) -> &'static str {
    if !live {
        "init"
    } else if synced {
        "synchron"
    } else {
        "live"
    }
}

static LIVE: Mutex<Option<bool>> = Mutex::new(None);

/// Ob der erste Sync vorbei ist; mit `synced` zum ersten Mal an der Spitze: merken (Datei `live` in `dir`)
fn reached_live(dir: &std::path::Path, synced: bool) -> bool {
    let mut l = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let f = dir.join("live");
    let live = l.get_or_insert_with(|| f.exists());
    if !*live && synced {
        if let Err(e) = std::fs::write(&f, b"1\n") {
            eprintln!("arcnode: {}: {e}", f.display());
        }
        *live = true;
    }
    *live
}

pub fn status() -> Value {
    let d = def();
    let st = node::st();
    let tip = st.chain.tip();
    let height = tip.height;
    let (meshd, linked, peers, told) = crate::mesh::summary();
    let net_height = told.unwrap_or(height).max(height);
    let synced = crate::mesh::caught_up(height);
    let stage = stage_of(reached_live(&st.store.dir, synced), synced);
    let percent = if net_height == 0 { 100.0 } else { (height as f64 * 100.0 / net_height as f64 * 100.0).floor() / 100.0 };
    let update = crate::mesh::rules_update();
    json!({
        "chain": NET, "height": height, "tip": tip.id.to_hex(), "time": tip_time(&st.chain),
        "net_height": net_height, "synced": synced, "stage": stage, "percent": percent,
        "meshd": meshd, "linked": linked, "peers": peers, "outdated_peers": crate::mesh::outdated(),
        "mempool": {"txs": st.pool.len(), "bytes": st.pool.bytes()}, "waiting_blob_bytes": crate::blobs::waiting_bytes(),
        "disk_bytes": disk_bytes(&st), "txs_indexed": st.index.txs(),
        "rules": {"known": params::RULES_KNOWN, "active": d.net.rules_at(height + 1),
                  "update": update.map(|(v, h)| json!({"version": v, "from_block": h, "blocks_left": h.saturating_sub(height)}))},
        "waiting": st.waiting, "tip_age_s": st.since.elapsed().as_secs(),
        "version": env!("CARGO_PKG_VERSION"),
    })
}

fn tip_time(chain: &ArcChain) -> u64 {
    chain.tip().time
}

#[cfg(test)]
mod tests {
    use super::*;

    /// init nur vor dem ersten Mal an der Spitze; danach ein neuer Block = live, nie wieder init
    #[test]
    fn stage_init_only_before_the_first_sync() {
        assert_eq!(stage_of(false, false), "init");
        assert_eq!(stage_of(true, false), "live");
        assert_eq!(stage_of(true, true), "synchron");
        let dir = std::env::temp_dir().join(format!("arcnode-stage-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        *LIVE.lock().unwrap() = None;
        assert!(!reached_live(&dir, false));
        assert!(reached_live(&dir, true));
        assert!(reached_live(&dir, false), "ein neuer Block danach: live, nicht init");
        *LIVE.lock().unwrap() = None;
        assert!(reached_live(&dir, false), "nach einem Neustart aus der Datei");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn addresses_and_scripts_go_both_ways() {
        let s = [&[0x76, 0xa9, 0x14][..], &[7u8; 20], &[0x88, 0xac]].concat();
        let a = address_of(&s).unwrap();
        assert_eq!(script_for(&a).unwrap(), s);
        let p2sh = [&[0xa9, 0x14][..], &[9u8; 20], &[0x87]].concat();
        assert_eq!(script_for(&address_of(&p2sh).unwrap()).unwrap(), p2sh);
        assert!(script_for("nonsense").is_none());
        assert!(address_of(b"\x6a").is_none());
    }

    #[test]
    fn the_share_port_answers_only_reads_and_relays() {
        let out: Value = serde_json::from_str(&handle(br#"{"id":1,"method":"putblob","params":["00"]}"#, true)).unwrap();
        assert_eq!(out["error"]["code"], -32601);
        let out: Value = serde_json::from_str(&handle(br#"[{"id":1,"method":"nope","params":[]}]"#, false)).unwrap();
        assert_eq!(out[0]["error"]["code"], -32601);
        let out: Value = serde_json::from_str(&handle(b"not json", false)).unwrap();
        assert_eq!(out["error"]["code"], -32700);
    }
}
