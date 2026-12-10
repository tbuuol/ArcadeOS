//! Is the index on RocksDB the same as the one on LMDB? Every table, every entry, at the same block. Only reads both;
//! both chainds may run.
//!   indexcmp <dir of index.lmdb> <dir of index.rocks>
//! `addr` was owner -> outpoint|value|height (duplicates) and is one key now: compared as that key. `ids` and `undo` keep
//! a different number of blocks: compared where both have one.
use chaind_core::kv;
use heed::types::Bytes;
use heed::{Database, EnvFlags, EnvOpenOptions};
use std::path::Path;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let old = unsafe { EnvOpenOptions::new().map_size(256 << 30).max_dbs(32).flags(EnvFlags::READ_ONLY).open(Path::new(&a[1])) }.expect("lmdb");
    for _ in 0..60 {
        let new = kv::Env::open_read_only(Path::new(&a[2])).expect("rocksdb");
        let (ro, rn) = (old.read_txn().unwrap(), new.read_txn().unwrap());
        let table = |n: &str| -> Option<Database<Bytes, Bytes>> { old.open_database(&ro, Some(n)).unwrap() };
        let ho = u32::from_be_bytes(table("meta").unwrap().get(&ro, b"indexed").unwrap().unwrap().try_into().unwrap());
        let hn = u32::from_be_bytes(new.open_table("meta").unwrap().get(&rn, b"indexed").unwrap().unwrap().try_into().unwrap());
        if ho != hn {
            println!("LMDB at {ho}, RocksDB at {hn}: again in 5 s");
            drop((ro, rn));
            std::thread::sleep(std::time::Duration::from_secs(5));
            continue;
        }
        println!("both at block {ho}");
        let mut bad = 0u64;
        for name in new.tables() {
            let t = new.open_table(&name).unwrap();
            let Some(o) = table(&name) else {
                println!("{name}: only in RocksDB, {} entries", t.len(&rn).unwrap());
                bad += 1;
                continue;
            };
            if name == "ids" || name == "undo" {
                let (mut both, mut diff) = (0, 0);
                for x in t.iter(&rn).unwrap() {
                    let (k, v) = x.unwrap();
                    if let Some(w) = o.get(&ro, &k).unwrap() {
                        both += 1;
                        diff += (w != &v[..]) as u64;
                    }
                }
                println!("{name}: {both} blocks in both, {diff} differ");
                bad += diff + (both == 0) as u64;
                continue;
            }
            // the new count of coins has no counterpart
            let mut inew = t.iter(&rn).unwrap().map(|x| x.unwrap()).filter(|(k, _)| !(name == "meta" && k == b"utxos"));
            let mut iold = o.iter(&ro).unwrap().map(|x| x.unwrap()).map(|(k, v)| if name == "addr" { ([k, v].concat(), Vec::new()) } else { (k.to_vec(), v.to_vec()) });
            let (mut n, mut diff) = (0u64, 0u64);
            let (mut x, mut y) = (iold.next(), inew.next());
            while x.is_some() || y.is_some() {
                let ord = match (&x, &y) {
                    (Some(p), Some(q)) => p.0.cmp(&q.0),
                    (Some(_), None) => std::cmp::Ordering::Less,
                    _ => std::cmp::Ordering::Greater,
                };
                if ord.is_ne() || x != y {
                    diff += 1;
                    if diff <= 5 {
                        println!("  {name}: LMDB {x:02x?}\n  {name}: RocksDB {y:02x?}");
                    }
                }
                if ord.is_le() {
                    x = iold.next();
                }
                if ord.is_ge() {
                    y = inew.next();
                }
                n += 1;
            }
            if name == "out" {
                let c = new.open_table("meta").unwrap().get(&rn, b"utxos").unwrap().map(|v| u64::from_be_bytes(v.try_into().unwrap()));
                println!("  count of UTXOs kept: {c:?}");
                if diff == 0 && c != Some(n) {
                    bad += 1;
                }
            }
            println!("{name}: {n} entries, {diff} differ, {} MB on disk", new.disk_bytes(&name) >> 20);
            bad += diff;
        }
        println!("{}", if bad == 0 { "SAME" } else { "DIFFERENT" });
        std::process::exit((bad != 0) as i32);
    }
    println!("never at the same block");
    std::process::exit(2);
}
