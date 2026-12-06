//! Adress-Index (Schritt 8, ord --index-addresses; Daten: die addr-Tabelle von chaind, A1): ord 0.29.1
//! src/index.rs output_addresses_are_updated, tests/server.rs address_page_* (JSON statt HTML),
//! tests/json_api.rs outputs_address (ord's Wallet ersetzt durch broadcast_to), dazu Seiten (A2) und Fehler.

use super::rpc::{code, txh};
use super::*;
use crate::runes::{Etching, Rune};
use serde_json::{json, Value};

const RUNE: u128 = 99246114928149462;

fn addresses() -> Context {
  Context::builder().arg("--index-runes").arg("--index-addresses").build()
}

fn address_of(script: &[u8]) -> String {
  chaind_core::addr::address_of(test_params(), script).unwrap().1
}

fn op(txid: &Txid, vout: u32) -> String {
  format!("{}:{vout}", txh(txid))
}

/// Eine Rune mit Vorrat 1000 (Symbol ¢) auf Ausgang 0 der Etching-Tx: (Block, Tx) des Ausgangs
fn etch(context: &Context, rune: u128) -> (usize, usize) {
  let (_, id) = context.etch(
    Runestone {
      etching: Some(Etching { rune: Some(Rune(rune)), premine: Some(1000), symbol: Some('¢'), ..default() }),
      ..default()
    },
    1,
  );
  (usize::try_from(id.block).unwrap(), 1)
}

/// index.rs output_addresses_are_updated (die beiden Ausgaenge gehen an dieselbe Adresse wie bei mockcore)
#[test]
fn output_addresses_are_updated() {
  let context = Context::builder().arg("--index-addresses").arg("--index-sats").build();

  context.mine_blocks(2);

  let first = context.script(false);
  let txid = context.broadcast_to(
    &[(1, 0, 0, Witness::new()), (2, 0, 0, Witness::new())],
    &[(50 * COIN_VALUE, first.clone()), (50 * COIN_VALUE, first.clone())],
  );

  context.mine_blocks(1);

  let first_address = address_of(&first);
  assert_eq!(context.ok("ord_address", json!([first_address]))["outputs"], json!([op(&txid, 0), op(&txid, 1)]));

  let second = context.script(true);
  let second_txid = context.broadcast_to(&[(3, 1, 0, Witness::new())], &[(50 * COIN_VALUE, second.clone())]);

  context.mine_blocks(1);

  assert_eq!(context.ok("ord_address", json!([first_address]))["outputs"], json!([op(&txid, 1)]));
  assert_eq!(context.ok("ord_address", json!([address_of(&second)]))["outputs"], json!([op(&second_txid, 0)]));
}

/// server.rs address_page_shows_outputs_and_sat_balance
#[test]
fn address_shows_outputs_and_sat_balance() {
  let context = addresses();
  context.mine_blocks(1);
  let script = context.script(false);
  let txid = context.broadcast_to(&[(1, 0, 0, Witness::new())], &[(2 * COIN_VALUE, script.clone()), (48 * COIN_VALUE, context.script(false))]);
  context.mine_blocks(1);

  assert_eq!(
    context.ok("ord_address", json!([address_of(&script)])),
    json!({"outputs": [op(&txid, 0)], "inscriptions": [], "sat_balance": 200000000, "runes_balances": []})
  );
}

/// server.rs address_page_shows_single_rune / _multiple_runes / _aggregated_runes_balance
#[test]
fn address_shows_runes() {
  let context = addresses();
  let script = context.script(false);
  let a = etch(&context, RUNE);
  let b = etch(&context, RUNE + 1);
  // jede Rune ganz an die Adresse (nicht zugeteilt -> erster Ausgang)
  for from in [a, b] {
    context.broadcast_to(&[(from.0, from.1, 0, Witness::new())], &[(10000, script.clone())]);
    context.mine_blocks(1);
  }
  let v = context.ok("ord_address", json!([address_of(&script)]));
  let name = |r: u128| Rune(r).to_string();
  assert_eq!(v["runes_balances"], json!([[name(RUNE), "1000", "¢"], [name(RUNE + 1), "1000", "¢"]]));
  assert_eq!(v["outputs"].as_array().unwrap().len(), 2);

  // zusammengefasst (address_page_shows_aggregated_runes_balance): 250 + Rest 750 auf zwei Ausgaenge derselben Adresse
  let context = addresses();
  let script = context.script(false);
  let a = etch(&context, RUNE);
  let id = crate::runes::RuneId { block: a.0 as u64, tx: 1 };
  let runestone = Runestone { edicts: vec![crate::runes::Edict { id, amount: 250, output: 1 }], ..default() };
  context.broadcast_to(
    &[(a.0, a.1, 0, Witness::new())],
    &[(5000, script.clone()), (5000, script.clone()), (0, runestone.encipher().into_bytes())],
  );
  context.mine_blocks(1);
  let v = context.ok("ord_address", json!([address_of(&script)]));
  assert_eq!(v["outputs"].as_array().unwrap().len(), 2);
  assert_eq!(v["runes_balances"], json!([[name(RUNE), "1000", "¢"]]));
}

/// server.rs address_page_shows_aggregated_inscriptions
#[test]
fn address_shows_aggregated_inscriptions() {
  let context = addresses();
  context.mine_blocks(2);
  let script = context.script(false);
  let mut ids = Vec::new();
  for h in [1, 2] {
    let txid = context.broadcast_to(
      &[(h, 0, 0, inscription("text/plain", "foo").to_witness())],
      &[(50 * COIN_VALUE, script.clone())],
    );
    context.mine_blocks(1);
    ids.push(InscriptionId { txid, index: 0 });
  }
  let v = context.ok("ord_address", json!([address_of(&script)]));
  let mut expected: Vec<_> = ids.iter().map(|id| (id.txid, id.to_string())).collect();
  expected.sort();
  assert_eq!(v["inscriptions"], json!(expected.into_iter().map(|(_, s)| s).collect::<Vec<_>>()));
  assert_eq!(v["sat_balance"], 100 * COIN_VALUE);
}

/// json_api.rs outputs_address: cardinal / runic / inscribed / any
#[test]
fn outputs_address() {
  let context = addresses();
  let script = context.script(false);
  let address = address_of(&script);

  context.mine_blocks(1);
  let reveal = context.broadcast_to(&[(1, 0, 0, inscription("text/plain", "foo").to_witness())], &[(50 * COIN_VALUE, context.script(false))]);
  context.mine_blocks(1);
  let inscription_send = context.broadcast_to(&[(2, 1, 0, Witness::new())], &[(9901, script.clone()), (50 * COIN_VALUE - 9901, context.script(false))]);
  context.mine_blocks(1);

  let a = etch(&context, RUNE);
  let rune_send = context.broadcast_to(&[(a.0, a.1, 0, Witness::new())], &[(10000, script.clone())]);
  context.mine_blocks(1);

  let h = context.height() as usize;
  let cardinal_send = context.broadcast_to(&[(h, 0, 0, Witness::new())], &[(2 * COIN_VALUE, script.clone()), (48 * COIN_VALUE, context.script(false))]);
  context.mine_blocks(6);

  let outputs = |ty: Option<&str>| {
    let v = context.ok("ord_outputs_address", json!([address, ty]));
    assert_eq!(v["more"], false);
    assert_eq!(v["next"], Value::Null);
    v["outputs"].as_array().unwrap().clone()
  };

  let cardinals = outputs(Some("cardinal"));
  assert_eq!(cardinals.len(), 1);
  assert_eq!(cardinals[0], context.ok("ord_output", json!([op(&cardinal_send, 0)])));
  assert_eq!(cardinals[0]["value"], 2 * COIN_VALUE);
  assert_eq!(cardinals[0]["confirmations"], 6);
  assert_eq!(cardinals[0]["inscriptions"], json!([]));
  assert_eq!(cardinals[0]["runes"], json!({}));
  assert_eq!(cardinals[0]["address"], json!(address));

  let runic = outputs(Some("runic"));
  assert_eq!(runic.len(), 1);
  assert_eq!(runic[0]["outpoint"], json!(op(&rune_send, 0)));
  assert_eq!(runic[0]["runes"][Rune(RUNE).to_string()], json!({"amount": 1000, "divisibility": 0, "symbol": "¢"}));

  let inscribed = outputs(Some("inscribed"));
  assert_eq!(inscribed.len(), 1);
  assert_eq!(inscribed[0]["outpoint"], json!(op(&inscription_send, 0)));
  assert_eq!(inscribed[0]["inscriptions"], json!([InscriptionId { txid: reveal, index: 0 }.to_string()]));
  assert_eq!(inscribed[0]["value"], 9901);

  let any = outputs(Some("any"));
  assert_eq!(any.len(), 3);
  assert_eq!(any, outputs(None));
}

/// A2: seitenweise zu 1000, in ord's Reihenfolge (txid, vout als LE-Bytes)
#[test]
fn outputs_address_pages() {
  let context = addresses();
  context.mine_blocks(1);
  let script = context.script(false);
  let n = 1003;
  let txid = context.broadcast_to(&[(1, 0, 0, Witness::new())], &vec![(1000, script.clone()); n]);
  context.mine_blocks(1);
  let address = address_of(&script);

  let mut order: Vec<u32> = (0..n as u32).collect();
  order.sort_by_key(|v| v.to_le_bytes());

  let first = context.ok("ord_outputs_address", json!([address]));
  let rows = first["outputs"].as_array().unwrap();
  assert_eq!(rows.len(), 1000);
  assert_eq!(first["more"], true);
  assert_eq!(first["next"], json!(op(&txid, order[999])));
  assert_eq!(rows[0]["outpoint"], json!(op(&txid, order[0])));

  let second = context.ok("ord_outputs_address", json!([address, null, first["next"].clone()]));
  let rows = second["outputs"].as_array().unwrap();
  assert_eq!(rows.iter().map(|r| r["outpoint"].clone()).collect::<Vec<_>>(), order[1000..].iter().map(|v| json!(op(&txid, *v))).collect::<Vec<_>>());
  assert_eq!(second["more"], false);

  // ord_address: alles, nach (txid, vout)
  let v = context.ok("ord_address", json!([address]));
  assert_eq!(v["outputs"].as_array().unwrap().len(), n);
  assert_eq!(v["outputs"][2], json!(op(&txid, 2)));
  assert_eq!(v["sat_balance"], 1000 * n as u64);
}

/// Fehler: ohne Index 404, fremdes Netz/Unsinn 400, unbekannter Typ 400, Typ ohne Runen-Index 400; Status
#[test]
fn address_errors_and_status() {
  let plain = Context::builder().build();
  let address = address_of(&plain.script(false));
  assert_eq!(plain.q("ord_address", json!([address])).unwrap_err(), (-5, "this server has no address index".to_string()));
  assert_eq!(code(plain.q("ord_outputs_address", json!([address]))), -5);
  assert_eq!(plain.ok("ord_status", json!([]))["address_index"], false);

  let context = addresses();
  assert_eq!(context.ok("ord_status", json!([]))["address_index"], true);
  // eine Mainnet-Adresse auf Regtest
  assert_eq!(code(context.q("ord_address", json!(["ltc1qw508d6qejxtdg4y5r3zarvary0c5xw7kgmn4n9"]))), -8);
  assert_eq!(code(context.q("ord_address", json!(["foo"]))), -8);
  assert_eq!(code(context.q("ord_outputs_address", json!([address, "bogus"]))), -8);
  // unbekannte Adresse: leer
  assert_eq!(
    context.ok("ord_address", json!([address])),
    json!({"outputs": [], "inscriptions": [], "sat_balance": 0, "runes_balances": []})
  );

  let no_runes = Context::builder().arg("--index-addresses").build();
  assert_eq!(code(no_runes.q("ord_outputs_address", json!([address, "cardinal"]))), -8);
  // ohne Ausgaenge: [] (die Schleife laeuft nicht), mit einem Ausgang ohne Runen-Index: null (wie ord)
  assert_eq!(no_runes.ok("ord_address", json!([address]))["runes_balances"], json!([]));
  no_runes.mine_blocks(1);
  let script = no_runes.script(false);
  no_runes.broadcast_to(&[(1, 0, 0, Witness::new())], &[(COIN_VALUE, script.clone())]);
  no_runes.mine_blocks(1);
  assert_eq!(no_runes.ok("ord_address", json!([address_of(&script)]))["runes_balances"], Value::Null);
}
