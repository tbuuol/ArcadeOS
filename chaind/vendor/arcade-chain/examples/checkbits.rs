//! Compare the retarget rules (src/retarget.rs) with every header a chaind store holds.
//!
//!   cargo run --release --example checkbits -- <chain key> <headers.dat>
//!
//! headers.dat: 112 bytes per height (block id 32 + header 80), as chaind-ng's core keeps it. Reads only.

use arcade_chain::header::Header;
use std::io::Read;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (Some(key), Some(path)) = (a.get(1), a.get(2)) else {
        eprintln!("checkbits <chain key> <headers.dat>");
        std::process::exit(2);
    };
    // testnet4 is not in ALL_CHAINS (a chain of its own, see params.rs)
    let p = if key == "btctest" { &arcade_chain::params::BITCOIN_TEST4 } else { arcade_chain::params::by_key(key).expect("unknown chain") };
    let mut f = std::io::BufReader::with_capacity(1 << 20, std::fs::File::open(path).expect("headers.dat"));
    let mut v: Vec<(u32, u32)> = Vec::new();
    let mut rec = [0u8; 112];
    while f.read_exact(&mut rec).is_ok() {
        let h = Header::parse(rec[32..].try_into().unwrap());
        v.push((h.bits, h.time));
    }
    let at = |h: u32| v.get(h as usize).copied();
    let (mut bad, mut min) = (0u64, 0u64);
    for h in 1..v.len() as u32 {
        let (bits, time) = v[h as usize];
        if bits == p.pow_limit_bits {
            min += 1;
        }
        if let Err(e) = arcade_chain::retarget::check(p, h, bits, time, &at) {
            bad += 1;
            if bad <= 15 {
                println!("height {h}: {e}");
            }
        }
    }
    println!("{key}: {} headers, {min} at powLimit, {bad} break the rule", v.len());
    if bad > 0 {
        std::process::exit(1);
    }
}
