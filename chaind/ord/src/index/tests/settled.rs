//! Plan Schritt 10.2 (wie ord's Savepoints nur nahe der Spitze, arcade-v1's settled height): Bloecke, die mehr als 300
//! unter den Koepfen liegen, schreiben keinen Rueckweg, nur eine Marke je Block. Die Tabellen sind danach genau dieselben
//! wie mit Rueckweg; nahe der Spitze bleibt der volle Rueckweg, und ein Reorg in einen gesetzten Block scheitert laut.
use super::*;
use chaind_core::sink::BlockSink;

fn rows(c: &Context, undo: bool) -> Vec<(Vec<u8>, Vec<u8>)> {
  let (env, store) = c.ord.db().unwrap();
  let r = env.read_txn().unwrap();
  if undo {
    store.undo_entries(&r)
  } else {
    store.kv_entries(&r)
  }
}

fn is_marker((k, v): &(Vec<u8>, Vec<u8>)) -> bool {
  k.len() == 8 && k[4..] == u32::MAX.to_be_bytes() && v.is_empty()
}

/// Inscription, Weitergabe, Gebuehr, verlorene Sats: ueber Sat-Index und Inscriptions-Tabellen
fn scenario(c: &Context) {
  c.mine_blocks(1);
  let txid = c.broadcast_tx(TransactionTemplate {
    inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
    fee: 10,
    ..default()
  });
  c.mine_blocks(1);
  c.broadcast_tx(TransactionTemplate { inputs: &[(2, 1, 0, Default::default())], outputs: 2, fee: 10, ..default() });
  c.mine_blocks_with_subsidy(1, 0);
  c.mine_blocks(2);
  assert!(c.inscription_exists(InscriptionId { txid, index: 0 }).unwrap());
}

#[test]
fn settled_blocks_write_no_undo_and_the_same_tables() {
  let normal = Context::builder().arg("--index-sats").build();
  scenario(&normal);
  let settled = Context::builder().arg("--index-sats").build();
  settled.ahead.set(400);
  scenario(&settled);

  assert_eq!(rows(&normal, false), rows(&settled, false));
  let undo = rows(&normal, true);
  assert!(undo.iter().any(|x| !is_marker(x)));
  let undo = rows(&settled, true);
  assert!(!undo.is_empty() && undo.iter().all(is_marker), "{undo:?}");
}

#[test]
fn near_the_tip_the_undo_stays_and_a_reorg_into_a_settled_block_fails_loudly() {
  let c = Context::builder().arg("--index-sats").build();
  c.ahead.set(400);
  scenario(&c);
  let settled_tip = c.height() as u32;
  // the headers come down to the index: new blocks are near the tip again and keep their undo
  c.ahead.set(0);
  c.mine_blocks(1);
  let before = rows(&c, false);
  c.mine_blocks(1);
  c.invalidate_tip();
  assert_eq!(rows(&c, false), before);
  // a settled block cannot be taken back: an error, never a silent nothing
  let (env, _) = c.ord.db().unwrap();
  let mut w = env.write_txn().unwrap();
  let err = BlockSink::disconnect(&*c.ord, &mut w, settled_tip).unwrap_err();
  assert!(err.contains("ohne Rueckweg"), "{err}");
}
