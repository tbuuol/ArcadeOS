//! Sat-Index (Schritt 7, ord --index-sats): ord 0.29.1 src/index.rs list_*/find_*/lost_* (find nur als Testhelfer,
//! Nutzer S2), tests/json_api.rs get_sat_*/get_output (Sat-Ranges), server.rs sat_recursive_endpoints,
//! null_output_receives_lost_sats, inscriptions_can_be_looked_up_by_sat_name; dazu Genesis, Reorg, Schalter.

use super::rpc::{code, txh};
use super::*;
use crate::inscriptions::inscription_id::txid_from_hex;
use serde_json::{json, Value};

/// Der Genesis-Coinbase-Ausgang (ord-litecoin)
fn genesis_outpoint() -> OutPoint {
  OutPoint { txid: txid_from_hex("97ddfbbae6be97fd6cdf3e7ca13232a3afff2353e29badfab7f73011edd4ced9").unwrap(), vout: 0 }
}

fn sats() -> Context {
  Context::builder().arg("--index-sats").build()
}

#[test]
fn list_first_coinbase_transaction() {
  let context = sats();
  assert_eq!(context.list(genesis_outpoint()).unwrap(), &[(0, 50 * COIN_VALUE)]);
}

#[test]
fn list_second_coinbase_transaction() {
  let context = sats();
  let txid = context.mine_blocks(1)[0].txs[0].txid.0;
  assert_eq!(context.list(OutPoint { txid, vout: 0 }).unwrap(), &[(50 * COIN_VALUE, 100 * COIN_VALUE)]);
}

#[test]
fn list_split_ranges_are_tracked_correctly() {
  let context = sats();

  context.mine_blocks(1);
  let split_coinbase_output = TransactionTemplate { inputs: &[(1, 0, 0, Default::default())], outputs: 2, fee: 0, ..default() };
  let txid = context.broadcast_tx(split_coinbase_output);

  context.mine_blocks(1);

  assert_eq!(context.list(OutPoint { txid, vout: 0 }).unwrap(), &[(50 * COIN_VALUE, 75 * COIN_VALUE)]);

  assert_eq!(context.list(OutPoint { txid, vout: 1 }).unwrap(), &[(75 * COIN_VALUE, 100 * COIN_VALUE)]);
}

#[test]
fn list_merge_ranges_are_tracked_correctly() {
  let context = sats();

  context.mine_blocks(2);
  let merge_coinbase_outputs = TransactionTemplate {
    inputs: &[(1, 0, 0, Default::default()), (2, 0, 0, Default::default())],
    fee: 0,
    ..default()
  };

  let txid = context.broadcast_tx(merge_coinbase_outputs);
  context.mine_blocks(1);

  assert_eq!(
    context.list(OutPoint { txid, vout: 0 }).unwrap(),
    &[(50 * COIN_VALUE, 100 * COIN_VALUE), (100 * COIN_VALUE, 150 * COIN_VALUE)],
  );
}

#[test]
fn list_fee_paying_transaction_range() {
  let context = sats();

  context.mine_blocks(1);
  let fee_paying_tx = TransactionTemplate { inputs: &[(1, 0, 0, Default::default())], outputs: 2, fee: 10, ..default() };
  let txid = context.broadcast_tx(fee_paying_tx);
  let coinbase_txid = context.mine_blocks(1)[0].txs[0].txid.0;

  assert_eq!(context.list(OutPoint { txid, vout: 0 }).unwrap(), &[(50 * COIN_VALUE, 7499999995)]);

  assert_eq!(context.list(OutPoint { txid, vout: 1 }).unwrap(), &[(7499999995, 9999999990)]);

  assert_eq!(
    context.list(OutPoint { txid: coinbase_txid, vout: 0 }).unwrap(),
    &[(10000000000, 15000000000), (9999999990, 10000000000)],
  );
}

#[test]
fn list_two_fee_paying_transaction_range() {
  let context = sats();

  context.mine_blocks(2);
  let first_fee_paying_tx = TransactionTemplate { inputs: &[(1, 0, 0, Default::default())], fee: 10, ..default() };
  let second_fee_paying_tx = TransactionTemplate { inputs: &[(2, 0, 0, Default::default())], fee: 10, ..default() };
  context.broadcast_tx(first_fee_paying_tx);
  context.broadcast_tx(second_fee_paying_tx);

  let coinbase_txid = context.mine_blocks(1)[0].txs[0].txid.0;

  assert_eq!(
    context.list(OutPoint { txid: coinbase_txid, vout: 0 }).unwrap(),
    &[(15000000000, 20000000000), (9999999990, 10000000000), (14999999990, 15000000000)],
  );
}

#[test]
fn list_null_output() {
  let context = sats();

  context.mine_blocks(1);
  let no_value_output = TransactionTemplate { inputs: &[(1, 0, 0, Default::default())], fee: 50 * COIN_VALUE, ..default() };
  let txid = context.broadcast_tx(no_value_output);
  context.mine_blocks(1);

  assert_eq!(context.list(OutPoint { txid, vout: 0 }).unwrap(), &[]);
}

#[test]
fn list_null_input() {
  let context = sats();

  context.mine_blocks(1);
  let no_value_output = TransactionTemplate { inputs: &[(1, 0, 0, Default::default())], fee: 50 * COIN_VALUE, ..default() };
  context.broadcast_tx(no_value_output);
  context.mine_blocks(1);

  let no_value_input = TransactionTemplate { inputs: &[(2, 1, 0, Default::default())], fee: 0, ..default() };
  let txid = context.broadcast_tx(no_value_input);
  context.mine_blocks(1);

  assert_eq!(context.list(OutPoint { txid, vout: 0 }).unwrap(), &[]);
}

#[test]
fn list_spent_output() {
  let context = sats();
  context.mine_blocks(1);
  context.broadcast_tx(TransactionTemplate { inputs: &[(1, 0, 0, Default::default())], fee: 0, ..default() });
  context.mine_blocks(1);
  let txid = context.tx(1, 0).txid.0;
  assert_eq!(context.list(OutPoint { txid, vout: 0 }), None);
}

#[test]
fn list_unknown_output() {
  let context = sats();

  assert_eq!(context.list(OutPoint { txid: [0; 32], vout: 0 }), None);
}

#[test]
fn find_first_sat() {
  let context = sats();
  assert_eq!(context.find(Sat(0)).unwrap(), SatPoint { outpoint: genesis_outpoint(), offset: 0 })
}

#[test]
fn find_second_sat() {
  let context = sats();
  assert_eq!(context.find(Sat(1)).unwrap(), SatPoint { outpoint: genesis_outpoint(), offset: 1 })
}

#[test]
fn find_first_sat_of_second_block() {
  let context = sats();
  context.mine_blocks(1);
  let tx = context.tx(1, 0);
  assert_eq!(
    context.find(Sat(50 * COIN_VALUE)).unwrap(),
    SatPoint { outpoint: OutPoint { txid: tx.txid.0, vout: 0 }, offset: 0 }
  )
}

#[test]
fn find_unmined_sat() {
  let context = sats();
  assert_eq!(context.find(Sat(50 * COIN_VALUE)), None);
}

#[test]
fn find_first_sat_spent_in_second_block() {
  let context = sats();
  context.mine_blocks(1);
  let spend_txid = context.broadcast_tx(TransactionTemplate { inputs: &[(1, 0, 0, Default::default())], fee: 0, ..default() });
  context.mine_blocks(1);
  assert_eq!(
    context.find(Sat(50 * COIN_VALUE)).unwrap(),
    SatPoint { outpoint: OutPoint { txid: spend_txid, vout: 0 }, offset: 0 }
  )
}

#[test]
fn lost_sats_are_tracked_correctly() {
  let context = sats();
  assert_eq!(context.statistic(Statistic::LostSats), 0);

  context.mine_blocks(1);
  assert_eq!(context.statistic(Statistic::LostSats), 0);

  context.mine_blocks_with_subsidy(1, 0);
  assert_eq!(context.statistic(Statistic::LostSats), 50 * COIN_VALUE);

  context.mine_blocks_with_subsidy(1, 0);
  assert_eq!(context.statistic(Statistic::LostSats), 100 * COIN_VALUE);

  context.mine_blocks(1);
  assert_eq!(context.statistic(Statistic::LostSats), 100 * COIN_VALUE);
}

#[test]
fn lost_sat_ranges_are_tracked_correctly() {
  let context = sats();

  let null_ranges = || context.list(OutPoint::null()).unwrap_or_default();

  assert!(null_ranges().is_empty());

  context.mine_blocks(1);

  assert!(null_ranges().is_empty());

  context.mine_blocks_with_subsidy(1, 0);

  assert_eq!(null_ranges(), [(100 * COIN_VALUE, 150 * COIN_VALUE)]);

  context.mine_blocks_with_subsidy(1, 0);

  assert_eq!(null_ranges(), [(100 * COIN_VALUE, 150 * COIN_VALUE), (150 * COIN_VALUE, 200 * COIN_VALUE)]);

  context.mine_blocks(1);

  assert_eq!(null_ranges(), [(100 * COIN_VALUE, 150 * COIN_VALUE), (150 * COIN_VALUE, 200 * COIN_VALUE)]);

  context.mine_blocks_with_subsidy(1, 0);

  assert_eq!(
    null_ranges(),
    [(100 * COIN_VALUE, 150 * COIN_VALUE), (150 * COIN_VALUE, 200 * COIN_VALUE), (250 * COIN_VALUE, 300 * COIN_VALUE)]
  );
}

#[test]
fn lost_rare_sats_are_tracked() {
  let context = sats();
  context.mine_blocks_with_subsidy(1, 0);
  context.mine_blocks_with_subsidy(1, 0);

  assert_eq!(
    context.ord.rare_sat_satpoint(Sat(50 * COIN_VALUE)).unwrap().unwrap(),
    SatPoint { outpoint: OutPoint::null(), offset: 0 },
  );

  assert_eq!(
    context.ord.rare_sat_satpoint(Sat(100 * COIN_VALUE)).unwrap().unwrap(),
    SatPoint { outpoint: OutPoint::null(), offset: 50 * COIN_VALUE },
  );
}

// ------------------------------------------------------------------ eigene: Genesis, Zaehler, Reorg, Schalter

/// Genesis (ord liest Block 0 mit): der mythische Sat 0 am Genesis-Coinbase-Ausgang, eine Range, Schalter gesetzt
#[test]
fn genesis_is_indexed_with_sats() {
  let context = sats();
  assert_eq!(context.ord.rare_sat_satpoint(Sat(0)).unwrap().unwrap(), SatPoint { outpoint: genesis_outpoint(), offset: 0 });
  assert_eq!(context.statistic(Statistic::SatRanges), 1);
  assert_eq!(context.statistic(Statistic::IndexSats), 1);
  assert_eq!(context.ord.rare_sat_satpoints().unwrap().len(), 1);

  // ohne Sat-Index: nichts davon
  let context = Context::builder().build();
  assert_eq!(context.ord.rare_sat_satpoint(Sat(0)).unwrap(), None);
  assert_eq!(context.statistic(Statistic::IndexSats), 0);
  assert_eq!(context.list(genesis_outpoint()), None);
}

/// Updater: SatRanges zaehlt jede Subsidy-Range und jede Teilung
#[test]
fn sat_ranges_statistic_counts_subsidies_and_splits() {
  let context = sats();
  context.mine_blocks(1);
  assert_eq!(context.statistic(Statistic::SatRanges), 2);
  context.broadcast_tx(TransactionTemplate { inputs: &[(1, 0, 0, Default::default())], outputs: 2, fee: 10, ..default() });
  context.mine_blocks(1);
  // Subsidy + Teilung im 1. Ausgang + Teilung im 2. Ausgang (Rest = Gebuehr)
  assert_eq!(context.statistic(Statistic::SatRanges), 5);
}

/// Reorg: Sat-Ranges, seltene Sats und Zaehler kommen mit dem Rueckweg zurueck
#[test]
fn reorg_restores_sat_ranges() {
  let context = sats();
  context.mine_blocks(1);
  let coinbase = OutPoint { txid: context.tx(1, 0).txid.0, vout: 0 };
  let txid = context.broadcast_tx(TransactionTemplate { inputs: &[(1, 0, 0, Default::default())], outputs: 2, fee: 10, ..default() });
  context.mine_blocks_with_subsidy(1, 0);
  assert_eq!(context.list(coinbase), None);
  assert_eq!(context.list(OutPoint { txid, vout: 0 }).unwrap(), &[(50 * COIN_VALUE, 7499999995)]);
  assert_eq!(context.ord.rare_sat_satpoint(Sat(50 * COIN_VALUE)).unwrap().unwrap().outpoint, OutPoint { txid, vout: 0 });
  assert!(context.statistic(Statistic::LostSats) > 0);
  assert!(!context.list(OutPoint::null()).unwrap().is_empty());

  context.invalidate_tip();

  assert_eq!(context.list(coinbase).unwrap(), &[(50 * COIN_VALUE, 100 * COIN_VALUE)]);
  assert_eq!(context.list(OutPoint { txid, vout: 0 }), None);
  assert_eq!(context.ord.rare_sat_satpoint(Sat(50 * COIN_VALUE)).unwrap().unwrap().outpoint, coinbase);
  assert_eq!(context.ord.rare_sat_satpoint(Sat(100 * COIN_VALUE)).unwrap(), None);
  assert_eq!(context.statistic(Statistic::LostSats), 0);
  assert_eq!(context.statistic(Statistic::SatRanges), 2);
  assert_eq!(context.list(OutPoint::null()), None);
}

/// Inscription auf einem seltenen Sat: sat, Charms, SAT_TO_SEQUENCE_NUMBER (assert_inscription_location mit Sat)
#[test]
fn inscription_gets_sat_and_sat_charms() {
  let context = sats();
  context.mine_blocks(1);
  let txid = context.broadcast_tx(TransactionTemplate {
    inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
    ..default()
  });
  context.mine_blocks(1);
  let inscription_id = InscriptionId { txid, index: 0 };
  context.assert_inscription_location(inscription_id, SatPoint { outpoint: OutPoint { txid, vout: 0 }, offset: 0 }, Some(50 * COIN_VALUE));
  let entry = context.get_inscription_entry(inscription_id).unwrap().unwrap();
  assert_eq!(entry.sat, Some(Sat(50 * COIN_VALUE)));
  assert!(Charm::Uncommon.is_set(entry.charms));
  assert!(Charm::Coin.is_set(entry.charms));
}

// ------------------------------------------------------------------ RPC (ord_sat, ord_output, ord_sat_*)

/// json_api.rs get_sat_without_sat_index (Zeitstempel geschaetzt, nicht verglichen)
#[test]
fn get_sat_without_sat_index() {
  let context = Context::builder().build();
  let mut v = context.ok("ord_sat", json!(["8399999990759999"]));
  v["timestamp"] = json!(0);
  assert_eq!(
    v,
    json!({
      "address": null,
      "number": 8399999990759999u64,
      "decimal": "27719999.0",
      "degree": "10°839999′2015″0‴",
      "name": "a",
      "block": 27719999,
      "cycle": 10,
      "epoch": 32,
      "period": 13749,
      "offset": 0,
      "rarity": "uncommon",
      "percentile": "100%",
      "satpoint": null,
      "timestamp": 0,
      "inscriptions": [],
      "charms": ["uncommon"],
    })
  );
}

/// json_api.rs get_sat_with_inscription_and_sat_index (Inscription per broadcast_tx statt Wallet)
#[test]
fn get_sat_with_inscription_and_sat_index() {
  let context = sats();
  context.mine_blocks(1);
  let reveal = context.broadcast_tx(TransactionTemplate {
    inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
    ..default()
  });
  context.mine_blocks(1);
  let inscription_id = InscriptionId { txid: reveal, index: 0 };

  let mut v = context.ok("ord_sat", json!([50 * COIN_VALUE]));
  assert_eq!(v["address"], json!(context.addr(&reveal, 0)));
  v["address"] = Value::Null;
  assert_eq!(
    v,
    json!({
      "address": null,
      "number": 50 * COIN_VALUE,
      "decimal": "1.0",
      "degree": "0°1′1″0‴",
      "name": "bgmbpulndxfd",
      "block": 1,
      "cycle": 0,
      "epoch": 0,
      "period": 0,
      "offset": 0,
      "rarity": "uncommon",
      "percentile": "0.00005952380958928572%",
      "satpoint": format!("{}:0:0", txh(&reveal)),
      "timestamp": 1,
      "inscriptions": [inscription_id.to_string()],
      "charms": ["coin", "uncommon"],
    })
  );

  // server.rs sat_number/sat_decimal/sat_degree/sat_name: dieselbe Sat-Seite fuer jede Schreibweise
  for q in [json!(0), json!("0.0"), json!("0°0′0″0‴"), json!("bgmbqkqiqsxl")] {
    let v = context.ok("ord_sat", json!([q]));
    assert_eq!(v["number"], 0);
    assert_eq!(v["rarity"], "mythic");
    assert_eq!(v["satpoint"], json!(format!("{}:0", rpc_outpoint(&genesis_outpoint()))));
    assert_eq!(v["timestamp"], 1317972665);
  }
  // server.rs sat_out_of_range: 400
  assert_eq!(code(context.q("ord_sat", json!(["8399999990760000"]))), -8);
}

fn rpc_outpoint(o: &OutPoint) -> String {
  format!("{}:{}", txh(&o.txid), o.vout)
}

/// json_api.rs get_sat_with_inscription_on_common_sat_and_more_inscriptions (Satpoint aus der ersten Inscription)
#[test]
fn get_sat_with_inscription_on_common_sat() {
  let context = sats();
  context.mine_blocks(1);
  // ein gewoehnlicher Sat: Offset 1 im Coinbase-Ausgang von Block 1 (Pointer wie ord's --satpoint)
  let reveal = context.broadcast_tx(TransactionTemplate {
    inputs: &[(1, 0, 0, envelope(&[b"ord", &[1], b"text/plain", &[2], &[1], &[], b"FOO"]))],
    ..default()
  });
  context.mine_blocks(1);
  let v = context.ok("ord_sat", json!([50 * COIN_VALUE + 1]));
  assert_eq!(v["rarity"], "common");
  assert_eq!(v["offset"], 1);
  assert_eq!(v["inscriptions"], json!([InscriptionId { txid: reveal, index: 0 }.to_string()]));
  assert_eq!(v["satpoint"], json!(format!("{}:0:1", txh(&reveal))));
}

/// json_api.rs get_output (mit Sat-Index: sat_ranges) und server.rs output_with_sat_index / null_output_receives_lost_sats
#[test]
fn get_output_with_sat_ranges() {
  let context = sats();
  // Genesis-Coinbase: eine Range ab dem mythischen Sat
  let v = context.ok("ord_output", json!([rpc_outpoint(&genesis_outpoint())]));
  assert_eq!(v["value"], 50 * COIN_VALUE);
  assert_eq!(v["sat_ranges"], json!([[0, 50 * COIN_VALUE]]));

  context.mine_blocks(3);
  let txid = context.broadcast_tx(TransactionTemplate {
    inputs: &[(1, 0, 0, Default::default()), (2, 0, 0, Default::default()), (3, 0, 0, Default::default())],
    fee: 0,
    ..default()
  });
  context.mine_blocks(1);
  let v = context.ok("ord_output", json!([format!("{}:0", txh(&txid))]));
  assert_eq!(v["sat_ranges"], json!([[5000000000u64, 10000000000u64], [10000000000u64, 15000000000u64], [15000000000u64, 20000000000u64]]));
  assert_eq!(v["value"], 3 * 50 * COIN_VALUE);
  assert_eq!(v["spent"], false);

  // ohne Sat-Index: null
  let plain = Context::builder().build();
  let v = plain.ok("ord_output", json!([rpc_outpoint(&genesis_outpoint())]));
  assert_eq!(v["sat_ranges"], Value::Null);
}

#[test]
fn null_output_receives_lost_sats() {
  let context = sats();
  context.mine_blocks_with_subsidy(1, 0);
  let v = context.ok("ord_output", json!([format!("{}:4294967295", "00".repeat(32))]));
  assert_eq!(v["value"], 5000000000u64);
  assert_eq!(v["confirmations"], 0);
  assert_eq!(v["spent"], false);
  assert_eq!(v["sat_ranges"], json!([[5000000000u64, 10000000000u64]]));
  // ord /sat: der Satpoint liegt im Lost-Ausgang, get_transaction(000..) findet nichts -> 500 "could not get
  // transaction for sat" (wie ord)
  assert_eq!(context.ord.rare_sat_satpoint(Sat(5000000000)).unwrap().unwrap(), SatPoint { outpoint: OutPoint::null(), offset: 0 });
  assert_eq!(code(context.q("ord_sat", json!([5000000000u64]))), -32603);
}

/// server.rs sat_recursive_endpoints (ohne die Cache-Kopfzeilen und /content) und
/// sat_recursive_endpoints_without_sat_index_return_404
#[test]
fn sat_recursive_endpoints() {
  let context = sats();

  assert_eq!(context.ok("ord_sat_inscriptions", json!([5000000000u64])), json!({"ids": [], "page": 0, "more": false}));
  assert_eq!(context.ok("ord_sat_at", json!([5000000000u64, 0])), json!({"id": null}));

  context.mine_blocks(1);

  let txid = context.broadcast_tx(TransactionTemplate {
    inputs: &[(1, 0, 0, inscription("text/plain", "foo").to_witness())],
    ..default()
  });

  context.mine_blocks(1);

  let mut ids = vec![InscriptionId { txid, index: 0 }];

  for i in 1..111 {
    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(i + 1, 1, 0, inscription("text/plain", "foo").to_witness())],
      ..default()
    });

    context.mine_blocks(1);

    ids.push(InscriptionId { txid, index: 0 });
  }

  let paginated_response = context.ok("ord_sat_inscriptions", json!([5000000000u64]));
  let equivalent_paginated_response = context.ok("ord_sat_inscriptions", json!([5000000000u64, 0]));

  assert_eq!(paginated_response["ids"].as_array().unwrap().len(), 100);
  assert_eq!(paginated_response["more"], true);
  assert_eq!(paginated_response["page"], 0);
  assert_eq!(paginated_response, equivalent_paginated_response);

  let paginated_response = context.ok("ord_sat_inscriptions", json!([5000000000u64, 1]));

  assert_eq!(paginated_response["ids"].as_array().unwrap().len(), 11);
  assert_eq!(paginated_response["more"], false);
  assert_eq!(paginated_response["page"], 1);

  let at = |i: i64| context.ok("ord_sat_at", json!([5000000000u64, i]))["id"].clone();
  assert_eq!(at(0), json!(ids[0].to_string()));
  assert_eq!(at(-111), json!(ids[0].to_string()));
  assert_eq!(at(110), json!(ids[110].to_string()));
  assert_eq!(at(-1), json!(ids[110].to_string()));
  assert_eq!(at(111), Value::Null);

  // server.rs inscriptions_can_be_looked_up_by_sat_name: die erste Inscription auf dem Sat
  let v = context.ok("ord_inscription", json!([Sat(5000000000).name()]));
  assert_eq!(v["id"], json!(ids[0].to_string()));
  assert_eq!(v["sat"], 5000000000u64);
  // inscriptions_can_be_looked_up_by_sat_name_with_letter_i: keine Inscription
  assert_eq!(context.ok("ord_inscription", json!(["i"])), Value::Null);

  // ohne Sat-Index: 404
  let plain = Context::builder().build();
  plain.mine_blocks(1);
  assert_eq!(code(plain.q("ord_sat_inscriptions", json!([5000000000u64]))), -5);
  assert_eq!(code(plain.q("ord_sat_at", json!([5000000000u64, 1]))), -5);
  // looking_up_inscription_by_sat_requires_sat_index
  assert_eq!(code(plain.q("ord_inscription", json!(["abcd"]))), -5);
}

/// ord_status meldet den Sat-Index
#[test]
fn status_reports_sat_index() {
  assert_eq!(sats().ok("ord_status", json!([]))["sat_index"], true);
  assert_eq!(Context::builder().build().ok("ord_status", json!([]))["sat_index"], false);
}

/// server.rs rare_with_sat_index / rare_without_sat_index (seitenweise statt Text, Nutzer 2026-12-06)
#[test]
fn rare() {
  let context = sats();
  let genesis = format!("{}:0", rpc_outpoint(&genesis_outpoint()));
  assert_eq!(
    context.ok("ord_rare", json!([])),
    json!({"rare": [{"sat": 0, "satpoint": genesis}], "more": false, "next": null})
  );
  assert_eq!(Context::builder().build().ok("ord_rare", json!([])), json!({"rare": [], "more": false, "next": null}));

  // Seiten: 1002 Bloecke -> 1003 seltene Sats (Genesis + je Block der erste Sat), 1000 + 3
  context.mine_blocks(1002);
  let first = context.ok("ord_rare", json!([]));
  assert_eq!(first["rare"].as_array().unwrap().len(), 1000);
  assert_eq!(first["more"], true);
  assert_eq!(first["next"], 999 * 50 * COIN_VALUE);
  let second = context.ok("ord_rare", json!([first["next"].clone()]));
  let rows = second["rare"].as_array().unwrap();
  assert_eq!(rows.iter().map(|r| r["sat"].as_u64().unwrap()).collect::<Vec<_>>(), [1000, 1001, 1002].map(|h| h * 50 * COIN_VALUE));
  assert_eq!(second["more"], false);
  assert_eq!(second["next"], Value::Null);
  assert_eq!(rows[2]["satpoint"], json!(format!("{}:0:0", txh(&context.tx(1002, 0).txid.0))));
  // Sat-Schreibweisen wie ord_sat, Unsinn = Parameterfehler
  assert_eq!(context.ok("ord_rare", json!(["999.0"]))["rare"][0]["sat"], 1000 * 50 * COIN_VALUE);
  assert_eq!(code(context.q("ord_rare", json!(["x!"]))), -8);
}
