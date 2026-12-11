//! How ord.rocks is made up: entries and bytes per key kind (the first byte), the largest values. Only reads.
//!   ordstat <dir of ord.rocks>
//!   ordstat <a> <b>   (compare two, entry by entry)
use chaind_core::kv;
use std::collections::BTreeMap;
use std::path::Path;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() == 3 {
        return compare(&a[1], &a[2]);
    }
    let e = kv::Env::open_read_only(Path::new(&a[1])).expect("rocksdb");
    let r = e.read_txn().unwrap();
    let t = e.open_table("ord").expect("ord");
    let mut kinds: BTreeMap<u8, (u64, u64, usize)> = BTreeMap::new();
    let mut sizes: BTreeMap<u32, u64> = BTreeMap::new();
    for x in t.iter(&r).unwrap() {
        let (k, v) = x.unwrap();
        let s = kinds.entry(k[0]).or_default();
        s.0 += 1;
        s.1 += (k.len() + v.len()) as u64;
        s.2 = s.2.max(v.len());
        if k[0] == b'R' {
            *sizes.entry((v.len() / 11).next_power_of_two() as u32).or_default() += 1;
        }
    }
    for (k, (n, b, m)) in kinds {
        println!("{:>4} {:>10} entries {:>8} MB  largest value {m} bytes", format!("{:?}", k as char), n, b >> 20);
    }
    println!("R: ranges per output (up to)");
    for (s, n) in sizes {
        println!("  {s:>8}: {n}");
    }
}

/// ordstat <a> <b>: two ord.rocks entry by entry, per table and key kind: only in a, only in b, different value
fn compare(a: &str, b: &str) {
    let ea = kv::Env::open_read_only(Path::new(a)).expect("rocksdb a");
    let eb = kv::Env::open_read_only(Path::new(b)).expect("rocksdb b");
    let (ra, rb) = (ea.read_txn().unwrap(), eb.read_txn().unwrap());
    for name in ["ord", "protocols"] {
        let (Some(ta), Some(tb)) = (ea.open_table(name), eb.open_table(name)) else {
            println!("{name}: missing");
            continue;
        };
        let mut ia = ta.iter(&ra).unwrap().map(|x| x.unwrap()).peekable();
        let mut ib = tb.iter(&rb).unwrap().map(|x| x.unwrap()).peekable();
        let mut d: BTreeMap<u8, [u64; 4]> = BTreeMap::new();
        let mut shown = 0;
        let (mut lo_b, mut hi_a) = (u32::MAX, 0u32);
        loop {
            let o = match (ia.peek(), ib.peek()) {
                (None, None) => break,
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (Some(x), Some(y)) => x.0.cmp(&y.0),
            };
            let (k, slot) = match o {
                std::cmp::Ordering::Less => (ia.next().unwrap().0, 1),
                std::cmp::Ordering::Greater => (ib.next().unwrap().0, 2),
                std::cmp::Ordering::Equal => {
                    let (x, y) = (ia.next().unwrap(), ib.next().unwrap());
                    if x.1 != y.1 && x.0[0] == b'a' {
                        let h = |v: &[u8]| u32::from_be_bytes(v[..4].try_into().unwrap());
                        lo_b = lo_b.min(h(&y.1));
                        hi_a = hi_a.max(h(&x.1));
                    }
                    (x.0, if x.1 == y.1 { 0 } else { 3 })
                }
            };
            d.entry(k[0]).or_default()[slot] += 1;
            if slot != 0 && shown < 10 {
                shown += 1;
                println!("  {name} {} {}", ["", "only a", "only b", "differs"][slot], hex(&k));
            }
        }
        println!("{name}: differing 'a': highest height in a {hi_a}, lowest in b {lo_b}");
        for (k, [same, oa, ob, df]) in d {
            println!("{name} {:?}: same {same}, only a {oa}, only b {ob}, differs {df}", k as char);
        }
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}
