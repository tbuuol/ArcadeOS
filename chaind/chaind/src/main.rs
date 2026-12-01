//! chaind: the one process. It wires the core to the chain modules compiled in, and nothing else: the core knows no
//! chain, a module knows no other module. THIS is the only place that says which modules exist.
//!
//!     chaind --list <chain list file> --data <dir> [--ram-mb <MB>]
//!     chaind cli --rpc <host:port> [--cookie <file>] <method> [params...]
//!     chaind adopt --chain <name> --from <old dir> --to <blocks dir> [--live]
//!     chaind compact --data <dir> --chain <name>[,<name>...]
//!
//! `adopt`    take over the raw blocks of a directory of chaind's first generation (headers.dat, blocks.dat, blkpos.dat;
//!            the old directory is only read), so a chain need not be downloaded again; run it with chaind stopped
//!            or the chain not in the list, then start the chain with `--to` as its blocks directory; `--live`: the
//!            taken-over height counts as Live at once (for checked data whose peers are gone)
//!
//! `compact`  a chain's index written again, dense (LMDB compacting copy, checked entry by entry, then swapped; the
//!            old one stays as index.lmdb.vor-compact); with chaind stopped (compact.rs)
//!
//! `--list`   the chain list the core re-reads while it runs (a line per chain: `name = module`)
//! `--data`   the directory with a directory per chain (`<data>/<name>/chain.conf`, `<data>/<name>/data`)
//! `--ram-mb` the one memory pool of the process, shared by all chains by need (default 1024)

mod compact;

use chaind_core::engine::Engine;
use chaind_core::ChainModule;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

fn modules() -> Vec<Box<dyn ChainModule>> {
    vec![Box::new(chaind_ltc::Ltc), Box::new(chaind_ltc::Btc), Box::new(chaind_kot::Kot)]
}

fn arg(args: &[String], key: &str) -> Option<String> {
    args.iter().position(|a| a == key).and_then(|i| args.get(i + 1)).cloned()
}

fn main() {
    chaind_core::log::init();
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(|s| s.as_str()) == Some("cli") {
        cli(&args[2..]);
    }
    if args.get(1).map(|s| s.as_str()) == Some("compact") {
        compact::run(&args[2..]);
    }
    if args.get(1).map(|s| s.as_str()) == Some("adopt") {
        let (Some(chain), Some(from), Some(to)) = (arg(&args, "--chain"), arg(&args, "--from"), arg(&args, "--to")) else {
            eprintln!("usage: chaind adopt --chain <name> --from <old dir> --to <blocks dir> [--live]");
            std::process::exit(2)
        };
        let Some(p) = modules().iter().find_map(|m| m.params(&chain)) else {
            eprintln!("error: no module knows the chain {chain}");
            std::process::exit(2)
        };
        let live = args.iter().any(|a| a == "--live");
        match chaind_core::store::ChainStore::adopt(std::path::Path::new(&from), std::path::Path::new(&to), &p.genesis_hash(), live) {
            Ok(top) => println!("{chain}: blocks 0..={top} taken over into {to} (stage {})", if live { "live" } else { "init" }),
            Err(e) => {
                eprintln!("error: {e}");
                std::process::exit(1)
            }
        }
        std::process::exit(0);
    }
    let (Some(list), Some(data)) = (arg(&args, "--list"), arg(&args, "--data")) else {
        eprintln!("usage: chaind --list <chain list file> --data <dir> [--ram-mb <MB>]");
        std::process::exit(2);
    };
    let ram: u64 = arg(&args, "--ram-mb").and_then(|v| v.parse().ok()).unwrap_or(1024) << 20;

    let stop = Arc::new(AtomicBool::new(false));
    for sig in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
        signal_hook::flag::register(sig, stop.clone()).expect("signal handler");
    }
    let mut engine = Engine::new(modules(), PathBuf::from(list), PathBuf::from(data), ram);
    engine.run(&stop);
    let _ = stop.load(Ordering::SeqCst);
}

/// `chaind cli --rpc <host:port> --cookie <file> <method> [params...]`: ask a running chain and print the result as
/// Core's cli does (strings bare, the rest as JSON). Numbers, true/false and JSON parameters stay what they are.
fn cli(args: &[String]) -> ! {
    use std::io::{Read, Write};
    let rpc = arg(args, "--rpc").unwrap_or_else(|| "127.0.0.1:19332".into());
    let rest: Vec<&String> = {
        let mut v = Vec::new();
        let mut i = 0;
        while i < args.len() {
            if args[i] == "--rpc" || args[i] == "--cookie" {
                i += 2;
                continue;
            }
            v.push(&args[i]);
            i += 1;
        }
        v
    };
    let Some(method) = rest.first() else {
        eprintln!("usage: chaind cli --rpc <host:port> [--cookie <file>] <method> [params...]");
        std::process::exit(2)
    };
    let auth = match arg(args, "--cookie") {
        Some(f) => match std::fs::read_to_string(&f) {
            Ok(c) => format!("Authorization: Basic {}\r\n", chaind_core::rpc::b64(c.trim().as_bytes())),
            Err(e) => {
                eprintln!("error: cookie {f}: {e} (is the chain running?)");
                std::process::exit(1)
            }
        },
        None => String::new(),
    };
    let params: Vec<serde_json::Value> = rest[1..].iter().map(|a| serde_json::from_str(a).unwrap_or_else(|_| serde_json::Value::String((*a).clone()))).collect();
    let body = serde_json::json!({"jsonrpc": "1.0", "id": "cli", "method": method, "params": params}).to_string();
    let Ok(mut s) = std::net::TcpStream::connect(&rpc) else {
        eprintln!("error: could not connect to chaind at {rpc}");
        std::process::exit(1)
    };
    let _ = write!(s, "POST / HTTP/1.1\r\nHost: {rpc}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    let mut resp = Vec::new();
    let _ = s.read_to_end(&mut resp);
    if resp.starts_with(b"HTTP/1.1 401") {
        eprintln!("error: not authorized (cookie?)");
        std::process::exit(1);
    }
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
