//! Ohne Rueckweg (Nutzer 2026-12-06): der Ord-Index traegt einen Block erst mit `lag` Bestaetigungen ein (ltcmain 6).
//! Ein Reorg, der flacher ist als der Abstand, erreicht ihn nie; einer, der tiefer reicht, haelt den Index laut an.
use super::*;

#[test]
fn a_lagged_index_sees_a_block_only_after_its_confirmations_and_a_shallow_reorg_never_reaches_it() {
  for sats in [false, true] {
    let builder = Context::builder().lag(2);
    let context = if sats { builder.arg("--index-sats").build() } else { builder.build() };
    context.mine_blocks(1);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(1, 0, 0, inscription("text/plain;charset=utf-8", "hello").to_witness())],
      ..default()
    });
    let first = InscriptionId { txid, index: 0 };

    // Block 2 traegt den Reveal; der Ord-Index steht bei 0
    context.mine_blocks(1);
    assert!(!context.inscription_exists(first).unwrap());
    // zwei Bestaetigungen spaeter ist er drin
    context.mine_blocks(2);
    assert!(context.inscription_exists(first).unwrap());

    // ein zweiter Reveal in Block 5; Block 5 faellt weg, bevor der Ord-Index ihn sieht (er steht bei 3)
    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(3, 0, 0, inscription("text/plain;charset=utf-8", "again").to_witness())],
      ..default()
    });
    let second = InscriptionId { txid, index: 0 };
    context.mine_blocks(1);
    context.invalidate_tip();
    context.mine_blocks(3);

    assert!(!context.inscription_exists(second).unwrap());
    context.assert_inscription_location(first, SatPoint { outpoint: OutPoint { txid: first.txid, vout: 0 }, offset: 0 }, sats.then_some(50 * COIN_VALUE));
  }
}

#[test]
fn a_reorg_into_blocks_the_ord_index_holds_stops_the_index() {
  let context = Context::builder().build();
  context.mine_blocks(2);
  // die Kette wird kuerzer: Block 2 soll zurueck, der Ord-Index (ohne Abstand) haelt ihn schon
  context.progress.htip.store(1, Ordering::SeqCst);
  context.progress.stored.store(1, Ordering::SeqCst);
  context.progress.wake();
  std::thread::sleep(std::time::Duration::from_millis(500));
  assert_eq!(context.i.indexed(), 2, "der Index darf den Block nicht ohne den Ord-Index zuruecknehmen");
}
