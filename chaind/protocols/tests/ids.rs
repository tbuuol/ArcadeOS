//! Spec 8.5: transfer ids (X1, X2), observed as using_tx_id of transfer-transfer events.
mod common;
use common::*;
use serde_json::{json, Value};

const T: &str = "text/plain";

fn using(c: &Context, transfer: &Txid) -> Value {
  let evs = c.ok("ltc20_event", json!({"inscription_id": Context::id_of(transfer, 0)}));
  let tt: Vec<&Value> = evs.as_array().unwrap().iter().filter(|e| e["event_type"] == "transfer-transfer").collect();
  assert_eq!(tt.len(), 1, "{evs}");
  tt[0]["using_tx_id"].clone()
}

fn transfer(c: &Context, amt: u32) -> Txid {
  c.inscribe(T, &format!(r#"{{"p":"ltc-20","op":"transfer","tick":"idid","amt":"{amt}"}}"#), &S(1))
}

#[test]
fn x1_ids_in_transaction_order() {
  let c = Context::funded(12);
  c.inscribe(T, r#"{"p":"ltc-20","op":"deploy","tick":"idid","max":"1000","dec":"0"}"#, &S(1));
  c.inscribe(T, r#"{"p":"ltc-20","op":"mint","tick":"idid","amt":"100"}"#, &S(1));
  c.mine();
  let old = transfer(&c, 10);
  let img = c.inscribe("image/png", "\u{1}PNG not json", &S(1));
  c.mine();
  // block h: tx1 "hello" (h:1), tx2 first move of the old transfer (h:2), tx3 image to the fee (h:3),
  // tx4 a new transfer (h:4), tx5 moves that one in the same block (keeps h:4)
  c.inscribe(T, "hello", &S(1));
  c.spend(&old, 0, &[(SUBSIDY, S(2))]);
  c.spend(&img, 0, &[]);
  let new = transfer(&c, 5);
  c.send(&[(usize::MAX, 3, 0, Vec::new())], &[(SUBSIDY, S(3))]);
  let h = c.mine();
  assert_eq!(using(&c, &old), json!(format!("{h}:2")));
  assert_eq!(using(&c, &new), json!(format!("{h}:4")));
}

#[test]
fn x2_second_move_no_id_but_fee_gets_one() {
  let c = Context::funded(12);
  c.inscribe(T, r#"{"p":"ltc-20","op":"deploy","tick":"idid","max":"1000","dec":"0"}"#, &S(1));
  c.inscribe(T, r#"{"p":"ltc-20","op":"mint","tick":"idid","amt":"100"}"#, &S(1));
  let hello = c.inscribe(T, "hello", &S(1));
  c.mine();
  let a = transfer(&c, 1);
  let b = transfer(&c, 2);
  // first move of "hello" (gets an id; its flag goes away)
  let m = c.spend(&hello, 0, &[(SUBSIDY, S(2))]);
  c.mine();
  // second move of "hello": no id, so the transfer gets h:1
  let m2 = c.spend(&m, 0, &[(SUBSIDY, S(3))]);
  c.spend(&a, 0, &[(SUBSIDY, S(4))]);
  let h = c.mine();
  assert_eq!(using(&c, &a), json!(format!("{h}:1")));
  // "hello" into the fee: gets h:1, the transfer h:2
  c.spend(&m2, 0, &[]);
  c.spend(&b, 0, &[(SUBSIDY, S(4))]);
  let h = c.mine();
  assert_eq!(using(&c, &b), json!(format!("{h}:2")));
}
