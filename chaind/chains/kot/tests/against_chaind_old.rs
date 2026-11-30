//! The Kotia module against chaind-old's Kotia data (plan stage A/B, 2026-11-30). Runs only when asked:
//!
//!   KOT_OLD=<chaind-old's Kotia dir, only read> KOT_NEW=<blocks dir made by `chaind adopt`> KOT_IDX=<empty dir>
//!   cargo test -p chaind-kot --release -- --ignored --nocapture
//!
//! Replays every stored block up to chaind-old's tip into a fresh index, with EVERY rule checked from block 1 (coin
//! and block rules, scripts, Kotia's work/stake, signature, difficulty, time stamps), then compares: the stake modifier
//! and kind of every block with chaind-old's modifiers.dat, and the whole UTXO set (outpoint, value, height, tx time,
//! coinbase/coinstake) with chaind-old's coin set.

use chaind_core::store::ChainStore;
use heed::types::Bytes;
use heed::{Database, EnvFlags, EnvOpenOptions};
use std::collections::HashMap;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;

fn varint(b: &[u8]) -> Option<(u64, usize)> {
    let mut n = 0u64;
    for (i, &x) in b.iter().enumerate().take(10) {
        n |= ((x & 0x7f) as u64) << (7 * i);
        if x & 0x80 == 0 {
            return Some((n, i + 1));
        }
    }
    None
}

/// Core's CompressAmount, undone (as chaind-old's store.rs)
fn decompress_amount(x: u64) -> u64 {
    if x == 0 {
        return 0;
    }
    let mut x = x - 1;
    let e = x % 10;
    x /= 10;
    let mut n = if e < 9 {
        let d = x % 9 + 1;
        x /= 9;
        x * 10 + d
    } else {
        x + 1
    };
    for _ in 0..e {
        n *= 10;
    }
    n
}

#[test]
#[ignore]
fn same_modifiers_and_utxo_set_as_chaind_old() {
    let (Ok(old), Ok(new), Ok(idx_dir)) = (std::env::var("KOT_OLD"), std::env::var("KOT_NEW"), std::env::var("KOT_IDX")) else {
        panic!("set KOT_OLD, KOT_NEW and KOT_IDX");
    };
    let old = PathBuf::from(old);
    // chaind-old's LMDB, opened read-only
    let env = unsafe { EnvOpenOptions::new().map_size(64 << 30).max_dbs(32).flags(EnvFlags::READ_ONLY).open(old.join("chain.lmdb")) }.expect("old lmdb");
    let r = env.read_txn().unwrap();
    let meta: Database<Bytes, Bytes> = env.open_database(&r, Some("meta")).unwrap().unwrap();
    let coins: Database<Bytes, Bytes> = env.open_database(&r, Some("coins")).unwrap().unwrap();
    let fmt = meta.get(&r, b"fmt").unwrap().map(|v| v[0]).unwrap_or(1);
    assert_eq!(fmt, 2, "this comparison reads chaind-old's record format 2");
    let tip = u32::from_le_bytes(meta.get(&r, b"tip").unwrap().unwrap().try_into().unwrap());
    eprintln!("chaind-old: tip {tip}, {} coins", coins.len(&r).unwrap());

    let store = ChainStore::open(&PathBuf::from(&new)).unwrap();
    let (_, stored, _, _) = store.read_state();
    assert!(stored >= tip, "the adopted blocks ({stored}) must reach chaind-old's tip ({tip})");
    let mods = std::fs::File::open(old.join("modifiers.dat")).expect("old modifiers.dat");
    let mut bad_mod = 0u32;
    let t0 = std::time::Instant::now();
    let idx = chaind_kot::replay(&store, &PathBuf::from(&idx_dir), tip, 1, |h, m, staked| {
        let mut rec = [0u8; 33];
        mods.read_exact_at(&mut rec, h as u64 * 33).expect("old modifier");
        if rec[..32] != m.0 || (rec[32] == 1) != staked {
            if bad_mod < 5 {
                eprintln!("modifier differs at {h}: old {} {}, new {} {}", arcade_chain::Hash256(rec[..32].try_into().unwrap()).to_hex(), rec[32], m.to_hex(), staked);
            }
            bad_mod += 1;
        }
        if h % 100_000 == 0 {
            eprintln!("  block {h}, {:.0} s", t0.elapsed().as_secs_f64());
        }
    })
    .expect("replay with every rule");
    eprintln!("replay 1..={tip}: every rule held, {:.0} s", t0.elapsed().as_secs_f64());
    assert_eq!(bad_mod, 0, "stake modifiers differ");

    // the UTXO sets
    let mut new_set: HashMap<[u8; 36], (u64, u32, u32, bool)> = HashMap::new();
    idx.each_utxo(|op, v, h, t, cb| {
        new_set.insert(*op, (v, h, t, cb));
    })
    .unwrap();
    let mut n_old = 0u64;
    let mut differ = 0u64;
    for kv in coins.iter(&r).unwrap() {
        let (k, v) = kv.unwrap();
        n_old += 1;
        let op: [u8; 36] = k.try_into().unwrap();
        let (hc, a) = varint(v).unwrap();
        let (time, b) = varint(&v[a..]).unwrap();
        let (amt, _) = varint(&v[a + b..]).unwrap();
        let want = (decompress_amount(amt), ((hc >> 1) & 0x7fff_ffff) as u32, time as u32, hc & 1 == 1);
        match new_set.get(&op) {
            Some(got) if *got == want => {}
            got => {
                if differ < 5 {
                    eprintln!("coin {}:{} old {want:?} new {got:?}", arcade_chain::Hash256(op[..32].try_into().unwrap()).to_hex(), u32::from_be_bytes(op[32..].try_into().unwrap()));
                }
                differ += 1;
            }
        }
    }
    eprintln!("UTXO: old {n_old}, new {}, differing {differ}", new_set.len());
    assert_eq!(differ, 0);
    assert_eq!(n_old, new_set.len() as u64);
}
