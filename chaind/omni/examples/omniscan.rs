//! Den Omni-Decoder ueber echte Bloecke laufen lassen (nur lesen): Klassen, Typen, Nutzlasten, die nicht lesen.
//!   cargo run --release --example omniscan -- <chain key> <blocks dir> <from> <to>
//! Liest blkpos.dat/blocks.dat von chaind selbst (nur lesend). Absender braucht die ausgegebenen Muenzen (Index):
//! hier nur Klasse und die Class-C-Nutzlast mit ihren Feldern.
use chaind_omni::decode::{class, class_c_payload, Class};
use chaind_omni::payload::interpret;
use std::collections::BTreeMap;
use std::os::unix::fs::FileExt;

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let net = chaind_omni::params::for_chain(&a[1]).expect("Omni-Netz");
    let p = if a[1] == "btctest" { &arcade_chain::params::BITCOIN_TEST4 } else { arcade_chain::params::by_key(&a[1]).expect("chain") };
    let dir = std::path::Path::new(&a[2]);
    let (from, to): (u32, u32) = (a[3].parse().unwrap(), a[4].parse().unwrap());
    let pos = std::fs::File::open(dir.join("blkpos.dat")).unwrap();
    let blocks = std::fs::File::open(dir.join("blocks.dat")).unwrap();
    let (mut ca, mut cb, mut cc, mut bad) = (0u64, 0u64, 0u64, 0u64);
    let mut types: BTreeMap<u16, u64> = BTreeMap::new();
    let mut first: BTreeMap<u16, (u32, String)> = BTreeMap::new();
    for h in from..=to {
        let mut b = [0u8; 12];
        if pos.read_exact_at(&mut b, h as u64 * 12).is_err() {
            break;
        }
        let off = u64::from_le_bytes(b[..8].try_into().unwrap());
        let n = u32::from_le_bytes(b[8..].try_into().unwrap()) as usize;
        if n == 0 {
            break;
        }
        let mut raw = vec![0u8; n];
        blocks.read_exact_at(&mut raw, off).unwrap();
        let blk = arcade_chain::Block::parse_with(&raw, &p.format).unwrap_or_else(|e| panic!("{h}: {e}"));
        for tx in &blk.txs {
            match class(net, tx, h) {
                Some(Class::A) => ca += 1,
                Some(Class::B) => cb += 1,
                Some(Class::C) => {
                    cc += 1;
                    match interpret(net, &class_c_payload(net, tx, h)) {
                        Some(pk) => {
                            *types.entry(pk.tx_type).or_default() += 1;
                            first.entry(pk.tx_type).or_insert((h, tx.txid.to_hex()));
                        }
                        None => {
                            bad += 1;
                            if bad <= 40 {
                                { let pl = class_c_payload(net, tx, h); println!("unreadable payload: block {h} tx {} len {} hex {}", tx.txid.to_hex(), pl.len(), pl.iter().take(48).map(|b| format!("{b:02x}")).collect::<String>()); }
                            }
                        }
                    }
                }
                None => {}
            }
        }
    }
    println!("{} {from}..={to}: class A {ca}, B {cb}, C {cc}, C unreadable {bad}", net.name);
    for (t, n) in &types {
        let (h, id) = &first[t];
        println!("  type {t:5}: {n:8}  (first: block {h} {id})");
    }
}
