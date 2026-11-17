//! A Core-compatible JSON-RPC subset over HTTP on localhost, with Core's cookie authentication
//! (`<dir>/.cookie`, user `__cookie__`): what the arcade's own services ask a coin node.

use crate::node::{Msg, Shared};
use arcade_chain::{Block, Hash256, Tx};
use crossbeam_channel::Sender;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::Ordering;
use std::sync::Arc;

type R = Result<Value, (i64, String)>;

fn err<T>(code: i64, m: impl Into<String>) -> Result<T, (i64, String)> {
    Err((code, m.into()))
}

/// What the share port answers (CHAIND_RPC_SHARE, see serve_share): reads of the chain and the mempool, fees, and
/// passing on a transaction somebody already signed. Never a wallet call, never stop.
pub const SHARED: &[&str] = &[
    "getblockchaininfo", "getblockcount", "getbestblockhash", "getblockhash", "getblockheader", "getblock",
    "getrawtransaction", "decoderawtransaction", "getrawmempool", "getmempoolentry", "getmempoolinfo", "gettxout",
    "getdifficulty", "sendrawtransaction", "estimatefee", "estimatesmartfee", "getnetworkinfo",
];

pub fn serve(sh: Arc<Shared>, bind: String, cookie: String, to_node: Sender<Msg>) {
    let auth = format!("Basic {}", b64(cookie.as_bytes()));
    listen(sh, bind, Some(auth), to_node)
}

/// The share port: only on 127.0.0.1, no cookie, and only the calls in SHARED (checked here, in the node itself, so
/// a service that shares the chain with other arcades cannot reach anything else even by mistake).
pub fn serve_share(sh: Arc<Shared>, bind: String, to_node: Sender<Msg>) {
    if !bind.starts_with("127.0.0.1:") {
        sh.log(&format!("rpc share {bind}: refused, only 127.0.0.1"));
        return;
    }
    listen(sh, bind, None, to_node)
}

fn listen(sh: Arc<Shared>, bind: String, auth: Option<String>, to_node: Sender<Msg>) {
    let l = match TcpListener::bind(&bind) {
        Ok(l) => l,
        Err(e) => {
            sh.log(&format!("rpc {bind}: {e}"));
            return;
        }
    };
    sh.log(&format!("rpc on {bind}{}", if auth.is_none() { " (share port: chain reads and signed transactions only)" } else { "" }));
    for s in l.incoming().flatten() {
        let (sh, auth, tn) = (sh.clone(), auth.clone(), to_node.clone());
        std::thread::spawn(move || {
            let _ = handle(&sh, s, auth.as_deref(), &tn);
        });
    }
}

fn b64(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut o = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                o.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                o.push('=');
            }
        }
    }
    o
}

fn handle(sh: &Shared, s: TcpStream, auth: Option<&str>, tn: &Sender<Msg>) -> std::io::Result<()> {
    let share = auth.is_none();
    let mut r = BufReader::new(s.try_clone()?);
    let mut w = s;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let (mut len, mut ok) = (0usize, share);
        // HTTP/1.0 or Connection: close: answer, then close (clients that read to the end wait for it)
        let mut close = line.contains("HTTP/1.0");
        loop {
            let mut h = String::new();
            r.read_line(&mut h)?;
            let h = h.trim_end();
            if h.is_empty() {
                break;
            }
            let (k, v) = h.split_once(':').unwrap_or((h, ""));
            match k.to_ascii_lowercase().as_str() {
                "content-length" => len = v.trim().parse().unwrap_or(0),
                "authorization" => ok = share || Some(v.trim()) == auth,
                "connection" => close = v.trim().eq_ignore_ascii_case("close"),
                _ => {}
            }
        }
        let mut body = vec![0u8; len.min(8 << 20)];
        r.read_exact(&mut body)?;
        let (code, out) = if !ok {
            (401, String::new())
        } else {
            match serde_json::from_slice::<Value>(&body) {
                Ok(Value::Array(calls)) => (200, Value::Array(calls.iter().take(1000).map(|c| one(sh, c, tn, share)).collect()).to_string()),
                Ok(c) => {
                    let v = one(sh, &c, tn, share);
                    (if v["error"].is_null() { 200 } else { 500 }, v.to_string())
                }
                Err(_) => (400, json!({"result": null, "error": {"code": -32700, "message": "Parse error"}, "id": null}).to_string()),
            }
        };
        let reason = match code { 200 => "OK", 401 => "Unauthorized", 400 => "Bad Request", _ => "Internal Server Error" };
        write!(w, "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{}\r\n{out}", out.len(), if close { "Connection: close\r\n" } else { "" })?;
        w.flush()?;
        if close {
            return Ok(());
        }
    }
}

fn one(sh: &Shared, c: &Value, tn: &Sender<Msg>, share: bool) -> Value {
    let id = c["id"].clone();
    let p = c["params"].as_array().cloned().unwrap_or_default();
    let m = c["method"].as_str().unwrap_or("");
    if share && !SHARED.contains(&m) {
        return json!({"result": null, "error": {"code": -32601, "message": format!("a shared node does not answer {m}")}, "id": id});
    }
    let r = call(sh, m, &p, tn).map(|v| match (share, m) {
        // the box's own sends: watched (CHAIND_INDEX), so their confirmations can be told without a transaction index
        (false, "sendrawtransaction" | "sendtoaddress") if crate::index::on() => {
            if let Some(t) = v.as_str().and_then(|s| Hash256::from_hex(s).ok()) {
                let _ = crate::index::watch(sh, &[t]);
            }
            v
        }
        // of the network info only what a borrower needs (the relay fee); the rest describes this machine
        (true, "getnetworkinfo") => json!({"version": v["version"], "subversion": v["subversion"], "protocolversion": v["protocolversion"], "relayfee": v["relayfee"]}),
        _ => v,
    });
    match r {
        Ok(v) => json!({"result": v, "error": null, "id": id}),
        Err((code, m)) => json!({"result": null, "error": {"code": code, "message": m}, "id": id}),
    }
}

fn hash_param(v: &Value) -> Result<Hash256, (i64, String)> {
    v.as_str().and_then(|s| Hash256::from_hex(s).ok()).ok_or((-8, "hash must be a 64-character hex string".into()))
}

fn verbosity(v: Option<&Value>, default: u64) -> u64 {
    match v {
        Some(Value::Bool(b)) => *b as u64,
        Some(Value::Number(n)) => n.as_u64().unwrap_or(default),
        _ => default,
    }
}

fn difficulty(bits: u32) -> f64 {
    let mut shift = (bits >> 24) & 0xff;
    let mut d = 0x0000ffff as f64 / (bits & 0x00ffffff) as f64;
    while shift < 29 {
        d *= 256.0;
        shift += 1;
    }
    while shift > 29 {
        d /= 256.0;
        shift -= 1;
    }
    d
}

fn header_json(sh: &Shared, height: u32) -> R {
    let st = sh.store;
    let (id, h) = st.header(height).ok_or((-5, "Block not found".to_string()))?;
    let tip = sh.ctip.load(Ordering::SeqCst);
    let mut v = json!({
        "hash": id.to_hex(), "confirmations": if height <= tip { (tip - height + 1) as i64 } else { -1 },
        "height": height, "version": h.version, "versionHex": format!("{:08x}", h.version),
        "merkleroot": h.merkle_root.to_hex(), "time": h.time, "nonce": h.nonce,
        "bits": format!("{:08x}", h.bits), "difficulty": difficulty(h.bits),
    });
    if height > 0 {
        v["previousblockhash"] = json!(h.prev.to_hex());
    }
    if let Some(n) = st.id_at(height + 1).filter(|_| height < sh.htip.load(Ordering::SeqCst)) {
        v["nextblockhash"] = json!(n.to_hex());
    }
    Ok(v)
}

fn height_of(sh: &Shared, id: &Hash256) -> Result<u32, (i64, String)> {
    sh.store.height_of(id).ok_or((-5, "Block not found".into()))
}

/// A transaction as Core shows it (decoderawtransaction / getrawtransaction verbose).
fn tx_json(sh: &Shared, t: &Tx) -> Value {
    let p = sh.params;
    let vin: Vec<Value> = t
        .inputs
        .iter()
        .map(|i| {
            if t.is_coinbase() {
                json!({"coinbase": hex::encode(&i.script_sig), "sequence": i.sequence})
            } else {
                json!({"txid": i.prevout.txid.to_hex(), "vout": i.prevout.vout,
                       "scriptSig": {"hex": hex::encode(&i.script_sig)}, "sequence": i.sequence})
            }
        })
        .collect();
    let vout: Vec<Value> = t
        .outputs
        .iter()
        .enumerate()
        .map(|(n, o)| {
            let mut spk = json!({"hex": hex::encode(&o.script_pubkey)});
            if let Some((kind, a)) = crate::addr::address(p, &o.script_pubkey) {
                spk["type"] = json!(kind);
                spk["addresses"] = json!([a]);
                spk["reqSigs"] = json!(1);
            } else if o.script_pubkey.first() == Some(&0x6a) {
                spk["type"] = json!("nulldata");
            } else {
                spk["type"] = json!("nonstandard");
            }
            json!({"value": o.value as f64 / 1e8, "n": n, "scriptPubKey": spk})
        })
        .collect();
    json!({"txid": t.txid.to_hex(), "hash": t.txid.to_hex(), "version": t.version, "size": t.raw.len(),
           "locktime": t.lock_time, "vin": vin, "vout": vout, "hex": hex::encode(&t.raw)})
}

/// Find a transaction by txid through the index: (raw bytes, height).
pub fn find_tx(sh: &Shared, txid: &Hash256) -> Option<(Vec<u8>, u32)> {
    let st = sh.store;
    let r = st.env.read_txn().ok()?;
    let tip = sh.ctip.load(Ordering::SeqCst);
    for item in st.txi.prefix_iter(&r, &txid.0[..8]).ok()? {
        let (k, v) = item.ok()?;
        let height = u32::from_be_bytes(k[8..12].try_into().ok()?);
        if height > tip {
            continue;
        }
        if crate::store::fmt() >= 2 {
            // only the block's height is indexed: find the transaction in it
            let raw = st.block(height)?;
            let b = arcade_chain::Block::parse_with(&raw, &sh.params.format).ok()?;
            if let Some(t) = b.txs.into_iter().find(|t| t.txid == *txid) {
                return Some((t.raw, height));
            }
            continue;
        }
        let off = u32::from_le_bytes(v[..4].try_into().ok()?);
        let len = u32::from_le_bytes(v[4..8].try_into().ok()?);
        let raw = st.block_part(height, off, len)?;
        if let Ok(t) = Tx::parse_with(&raw, &sh.params.format) {
            if t.txid == *txid {
                return Some((raw, height));
            }
        }
    }
    None
}

fn call(sh: &Shared, m: &str, p: &[Value], tn: &Sender<Msg>) -> R {
    // Kotia: its wallet (kotia_wallet.rs), only when CHAIND_KOTIA_WALLET loaded one
    if let Some(r) = crate::kotia_wallet::call(sh, m, p) {
        return r;
    }
    let st = sh.store;
    let tip = sh.ctip.load(Ordering::SeqCst);
    match m {
        "getblockcount" => Ok(json!(tip)),
        "getbestblockhash" => Ok(json!(st.id_at(tip).map(|h| h.to_hex()))),
        "getblockhash" => {
            let h = p.first().and_then(|v| v.as_u64()).ok_or((-1, "height".to_string()))? as u32;
            if h > tip {
                return err(-8, "Block height out of range");
            }
            Ok(json!(st.id_at(h).map(|x| x.to_hex())))
        }
        // Kotia: as Kotia Core reports it (GetPoSKernelPS over the last 72 PoS blocks; expected time as its RPC),
        // plus what chaind staked (time, reward) in the last 48 h
        "getstakinginfo" if sh.params.format.tx_time => {
            let s = sh.stake.lock().unwrap().clone();
            let (mut kernels, mut secs, mut n, mut prev) = (0f64, 0u64, 0, None::<(u32, u32)>);
            let mut h = tip;
            let mut last_bits = 0;
            while h > 0 && n < 72 {
                if let Some((_, true)) = st.modifier(h) {
                    if let Some((_, hd)) = st.header(h) {
                        if last_bits == 0 {
                            last_bits = hd.bits;
                        }
                        if let Some((pb, pt)) = prev {
                            kernels += difficulty(pb) * 4294967296.0;
                            secs += pt.saturating_sub(hd.time) as u64;
                            n += 1;
                        }
                        prev = Some((hd.bits, hd.time));
                    }
                }
                h -= 1;
            }
            let net = if secs > 0 { kernels / secs as f64 * 16.0 } else { 0.0 };
            let expected = if s.staking && s.weight > 0 { (1.0455 * 120.0 * net / s.weight as f64) as u64 } else { 0 };
            Ok(json!({
                "enabled": s.enabled, "staking": s.staking, "errors": "", "difficulty": difficulty(last_bits),
                "search-interval": if s.enabled { 16 } else { 0 }, "weight": s.weight, "netstakeweight": net as u64,
                "expectedtime": expected,
                "chaind": {"mode": s.mode, "stakes": s.stakes.iter().map(|(t, r)| json!({"time": t, "reward": *r as f64 / 1e8})).collect::<Vec<_>>()},
            }))
        }
        "getblockchaininfo" => {
            let checked = sh.htip.load(Ordering::SeqCst);
            // headers: as far as the network is (the peers' median height) while ours are still coming, so that
            // blocks / headers is the real progress; the headers checked so far are in chaind.headers_checked
            let net = sh.network_height();
            let htip = net.unwrap_or(checked).max(checked);
            let best = st.header(tip).ok_or((-1, "no tip".to_string()))?;
            Ok(json!({
                "chain": core_chain(sh.params.net), "blocks": tip, "headers": htip, "bestblockhash": best.0.to_hex(),
                "difficulty": difficulty(best.1.bits), "mediantime": best.1.time,
                "verificationprogress": if htip > 0 { tip as f64 / htip as f64 } else { 0.0 },
                "initialblockdownload": tip + 6 < htip, "pruned": false,
                "chaind": {"headers_checked": checked, "network_height": net, "scripts_verified_to": sh.vtip.load(Ordering::SeqCst), "written_to": sh.flushed.load(Ordering::SeqCst),
                    "stage": if sh.staged { json!(crate::stage::name(sh.stage.load(Ordering::SeqCst))) } else { Value::Null },
                    "blocks_on_disk": if sh.staged { json!(sh.stored.load(Ordering::SeqCst)) } else { Value::Null }},
            }))
        }
        "getblockheader" => {
            let id = hash_param(p.first().unwrap_or(&Value::Null))?;
            let h = height_of(sh, &id)?;
            if verbosity(p.get(1), 1) == 0 {
                return Ok(json!(hex::encode(st.header(h).unwrap().1.encode())));
            }
            header_json(sh, h)
        }
        "getblock" => {
            let id = hash_param(p.first().unwrap_or(&Value::Null))?;
            let h = height_of(sh, &id)?;
            if h > tip {
                return err(-5, "Block not available yet");
            }
            let raw = st.block(h).ok_or((-5, "Block not found".to_string()))?;
            match verbosity(p.get(1), 1) {
                0 => Ok(json!(hex::encode(&raw))),
                v => {
                    let b = Block::parse_with(&raw, &sh.params.format).map_err(|e| (-22, e.to_string()))?;
                    let mut j = header_json(sh, h)?;
                    j["size"] = json!(raw.len());
                    j["tx"] = if v >= 2 { json!(b.txs.iter().map(|t| tx_json(sh, t)).collect::<Vec<_>>()) } else { json!(b.txs.iter().map(|t| t.txid.to_hex()).collect::<Vec<_>>()) };
                    Ok(j)
                }
            }
        }
        "getrawtransaction" => {
            let txid = hash_param(p.first().unwrap_or(&Value::Null))?;
            let mem = sh.mempool.lock().unwrap().txs.get(&txid).map(|t| t.tx.clone());
            if let Some(t) = mem {
                if verbosity(p.get(1), 0) == 0 {
                    return Ok(json!(hex::encode(&t.raw)));
                }
                return Ok(tx_json(sh, &t));
            }
            // No transaction index (fixed rule): a confirmed transaction is found with the hash of its block (as Core
            // without -txindex, third parameter), or still through an index left in an old directory
            let in_block = p.get(2).and_then(|v| v.as_str()).and_then(|s| Hash256::from_hex(s).ok()).and_then(|bh| {
                let h = st.height_of(&bh).filter(|h| *h <= tip)?;
                let b = arcade_chain::Block::parse_with(&st.block(h)?, &sh.params.format).ok()?;
                b.txs.into_iter().find(|t| t.txid == txid).map(|t| (t.raw, h))
            });
            // or, for the box's own transactions (CHAIND_INDEX watch list), in the block the pass saw them in
            let watched = || {
                let h = crate::index::watched_height(sh, &txid)?;
                let b = arcade_chain::Block::parse_with(&st.block(h)?, &sh.params.format).ok()?;
                b.txs.into_iter().find(|t| t.txid == txid).map(|t| (t.raw, h))
            };
            let (raw, h) = in_block.or_else(watched).or_else(|| find_tx(sh, &txid)).ok_or((-5, if p.get(2).is_some() {
                "No such transaction found in the provided block.".to_string()
            } else {
                "No such mempool transaction. Use -txindex or provide a block hash to enable blockchain transaction queries.".to_string()
            }))?;
            if verbosity(p.get(1), 0) == 0 {
                return Ok(json!(hex::encode(&raw)));
            }
            let t = Tx::parse_with(&raw, &sh.params.format).map_err(|e| (-22, e.to_string()))?;
            let mut j = tx_json(sh, &t);
            let (id, hd) = st.header(h).unwrap();
            j["blockhash"] = json!(id.to_hex());
            j["confirmations"] = json!(tip - h + 1);
            j["time"] = json!(hd.time);
            j["blocktime"] = json!(hd.time);
            Ok(j)
        }
        "decoderawtransaction" => {
            let raw = p.first().and_then(|v| v.as_str()).and_then(|s| hex::decode(s).ok()).ok_or((-22, "TX decode failed".to_string()))?;
            let t = Tx::parse_with(&raw, &sh.params.format).map_err(|_| (-22, "TX decode failed".to_string()))?;
            Ok(tx_json(sh, &t))
        }
        "getrawmempool" => {
            let mp = sh.mempool.lock().unwrap();
            if verbosity(p.first(), 0) == 0 {
                return Ok(json!(mp.order.iter().map(|t| t.to_hex()).collect::<Vec<_>>()));
            }
            let mut o = serde_json::Map::new();
            for id in &mp.order {
                let t = &mp.txs[id];
                o.insert(id.to_hex(), json!({"size": t.tx.raw.len(), "fee": t.fee as f64 / 1e8, "time": t.time, "height": tip}));
            }
            Ok(Value::Object(o))
        }
        "getmempoolinfo" => {
            let mp = sh.mempool.lock().unwrap();
            Ok(json!({"size": mp.txs.len(), "bytes": mp.txs.values().map(|t| t.tx.raw.len()).sum::<usize>(), "mempoolminfee": 0.0}))
        }
        // a coin of the coin set (Core's gettxout): null when spent (or, with include_mempool, spent in the mempool)
        "gettxout" => {
            let txid = hash_param(p.first().unwrap_or(&Value::Null))?;
            let n = p.get(1).and_then(|v| v.as_u64()).filter(|v| *v <= u32::MAX as u64).ok_or((-8, "n".to_string()))? as u32;
            let with_mempool = p.get(2).and_then(|v| v.as_bool()).unwrap_or(true);
            let k = crate::store::outkey(&txid, n);
            let mp = sh.mempool.lock().unwrap();
            if with_mempool && mp.spends(&k).is_some() {
                return Ok(Value::Null);
            }
            let (coin, conf) = match mp.coin(&k).filter(|_| with_mempool) {
                Some(c) => (c, 0),
                None => {
                    let r = st.env.read_txn().map_err(|e| (-1, e.to_string()))?;
                    match st.coins.get(&r, &k).ok().flatten().and_then(crate::store::Coin::decode) {
                        Some(c) => {
                            let conf = tip.saturating_sub(c.height) + 1;
                            (c, conf)
                        }
                        None => return Ok(Value::Null),
                    }
                }
            };
            let mut spk = json!({"hex": hex::encode(&coin.script)});
            if let Some((kind, a)) = crate::addr::address(sh.params, &coin.script) {
                spk["type"] = json!(kind);
                spk["addresses"] = json!([a]);
                spk["reqSigs"] = json!(1);
            } else {
                spk["type"] = json!("nonstandard");
            }
            Ok(json!({"bestblock": st.id_at(tip).map(|h| h.to_hex()), "confirmations": conf, "value": coin.value as f64 / 1e8,
                      "scriptPubKey": spk, "coinbase": coin.coinbase}))
        }
        "getmempoolentry" => {
            let txid = hash_param(p.first().unwrap_or(&Value::Null))?;
            let mp = sh.mempool.lock().unwrap();
            let t = mp.txs.get(&txid).ok_or((-5, "Transaction not in mempool".to_string()))?;
            Ok(json!({"size": t.tx.raw.len(), "fee": t.fee as f64 / 1e8, "modifiedfee": t.fee as f64 / 1e8, "time": t.time, "height": tip}))
        }
        "getdifficulty" => Ok(json!(difficulty(st.header(tip).ok_or((-1, "no tip".to_string()))?.1.bits))),
        // no fee market estimate here: the relay minimum, per kB (as an old Core with too few data says)
        "estimatefee" => Ok(json!(crate::mempool::MIN_FEE_PER_KB as f64 / 1e8)),
        "estimatesmartfee" => Ok(json!({"feerate": crate::mempool::MIN_FEE_PER_KB as f64 / 1e8,
                                        "blocks": p.first().and_then(|v| v.as_u64()).unwrap_or(2).max(1)})),
        "getnetworkinfo" => Ok(json!({"version": 10000, "subversion": "/chaind:0.1.0/", "protocolversion": sh.params.protocol_version,
            "connections": sh.relay.lock().unwrap().len(), "relayfee": crate::mempool::MIN_FEE_PER_KB as f64 / 1e8})),
        "sendrawtransaction" => {
            let raw = p.first().and_then(|v| v.as_str()).and_then(|s| hex::decode(s).ok()).ok_or((-22, "TX decode failed".to_string()))?;
            let txid = crate::mempool::accept(sh, &raw).map_err(|e| (-26, e))?;
            crate::relay::announce(sh, txid);
            Ok(json!(txid.to_hex()))
        }
        "getbalance" => {
            let w = sh.wallet.lock().unwrap();
            let w = w.as_ref().ok_or((-18, "No wallet is loaded".to_string()))?;
            Ok(json!(w.balance(tip, sh.params).0 as f64 / 1e8))
        }
        "getwalletinfo" => {
            let w = sh.wallet.lock().unwrap();
            let w = w.as_ref().ok_or((-18, "No wallet is loaded".to_string()))?;
            let (ok, imm) = w.balance(tip, sh.params);
            Ok(json!({"walletname": "chaind", "balance": ok as f64 / 1e8, "immature_balance": imm as f64 / 1e8, "unconfirmed_balance": 0.0,
                      "txcount": w.coins.len(), "keypoolsize": w.keys()}))
        }
        "sendtoaddress" => {
            let addr = p.first().and_then(|v| v.as_str()).ok_or((-5, "Invalid address".to_string()))?;
            let script = crate::wallet::address_script(sh.params, addr).ok_or((-5, "Invalid address".to_string()))?;
            let amount = p.get(1).and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok()))).ok_or((-3, "Invalid amount".to_string()))?;
            if !(amount > 0.0 && amount < 1e9) {
                return err(-3, "Invalid amount");
            }
            let sats = (amount * 1e8).round() as u64;
            let mut w = sh.wallet.lock().unwrap();
            let w = w.as_mut().ok_or((-18, "No wallet is loaded".to_string()))?;
            let (raw, used) = w.pay(sh.params, tip, script, sats).map_err(|e| (-6, e))?;
            let txid = crate::mempool::accept(sh, &raw).map_err(|e| (-4, format!("Transaction rejected: {e}")))?;
            w.lock(&used);
            crate::relay::announce(sh, txid);
            sh.log(&format!("sent {amount} to {addr}: {}", txid.to_hex()));
            Ok(json!(txid.to_hex()))
        }
        "gettxoutsetinfo" => {
            // write the coins out first, so the set read is that of one block
            let (s, r) = crossbeam_channel::bounded(1);
            let _ = tn.send(Msg::Flush(s));
            let _ = r.recv_timeout(std::time::Duration::from_secs(600));
            let s = if sh.params.format.segwit { crate::utxo::stats_v2(st) } else { crate::utxo::stats(st) }.map_err(|e| (-1, e))?;
            Ok(json!({"height": s.height, "bestblock": s.best.to_hex(), "transactions": s.transactions, "txouts": s.txouts,
                      "hash_serialized": s.hash.to_hex(), "hash_serialized_2": s.hash.to_hex(), "total_amount": s.total as f64 / 1e8}))
        }
        // CHAIND_INDEX (index.rs): the coins of addresses, from the address index into the coin set, with the mempool
        // (spent there: left out; paid there: confirmations 0) unless the second parameter is false
        "getaddresscoins" if crate::index::on() => {
            let addrs: Vec<String> = match p.first() {
                Some(Value::String(a)) => vec![a.clone()],
                Some(Value::Array(v)) => v.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
                _ => return err(-8, "address or list of addresses"),
            };
            let with_mempool = p.get(1).and_then(|v| v.as_bool()).unwrap_or(true);
            let keys: Vec<crate::index::AKey> = addrs.iter().map(|a| crate::index::akey_of(sh.params, a).ok_or((-5, format!("Invalid address {a}")))).collect::<Result<_, _>>()?;
            let at = sh.flushed.load(Ordering::SeqCst);
            let r = st.env.read_txn().map_err(|e| (-1, e.to_string()))?;
            let mp = sh.mempool.lock().unwrap();
            let mut out = Vec::new();
            for (a, k) in addrs.iter().zip(&keys) {
                let script = hex::encode(crate::index::script_of(k));
                for item in st.addr.prefix_iter(&r, k).map_err(|e| (-1, e.to_string()))? {
                    let (key, _) = item.map_err(|e| (-1, e.to_string()))?;
                    let ok: crate::store::OutKey = key[21..].try_into().map_err(|_| (-1, "addr index".to_string()))?;
                    if with_mempool && mp.spends(&ok).is_some() {
                        continue;
                    }
                    let Some(c) = st.coins.get(&r, &ok).ok().flatten().and_then(crate::store::Coin::decode) else { continue };
                    let txid = Hash256(ok[..32].try_into().unwrap());
                    out.push(json!({"address": a, "txid": txid.to_hex(), "vout": u32::from_be_bytes(ok[32..].try_into().unwrap()), "sats": c.value,
                        "height": c.height, "confirmations": at.saturating_sub(c.height) + 1, "coinbase": c.coinbase, "scriptPubKey": script}));
                }
                if with_mempool {
                    for id in &mp.order {
                        let t = &mp.txs[id];
                        for (v, o) in t.tx.outputs.iter().enumerate() {
                            if crate::index::akey(&o.script_pubkey).as_ref() == Some(k) && mp.spends(&crate::store::outkey(id, v as u32)).is_none() {
                                out.push(json!({"address": a, "txid": id.to_hex(), "vout": v, "sats": o.value, "height": null, "confirmations": 0,
                                    "coinbase": false, "scriptPubKey": script}));
                            }
                        }
                    }
                }
            }
            Ok(json!({"height": at, "coins": out}))
        }
        // CHAIND_INDEX: blocks from..from+count-1 (at most up to what is written): their hash and parent, and each data
        // transaction (OP_RETURN / bare multisig) raw, with the coins its inputs spent (value, script)
        "getdatatxs" if crate::index::on() => {
            let from = p.first().and_then(|v| v.as_u64()).ok_or((-8, "from height".to_string()))? as u32;
            let count = p.get(1).and_then(|v| v.as_u64()).unwrap_or(100).clamp(1, 2000) as u32;
            let at = sh.flushed.load(Ordering::SeqCst);
            let r = st.env.read_txn().map_err(|e| (-1, e.to_string()))?;
            let mut blocks = Vec::new();
            let mut h = from.max(1);
            while h <= at && h < from.max(1) + count {
                let (id, hd) = st.header(h).ok_or((-1, format!("no header {h}")))?;
                let mut recs: Vec<(u16, Vec<(u64, Vec<u8>)>)> = Vec::new();
                for item in st.data.prefix_iter(&r, &h.to_be_bytes()).map_err(|e| (-1, e.to_string()))? {
                    let (k, v) = item.map_err(|e| (-1, e.to_string()))?;
                    let pos = u16::from_be_bytes(k[4..6].try_into().unwrap());
                    recs.push((pos, crate::index::decode_inputs(v).ok_or((-1, format!("data record {h}/{pos}")))?));
                }
                let mut txs = Vec::new();
                if !recs.is_empty() {
                    let b = Block::parse_with(&st.block(h).ok_or((-1, format!("no block {h}")))?, &sh.params.format).map_err(|e| (-1, e.to_string()))?;
                    for (pos, ins) in recs {
                        let t = b.txs.get(pos as usize).ok_or((-1, format!("no tx {h}/{pos}")))?;
                        txs.push(json!({"pos": pos, "txid": t.txid.to_hex(), "hex": hex::encode(&t.raw),
                            "ins": ins.iter().map(|(v, s)| json!([v, hex::encode(s)])).collect::<Vec<_>>()}));
                    }
                }
                blocks.push(json!({"height": h, "hash": id.to_hex(), "prev": hd.prev.to_hex(), "time": hd.time, "txs": txs}));
                h += 1;
            }
            Ok(json!({"tip": at, "blocks": blocks}))
        }
        // CHAIND_INDEX: watch the box's own transactions (sends through this RPC are watched by themselves); answers
        // each one's block height (0: not in a block yet). Only from now on: one already in a block is found by the
        // pass only when it reads that block again (a new index).
        "watchtx" if crate::index::on() => {
            let ids: Vec<Hash256> = match p.first() {
                Some(Value::Array(v)) => v.iter().map(hash_param).collect::<Result<_, _>>()?,
                Some(v) => vec![hash_param(v)?],
                None => vec![],
            };
            crate::index::watch(sh, &ids).map_err(|e| (-1, e))?;
            // with a height: look for the ones not seen yet in the blocks from there to the tip, once (the box's
            // history from before the watch list; the raw blocks are read, nothing is indexed)
            if let Some(from) = p.get(1).and_then(|v| v.as_u64()) {
                let n = crate::index::scan(sh, &ids, from as u32).map_err(|e| (-1, e))?;
                sh.log(&format!("watchtx: {} transactions looked for from block {from}, {n} found", ids.len()));
            }
            let w = sh.watch.lock().unwrap();
            Ok(Value::Object(ids.iter().map(|t| (t.to_hex(), json!(w.get(t).copied().unwrap_or(0)))).collect()))
        }
        // the chain's stage and how far each part is (stage.rs): init -> index -> live
        "getstageinfo" => {
            let net = sh.network_height();
            Ok(json!({"chain": sh.params.name, "staged": sh.staged, "stage": crate::stage::name(if sh.staged { sh.stage.load(Ordering::SeqCst) } else { crate::stage::LIVE }),
                "phase": if sh.staged { json!(crate::stage::phase_name(sh)) } else { Value::Null }, "phase_target": sh.phase_target.load(Ordering::SeqCst),
                "headers": sh.htip.load(Ordering::SeqCst), "network_height": net, "blocks_on_disk": sh.base(), "indexed": tip,
                "scripts_verified": sh.vtip.load(Ordering::SeqCst), "written": sh.flushed.load(Ordering::SeqCst),
                "init_slot": crate::stage::init_holder(), "arcade": crate::arcade::info(sh)}))
        }
        // CHAIND_INDEX: the arcade's index (arcade.rs) for arcadeos-admin
        "arcadeinfo" if crate::index::on() => Ok(crate::arcade::info(sh)),
        "arcadestate" if crate::index::on() => {
            let kind = p.first().and_then(|v| v.as_str()).unwrap_or("");
            crate::arcade::state(sh, kind, p.get(1).and_then(|v| v.as_u64())).map_err(|e| (-8, e))
        }
        "getinscriptioncontent" if crate::index::on() => {
            let t = p.first().and_then(|v| v.as_str()).unwrap_or("");
            let (ctype, body) = crate::arcade::content(sh, t).map_err(|(c, e)| (-(c as i64), e))?;
            Ok(json!({"type": ctype, "hex": hex::encode(body)}))
        }
        "uptime" => Ok(json!(sh.started.elapsed().as_secs())),
        "stop" => {
            sh.stop.store(true, Ordering::SeqCst);
            sh.wake();
            Ok(json!("chaind stopping"))
        }
        _ => err(-32601, "Method not found"),
    }
}

/// The chain's name as Core's getblockchaininfo gives it ("main", "test", "regtest"), whatever arcade-chain calls it.
fn core_chain(net: &str) -> &'static str {
    match net {
        "regtest" => "regtest",
        n if n.contains("test") => "test",
        _ => "main",
    }
}
