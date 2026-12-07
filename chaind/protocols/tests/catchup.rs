//! Catch-up (a fresh sink attached to an already indexed chain), reset, and H5 (a replay gives the same hashes).
mod common;
use common::*;
use serde_json::{json, Value};

const T: &str = "text/plain";

/// A bit of everything: tokens, settlements, a fee spend, names, maps, a namespace
fn scenario(c: &Context) {
  c.inscribe(T, r#"{"p":"ltc-20","op":"deploy","tick":"CTCH","max":"1000","lim":"500","dec":"1"}"#, &S(1));
  c.inscribe(T, "first.ltc", &S(1));
  c.inscribe(T, "0.litemap", &S(1));
  c.mine();
  c.inscribe(T, r#"{"p":"ltc-20","op":"mint","tick":"ctch","amt":"500"}"#, &S(1));
  c.inscribe(T, r#"{p:'sns',op:'ns',ns:'demo'}"#, &S(2));
  c.mine();
  let t1 = c.inscribe(T, r#"{"p":"ltc-20","op":"transfer","tick":"ctch","amt":"100"}"#, &S(1));
  let t2 = c.inscribe(T, r#"{"p":"ltc-20","op":"transfer","tick":"ctch","amt":"50"}"#, &S(1));
  let n = c.inscribe(T, "moving.ltc", &S(1));
  c.mine();
  c.spend(&t1, 0, &[(SUBSIDY, S(5))]);
  c.spend(&t2, 0, &[]);
  let m = c.spend(&n, 0, &[(SUBSIDY, S(6))]);
  c.mine();
  c.spend(&m, 0, &[(SUBSIDY, vec![0x6a])]);
  c.mine();
}

fn hashes(c: &Context, sink: &chaind_protocols::sink::ProtocolsSink) -> Value {
  c.rpc_on(sink, "ordmeta_state_hashes", Value::Null).unwrap()
}

#[test]
fn a_late_sink_catches_up_to_the_same_state() {
  let c = Context::builder().late_sink().build();
  c.mine_n(8);
  scenario(&c);
  // more than one chunk of blocks
  c.mine_n(chaind_protocols::sink::CHUNK + 5);
  let late = c.late.clone().unwrap();
  assert_eq!(c.dump(&late), vec![], "dormant: nothing written");
  late.activate();
  c.wait_caught_up(&late);
  let a = c.dump(&c.proto);
  assert!(a.len() > 30);
  assert_eq!(a, c.dump(&late));
  // H5: the same hashes from both
  let h = hashes(&c, &c.proto);
  assert_eq!(h, hashes(&c, &late));
  // and it goes on block by block with the index
  c.inscribe(T, "later.ltc", &S(1));
  c.mine();
  c.wait_caught_up(&late);
  assert_eq!(c.dump(&c.proto), c.dump(&late));
  assert_eq!(c.rpc_on(&late, "ltcnames_get_info_of_sns", json!({"name": "later.ltc"})).unwrap()["sns_name"], "later.ltc");
}

#[test]
fn a_reset_replays_to_the_same_state() {
  let c = Context::funded(8);
  scenario(&c);
  let ord_tables = |c: &Context| {
    let (env, store) = c.ord.db().unwrap();
    let r = env.read_txn().unwrap();
    [b"S", b"I", b"U", b"P", b"V", b"!"].iter().flat_map(|p| store.prefix(&r, *p).unwrap()).collect::<Vec<_>>()
  };
  let ord_before = ord_tables(&c);
  let before = c.dump(&c.proto);
  let h = hashes(&c, &c.proto);
  c.proto.reset().unwrap();
  assert_eq!(c.dump(&c.proto), vec![]);
  // the index runs the catch-up (no new block needed)
  c.wait_caught_up(&c.proto);
  assert_eq!(c.dump(&c.proto), before);
  assert_eq!(hashes(&c, &c.proto), h);
  assert_eq!(ord_tables(&c), ord_before, "ord's tables untouched");
}
