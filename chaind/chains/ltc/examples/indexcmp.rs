//! Is the index on RocksDB the same as the one on LMDB? Every table, every entry, at the same block. Only reads both;
//! both chainds may run.
//!   indexcmp <dir of index.lmdb> <dir of index.rocks>
//! `addr` was owner -> outpoint|value|height (duplicates) and is one key now: compared as that key. `ids` and `undo` keep
//! a different number of blocks: compared where both have one. Omni has its own database since step 3 (omni.rocks next
//! to index.rocks): its tables are compared with those in the LMDB index, once it is at the same block (its own `!d`
//! left out). The Omni list (`omnilist`) has no counterpart: only counted. Ord has its own database since step 4
//! (ord.rocks): compared where the LMDB index has the same table (ltcmain; without Ord's own `w` and `x` entries),
//! otherwise only counted (tLTC had no Ord before).
use chaind_core::kv;
use heed::types::Bytes;
use heed::{Database, EnvFlags, EnvOpenOptions, RoTxn};
use std::path::Path;

type Row = (Vec<u8>, Vec<u8>);

/// Every entry of both, in key order: (entries, how many differ), the first few printed
fn compare(name: &str, old: impl Iterator<Item = Row>, new: impl Iterator<Item = Row>) -> (u64, u64) {
    let (mut iold, mut inew) = (old, new);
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
    (n, diff)
}

fn old_rows<'t>(o: Database<Bytes, Bytes>, ro: &'t RoTxn, name: &str) -> impl Iterator<Item = Row> + 't {
    let addr = name == "addr";
    o.iter(ro).unwrap().map(|x| x.unwrap()).map(move |(k, v)| if addr { ([k, v].concat(), Vec::new()) } else { (k.to_vec(), v.to_vec()) })
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let old = unsafe { EnvOpenOptions::new().map_size(256 << 30).max_dbs(32).flags(EnvFlags::READ_ONLY).open(Path::new(&a[1])) }.expect("lmdb");
    let omni_dir = Path::new(&a[2]).with_file_name("omni.rocks");
    for _ in 0..60 {
        let new = kv::Env::open_read_only(Path::new(&a[2])).expect("rocksdb");
        let omni = omni_dir.exists().then(|| kv::Env::open_read_only(&omni_dir).expect("omni rocksdb"));
        let (ro, rn) = (old.read_txn().unwrap(), new.read_txn().unwrap());
        let ra = omni.as_ref().map(|e| e.read_txn().unwrap());
        let table = |n: &str| -> Option<Database<Bytes, Bytes>> { old.open_database(&ro, Some(n)).unwrap() };
        let ho = u32::from_be_bytes(table("meta").unwrap().get(&ro, b"indexed").unwrap().unwrap().try_into().unwrap());
        let hn = u32::from_be_bytes(new.open_table("meta").unwrap().get(&rn, b"indexed").unwrap().unwrap().try_into().unwrap());
        // Omni's own height (`!d` in its table `omni`)
        let ha = omni.as_ref().zip(ra.as_ref()).map(|(e, r)| {
            e.open_table("omni").and_then(|t| t.get(r, b"!d").unwrap()).and_then(|v| v.get(..4).map(|x| u32::from_be_bytes(x.try_into().unwrap()))).unwrap_or(0)
        });
        if ho != hn || ha.is_some_and(|h| h != ho) {
            println!("LMDB at {ho}, RocksDB at {hn}, Omni at {ha:?}: again in 5 s");
            drop((ro, rn, ra));
            std::thread::sleep(std::time::Duration::from_secs(5));
            continue;
        }
        println!("both at block {ho}{}", if ha.is_some() { " (Omni too)" } else { "" });
        let mut bad = 0u64;
        for name in new.tables() {
            let t = new.open_table(&name).unwrap();
            if name == "omnilist" {
                println!("{name}: {} candidates (no counterpart), {} MB on disk", t.len(&rn).unwrap(), new.disk_bytes(&name) >> 20);
                continue;
            }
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
            let inew = t.iter(&rn).unwrap().map(|x| x.unwrap()).filter(|(k, _)| !(name == "meta" && k == b"utxos"));
            let (n, diff) = compare(&name, old_rows(o, &ro, &name), inew);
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
        if let (Some(e), Some(r)) = (&omni, &ra) {
            for name in e.tables() {
                let t = e.open_table(&name).unwrap();
                let Some(o) = table(&name) else {
                    println!("omni.rocks {name}: not in LMDB, {} entries", t.len(r).unwrap());
                    bad += 1;
                    continue;
                };
                let inew = t.iter(r).unwrap().map(|x| x.unwrap()).filter(|(k, _)| !(name == "omni" && k == b"!d"));
                let (n, diff) = compare(&name, old_rows(o, &ro, &name), inew);
                println!("omni.rocks {name}: {n} entries, {diff} differ, {} MB on disk", e.disk_bytes(&name) >> 20);
                bad += diff;
            }
        }
        let ord_dir = Path::new(&a[2]).with_file_name("ord.rocks");
        if ord_dir.exists() {
            let e = kv::Env::open_read_only(&ord_dir).expect("ord rocksdb");
            let r = e.read_txn().unwrap();
            for name in e.tables() {
                let t = e.open_table(&name).unwrap();
                let Some(o) = table(&name) else {
                    println!("ord.rocks {name}: {} entries (no counterpart), {} MB on disk", t.len(&r).unwrap(), e.disk_bytes(&name) >> 20);
                    continue;
                };
                let inew = t.iter(&r).unwrap().map(|x| x.unwrap()).filter(|(k, _)| !(name == "ord" && (k[0] == b'w' || k[0] == b'x')));
                let (n, diff) = compare(&name, old_rows(o, &ro, &name), inew);
                println!("ord.rocks {name}: {n} entries, {diff} differ, {} MB on disk", e.disk_bytes(&name) >> 20);
                bad += diff;
            }
        }
        println!("{}", if bad == 0 { "SAME" } else { "DIFFERENT" });
        std::process::exit((bad != 0) as i32);
    }
    println!("never at the same block");
    std::process::exit(2);
}
