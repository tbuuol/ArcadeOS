//! ord-litecoin src/core_compat.rs (decode_block mit MWEB): derselbe Block aus tests/data, zerlegt von chaind's
//! Block::parse_with. Erwartet wie dort: 3 transparente Transaktionen, die HogEx (Tx 2) mit txid e07612bb...; ein
//! abgeschnittener Block wird abgelehnt.
use arcade_chain::params::LITECOIN_MAIN;
use arcade_chain::Block;

fn raw(hex: &str) -> Vec<u8> {
  (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap()).collect()
}

#[test]
fn mweb_block_parses_like_ord_litecoin() {
  let b = Block::parse_with(&raw(include_str!("data/litecoin-mweb-block.hex").trim()), &LITECOIN_MAIN.format).unwrap();
  assert_eq!(b.id.to_hex(), "1c2cd34bc199c7061cb9bb975f8a15ad8b4696def85c958cd9e6e2ce36d594de");
  assert_eq!(b.txs.len(), 3);
  assert_eq!(b.txs[2].txid.to_hex(), "e07612bbecf4ea5ec7e2c94965cdec8a79abd4684089d32d3462596fc3023652");
  assert!(b.txs[2].hogex && !b.txs[0].hogex && !b.txs[1].hogex);
  assert_eq!(b.header.merkle_root, b.computed_merkle_root());
}

#[test]
fn truncated_mweb_block_is_rejected() {
  assert!(Block::parse_with(&raw(&include_str!("data/litecoin-mweb-block.hex")[..150]), &LITECOIN_MAIN.format).is_err());
}

/// MWEB ist nicht im Ord-Index (Nutzer 2026-12-06): die HogEx wird uebergangen. Der Peg-in-Ausgang behaelt seine Sats,
/// die HogEx-Ausgaenge gibt es nicht; ein Peg-out hat unbekannte Sats (sie verschieben die bekannten nicht), und die
/// MWEB-Gebuehr, die die Coinbase mit einfordert, ist unbekannt statt ein Fehler.
#[test]
fn the_hogex_is_skipped_and_mweb_sats_are_unknown() {
  use super::super::entry::{key, sat_range_load};
  use super::super::store::Store;
  use super::super::updater::index_block;
  use super::{raw_tx, OutPoint, REGTEST};
  use crate::sat::COIN_VALUE;
  use crate::script::Witness;
  use chaind_core::mempool::Coin;

  let dir = std::env::temp_dir().join(format!("chaind-ord-hogex-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(&dir).unwrap();
  let env = unsafe { heed::EnvOpenOptions::new().map_size(1 << 30).max_dbs(4).open(&dir) }.unwrap();
  let mut w = env.write_txn().unwrap();
  let s = Store::open(&env, &mut w).unwrap();
  let block = |txs: Vec<arcade_chain::Tx>| Block {
    id: arcade_chain::Hash256::ZERO,
    header: arcade_chain::Header::parse(&[0u8; 80]),
    auxpow: None,
    txs,
    sig: None,
    extra: Vec::new(),
  };
  let cb = |h: u8, value: u64| raw_tx(&[([0; 32], u32::MAX, vec![1, h], Witness::new())], &[(value, vec![0x51, h])]);
  let coin = |value: u64, pegout: bool| Coin { value, height: 1, coinbase: false, pegout, script: vec![0x51] };
  let ranges = |w: &heed::RwTxn, o: OutPoint| -> Option<Vec<(u64, u64)>> {
    s.get(w, &key::sat_ranges(&o)).unwrap().map(|v| v.chunks_exact(11).map(|c| sat_range_load(c.try_into().unwrap())).collect())
  };
  let known = |r: Vec<(u64, u64)>| -> Vec<(u64, u64)> { r.into_iter().filter(|(s, _)| !super::super::entry::is_unknown_sat(*s)).collect() };
  let fifty = 50 * COIN_VALUE;

  // Block 1: Coinbase C1
  let c1 = cb(1, fifty);
  index_block(&s, &mut w, REGTEST, true, None, &block(vec![c1.clone()]), 1, &[vec![]]).unwrap();
  let c1_ranges = ranges(&w, OutPoint { txid: c1.txid.0, vout: 0 }).unwrap();

  // Block 2: T schickt C1 an einen Peg-in-Ausgang P; die HogEx nimmt P und gibt HogAddr 30 + Peg-out 19 (1 LTC
  // MWEB-Gebuehr); die Coinbase fordert 50 + 1
  let t = raw_tx(&[(c1.txid.0, 0, vec![], Witness::new())], &[(fifty, vec![0x52])]);
  let mut hogex = raw_tx(&[(t.txid.0, 0, vec![], Witness::new())], &[(30 * COIN_VALUE, vec![0x53]), (19 * COIN_VALUE, vec![0x54])]);
  hogex.hogex = true;
  let c2 = cb(2, fifty + COIN_VALUE);
  let b2 = block(vec![c2.clone(), t.clone(), hogex.clone()]);
  index_block(&s, &mut w, REGTEST, true, None, &b2, 2, &[vec![], vec![coin(fifty, false)], vec![coin(fifty, false)]]).unwrap();
  // P behaelt die Sats von C1, die HogEx-Ausgaenge gibt es nicht
  assert_eq!(ranges(&w, OutPoint { txid: t.txid.0, vout: 0 }).unwrap(), c1_ranges);
  assert_eq!(ranges(&w, OutPoint { txid: hogex.txid.0, vout: 0 }), None);
  assert_eq!(ranges(&w, OutPoint { txid: hogex.txid.0, vout: 1 }), None);
  // die Coinbase: ihre eigene Subsidy bekannt, die MWEB-Gebuehr unbekannt; nichts verloren
  let c2_all = ranges(&w, OutPoint { txid: c2.txid.0, vout: 0 }).unwrap();
  let c2_known = known(c2_all.clone());
  assert_eq!(c2_known.iter().map(|(a, b)| b - a).sum::<u64>(), fifty);
  assert_eq!(c2_all.iter().map(|(a, b)| b - a).sum::<u64>(), fifty + COIN_VALUE);

  // Block 3: U gibt den Peg-out (19, unbekannt) und C2 (51) aus: X1 19, X2 51 -- X1 bekommt nur Unbekanntes, X2 genau
  // die Sats von C2 (die unbekannten verschieben sie nicht)
  let u = raw_tx(
    &[(hogex.txid.0, 1, vec![], Witness::new()), (c2.txid.0, 0, vec![], Witness::new())],
    &[(19 * COIN_VALUE, vec![0x55]), (fifty + COIN_VALUE, vec![0x56])],
  );
  let c3 = cb(3, fifty);
  index_block(&s, &mut w, REGTEST, true, None, &block(vec![c3, u.clone()]), 3, &[vec![], vec![coin(19 * COIN_VALUE, true), coin(fifty + COIN_VALUE, false)]]).unwrap();
  assert_eq!(known(ranges(&w, OutPoint { txid: u.txid.0, vout: 0 }).unwrap()), vec![]);
  assert_eq!(ranges(&w, OutPoint { txid: u.txid.0, vout: 1 }).unwrap(), c2_all);

  // ohne Peg-out-Merkmal bleibt ein fehlender Ausgang ein Fehler
  let v = raw_tx(&[(hogex.txid.0, 0, vec![], Witness::new())], &[(30 * COIN_VALUE, vec![0x57])]);
  assert!(index_block(&s, &mut w, REGTEST, true, None, &block(vec![cb(4, fifty), v]), 4, &[vec![], vec![coin(30 * COIN_VALUE, false)]]).is_err());
  drop(w);
  let _ = env.prepare_for_closing();
  let _ = std::fs::remove_dir_all(&dir);
}
