//! Spec 8.6 (H1, H2; H3/H4 are unit tests in src/hash.rs; H5 in catchup.rs) and 8.7 (A1..A5; A3 in names_maps.rs).
mod common;
use chaind_protocols::addr::standard_address;
use chaind_protocols::store::PLUGINS;
use common::*;
use serde_json::{json, Value};

const T: &str = "text/plain";
const EMPTY_HASH: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

#[test]
fn h1_h2_empty_blocks() {
  let c = Context::new();
  c.mine_n(2);
  for p in PLUGINS {
    let b1 = c.hash(p, 1);
    assert_eq!((b1.block.as_str(), b1.cumulative.as_str(), b1.count), (EMPTY_HASH, EMPTY_HASH, 0), "{p:?}");
    let b2 = c.hash(p, 2);
    assert_eq!(b2.block, EMPTY_HASH);
    assert_eq!(b2.cumulative, "3b7546ed79e3e5a7907381b093c5a182cbf364c5dd0443dfa956c8cca271cc33");
  }
  let v = c.ok("ltc20_get_hash_of_all_activity", json!({"block_height": 2}));
  assert!(v.to_string().contains("3b7546ed79e3e5a7907381b093c5a182cbf364c5dd0443dfa956c8cca271cc33"), "{v}");
}

#[test]
fn a1_a2_balances() {
  let c = Context::funded(8);
  c.inscribe(T, r#"{"p":"ltc-20","op":"deploy","tick":"TEST","max":"100","lim":"80","dec":"2"}"#, &S(1));
  c.mine();
  c.inscribe(T, r#"{"p":"ltc-20","op":"mint","tick":"test","amt":"80"}"#, &S(1));
  c.inscribe(T, r#"{"p":"ltc-20","op":"mint","tick":"test","amt":"80"}"#, &S(1));
  let hm = c.mine();
  c.inscribe(T, r#"{"p":"ltc-20","op":"transfer","tick":"test","amt":"60"}"#, &S(1));
  let ht = c.mine();
  let addr = standard_address(&S(1)).unwrap();
  let v = c.ok("ltc20_get_current_balance_of_wallet", json!({"ticker": "TEST", "address": addr}));
  assert_eq!(
    v,
    json!({"overall_balance": "100000000000000000000", "available_balance": "40000000000000000000", "block_height": ht})
  );
  let on = |h: u32| c.rpc("ltc20_balance_on_block", json!({"block_height": h, "ticker": "test", "pkscript": hex(&S(1))}));
  assert!(on(hm).is_err(), "nothing before the mints");
  let all = json!({"overall_balance": "100000000000000000000", "available_balance": "100000000000000000000"});
  assert_eq!(on(ht).unwrap(), all);
  assert_eq!(on(ht + 1).unwrap(), json!({"overall_balance": "100000000000000000000", "available_balance": "40000000000000000000"}));
}

#[test]
fn a4_a5_names_lookup_and_db_version() {
  let c = Context::funded(4);
  let a = c.inscribe(T, "alice.ltc", &S(1));
  c.mine();
  assert!(c.rpc("ltcnames_get_info_of_sns", json!({"name": "Alice.ltc"})).is_err());
  let v = c.ok("ltcnames_get_info_of_sns", json!({"name": "alice.ltc"}));
  assert_eq!(v["inscription_id"], Context::id_of(&a, 0));
  assert_eq!(v["sns_name"], "alice.ltc");
  let e = c.rpc("ltc20_db_version", Value::Null).unwrap_err();
  assert!(e.1.contains("OPI database version is not declared for this profile"), "{e:?}");
}
