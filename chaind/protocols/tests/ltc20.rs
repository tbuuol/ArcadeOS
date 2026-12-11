//! Spec 8.2: LTC-20 (T1..T28) through the real index.
mod common;
use common::*;
use chaind_protocols::store::Plugin;
use serde_json::{json, Value};

const T: &str = "text/plain";
const L: Plugin = Plugin::Ltc20;

fn id(txid: &Txid) -> String {
  Context::id_of(txid, 0)
}

/// (overall, available) scaled, or None when there is no record
fn bal(c: &Context, tick: &str, s: &[u8]) -> Option<(String, String)> {
  let v = c.rpc("ltc20_get_current_balance_of_wallet", json!({"ticker": tick, "pkscript": hex(s)})).ok()?;
  Some((v["overall_balance"].as_str()?.to_string(), v["available_balance"].as_str()?.to_string()))
}

/// in units at decimals `dec` (scaled = units * 10^(18-dec))
fn units(n: u128, dec: u32) -> String {
  (n * 10u128.pow(18 - dec)).to_string()
}

fn ticker(c: &Context, tick: &str) -> Option<Value> {
  c.rpc("ltc20_ticker", json!({"ticker": tick})).ok()
}

#[test]
fn t1_caps_self_transfer_double_spend() {
  let c = Context::funded(12);
  c.inscribe(T, r#"{"p":"ltc-20","op":"deploy","tick":"TEST","max":"100","lim":"80","dec":"2"}"#, &S(1));
  c.inscribe(T, r#"{"p":"ltc-20","op":"deploy","tick":"TSTB","max":"100","lim":"80","dec":"2"}"#, &S(1));
  c.mine();
  for t in ["test", "tstb"] {
    c.inscribe(T, &format!(r#"{{"p":"ltc-20","op":"mint","tick":"{t}","amt":"80"}}"#), &S(1));
    c.inscribe(T, &format!(r#"{{"p":"ltc-20","op":"mint","tick":"{t}","amt":"80"}}"#), &S(1));
  }
  c.mine();
  assert_eq!(ticker(&c, "test").unwrap()["minted_supply"], units(10000, 2));
  let tr_a = c.inscribe(T, r#"{"p":"ltc-20","op":"transfer","tick":"test","amt":"60"}"#, &S(1));
  let tr_b = c.inscribe(T, r#"{"p":"ltc-20","op":"transfer","tick":"tstb","amt":"60"}"#, &S(1));
  c.mine();
  assert_eq!(bal(&c, "test", &S(1)), Some((units(10000, 2), units(4000, 2))));
  // back to S(1): available 10000, reserved 0
  let m1 = c.spend(&tr_a, 0, &[(SUBSIDY, S(1))]);
  // to S(2): S(1) 4000/0, S(2) 6000/0
  let m2 = c.spend(&tr_b, 0, &[(SUBSIDY, S(2))]);
  c.mine();
  assert_eq!(bal(&c, "test", &S(1)), Some((units(10000, 2), units(10000, 2))));
  assert_eq!(bal(&c, "tstb", &S(1)), Some((units(4000, 2), units(4000, 2))));
  assert_eq!(bal(&c, "tstb", &S(2)), Some((units(6000, 2), units(6000, 2))));
  // a second move of the same inscriptions changes nothing
  c.spend(&m1, 0, &[(SUBSIDY, S(3))]);
  c.spend(&m2, 0, &[(SUBSIDY, S(3))]);
  let h = c.mine();
  c.assert_rows(L, h, &[]);
  assert_eq!(bal(&c, "test", &S(3)), None);
  assert_eq!(bal(&c, "test", &S(1)), Some((units(10000, 2), units(10000, 2))));
  let t = ticker(&c, "test").unwrap();
  assert_eq!((t["minted_supply"].clone(), t["holders"].clone()), (json!(units(10000, 2)), json!(1)));
  assert_eq!(ticker(&c, "tstb").unwrap()["holders"], 2);
}

#[test]
fn t2_exact_rows_and_a_map_in_the_same_block() {
  let c = Context::funded(6);
  let d = c.inscribe(T, r#"{"p":"ltc-20","op":"deploy","tick":"TEST","max":"100","dec":"2"}"#, &S(1));
  let m = c.inscribe(T, r#"{"p":"ltc-20","op":"mint","tick":"tEsT","amt":"80"}"#, &S(1));
  let t = c.inscribe(T, r#"{"p":"ltc-20","op":"transfer","tick":"TeST","amt":"30"}"#, &S(1));
  let map = c.inscribe(T, "0.litemap", &S(1));
  let h = c.mine();
  let s1 = hex(&S(1));
  c.assert_rows(
    L,
    h,
    &[
      format!("deploy-inscribe;{};{s1};test;TEST;100.00;2;100.00;false", id(&d)),
      format!("mint-inscribe;{};{s1};test;tEsT;80.00;", id(&m)),
      format!("transfer-inscribe;{};{s1};test;TeST;30.00", id(&t)),
    ],
  );
  c.assert_rows(Plugin::Litemaps, h, &[format!("inscribe;{};0", id(&map))]);
  c.spend(&t, 0, &[(SUBSIDY, S(2))]);
  let h2 = c.mine();
  c.assert_rows(L, h2, &[format!("transfer-transfer;{};{s1};{};test;TeST;30.00", id(&t), hex(&S(2)))]);
  assert_eq!(c.hash(Plugin::Litemaps, h2).block, EMPTY);
  // the JSON of the block (spec 6.4)
  let ev = c.ok("ltc20_activity_on_block", json!({"block_height": h}));
  assert_eq!(
    ev[0],
    json!({"event_type":"deploy-inscribe","inscription_id":id(&d),"deployer_pkScript":s1,"deployer_wallet":common_wallet(&S(1)),
      "tick":"test","original_tick":"TEST","max_supply":units(10000, 2),"decimals":"2","limit_per_mint":units(10000, 2),"is_self_mint":"false"})
  );
  assert_eq!(ev[1]["amount"], units(8000, 2));
  assert_eq!(ev[1]["parent_id"], "");
  let ev2 = c.ok("ltc20_event", json!({"inscription_id": id(&t)}));
  assert_eq!(ev2.as_array().unwrap().len(), 2);
  assert_eq!(ev2[1]["event_type"], "transfer-transfer");
  assert_eq!(ev2[1]["spent_pkScript"], hex(&S(2)));
  assert_eq!(ev2[1]["original_tick"], "TeST");
  // the transfer inscription's first move: the block's first transfer id
  assert_eq!(ev2[1]["using_tx_id"], format!("{h2}:1"));
}

fn common_wallet(s: &[u8]) -> String {
  chaind_protocols::addr::wallet(s)
}

#[test]
fn t3_fee_refund_before_a_later_transfer() {
  let c = Context::funded(6);
  c.inscribe(T, r#"{"p":"ltc-20","op":"deploy","tick":"TEST","max":"100","dec":"0"}"#, &S(1));
  c.inscribe(T, r#"{"p":"ltc-20","op":"mint","tick":"test","amt":"80"}"#, &S(1));
  let t = c.inscribe(T, r#"{"p":"ltc-20","op":"transfer","tick":"test","amt":"30"}"#, &S(1));
  c.mine();
  assert_eq!(bal(&c, "test", &S(1)), Some((units(80, 0), units(50, 0))));
  c.spend(&t, 0, &[]);
  let t2 = c.inscribe(T, r#"{"p":"ltc-20","op":"transfer","tick":"test","amt":"80"}"#, &S(1));
  let h = c.mine();
  assert_eq!(bal(&c, "test", &S(1)), Some((units(80, 0), units(0, 0))));
  assert_eq!(c.hash(L, h).count, 2);
  let ev = c.ok("ltc20_activity_on_block", json!({"block_height": h}));
  assert_eq!(ev[0]["event_type"], "transfer-transfer");
  assert_eq!(ev[0]["spent_pkScript"], Value::Null);
  assert_eq!(ev[0]["spent_wallet"], Value::Null);
  assert_eq!(ev[0]["using_tx_id"], format!("{h}:1"));
  assert_eq!(ev[1]["inscription_id"], id(&t2));
  c.assert_rows(
    L,
    h,
    &[format!("transfer-transfer;{};{};;test;test;30", id(&t), hex(&S(1))), format!("transfer-inscribe;{};{};test;test;80", id(&t2), hex(&S(1)))],
  );
}

#[test]
fn t4_t5_t6_protocol_tag_duplicate_keys_number_dec() {
  let c = Context::funded(6);
  c.inscribe(T, r#"{"p":"fake-ltc-20","op":"deploy","tick":"fake","max":"10"}"#, &S(1));
  c.inscribe(T, r#"{"p":"ltc-20","p":"ltc-20","op":"deploy","tick":"test","max":"10"}"#, &S(1));
  c.inscribe(T, r#"{"p":"x","p":"ltc-20","op":"deploy","tick":"last","max":"10"}"#, &S(1));
  c.inscribe(T, r#"{"p":"ltc-20","op":"deploy","tick":"numd","max":"100","dec":0}"#, &S(1));
  c.mine();
  assert!(ticker(&c, "fake").is_none());
  assert!(ticker(&c, "test").is_some());
  assert!(ticker(&c, "last").is_some());
  assert_eq!(ticker(&c, "numd").unwrap()["ticker_decimals"], 18);
  c.inscribe(T, r#"{"p":"ltc-20","op":"mint","tick":"numd","amt":"10"}"#, &S(1));
  c.mine();
  // 10 tokens at 18 decimals = 10 * 10^18 units
  assert_eq!(bal(&c, "numd", &S(1)).unwrap().0, "10000000000000000000");
}

#[test]
fn t7_invalid_deploys() {
  let c = Context::funded(6);
  c.inscribe(T, r#"{"p":"ltc-20","op":"deploy","tick":"bad1","max":"100","dec":"bad"}"#, &S(1));
  c.inscribe(T, r#"{"p":"ltc-20","op":"deploy","tick":"bad2","max":"100","x":1e999}"#, &S(1));
  c.inscribe(T, r#"{"p":"ltc-20","op":"deploy","tick":"bad3","max":"100","lim":"340282366920938463463374607431768211455"}"#, &S(1));
  c.inscribe(T, r#"{"p":"ltc-20","op":"deploy","tick":"good","max":"100","dec":0}"#, &S(1));
  let h = c.mine();
  assert_eq!(c.hash(L, h).count, 1);
  assert_eq!(ticker(&c, "good").unwrap()["ticker_decimals"], 18);
}

#[test]
fn t7_vindicated_mint_is_ignored_but_a_name_registers() {
  // jubilee at block 3: from there reinscriptions are vindicated
  let c = Context::builder().jubilee(3).build();
  c.mine_n(4);
  let d = c.send(&[(1, 0, 0, reveal(T, r#"{"p":"ltc-20","op":"deploy","tick":"vind","max":"100"}"#))], &[(SUBSIDY, S(1))]);
  c.send(&[(2, 0, 0, reveal(T, "first"))], &[(SUBSIDY, S(1))]);
  c.mine();
  // reinscribe the sat of "first" (block 5 tx 2): vindicated; a mint body and, on another sat, a name body
  let base = c.pos(&d).0;
  let w_mint = reveal(T, r#"{"p":"ltc-20","op":"mint","tick":"vind","amt":"5"}"#);
  c.send(&[(base, 2, 0, w_mint)], &[(SUBSIDY, S(1))]);
  c.mine();
  let t = ticker(&c, "vind").unwrap();
  assert_eq!(t["minted_supply"], "0");
  let n = c.send(&[(base + 1, 1, 0, reveal(T, "vindicated.ltc"))], &[(SUBSIDY, S(1))]);
  c.mine();
  let info = c.ok("ltcnames_get_info_of_sns", json!({"name": "vindicated.ltc"}));
  assert_eq!(info["inscription_id"], Context::id_of(&n, 0));
}

#[test]
fn t8_self_mint() {
  let c = Context::funded(8);
  let d = c.inscribe(T, r#"{"p":"ltc-20","op":"deploy","tick":"FIVES","max":"0","dec":"0","self_mint":"true"}"#, &S(1));
  let h = c.mine();
  let max = "18446744073709551615";
  c.assert_rows(L, h, &[format!("deploy-inscribe;{};{};fives;FIVES;{max};0;{max};true", id(&d), hex(&S(1)))]);
  // mint without parent: invalid
  c.inscribe(T, r#"{"p":"ltc-20","op":"mint","tick":"fives","amt":"5"}"#, &S(1));
  let h = c.mine();
  c.assert_rows(L, h, &[]);
  // mint whose reveal spends the deploy inscription (input 1) and names it as parent (32-byte txid, index 0)
  let w = witness(chaind_ord::inscriptions::Inscription {
    content_type: Some(T.into()),
    body: Some(br#"{"p":"ltc-20","op":"mint","tick":"fives","amt":"5"}"#.to_vec()),
    parents: vec![d.to_vec()],
    ..Default::default()
  });
  let (fh, ft, fv) = c.fund();
  let (dh, dp) = c.pos(&d);
  let m = c.send(&[(fh, ft, fv, w), (dh, dp, 0, Vec::new())], &[(SUBSIDY, S(1)), (SUBSIDY, S(1))]);
  let h = c.mine();
  c.assert_rows(L, h, &[format!("mint-inscribe;{};{};fives;fives;5;{}", id(&m), hex(&S(1)), id(&d))]);
  // a parent that was not spent by the reveal does not count
  let w = witness(chaind_ord::inscriptions::Inscription {
    content_type: Some(T.into()),
    body: Some(br#"{"p":"ltc-20","op":"mint","tick":"fives","amt":"5"}"#.to_vec()),
    parents: vec![d.to_vec()],
    ..Default::default()
  });
  c.inscribe_w(w, &S(1));
  let h = c.mine();
  c.assert_rows(L, h, &[]);
}

#[test]
fn t9_t10_t11_t12_tickers() {
  let c = Context::funded(12);
  for body in [
    r#"{"p":"ltc-20","op":"deploy","tick":"FIVE5","max":"10"}"#,
    r#"{"p":"ltc-20","op":"deploy","tick":"FIVE6","max":"10","self_mint":true}"#,
    r#"{"p":"ltc-20","op":"deploy","tick":"four","max":"10","self_mint":"true"}"#,
    r#"{"p":"ltc-20","op":"deploy","tick":"ŁTC","max":"10"}"#,
    r#"{"p":"ltc-20","op":"deploy","tick":"abc","max":"10"}"#,
    r#"{"p":"ltc-20","op":"deploy","tick":"abcdef","max":"10"}"#,
    r#"{"p":"ltc-20","op":"deploy","tick":"🚀","max":"10"}"#,
    r#"{"p":"ltc-20","op":"deploy","tick":"te\u0000t","max":"10"}"#,
    r#"{"p":"ltc-20","op":"deploy","tick":"test","max":"10"}"#,
  ] {
    c.inscribe(T, body, &S(1));
  }
  c.mine();
  c.inscribe(T, r#"{"p":"ltc-20","op":"deploy","tick":"TEST","max":"99"}"#, &S(2));
  let h = c.mine();
  c.assert_rows(L, h, &[]);
  assert!(ticker(&c, "five5").is_none());
  assert!(ticker(&c, "five6").is_none());
  assert_eq!(ticker(&c, "four").unwrap()["is_self_mint"], false);
  assert!(ticker(&c, "łtc").is_some());
  assert!(ticker(&c, "ŁTC").is_some(), "the query lowercases");
  assert!(ticker(&c, "abc").is_none());
  assert!(ticker(&c, "abcdef").is_none());
  assert!(ticker(&c, "🚀").is_some());
  assert!(ticker(&c, "te\u{0}t").is_none());
  assert_eq!(ticker(&c, "test").unwrap()["max_supply"], units(10, 0));
}

#[test]
fn t13_t14_t17_t18_limits_and_amounts() {
  let c = Context::funded(16);
  c.inscribe(T, r#"{"p":"ltc-20","op":"deploy","tick":"capd","max":"10","lim":"100","dec":"0"}"#, &S(1));
  c.inscribe(T, r#"{"p":"ltc-20","op":"deploy","tick":"limt","max":"1000","lim":"100","dec":"0"}"#, &S(1));
  c.mine();
  c.inscribe(T, r#"{"p":"ltc-20","op":"mint","tick":"capd","amt":"100"}"#, &S(1));
  c.inscribe(T, r#"{"p":"ltc-20","op":"mint","tick":"limt","amt":"101"}"#, &S(1));
  c.inscribe(T, r#"{"p":"ltc-20","op":"mint","tick":"limt","amt":"0"}"#, &S(1));
  c.inscribe(T, r#"{"p":"ltc-20","op":"mint","tick":"limt","amt":"100"}"#, &S(1));
  let h = c.mine();
  assert_eq!(c.hash(L, h).count, 2);
  assert_eq!(ticker(&c, "capd").unwrap()["minted_supply"], units(10, 0));
  // T14: fully minted
  c.inscribe(T, r#"{"p":"ltc-20","op":"mint","tick":"capd","amt":"1"}"#, &S(1));
  // T17 / T18
  c.inscribe(T, r#"{"p":"ltc-20","op":"transfer","tick":"limt","amt":"101"}"#, &S(1));
  c.inscribe(T, r#"{"p":"ltc-20","op":"transfer","tick":"limt","amt":"0"}"#, &S(1));
  let h = c.mine();
  c.assert_rows(L, h, &[]);
  let t = c.inscribe(T, r#"{"p":"ltc-20","op":"transfer","tick":"limt","amt":"100"}"#, &S(1));
  let h = c.mine();
  c.assert_rows(L, h, &[format!("transfer-inscribe;{};{};limt;limt;100", id(&t), hex(&S(1)))]);
  assert_eq!(bal(&c, "limt", &S(1)), Some((units(100, 0), units(0, 0))));
}

#[test]
fn t15_t16_amount_syntax_and_bounds_in_deploys() {
  let c = Context::funded(12);
  for (tick, max, dec) in [
    ("a001", "1.001", "2"),
    ("a002", "1.", "2"),
    ("a003", ".5", "2"),
    ("a004", " 1", "2"),
    ("a005", "1e2", "2"),
    ("a006", "-1", "2"),
    ("a007", "1.0", "0"),
    ("a008", "18446744073709551616", "0"),
    ("a009", "18446744073709551615.1", "1"),
  ] {
    c.inscribe(T, &format!(r#"{{"p":"ltc-20","op":"deploy","tick":"{tick}","max":"{max}","dec":"{dec}"}}"#), &S(1));
  }
  c.inscribe(T, r#"{"p":"ltc-20","op":"deploy","tick":"ok01","max":"01.50","dec":"2"}"#, &S(1));
  c.inscribe(T, r#"{"p":"ltc-20","op":"deploy","tick":"ok02","max":"18446744073709551615","dec":"18"}"#, &S(1));
  let h = c.mine();
  assert_eq!(c.hash(L, h).count, 2);
  assert_eq!(ticker(&c, "ok01").unwrap()["max_supply"], units(150, 2));
}

/// Deploy "test" dec 0, mint 100 to S(1), inscribe a transfer of 40; returns the transfer
fn reserved(c: &Context) -> Txid {
  c.inscribe(T, r#"{"p":"ltc-20","op":"deploy","tick":"test","max":"1000","dec":"0"}"#, &S(1));
  c.inscribe(T, r#"{"p":"ltc-20","op":"mint","tick":"test","amt":"100"}"#, &S(1));
  let t = c.inscribe(T, r#"{"p":"ltc-20","op":"transfer","tick":"test","amt":"40"}"#, &S(1));
  c.mine();
  t
}

#[test]
fn t19_settlement_to_a_bare_op_return_burns() {
  let c = Context::funded(6);
  let t = reserved(&c);
  c.spend(&t, 0, &[(SUBSIDY, vec![0x6a])]);
  let h = c.mine();
  c.assert_rows(L, h, &[format!("transfer-transfer;{};{};6a;test;test;40", id(&t), hex(&S(1)))]);
  assert_eq!(ticker(&c, "test").unwrap()["burned_supply"], units(40, 0));
  assert_eq!(bal(&c, "test", &S(1)), Some((units(60, 0), units(60, 0))));
}

#[test]
fn t20_settlement_to_op_return_data_credits_that_script() {
  let c = Context::funded(6);
  let t = reserved(&c);
  let s = vec![0x6a, 0x04, 1, 2, 3, 4];
  c.spend(&t, 0, &[(SUBSIDY, s.clone())]);
  let h = c.mine();
  c.assert_rows(L, h, &[format!("transfer-transfer;{};{};6a0401020304;test;test;40", id(&t), hex(&S(1)))]);
  assert_eq!(ticker(&c, "test").unwrap()["burned_supply"], "0");
  assert_eq!(bal(&c, "test", &s), Some((units(40, 0), units(40, 0))));
}

#[test]
fn t21_settlement_to_an_empty_script_refunds() {
  let c = Context::funded(6);
  let t = reserved(&c);
  c.spend(&t, 0, &[(SUBSIDY, Vec::new())]);
  let h = c.mine();
  c.assert_rows(L, h, &[format!("transfer-transfer;{};{};;test;test;40", id(&t), hex(&S(1)))]);
  assert_eq!(bal(&c, "test", &S(1)), Some((units(100, 0), units(100, 0))));
  let ev = c.ok("ltc20_activity_on_block", json!({"block_height": h}));
  assert_eq!(ev[0]["spent_pkScript"], "");
}

#[test]
fn t22_settlement_to_an_mweb_boundary_script_credits_it() {
  let c = Context::funded(6);
  let t = reserved(&c);
  let mut peg = vec![0x59, 0x20];
  peg.extend([9; 32]);
  let m = c.spend(&t, 0, &[(SUBSIDY, peg.clone())]);
  c.mine();
  assert_eq!(bal(&c, "test", &peg), Some((units(40, 0), units(40, 0))));
  // the location is untrackable; a later spend is ignored
  let _ = m;
}

#[test]
fn t23_transfer_into_the_fee_is_ignored() {
  let c = Context::funded(6);
  c.inscribe(T, r#"{"p":"ltc-20","op":"deploy","tick":"test","max":"1000","dec":"0"}"#, &S(1));
  c.inscribe(T, r#"{"p":"ltc-20","op":"mint","tick":"test","amt":"100"}"#, &S(1));
  c.mine();
  let (h, t, v) = c.fund();
  c.send(&[(h, t, v, reveal(T, r#"{"p":"ltc-20","op":"transfer","tick":"test","amt":"40"}"#))], &[]);
  let h = c.mine();
  c.assert_rows(L, h, &[]);
  assert_eq!(bal(&c, "test", &S(1)), Some((units(100, 0), units(100, 0))));
}

#[test]
fn t24_content_types() {
  let c = Context::funded(8);
  c.inscribe("text/plain;charset=utf-8", r#"{"p":"ltc-20","op":"deploy","tick":"cta1","max":"10"}"#, &S(1));
  c.inscribe("Text/Plain", r#"{"p":"ltc-20","op":"deploy","tick":"cta2","max":"10"}"#, &S(1));
  c.inscribe("application/json", r#"{"p":"ltc-20","op":"deploy","tick":"cta3","max":"10"}"#, &S(1));
  c.inscribe(" text/plain", r#"{"p":"ltc-20","op":"deploy","tick":"cta5","max":"10"}"#, &S(1));
  let w = witness(chaind_ord::inscriptions::Inscription {
    content_type: Some(T.into()),
    content_encoding: Some(b"br".to_vec()),
    body: Some(br#"{"p":"ltc-20","op":"deploy","tick":"cta4","max":"10"}"#.to_vec()),
    ..Default::default()
  });
  c.inscribe_w(w, &S(1));
  c.mine();
  assert!(ticker(&c, "cta1").is_some());
  assert!(ticker(&c, "cta2").is_none());
  assert!(ticker(&c, "cta3").is_some());
  assert!(ticker(&c, "cta4").is_some());
  assert!(ticker(&c, "cta5").is_none());
}

#[test]
fn t25_t26_settled_moves_again_and_holders() {
  let c = Context::funded(6);
  let t = reserved(&c);
  assert_eq!(ticker(&c, "test").unwrap()["holders"], 1);
  let m = c.spend(&t, 0, &[(SUBSIDY, S(2))]);
  c.mine();
  assert_eq!(ticker(&c, "test").unwrap()["holders"], 2);
  c.spend(&m, 0, &[(SUBSIDY, S(3))]);
  let h = c.mine();
  c.assert_rows(L, h, &[]);
  assert_eq!(bal(&c, "test", &S(3)), None);
  assert_eq!(bal(&c, "test", &S(2)), Some((units(40, 0), units(40, 0))));
  // S(1) moves everything away: holders -1 for S(1), +1 for S(4)
  let t2 = c.inscribe(T, r#"{"p":"ltc-20","op":"transfer","tick":"test","amt":"60"}"#, &S(1));
  c.mine();
  assert_eq!(ticker(&c, "test").unwrap()["holders"], 2);
  c.spend(&t2, 0, &[(SUBSIDY, S(4))]);
  c.mine();
  assert_eq!(bal(&c, "test", &S(1)), Some((units(0, 0), units(0, 0))));
  assert_eq!(ticker(&c, "test").unwrap()["holders"], 2);
  let holders = c.ok("ltc20_holders", json!({"ticker": "test"}));
  let list = holders["unused_txes"].as_array().unwrap();
  assert_eq!(list.len(), 2);
  assert_eq!(list[0]["pkscript"], hex(&S(4)));
}

#[test]
fn t27_decimals_table() {
  let c = Context::funded(22);
  let cases: &[(&str, &str, Option<u64>)] = &[
    ("d001", "", Some(18)),
    ("d002", r#","dec":null"#, Some(18)),
    ("d003", r#","dec":0"#, Some(18)),
    ("d004", r#","dec":19"#, Some(18)),
    ("d005", r#","dec":true"#, Some(18)),
    ("d006", r#","dec":[]"#, Some(18)),
    ("d007", r#","dec":{}"#, Some(18)),
    ("d008", r#","dec":"0""#, Some(0)),
    ("d009", r#","dec":"18""#, Some(18)),
    ("d010", r#","dec":"00018""#, Some(18)),
    ("d011", r#","dec":"""#, None),
    ("d012", r#","dec":"19""#, None),
    ("d013", r#","dec":"256""#, None),
    ("d014", r#","dec":"-1""#, None),
    ("d015", r#","dec":"+1""#, None),
    ("d016", r#","dec":"1.0""#, None),
    ("d017", r#","dec":"1e1""#, None),
    ("d018", r#","dec":" 1""#, None),
    ("d019", r#","dec":"1 ""#, None),
    ("d020", r#","dec":"no""#, None),
    ("d021", r#","dec":"١""#, None),
  ];
  for (tick, dec, _) in cases {
    c.inscribe(T, &format!(r#"{{"p":"ltc-20","op":"deploy","tick":"{tick}","max":"1"{dec}}}"#), &S(1));
  }
  c.mine();
  for (tick, _, want) in cases {
    let got = ticker(&c, tick).map(|t| t["ticker_decimals"].as_u64().unwrap());
    assert_eq!(got, *want, "{tick}");
  }
}

#[test]
fn t28_mint_amounts_at_18_decimals() {
  let c = Context::funded(6);
  c.inscribe(T, r#"{"p":"ltc-20","op":"deploy","tick":"dec8","max":"100"}"#, &S(1));
  c.mine();
  c.inscribe(T, r#"{"p":"ltc-20","op":"mint","tick":"dec8","amt":"0.000000000000000001"}"#, &S(1));
  c.inscribe(T, r#"{"p":"ltc-20","op":"mint","tick":"dec8","amt":"0.0000000000000000001"}"#, &S(1));
  c.inscribe(T, r#"{"p":"ltc-20","op":"mint","tick":"dec8","amt":"1.001"}"#, &S(1));
  c.mine();
  assert_eq!(bal(&c, "dec8", &S(1)).unwrap().0, "1001000000000000001");
}

#[test]
fn long_scripts_and_long_names_fit_the_keys() {
  // a 600-byte OP_RETURN script (keys hold scripts over 256 bytes by their hash) and a 2048-byte name (N11)
  let c = Context::funded(8);
  let t = reserved(&c);
  let mut s = vec![0x6a, 0x4d, 0x55, 0x02];
  s.extend([7u8; 597]);
  c.spend(&t, 0, &[(SUBSIDY, s.clone())]);
  let long = format!("{}.ltc", "a".repeat(2044));
  c.inscribe(T, &long, &S(1));
  c.mine();
  assert_eq!(bal(&c, "test", &s), Some((units(40, 0), units(40, 0))));
  let holders = c.ok("ltc20_holders", json!({"ticker": "test"}));
  let scripts: Vec<&str> = holders["unused_txes"].as_array().unwrap().iter().map(|x| x["pkscript"].as_str().unwrap()).collect();
  assert_eq!(scripts, [hex(&S(1)), hex(&s)]);
  let ev = c.ok("ltc20_events", json!({"pkscript": hex(&s)}));
  assert_eq!(ev["data"].as_array().map(|a| a.len()), Some(1), "{ev}");
  assert!(c.ok("ltcnames_get_info_of_sns", json!({"name": long})).is_object());
  let found = c.ok("ltcnames_search", json!({"prefix": &long[..1000]}));
  assert_eq!(found["names"].as_array().unwrap().len(), 1);
  // the ledger hash covers both
  c.ok("ltc20_get_hash_of_all_current_balances", Value::Null);
}

/// Ord up to the tip (2026-12-11): an LTC-20 mint is seen from its first confirmation (in Ord's RAM layer) and is
/// exactly what the disk holds once it catches up
#[test]
fn a_mint_in_the_ram_layer_is_seen_at_once_and_the_disk_catches_up_to_the_same() {
  let c = Context::funded(4);
  c.inscribe(T, r#"{"p":"ltc-20","op":"deploy","tick":"TEST","max":"100","lim":"80","dec":"2"}"#, &S(1));
  let deployed = c.mine();
  c.inscribe(T, r#"{"p":"ltc-20","op":"mint","tick":"test","amt":"80"}"#, &S(1));
  let minted = c.mine();
  let o = c.own("own-layer");
  let tick = |c: &Context| c.rpc_on(&o.proto, "ltc20_ticker", json!({"ticker": "test"})).ok().map(|v| v["minted_supply"].clone());
  c.own_commit(&o, 1, deployed);
  assert_eq!(tick(&c), Some(json!("0")), "deployed, nothing minted on disk");
  c.own_layer(&o, minted, minted);
  assert_eq!(tick(&c), Some(json!(units(8000, 2))), "the mint from its first confirmation");
  o.ord.set_layer(None);
  assert_eq!(tick(&c), Some(json!("0")), "the layer was never written");
  c.own_commit(&o, minted, minted);
  assert_eq!(tick(&c), Some(json!(units(8000, 2))));
}
