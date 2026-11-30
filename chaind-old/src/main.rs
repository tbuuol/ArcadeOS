//! chaind: a lean, fully validating node for one chain, for ArcadeOS.
//!
//! The chain lives on disk (headers in a flat file, raw blocks appended, coins and indexes in LMDB); the process
//! itself holds only what is in flight, within budgets. Sync is a pipeline over all cores: headers' proof of work
//! in parallel, blocks downloaded from several peers, parsed and checked in parallel, connected in order, their
//! scripts checked in parallel; coins reach LMDB only for blocks that passed everything.
//!
//! Settings (environment):
//!   CHAIND_CHAIN       peptest | pepmain | ltctest | ltcmain | dogemain          (peptest)
//!   CHAIND_DIR         data directory                                            (required)
//!   CHAIND_RPC         RPC address, cookie in <dir>/.cookie                      (127.0.0.1:44880)
//!   CHAIND_PEERS       peers, comma-separated                    (the chain's known peers)
//!   CHAIND_DOWNLOADERS download threads                                          (6)
//!   CHAIND_BATCH       blocks per download request                               (64)
//!   CHAIND_SYNC_MB     memory for the pipeline while syncing                     (256)
//!   CHAIND_ASSUME_VALID=1  skip scripts below the newest checkpoint              (off: all scripts checked)
//!   CHAIND_ASSUME_VALID=<block hash>  as Core's -assumevalid: no scripts checked up to that block, if it is on
//!                      the best header chain with two weeks of headers on top (rules.rs)  (off: all checked)
//!   CHAIND_COOKIE      where to write the RPC cookie                             (<dir>/.cookie)
//!   CHAIND_STAKE_WATCH file of scriptPubKeys (hex) to stake as a dry run (Kotia)  (off)
//!   CHAIND_STAKE_KEYS  Kotia staking keys (dumpwallet file): signed check         (off)
//!   CHAIND_STAKE=1     with CHAIND_STAKE_KEYS: send staked blocks; stop file CHAIND_STAKE_OFF
//!   CHAIND_WALLET      file of WIF keys for sendtoaddress / getbalance           (no wallet)
//!   CHAIND_KOTIA_WALLET  Kotia: key file (dumpwallet) for Kotia Core's wallet RPCs (kotia_wallet.rs)  (none)
//!   CHAIND_LISTEN      incoming peers, e.g. "[::]:46174": they get block data only (listen.rs)  (none)
//!   CHAIND_RPC_SHARE   127.0.0.1:PORT without cookie, only chain reads + sendrawtransaction (rpc.rs SHARED)  (none)
//!
//! Built on arcade-chain and libbitcoinconsensus from Martin Seeger's arcade-v1 (MIT, see vendor/).

mod addr;
mod kotia;
mod kotia_wallet;
mod listen;
mod mempool;
mod net;
mod relay;
mod wallet;
mod node;
mod index;
mod ctx;
mod stage;
mod arcade;
mod rpc;
mod rules;
mod stake;
mod stakeblock;
mod store;
mod utxo;

use arcade_chain::params::{ChainParams, DOGECOIN_MAIN, LITECOIN_MAIN, LITECOIN_TEST, PEPECOIN_MAIN, PEPECOIN_TEST};
use std::sync::atomic::Ordering;
use std::sync::Arc;

fn env(k: &str, d: &str) -> String {
    std::env::var(k).unwrap_or_else(|_| d.to_string())
}

/// This process' memory: all of it, its own (heap, stacks), and mapped files (page cache it can lose).
pub fn mem() -> String {
    let s = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let kb = |k: &str| s.lines().find(|l| l.starts_with(k)).and_then(|l| l.split_whitespace().nth(1)).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    format!("RSS {} MB (own {} MB, mapped files {} MB)", kb("VmRSS:") >> 10, kb("RssAnon:") >> 10, kb("RssFile:") >> 10)
}

/// `chaind cli <method> [params...]`: ask a running chaind (CHAIND_RPC, cookie at CHAIND_COOKIE or
/// <CHAIND_DIR>/.cookie) and print the result as Core's cli does. Numbers, true/false and JSON stay as they are.
fn cli(args: &[String]) -> ! {
    use std::io::{Read, Write};
    let rpc = env("CHAIND_RPC", "127.0.0.1:44880");
    let cookie = std::env::var("CHAIND_COOKIE").unwrap_or_else(|_| format!("{}/.cookie", env("CHAIND_DIR", ".")));
    let Ok(c) = std::fs::read_to_string(&cookie) else {
        eprintln!("error: no cookie at {cookie} (is chaind running?)");
        std::process::exit(1)
    };
    let params: Vec<serde_json::Value> = args[1..].iter().map(|a| serde_json::from_str(a).unwrap_or_else(|_| serde_json::Value::String(a.clone()))).collect();
    let body = serde_json::json!({"jsonrpc": "1.0", "id": "cli", "method": args.first().cloned().unwrap_or_default(), "params": params}).to_string();
    let auth = {
        const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let b = c.trim().as_bytes();
        let mut o = String::new();
        for ch in b.chunks(3) {
            let n = (ch[0] as u32) << 16 | (*ch.get(1).unwrap_or(&0) as u32) << 8 | *ch.get(2).unwrap_or(&0) as u32;
            for i in 0..4 {
                o.push(if i <= ch.len() { T[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
            }
        }
        o
    };
    let Ok(mut s) = std::net::TcpStream::connect(&rpc) else {
        eprintln!("error: could not connect to chaind at {rpc}");
        std::process::exit(1)
    };
    let _ = write!(s, "POST / HTTP/1.1\r\nHost: {rpc}\r\nAuthorization: Basic {auth}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    let mut resp = Vec::new();
    let _ = s.read_to_end(&mut resp);
    let at = resp.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4).unwrap_or(resp.len());
    let v: serde_json::Value = serde_json::from_slice(&resp[at..]).unwrap_or(serde_json::Value::Null);
    if !v["error"].is_null() {
        eprintln!("error: {}", v["error"]);
        std::process::exit(1);
    }
    match &v["result"] {
        serde_json::Value::String(s) => println!("{s}"),
        r => println!("{}", serde_json::to_string_pretty(r).unwrap_or_default()),
    }
    std::process::exit(0)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(|s| s.as_str()) == Some("cli") {
        cli(&args[2..]);
    }
    // `chaind compact <dir>` (node stopped): drop a transaction index left from before, then rewrite the database
    // with only its live pages (LMDB never shrinks its file by itself); the old file is replaced at the end.
    if args.get(1).map(|s| s.as_str()) == Some("compact") {
        let dir = std::path::Path::new(&args[2]);
        let real = std::fs::canonicalize(dir.join("chain.lmdb")).unwrap_or_else(|e| { eprintln!("{e}"); std::process::exit(1) });
        let st = store::Store::open(dir).unwrap_or_else(|e| { eprintln!("{e}"); std::process::exit(1) });
        let t0 = std::time::Instant::now();
        let n = st.env.read_txn().ok().and_then(|r| st.txi?.len(&r).ok()).unwrap_or(0);
        if n > 0 {
            let mut w = st.env.write_txn().expect("lmdb write");
            st.txi.unwrap().clear(&mut w).expect("drop txi");
            w.commit().expect("lmdb commit");
            println!("transaction index dropped ({n} entries) in {:.1}s", t0.elapsed().as_secs_f64());
        }
        let tmp = real.join("data.mdb.compact");
        let _ = std::fs::remove_file(&tmp);
        st.env.copy_to_file(&tmp, heed::CompactionOption::Enabled).unwrap_or_else(|e| { eprintln!("copy: {e}"); std::process::exit(1) });
        let before = std::fs::metadata(real.join("data.mdb")).map(|m| m.len()).unwrap_or(0);
        let after = std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0);
        drop(st);
        std::fs::rename(&tmp, real.join("data.mdb")).unwrap_or_else(|e| { eprintln!("rename: {e}"); std::process::exit(1) });
        println!("compacted {} MB -> {} MB in {:.1}s", before >> 20, after >> 20, t0.elapsed().as_secs_f64());
        std::process::exit(0);
    }
    // `chaind dbinfo <dir>`: what LMDB really holds (the file only ever grows to its high-water mark)
    if args.get(1).map(|s| s.as_str()) == Some("dbinfo") {
        let st = store::Store::open(std::path::Path::new(&args[2])).unwrap_or_else(|e| { eprintln!("{e}"); std::process::exit(1) });
        let r = st.env.read_txn().unwrap();
        let mut total = 0u64;
        for (name, db) in [("coins", &st.coins), ("meta", &st.meta), ("addr", &st.addr), ("watch", &st.watch), ("undo", &st.undo_db), ("insc", &st.insc), ("insc_n", &st.insc_n), ("insc_o", &st.insc_o), ("card", &st.card), ("pend", &st.pend), ("tag", &st.tag), ("tag_a", &st.tag_a), ("msg", &st.msg), ("key", &st.key)] {
            let s = db.stat(&r).unwrap();
            let pages = (s.branch_pages + s.leaf_pages + s.overflow_pages) as u64;
            total += pages * s.page_size as u64;
            println!("{name:6} {:>10} entries {:>8} pages = {:>6} MB  ({:.1} bytes per entry)", s.entries, pages, pages * s.page_size as u64 >> 20,
                pages as f64 * s.page_size as f64 / s.entries.max(1) as f64);
        }
        let i = st.env.info();
        println!("format {}, data {} MB, file high-water mark {} MB", store::fmt(), total >> 20, (i.last_page_number as u64 * 4096) >> 20);
        std::process::exit(0);
    }
    // `chaind run <conf>`: the chains of this process from a file, one [section] per chain (its CHAIND_* settings
    // without the prefix, KEY=VALUE; enabled=0 leaves it out). Each chain runs in its own threads; a panic in one
    // stops that chain only (panic = unwind), the others go on; the process ends with the last one (the supervisor
    // starts it again).
    if args.get(1).map(|s| s.as_str()) == Some("run") {
        let conf = std::fs::read_to_string(args.get(2).map(|s| s.as_str()).unwrap_or("/state/chaind/chains.conf")).unwrap_or_else(|e| {
            eprintln!("chaind run: {e}");
            std::process::exit(1)
        });
        let mut chains = parse_conf(&conf);
        // [chaind]: the process' own settings: SYNC_MB = the ONE memory budget all chains share
        let total_mb: u64 = chains.iter().find(|c| c.0 == "chaind").and_then(|c| c.1.iter().find(|kv| kv.0.eq_ignore_ascii_case("SYNC_MB")))
            .and_then(|kv| kv.1.parse().ok()).unwrap_or(600);
        chains.retain(|c| c.0 != "chaind");
        if chains.is_empty() {
            eprintln!("chaind run: no chain enabled");
            std::process::exit(1);
        }
        let n = chains.len() as u64;
        let mut threads = Vec::new();
        for (name, mut kv) in chains {
            if !kv.iter().any(|x| x.0.eq_ignore_ascii_case("SYNC_MB")) {
                kv.push(("SYNC_MB".into(), (total_mb / n).max(64).to_string()));
            }
            kv.push(("RUN".into(), "1".into()));
            let c = ctx::Ctx::new(&name, &kv);
            threads.push((name.clone(), std::thread::Builder::new().name(name.clone()).spawn(move || {
                ctx::enter(c);
                // a panic stops this chain only; the others go on
                if std::panic::catch_unwind(chain_main).is_err() {
                    eprintln!("chaind run: chain {name} stopped by a panic");
                }
            }).expect("chain thread")));
        }
        for (name, t) in threads {
            let _ = t.join();
            eprintln!("chaind run: chain {name} ended");
        }
        std::process::exit(0);
    }
    chain_main()
}

/// [name] sections with KEY=VALUE lines; a section with enabled=0 is left out
fn parse_conf(s: &str) -> Vec<(String, Vec<(String, String)>)> {
    let mut out: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for l in s.lines().map(|l| l.trim()).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        if let Some(n) = l.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            out.push((n.trim().to_string(), Vec::new()));
        } else if let (Some(last), Some((k, v))) = (out.last_mut(), l.split_once('=')) {
            last.1.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    out.retain(|(_, kv)| !kv.iter().any(|(k, v)| k == "enabled" && v == "0"));
    out
}

/// One chain: its settings from the environment (CHAIND_*)
fn chain_main() {
    let params: &'static ChainParams = match crate::ctx::get_or("CHAIN", "peptest").as_str() {
        "peptest" => &PEPECOIN_TEST,
        "pepmain" => &PEPECOIN_MAIN,
        "ltctest" => &LITECOIN_TEST,
        "ltcmain" => &LITECOIN_MAIN,
        "dogemain" => &DOGECOIN_MAIN,
        "kotia" => &arcade_chain::params::KOTIA_MAIN,
        c => {
            eprintln!("chaind: unknown chain {c}");
            std::process::exit(1);
        }
    };
    let dir = std::path::PathBuf::from(crate::ctx::get("DIR").ok_or(()).unwrap_or_else(|_| {
        eprintln!("chaind: set CHAIND_DIR");
        std::process::exit(1)
    }));
    crate::ctx::current().txtime.store(params.format.tx_time, std::sync::atomic::Ordering::Relaxed);
    let store: &'static store::Store = Box::leak(Box::new(store::Store::open(&dir).unwrap_or_else(|e| {
        eprintln!("chaind: {e}");
        std::process::exit(1)
    })));
    // No transaction index (fixed rule since 2026-11-17): one left from before is dropped; its pages go back to LMDB
    // for the coins (`chaind compact <dir>` with the node stopped gives the space back to the disk).
    {
        let n = store.env.read_txn().ok().and_then(|r| store.txi?.len(&r).ok()).unwrap_or(0);
        if n > 0 {
            let t0 = std::time::Instant::now();
            eprintln!("dropping the transaction index left from before ({n} entries) ...");
            let mut w = store.env.write_txn().expect("lmdb write");
            store.txi.unwrap().clear(&mut w).expect("drop txi");
            w.commit().expect("lmdb commit");
            eprintln!("transaction index dropped in {:.1}s", t0.elapsed().as_secs_f64());
        }
    }
    // the workers run libbitcoinconsensus and secp256k1, which keep big buffers on the stack: 16 MB each
    // (std's 2 MB overflowed on a Litecoin testnet block); it is address space, only what is touched is memory
    let _ = rayon::ThreadPoolBuilder::new().stack_size(16 << 20).thread_name(|i| format!("work{i}")).build_global();
    let sync_mb: u64 = crate::ctx::get_or("SYNC_MB", "256").parse().unwrap_or(256);
    let budget = node::Budget { inflight_bytes: (sync_mb / 4) << 20, cache_bytes: ((sync_mb * 3 / 4) << 20) as usize, script_window: 2000 };
    let peers: Vec<String> = match crate::ctx::get("PEERS").ok_or(()) {
        Ok(p) => p.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect(),
        Err(_) => {
            let mut v: Vec<String> = params.fixed_peers.iter().map(|s| s.to_string()).collect();
            for seed in params.dns_seeds {
                use std::net::ToSocketAddrs;
                if let Ok(a) = (*seed, params.p2p_port).to_socket_addrs() {
                    v.extend(a.filter(|x| x.is_ipv4()).take(12).map(|x| x.to_string()));
                }
            }
            v.dedup();
            v
        }
    };
    // genesis first, so the shared state starts from what is on disk
    {
        let (t, r) = crossbeam_channel::unbounded();
        let tmp = Arc::new(node::Shared::new(store, params, node::Budget { inflight_bytes: 0, cache_bytes: 0, script_window: 1 }, vec![]));
        node::Connector::new(tmp, r, t).init();
    }
    let sh = Arc::new(node::Shared::new(store, params, budget, peers));
    sh.log(&format!(
        "chaind {} for {}: coins at {}, headers at {}, {} cores, sync memory {sync_mb} MB, scripts {}",
        env!("CARGO_PKG_VERSION"),
        params.name,
        sh.ctip.load(Ordering::SeqCst),
        sh.htip.load(Ordering::SeqCst),
        rayon::current_num_threads(),
        if rules::verify_all_scripts() { "all checked" } else { "checked above the newest checkpoint" }
    ));
    if let Some(av) = rules::assume_valid_block() {
        let h = store.height_of(&av).map_or("not in our headers yet".to_string(), |h| format!("height {h}"));
        sh.log(&format!("assume valid: no scripts checked up to block {} ({h}) once two weeks of headers are on top", av.to_hex()));
    }
    if let Ok(path) = crate::ctx::get("WALLET").ok_or(()) {
        match wallet::Wallet::load(params, &path) {
            Ok(mut w) => {
                let t = std::time::Instant::now();
                if let Err(e) = w.rescan(store) {
                    sh.log(&format!("wallet: {e}"));
                }
                let (ok, imm) = w.balance(sh.ctip.load(Ordering::SeqCst), params);
                sh.log(&format!("wallet: {} keys, {} coins, balance {} (+{} immature), read in {:.1}s",
                    w.keys(), w.coins.len(), ok as f64 / 1e8, imm as f64 / 1e8, t.elapsed().as_secs_f64()));
                *sh.wallet.lock().unwrap() = Some(w);
            }
            Err(e) => sh.log(&e),
        }
    }
    // Kotia: its own wallet (kotia_wallet.rs; not the faucet wallet above)
    if let Ok(path) = crate::ctx::get("KOTIA_WALLET").ok_or(()) {
        match kotia_wallet::load(params, &path) {
            Ok((n, labelled)) => sh.log(&format!("kotia wallet: {n} keys ({labelled} with a label)")),
            Err(e) => sh.log(&e),
        }
    }
    let (tx, rx) = crossbeam_channel::unbounded();
    // RPC with Core's cookie
    let cookie = format!("__cookie__:{}", {
        let mut b = [0u8; 32];
        if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
            use std::io::Read;
            let _ = f.read_exact(&mut b);
        }
        hex::encode(b)
    });
    let cpath = crate::ctx::get("COOKIE").map(std::path::PathBuf::from).unwrap_or_else(|| dir.join(".cookie"));
    if let Some(d) = cpath.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(&cpath, &cookie);
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&cpath, std::fs::Permissions::from_mode(0o600));
    }
    {
        let (sh, tx, bind) = (sh.clone(), tx.clone(), crate::ctx::get_or("RPC", "127.0.0.1:44880"));
        crate::ctx::spawn(move || rpc::serve(sh, bind, cookie, tx));
    }
    // share port for other arcades (through arcadeos-admin): 127.0.0.1 only, chain reads + signed txs only (rpc.rs SHARED)
    if let Ok(bind) = crate::ctx::get("RPC_SHARE").ok_or(()) {
        let (sh, tx) = (sh.clone(), tx.clone());
        crate::ctx::spawn(move || rpc::serve_share(sh, bind, tx));
    }
    {
        let (sh, tx) = (sh.clone(), tx.clone());
        crate::ctx::spawn(move || net::header_thread(params, sh, tx));
    }
    let n: usize = crate::ctx::get_or("DOWNLOADERS", "6").parse().unwrap_or(6);
    for i in 0..n {
        let (sh, tx) = (sh.clone(), tx.clone());
        crate::ctx::spawn(move || net::download_thread(params, sh, i, tx));
    }
    for i in 0..2 {
        let sh = sh.clone();
        crate::ctx::spawn(move || relay::relay_thread(params, sh, i));
    }
    // incoming peers (seed node): block data only, see listen.rs
    if let Ok(b) = crate::ctx::get("LISTEN").ok_or(()) {
        listen::start(sh.clone(), &b);
    }
    // Kotia: staking (dry run, signed check or staking; see stake.rs)
    if crate::ctx::get("STAKE_WATCH").is_some() || crate::ctx::get("STAKE_KEYS").is_some() {
        let sh = sh.clone();
        crate::ctx::spawn(move || stake::run(sh));
    }
    // SIGTERM / SIGINT: stop cleanly (the connector writes everything that passed)
    {
        let sh = sh.clone();
        let mut signals = signal_hook::iterator::Signals::new([signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT]).expect("signals");
        crate::ctx::spawn(move || {
            if signals.forever().next().is_some() {
                sh.log("stop requested");
                sh.stop.store(true, Ordering::SeqCst);
                sh.wake();
            }
        });
    }
    if sh.staged {
        sh.log(&format!("staged: {} (raw blocks on disk to {})", stage::name(sh.stage.load(Ordering::SeqCst)), sh.stored.load(Ordering::SeqCst)));
        node::Connector::new(sh.clone(), rx, tx).run_staged();
    } else {
        node::Connector::new(sh.clone(), rx, tx).run();
    }
    let _ = std::fs::remove_file(&cpath);
}
