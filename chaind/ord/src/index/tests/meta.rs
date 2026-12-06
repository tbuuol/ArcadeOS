//! Schritt 6 durch den echten chaind-ltc-Index: OrdSink::with_meta (Tabellen meta/meta_undo im selben Schreibvorgang)
//! und die Methoden ltc20_*/ltcnames_*/litemaps_* (crate::meta::rpc). Ablauf: LTC-20 deploy/mint/transfer + Versand,
//! .ltc-Name, .litemap, Abfragen, Reorg. Erwartete Werte nach den Regeln der Referenz (Betraege in 10^-18-Einheiten
//! wie OPI, Event-Zeilen wie tests/unit/api_protocols.rs).

use super::*;
use crate::rpc::{OrdChain, RpcErr};
use serde_json::{json, Value};

fn a() -> Vec<u8> {
  let mut v = vec![0x00, 20];
  v.extend([0xaa; 20]);
  v
}

fn b() -> Vec<u8> {
  let mut v = vec![0x00, 20];
  v.extend([0xbb; 20]);
  v
}

impl Context {
  fn m(&self, method: &str, p: Value) -> Result<Value, RpcErr> {
    crate::meta::rpc::call(&self.ord, self, method, p.as_array().unwrap()).expect("eine meta-Methode")
  }

  /// Eine Inscription aus dem Coinbase-Ausgang von Block `fund` an `owner`
  fn inscribe_to(&self, fund: usize, body: &str, owner: Vec<u8>) -> Txid {
    let value = self.tx(fund, 0).outputs[0].value;
    self.broadcast_to(&[(fund, 0, 0, inscription("text/plain", body).to_witness())], &[(value, owner)])
  }
}

fn sha(rows: &[String]) -> String {
  use sha2::{Digest, Sha256};
  hex::encode(Sha256::digest(rows.join("|").as_bytes()))
}

const E18: u128 = 1_000_000_000_000_000_000;

#[test]
fn ltc20_names_and_maps_through_the_chaind_index() {
  let context = Context::builder().meta().build();
  context.mine_blocks(5);
  let deploy = context.inscribe_to(1, r#"{"p":"ltc-20","op":"deploy","tick":"LITE","max":"1000","lim":"100","dec":"0"}"#, a());
  context.mine_blocks(1);
  let mint = context.inscribe_to(2, r#"{"p":"ltc-20","op":"mint","tick":"lite","amt":"100"}"#, a());
  context.mine_blocks(1);
  let transfer = context.inscribe_to(3, r#"{"p":"ltc-20","op":"transfer","tick":"lite","amt":"40"}"#, a());
  context.mine_blocks(1);
  let transfer_value = context.tx(8, 1).outputs[0].value;
  context.broadcast_to(&[(8, 1, 0, Witness::new())], &[(transfer_value, b())]);
  context.mine_blocks(1);
  let name = context.inscribe_to(4, "alice.ltc", a());
  context.mine_blocks(1);
  let map = context.inscribe_to(5, "5.litemap", a());
  context.mine_blocks(1);
  assert_eq!(context.tip(), 11);

  let id = |txid: &Txid| format!("{}i0", crate::inscriptions::inscription_id::txid_hex(txid));
  let (pa, pb) = (hex::encode(a()), hex::encode(b()));

  // Stand und Versionen
  assert_eq!(context.m("ltc20_block_height", json!([])).unwrap(), json!(11));
  assert_eq!(context.m("ltc20_extras_block_height", json!([])).unwrap(), json!(11));
  assert_eq!(context.m("ltc20_event_hash_version", json!([])).unwrap(), json!(3));

  // Salden: A 100 - 40 = 60 verfuegbar, B 40
  let balance = context.m("ltc20_get_current_balance_of_wallet", json!([{"ticker":"LITE","pkscript":pa}])).unwrap();
  assert_eq!(balance["overall_balance"], (60 * E18).to_string());
  assert_eq!(balance["available_balance"], (60 * E18).to_string());
  assert_eq!(balance["block_height"], 11);
  let address = crate::meta::chain::address(&b(), crate::meta::config::Network::Regtest).unwrap();
  let balance = context.m("ltc20_get_current_balance_of_wallet", json!([{"ticker":"lite","address":address}])).unwrap();
  assert_eq!(balance["overall_balance"], (40 * E18).to_string());
  // vor dem Versand (Anfang von Block 9): A 100 gesamt, davon 40 reserviert
  let before = context.m("ltc20_balance_on_block", json!([{"block_height":9,"ticker":"lite","pkscript":pa}])).unwrap();
  assert_eq!(before["overall_balance"], (100 * E18).to_string());
  assert_eq!(before["available_balance"], (60 * E18).to_string());

  let holders = context.m("ltc20_holders", json!([{"ticker":"lite"}])).unwrap();
  let rows = holders["unused_txes"].as_array().unwrap();
  assert_eq!(rows.len(), 2);
  assert_eq!(rows[0]["pkscript"], pa);
  assert_eq!(rows[1]["pkscript"], pb);
  assert_eq!(rows[1]["wallet"], address);

  // Events und Block-Hashes
  let events = context.m("ltc20_activity_on_block", json!([{"block_height":6}])).unwrap();
  assert_eq!(events[0]["event_type"], "deploy-inscribe");
  assert_eq!(events[0]["inscription_id"], id(&deploy));
  let hash = context.m("ltc20_get_hash_of_all_activity", json!([{"block_height":6}])).unwrap();
  assert_eq!(
    hash["block_event_hash"],
    sha(&[format!("deploy-inscribe;{};{pa};lite;LITE;1000;0;100;false", id(&deploy))])
  );
  let hash = context.m("ltc20_get_hash_of_all_activity", json!([{"block_height":9}])).unwrap();
  assert_eq!(
    hash["block_event_hash"],
    sha(&[format!("transfer-transfer;{};{pa};{pb};lite;lite;40", id(&transfer))])
  );
  let events = context.m("ltc20_event", json!([{"inscription_id":id(&mint)}])).unwrap();
  assert_eq!(events[0]["event_type"], "mint-inscribe");
  let batch = context.m("ltc20_events_by_inscriptions", json!([{"inscription_ids":[id(&transfer)]}])).unwrap();
  assert_eq!(batch["block_height"], 11);
  assert_eq!(batch["inscriptions"][0]["events"].as_array().unwrap().len(), 2);
  let current = context.m("ltc20_get_hash_of_all_current_balances", json!([])).unwrap();
  assert_eq!(current["block_height"], 11);
  assert!(current["current_balances_hash"].as_str().is_some_and(|h| h.len() == 64));
  assert_eq!(
    context.m("ltc20_get_valid_tx_notes_of_wallet", json!([{"pkscript":pa}])).unwrap_err(),
    (-8, "no unused tx found".to_string())
  );

  // .ltc-Name und .litemap
  let info = context.m("ltcnames_get_info_of_sns", json!([{"name":"alice.ltc"}])).unwrap();
  assert_eq!(info["inscription_id"], id(&name));
  assert_eq!(info["domain"], "ltc");
  let by = context.m("ltcnames_by_inscription", json!([{"inscription_id":id(&name)}])).unwrap();
  assert_eq!(by["name"], "alice.ltc");
  assert_eq!(by["block_height"], 10);
  let names = context.m("ltcnames_by_inscriptions", json!([{"inscription_ids":[id(&name), id(&map)]}])).unwrap();
  assert_eq!(names["names"][0]["name"]["name"], "alice.ltc");
  assert!(names["names"][1]["name"].is_null());
  let claim = context.m("litemaps_get_inscription_id_of_bitmap", json!([{"bitmap_number":"5"}])).unwrap();
  assert_eq!(claim["inscription_id"], id(&map));
  let by = context.m("litemaps_by_inscription", json!([{"inscription_id":id(&map)}])).unwrap();
  assert_eq!(by["litemap_number"], 5);

  // Fehler wie die Referenz (404 / 400)
  assert_eq!(context.m("ltc20_get_info_of_sns", json!([{"name":"alice.ltc"}])).unwrap_err().0, -5);
  assert_eq!(context.m("ltc20_db_version", json!([])).unwrap_err().0, -1);
  assert_eq!(
    context.m("ltc20_get_hash_of_all_activity", json!([])).unwrap_err(),
    (-8, "block_height is required".to_string())
  );
  assert_eq!(context.m("ltcnames_get_info_of_sns", json!([{"name":"bob.ltc"}])).unwrap_err().0, -8);
  assert!(crate::meta::rpc::call(&context.ord, &context, "ltc20_unknown", &[]).is_none());

  // Reorg: Block 11 (litemap) zurueck, danach wieder angehaengt
  context.invalidate_tip();
  assert_eq!(context.m("litemaps_block_height", json!([])).unwrap(), json!(10));
  assert_eq!(context.m("litemaps_get_inscription_id_of_bitmap", json!([{"bitmap_number":"5"}])).unwrap_err().0, -8);
  assert!(context.m("ltc20_get_hash_of_all_activity", json!([{"block_height":11}])).is_err());
  let map = context.inscribe_to(5, "5.litemap", a());
  context.mine_blocks(1);
  let claim = context.m("litemaps_get_inscription_id_of_bitmap", json!([{"bitmap_number":"5"}])).unwrap();
  assert_eq!(claim["inscription_id"], id(&map));
}

#[test]
fn methods_answer_only_with_the_meta_index() {
  let context = Context::builder().build();
  context.mine_blocks(1);
  assert_eq!(context.m("ltc20_block_height", json!([])).unwrap_err().0, -1);
  assert_eq!(crate::meta::rpc::methods().len(), 3 * crate::meta::protocol::ACTIONS.len() + 2 + crate::meta::rpc::ROUTES.len());
}
