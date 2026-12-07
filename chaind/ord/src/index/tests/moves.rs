//! Bewegungs-Protokoll `V` (Nutzer 2026-12-07 "alle Bewegungen"): jede Entstehung und Bewegung einer Inscription,
//! in ord-Reihenfolge, als Verweis.
use super::*;
use crate::index::entry::{Move, MoveKind};

fn moves(context: &Context, height: u32) -> Vec<Move> {
  let (env, store) = context.ord.db().unwrap();
  let r = env.read_txn().unwrap();
  let mut pre = vec![b'V'];
  pre.extend_from_slice(&height.to_be_bytes());
  store.prefix(&r, &pre).unwrap().into_iter().map(|(_, v)| Move::load(&v).unwrap()).collect()
}

#[test]
fn every_creation_and_move_of_an_inscription_is_logged_in_order() {
  let context = Context::builder().build();
  context.mine_blocks(1);

  // Block 2: Entstehung in Tx 1, Ausgang 0
  let txid = context.broadcast_tx(TransactionTemplate {
    inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
    ..default()
  });
  let id = InscriptionId { txid, index: 0 };
  context.mine_blocks(1);
  let seq = context.get_inscription_entry(id).unwrap().unwrap().sequence_number;
  assert_eq!(moves(&context, 2), [Move { seq, pos: 1, kind: MoveKind::Created, vout: 0, offset: 0 }]);

  // Block 3: weitergegeben (Tx 1), dann landet sie im zweiten Ausgang
  context.broadcast_tx(TransactionTemplate {
    inputs: &[(2, 0, 0, Default::default()), (2, 1, 0, Default::default())],
    outputs: 2,
    ..default()
  });
  context.mine_blocks(1);
  let at = context.get_inscription_satpoint_by_id(id).unwrap().unwrap();
  assert_eq!(moves(&context, 3), [Move { seq, pos: 1, kind: MoveKind::Moved, vout: at.outpoint.vout, offset: at.offset }]);

  // Block 4: als Gebuehr ausgegeben (Tx 1), dann landet sie in der Coinbase (Tx 0, die ord zuletzt liest)
  context.broadcast_tx(TransactionTemplate {
    inputs: &[(3, 1, at.outpoint.vout as usize, Default::default())],
    fee: 50 * COIN_VALUE,
    outputs: 0,
    ..default()
  });
  context.mine_blocks(1);
  let landed = context.get_inscription_satpoint_by_id(id).unwrap().unwrap();
  assert_eq!(
    moves(&context, 4),
    [
      Move { seq, pos: 1, kind: MoveKind::Fee, vout: crate::index::entry::VOUT_NULL, offset: 0 },
      Move { seq, pos: 0, kind: MoveKind::Moved, vout: landed.outpoint.vout, offset: landed.offset },
    ]
  );
}

#[test]
fn a_move_round_trips() {
  let m = Move { seq: 7, pos: 3, kind: MoveKind::Fee, vout: crate::index::entry::VOUT_UNBOUND, offset: 1 << 40 };
  assert_eq!(Move::load(&m.store()), Some(m));
  assert_eq!(Move::load(&[0; 20]), None);
}
