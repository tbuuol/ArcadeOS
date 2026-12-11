//! A Core-compatible JSON-RPC subset over HTTP on localhost, one endpoint per chain, with Core's cookie
//! authentication (`__cookie__:<random>` in the chain's cookie file). What every chain answers the same way (blocks,
//! headers, where the chain stands) is here; a module answers its own methods (its index) first.
//!
//! The share port (`rpc_share` in the chain's conf) is 127.0.0.1 only, without cookie, and answers only reads and the
//! passing on of transactions somebody already signed (sendrawtransaction): the
//! calls in `SHARED` and those the module lists as shared. It is checked here, in the node, so a service that passes
//! the share port on cannot reach anything else even by mistake.

use crate::log::log;
use crate::module::{ChainRpc, RpcError, Stage};
use crate::ram::Pool;
use crate::slot::InitSlot;
use crate::sync::Chain;
use arcade_chain::params::MEDIAN_TIME_SPAN;
use arcade_chain::{Block, Hash256};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

/// What the share port answers of the core's methods: reads of the chain only.
pub const SHARED: &[&str] = &[
    "getblockchaininfo", "getblockcount", "getbestblockhash", "getblockhash", "getblockheader", "getblock", "getnetworkinfo", "getchainstage",
    "sendrawtransaction", "getrawmempool", "getmempoolinfo", "getmempoolentry", "getconnectioncount",
];

pub struct RpcCtx {
    pub chain: Arc<Chain>,
    pub module: Option<Arc<dyn ChainRpc>>,
    pub slot: Arc<InitSlot>,
    pub pool: Arc<Pool>,
    pub mempool: Arc<std::sync::Mutex<crate::mempool::Mempool>>,
    /// None: the module gives no coins, the chain takes no transactions; else the chain's connections (net.rs)
    pub relay: Option<Arc<crate::net::Net>>,
}

type R = Result<Value, RpcError>;

fn err<T>(code: i64, m: impl Into<String>) -> Result<T, RpcError> {
    Err((code, m.into()))
}

pub fn b64(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut o = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            o.push(if i <= c.len() { T[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    o
}

/// A new cookie (`__cookie__:<64 hex>`), written to `path` readable by this user only. Returns the cookie.
pub fn write_cookie(path: &Path) -> Result<String, String> {
    let mut b = [0u8; 32];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).map_err(|e| format!("/dev/urandom: {e}"))?;
    let cookie = format!("__cookie__:{}", b.iter().map(|x| format!("{x:02x}")).collect::<String>());
    if let Some(d) = path.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, &cookie).map_err(|e| format!("{}: {e}", tmp.display()))?;
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(cookie)
}

/// Start an endpoint: bound now (so a busy port is an error the caller sees), served by a thread that ends when the
/// chain stops. `cookie`: Some = the cookie port, None = the share port (127.0.0.1 only).
pub fn start(ctx: Arc<RpcCtx>, bind: &str, cookie: Option<String>) -> Result<JoinHandle<()>, String> {
    if cookie.is_none() && !bind.starts_with("127.0.0.1:") {
        return Err(format!("share port {bind}: only on 127.0.0.1"));
    }
    let l = TcpListener::bind(bind).map_err(|e| format!("rpc {bind}: {e}"))?;
    l.set_nonblocking(true).map_err(|e| e.to_string())?;
    let auth = cookie.map(|c| format!("Basic {}", b64(c.as_bytes())));
    let name = ctx.chain.name.clone();
    log(&name, &format!("rpc on {bind}{}", if auth.is_none() { " (share port: chain reads only)" } else { "" }));
    std::thread::Builder::new()
        .name(format!("{name}-rpc"))
        .spawn(move || {
            while !ctx.chain.progress.stop.load(std::sync::atomic::Ordering::Relaxed) {
                match l.accept() {
                    Ok((s, _)) => {
                        let (ctx, auth) = (ctx.clone(), auth.clone());
                        let _ = std::thread::Builder::new().name(format!("{name}-rpc-c")).spawn(move || {
                            let _ = s.set_nonblocking(false);
                            let _ = s.set_read_timeout(Some(Duration::from_secs(60)));
                            let _ = handle(&ctx, s, auth.as_deref());
                        });
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(100)),
                    Err(e) => {
                        log(&name, &format!("rpc accept: {e}"));
                        std::thread::sleep(Duration::from_millis(500));
                    }
                }
            }
        })
        .map_err(|e| e.to_string())
}

fn handle(ctx: &RpcCtx, s: TcpStream, auth: Option<&str>) -> std::io::Result<()> {
    let share = auth.is_none();
    let mut r = BufReader::new(s.try_clone()?);
    let mut w = s;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line)? == 0 {
            return Ok(());
        }
        let (mut len, mut ok) = (0usize, share);
        let mut close = line.contains("HTTP/1.0");
        loop {
            let mut h = String::new();
            if r.read_line(&mut h)? == 0 {
                return Ok(());
            }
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
                Ok(Value::Array(calls)) => (200, Value::Array(calls.iter().take(1000).map(|c| one(ctx, c, share)).collect()).to_string()),
                Ok(c) => {
                    let v = one(ctx, &c, share);
                    (if v["error"].is_null() { 200 } else { 500 }, v.to_string())
                }
                Err(_) => (400, json!({"result": null, "error": {"code": -32700, "message": "Parse error"}, "id": null}).to_string()),
            }
        };
        let reason = match code {
            200 => "OK",
            401 => "Unauthorized",
            400 => "Bad Request",
            _ => "Internal Server Error",
        };
        write!(w, "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n{}\r\n{out}", out.len(), if close { "Connection: close\r\n" } else { "" })?;
        w.flush()?;
        if close {
            return Ok(());
        }
    }
}

fn one(ctx: &RpcCtx, c: &Value, share: bool) -> Value {
    let id = c["id"].clone();
    let p = c["params"].as_array().cloned().unwrap_or_default();
    let m = c["method"].as_str().unwrap_or("");
    match call(ctx, m, &p, share) {
        Ok(v) => json!({"result": v, "error": null, "id": id}),
        Err((code, message)) => json!({"result": null, "error": {"code": code, "message": message}, "id": id}),
    }
}

/// One call: the module first (its own methods), then the core's; on the share port only what is shared.
pub fn call(ctx: &RpcCtx, m: &str, p: &[Value], share: bool) -> R {
    if share {
        let module_shared = ctx.module.as_ref().map(|r| r.shared()).unwrap_or(&[]);
        if !SHARED.contains(&m) && !module_shared.contains(&m) {
            return err(-32601, format!("a shared node does not answer {m}"));
        }
    }
    if let Some(r) = ctx.module.as_ref().and_then(|r| r.call(m, p)) {
        return r;
    }
    core_call(ctx, m, p)
}

/// Core's "chain" name from the chain key: what Core-speaking clients expect.
fn core_chain(key: &str) -> &'static str {
    if key.ends_with("regtest") {
        "regtest"
    } else if key.contains("test") {
        "test"
    } else {
        "main"
    }
}

/// Core's difficulty: how much harder than the easiest target of Bitcoin's form (0x1d00ffff) the bits are.
pub fn difficulty(bits: u32) -> f64 {
    let (mut shift, mut d) = ((bits >> 24) & 0xff, 0x0000_ffff as f64 / (bits & 0x00ff_ffff).max(1) as f64);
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

fn hash_param(v: Option<&Value>) -> Result<Hash256, RpcError> {
    v.and_then(|v| v.as_str()).and_then(|s| Hash256::from_hex(s).ok()).ok_or((-8, "parameter 1 must be a block hash (64 hex digits)".to_string()))
}

/// verbose / verbosity as Core takes it: a bool or a number
fn verbosity(v: Option<&Value>, default: u64) -> u64 {
    match v {
        Some(Value::Bool(b)) => *b as u64,
        Some(Value::Number(n)) => n.as_u64().unwrap_or(default),
        _ => default,
    }
}

fn median_time(c: &Chain, h: u32) -> u32 {
    let mut t: Vec<u32> = (0..MEDIAN_TIME_SPAN as u32).take_while(|i| *i <= h).filter_map(|i| c.store.header(h - i).map(|x| x.1.time)).collect();
    t.sort_unstable();
    t.get(t.len() / 2).copied().unwrap_or(0)
}

fn header_json(c: &Chain, h: u32) -> R {
    let (id, hd) = c.store.header(h).ok_or((-5, "Block not found".to_string()))?;
    let (htip, stored) = (c.htip(), c.stored());
    let mut j = json!({
        "hash": id.to_hex(), "confirmations": if h <= stored { (stored - h + 1) as i64 } else { 0 }, "height": h,
        "version": hd.version, "versionHex": format!("{:08x}", hd.version), "merkleroot": hd.merkle_root.to_hex(), "time": hd.time,
        "mediantime": median_time(c, h), "nonce": hd.nonce, "bits": format!("{:08x}", hd.bits), "difficulty": difficulty(hd.bits),
    });
    if h > 0 {
        j["previousblockhash"] = json!(hd.prev.to_hex());
    }
    if h < htip {
        if let Some(n) = c.store.id_at(h + 1) {
            j["nextblockhash"] = json!(n.to_hex());
        }
    }
    Ok(j)
}

/// The height of a block id on the best chain, at most `top`.
fn height_on_chain(c: &Chain, id: &Hash256, top: u32) -> Result<u32, RpcError> {
    match c.store.height_of(id) {
        Some(h) if h <= top => Ok(h),
        _ => err(-5, "Block not found"),
    }
}

/// A transaction as Core's decoderawtransaction shows it (the fields the box's services read; as chaind-old's tx_json).
pub fn tx_json(p: &arcade_chain::params::ChainParams, t: &arcade_chain::Tx) -> Value {
    let h = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
    let vin: Vec<Value> = t
        .inputs
        .iter()
        .map(|i| {
            if t.is_coinbase() {
                json!({"coinbase": h(&i.script_sig), "sequence": i.sequence})
            } else {
                json!({"txid": i.prevout.txid.to_hex(), "vout": i.prevout.vout, "scriptSig": {"hex": h(&i.script_sig)}, "sequence": i.sequence})
            }
        })
        .collect();
    let vout: Vec<Value> = t
        .outputs
        .iter()
        .enumerate()
        .map(|(n, o)| {
            let mut spk = json!({"hex": h(&o.script_pubkey)});
            if let Some((kind, a)) = crate::addr::address_of(p, &o.script_pubkey) {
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
    let mut j = json!({"txid": t.txid.to_hex(), "hash": t.txid.to_hex(), "version": t.version, "size": t.raw.len(),
        "locktime": t.lock_time, "vin": vin, "vout": vout, "hex": h(&t.raw)});
    if let Some(time) = t.time {
        j["time"] = json!(time);
    }
    j
}

fn core_call(ctx: &RpcCtx, m: &str, p: &[Value]) -> R {
    let c = &ctx.chain;
    let (htip, stored) = (c.htip(), c.stored());
    match m {
        "getblockcount" => Ok(json!(stored)),
        "getbestblockhash" => Ok(json!(c.store.id_at(stored).map(|h| h.to_hex()))),
        "getblockhash" => {
            let h = p.first().and_then(|v| v.as_u64()).ok_or((-8, "parameter 1 must be a height".to_string()))?;
            if h > stored as u64 {
                return err(-8, "Block height out of range");
            }
            Ok(json!(c.store.id_at(h as u32).map(|x| x.to_hex())))
        }
        "getblockheader" => {
            let id = hash_param(p.first())?;
            let h = height_on_chain(c, &id, htip)?;
            if verbosity(p.get(1), 1) == 0 {
                let hd = c.store.header(h).ok_or((-5, "Block not found".to_string()))?.1;
                return Ok(json!(hd.encode().iter().map(|x| format!("{x:02x}")).collect::<String>()));
            }
            header_json(c, h)
        }
        "getblock" => {
            let id = hash_param(p.first())?;
            let h = height_on_chain(c, &id, htip)?;
            if h > stored {
                return err(-1, "Block not available (not on disk yet)");
            }
            let raw = c.store.block(h).ok_or((-1, "Block not available".to_string()))?;
            match verbosity(p.get(1), 1) {
                0 => Ok(json!(raw.iter().map(|x| format!("{x:02x}")).collect::<String>())),
                _ => {
                    let b = Block::parse_with(&raw, &c.params.format).map_err(|e| (-22, e.to_string()))?;
                    let mut j = header_json(c, h)?;
                    j["size"] = json!(raw.len());
                    j["nTx"] = json!(b.txs.len());
                    j["tx"] = json!(b.txs.iter().map(|t| t.txid.to_hex()).collect::<Vec<_>>());
                    Ok(j)
                }
            }
        }
        "getblockchaininfo" => {
            // headers: as far as the network is while ours are still coming, so that blocks / headers is the progress
            let net = c.network_height();
            let headers = net.unwrap_or(htip).max(htip);
            let (best, hd) = c.store.header(stored).ok_or((-1, "no tip".to_string()))?;
            Ok(json!({
                "chain": core_chain(c.params.key), "blocks": stored, "headers": headers, "bestblockhash": best.to_hex(),
                "difficulty": difficulty(hd.bits), "time": hd.time, "mediantime": median_time(c, stored),
                "verificationprogress": if headers > 0 { stored as f64 / headers as f64 } else { 0.0 },
                "initialblockdownload": c.stage() == Stage::Init, "pruned": false, "warnings": "",
                "chaind": stage_json(ctx),
            }))
        }
        "getchainstage" => Ok(stage_json(ctx)),
        "sendrawtransaction" => {
            let relay = ctx.relay.as_ref().ok_or((-1, "this chain takes no transactions".to_string()))?;
            let hex = p.first().and_then(|v| v.as_str()).ok_or((-8, "parameter 1 must be the transaction in hex".to_string()))?;
            let raw = unhex(hex).ok_or((-22, "TX decode failed".to_string()))?;
            relay.submit(&raw).map(|id| json!(id.to_hex())).map_err(|e| (-26, e))
        }
        "decoderawtransaction" => {
            let hex = p.first().and_then(|v| v.as_str()).ok_or((-8, "parameter 1 must be the transaction in hex".to_string()))?;
            let raw = unhex(hex).ok_or((-22, "TX decode failed".to_string()))?;
            let t = arcade_chain::Tx::parse_with(&raw, &c.params.format).map_err(|_| (-22, "TX decode failed".to_string()))?;
            Ok(tx_json(c.params, &t))
        }
        "getrawmempool" => {
            let mp = ctx.mempool.lock().unwrap();
            if verbosity(p.first(), 0) == 0 {
                return Ok(json!(mp.order.iter().map(|t| t.to_hex()).collect::<Vec<_>>()));
            }
            Ok(serde_json::Value::Object(mp.order.iter().map(|t| (t.to_hex(), entry_json(&mp.txs[t]))).collect()))
        }
        "getmempoolinfo" => {
            let mp = ctx.mempool.lock().unwrap();
            Ok(json!({"loaded": true, "size": mp.txs.len(), "bytes": mp.bytes, "usage": mp.bytes,
                "minrelaytxfee": mp.min_fee_per_kb as f64 / 1e8, "mempoolminfee": mp.min_fee_per_kb as f64 / 1e8,
                "relay_peers": ctx.relay.as_ref().map_or(0, |r| r.conns().iter().filter(|c| c.relay_txs).count())}))
        }
        "getmempoolentry" => {
            let id = hash_param(p.first())?;
            let mp = ctx.mempool.lock().unwrap();
            mp.txs.get(&id).map(entry_json).ok_or((-5, "Transaction not in mempool".to_string()))
        }
        "getconnectioncount" => Ok(json!(c.net.conns().len())),
        // as Core: one entry per connection (not on the share port: peer addresses)
        "getpeerinfo" => Ok(json!(c
            .net
            .conns()
            .iter()
            .map(|p| json!({
                "id": p.id, "addr": p.addr.to_string(), "inbound": p.kind == crate::net::Kind::Inbound, "connection_type": p.kind.name(),
                "services": format!("{:016x}", p.version.services), "relaytxes": p.relay_txs, "version": p.version.version,
                "subver": p.version.user_agent, "startingheight": p.version.start_height,
                "conntime_s": p.since.elapsed().as_secs(), "bytessent": p.bytes_out.load(std::sync::atomic::Ordering::Relaxed),
                "bytesrecv": p.bytes_in.load(std::sync::atomic::Ordering::Relaxed),
                "pingtime_ms": match p.ping_ms.load(std::sync::atomic::Ordering::Relaxed) { u64::MAX => serde_json::Value::Null, ms => json!(ms) },
            }))
            .collect::<Vec<_>>())),
        "getnetworkinfo" => Ok(json!({
            "version": 20000, "subversion": format!("/chaind:{}/", env!("CARGO_PKG_VERSION")), "protocolversion": c.params.protocol_version,
            "localservices": "0000000000000000", "networkactive": true, "relayfee": 0.001, "warnings": "",
        })),
        "uptime" => Ok(json!(crate::log::uptime() as u64)),
        _ => err(-32601, "Method not found"),
    }
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

fn entry_json(t: &crate::mempool::MemTx) -> Value {
    json!({"size": t.tx.raw.len(), "vsize": t.tx.raw.len(), "fee": t.fee as f64 / 1e8, "fees": {"base": t.fee as f64 / 1e8}, "time": t.time})
}

/// Where the chain stands, chaind's own view: stage, headers, blocks on disk, index, network, slot, memory.
fn stage_json(ctx: &RpcCtx) -> Value {
    let c = &ctx.chain;
    let p = c.book().stats();
    let indexes: serde_json::Map<String, Value> = c
        .progress
        .indexes
        .lock()
        .unwrap()
        .iter()
        .map(|(n, s)| (n.clone(), json!({"height": s.height, "lag": s.lag, "error": s.error})))
        .collect();
    json!({
        "indexes": indexes,
        "stage": c.stage().name(), "init_phase": c.init_phase_name(), "headers": c.htip(), "blocks_on_disk": c.stored(),
        "indexed": c.progress.indexed.load(std::sync::atomic::Ordering::SeqCst), "network_height": c.network_height(),
        "init_slot": ctx.slot.holder(), "memory_mb": ctx.pool.used_by(&c.name) >> 20, "pool_mb": ctx.pool.total() >> 20,
        "peers": {"known": p.known, "connected": p.connected, "resting": p.paused, "connects": p.connects, "drops": p.drops},
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_as_http_basic_wants_it() {
        assert_eq!(b64(b"__cookie__:ab"), "X19jb29raWVfXzphYg==");
        assert_eq!(b64(b"abc"), "YWJj");
    }

    #[test]
    fn difficulty_of_the_easiest_bitcoin_target_is_one() {
        assert!((difficulty(0x1d00ffff) - 1.0).abs() < 1e-9);
        assert!(difficulty(0x1b0404cb) > 16_000.0);
    }

    #[test]
    fn chain_names_as_core_has_them() {
        assert_eq!(core_chain("ltctest"), "test");
        assert_eq!(core_chain("ltcmain"), "main");
        assert_eq!(core_chain("ltcregtest"), "regtest");
    }

    #[test]
    fn cookie_file_is_private() {
        let d = std::env::temp_dir().join(format!("chaind-cookie-{}", std::process::id()));
        let f = d.join(".cookie");
        let c = write_cookie(&f).unwrap();
        assert!(c.starts_with("__cookie__:") && c.len() == 11 + 64);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&f).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read_to_string(&f).unwrap(), c);
        let _ = std::fs::remove_dir_all(&d);
    }
}

#[cfg(test)]
mod http_tests {
    use super::*;
    use crate::config::ChainConf;
    use crate::module::Progress;
    use arcade_chain::p2p::HeaderEntry;
    use arcade_chain::Header;

    /// A regtest chain with `n` mined headers (no network: no DNS seeds), its blocks counted as on disk up to `stored`.
    fn chain(n: u32) -> (Arc<Chain>, std::path::PathBuf) {
        let d = std::env::temp_dir().join(format!("chaind-rpc-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let p = &arcade_chain::params::LITECOIN_REGTEST;
        let c = Chain::open("t", p, &d, &ChainConf::default(), Arc::new(Pool::new(64 << 20)), Arc::new(InitSlot::new()), Arc::new(Progress::default())).unwrap();
        let mut parent = c.store.header(0).unwrap().1;
        let mut batch = Vec::new();
        for _ in 0..n {
            let mut h = Header { version: 0x2000_0000, prev: p.block_id(&parent), merkle_root: Hash256([1; 32]), time: parent.time + 60, bits: 0x207f_ffff, nonce: 0 };
            loop {
                let e = HeaderEntry { header: h, auxpow: None };
                let id = p.block_id(&h);
                if crate::sync::pow_ok(p, &id, &e).is_ok() {
                    batch.push((id, e));
                    break;
                }
                h.nonce += 1;
            }
            parent = h;
        }
        c.apply_headers(batch).unwrap();
        (c, d)
    }

    fn free_port() -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().to_string()
    }

    fn ask(addr: &str, cookie: Option<&str>, body: &str) -> (u16, Value) {
        let mut s = TcpStream::connect(addr).unwrap();
        let auth = cookie.map(|c| format!("Authorization: Basic {}\r\n", b64(c.as_bytes()))).unwrap_or_default();
        write!(s, "POST / HTTP/1.1\r\nHost: x\r\n{auth}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        let code: u16 = resp[9..12].parse().unwrap();
        let at = resp.find("\r\n\r\n").unwrap() + 4;
        (code, serde_json::from_str(&resp[at..]).unwrap_or(Value::Null))
    }

    #[test]
    fn cookie_port_share_port_and_block_methods() {
        let (c, d) = chain(3);
        let pool = Arc::new(Pool::new(64 << 20));
        let mempool = Arc::new(std::sync::Mutex::new(crate::mempool::Mempool::new("t", pool.clone(), crate::mempool::DEFAULT_MIN_FEE_PER_KB)));
        let ctx = Arc::new(RpcCtx { chain: c.clone(), module: None, slot: Arc::new(InitSlot::new()), pool, mempool, relay: None });
        let cookie = write_cookie(&d.join(".cookie")).unwrap();
        let (a1, a2) = (free_port(), free_port());
        let h1 = start(ctx.clone(), &a1, Some(cookie.clone())).unwrap();
        let h2 = start(ctx.clone(), &a2, None).unwrap();
        assert!(start(ctx.clone(), "0.0.0.0:1", None).is_err()); // a share port elsewhere than 127.0.0.1 is refused

        // without the cookie: 401; with it: answers
        assert_eq!(ask(&a1, None, r#"{"method":"getblockcount","params":[],"id":1}"#).0, 401);
        assert_eq!(ask(&a1, Some("__cookie__:wrong"), r#"{"method":"getblockcount","params":[],"id":1}"#).0, 401);
        let (code, v) = ask(&a1, Some(&cookie), r#"{"method":"getblockcount","params":[],"id":7}"#);
        assert_eq!((code, v["result"].clone(), v["id"].clone()), (200, json!(0), json!(7))); // no blocks on disk yet

        // headers are there: a header by hash, with its height and the next one
        let id2 = c.store.id_at(2).unwrap().to_hex();
        let (_, v) = ask(&a1, Some(&cookie), &format!(r#"{{"method":"getblockheader","params":["{id2}"],"id":1}}"#));
        assert_eq!(v["result"]["height"], json!(2));
        assert_eq!(v["result"]["nextblockhash"], json!(c.store.id_at(3).unwrap().to_hex()));
        // a block not on disk is an error, not an empty answer
        let (code, v) = ask(&a1, Some(&cookie), &format!(r#"{{"method":"getblock","params":["{id2}"],"id":1}}"#));
        assert_eq!(code, 500);
        assert!(v["error"]["message"].as_str().unwrap().contains("not on disk"));

        // getblockchaininfo: Init (nothing on disk), headers 3
        let (_, v) = ask(&a1, Some(&cookie), r#"{"method":"getblockchaininfo","params":[],"id":1}"#);
        assert_eq!(v["result"]["chain"], json!("regtest"));
        assert_eq!(v["result"]["headers"], json!(3));
        assert_eq!(v["result"]["initialblockdownload"], json!(true));
        assert_eq!(v["result"]["chaind"]["stage"], json!("init"));

        // the share port: no cookie needed, reads only
        let (code, v) = ask(&a2, None, r#"{"method":"getblockcount","params":[],"id":1}"#);
        assert_eq!((code, v["result"].clone()), (200, json!(0)));
        let (code, v) = ask(&a2, None, r#"{"method":"uptime","params":[],"id":1}"#);
        assert_eq!(code, 500);
        assert!(v["error"]["message"].as_str().unwrap().contains("shared node"));

        // a batch, and an unknown method
        let (_, v) = ask(&a1, Some(&cookie), r#"[{"method":"getblockcount","params":[],"id":1},{"method":"nope","params":[],"id":2}]"#);
        assert_eq!(v[0]["result"], json!(0));
        assert_eq!(v[1]["error"]["code"], json!(-32601));

        // the endpoints end with the chain
        c.progress.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        h1.join().unwrap();
        h2.join().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }
}
