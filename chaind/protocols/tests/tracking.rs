//! Spec 8.1: tracking and placement (E1..E23) through the real index, observed through names, maps and LTC-20.
mod common;
use chaind_ord::inscriptions::Inscription;
use chaind_ord::script::{Builder, OP_CHECKSIG, OP_ENDIF, OP_FALSE, OP_IF};
use chaind_protocols::store::Plugin;
use common::*;
use serde_json::{json, Value};

const T: &str = "text/plain";

/// The registration record of a name, or None
fn name(c: &Context, n: &str) -> Option<Value> {
  c.rpc("ltcnames_claim", json!({"key": n})).ok().map(|v| v["data"].clone())
}

fn owner(rec: &Value) -> Value {
  rec["inscription"]["owner"]["script"].clone()
}

fn loc(rec: &Value) -> Value {
  rec["inscription"]["location"].clone()
}

fn out(txid: &Txid, vout: u32, offset: u64) -> Value {
  json!({"Output": {"outpoint": format!("{}:{vout}", chaind_ord::inscriptions::inscription_id::txid_hex(txid)), "offset": offset}})
}

/// Split a funding coinbase into outputs of these values (+ the rest), mined; returns the tx
fn coins(c: &Context, values: &[u64]) -> Txid {
  let (h, t, v) = c.fund();
  let mut outs: Vec<(u64, Vec<u8>)> = values.iter().map(|&x| (x, S(0))).collect();
  outs.push((SUBSIDY - values.iter().sum::<u64>(), S(0)));
  let tx = c.send(&[(h, t, v, Vec::new())], &outs);
  c.mine();
  tx
}

fn at(c: &Context, txid: &Txid, vout: u32, w: Vec<Vec<u8>>) -> (usize, usize, u32, Vec<Vec<u8>>) {
  let (h, i) = c.pos(txid);
  (h, i, vout, w)
}

#[test]
fn e1_e2_e3_zero_value_output_plain_input_fee_to_coinbase() {
  let c = Context::funded(6);
  let src = coins(&c, &[100, 200]);
  // E1
  let r = c.send(&[at(&c, &src, 0, reveal(T, "alice.ltc"))], &[(0, S(7)), (100, S(1))]);
  c.mine();
  let rec = name(&c, "alice.ltc").unwrap();
  assert_eq!(owner(&rec), hex(&S(1)));
  assert_eq!(loc(&rec), out(&r, 1, 0));
  // E2: [plain 200, inscribed 100] -> [200 S(5), 100 S(6)]
  let m = c.send(&[at(&c, &src, 1, Vec::new()), at(&c, &r, 1, Vec::new())], &[(200, S(5)), (100, S(6))]);
  c.mine();
  let rec = name(&c, "alice.ltc").unwrap();
  assert_eq!(owner(&rec), hex(&S(6)));
  assert_eq!(loc(&rec), out(&m, 1, 0));
  // E3: spent into [0 S(8)]: the 100 are fee; coinbase [subsidy S(9), 100 S(10)]
  let f = c.send(&[at(&c, &m, 1, Vec::new())], &[(0, S(8))]);
  let h = c.mine_cb(&[(SUBSIDY, S(9)), (100, S(10))]);
  let rec = name(&c, "alice.ltc").unwrap();
  assert_eq!(owner(&rec), hex(&S(10)));
  assert_eq!(loc(&rec), out(&c.txid(h as usize, 0), 1, 0));
  // the activity entry: transaction = the spending tx
  let ev = c.ok("ltcnames_events", json!({"pkscript": hex(&S(10))}));
  let row = &ev["data"][0];
  assert_eq!(row["action"], "move");
  assert_eq!(row["transaction"], chaind_ord::inscriptions::inscription_id::txid_hex(&f));
  assert_eq!(row["height"], h);
  // no row for moves
  c.assert_rows(Plugin::Names, h, &[]);
}

#[test]
fn e4_fee_created_with_an_earlier_fee_in_the_block() {
  let c = Context::funded(4);
  let src = coins(&c, &[200, 100]);
  // tx1 plain: in 200, out 150 (fee 50); tx2 reveal with input 100, outputs [0 S(4)] (fee 100)
  c.send(&[at(&c, &src, 0, Vec::new())], &[(150, S(3))]);
  c.send(&[at(&c, &src, 1, reveal(T, "fees.ltc"))], &[(0, S(4))]);
  let h = c.mine_cb(&[(SUBSIDY + 50, S(5)), (100, S(6))]);
  let rec = name(&c, "fees.ltc").unwrap();
  assert_eq!(rec["inscription"]["sequence"], 0);
  assert_eq!(owner(&rec), hex(&S(6)));
  assert_eq!(loc(&rec), out(&c.txid(h as usize, 0), 1, 0));
}

#[test]
fn e5_e7_reinscriptions_before_the_jubilee() {
  let c = Context::funded(8);
  let first = c.inscribe(T, "unrelated content", &S(1));
  c.mine();
  // E5: one blessed inscription there -> cursed
  let second = c.send(&[at(&c, &first, 0, reveal(T, "alice.ltc"))], &[(SUBSIDY, S(1))]);
  c.mine();
  assert!(name(&c, "alice.ltc").is_none());
  // E7: the first is cursed (pointer), the second on it is blessed, a third (two there) is cursed
  let cursed = c.inscribe_w(witness(Inscription { content_type: Some(T.into()), body: Some(b"x".to_vec()), pointer: Some(vec![0]), ..Default::default() }), &S(1));
  c.mine();
  let b = c.send(&[at(&c, &cursed, 0, reveal(T, "bob.ltc"))], &[(SUBSIDY, S(1))]);
  c.mine();
  assert!(name(&c, "bob.ltc").is_some());
  c.send(&[at(&c, &b, 0, reveal(T, "carol.ltc"))], &[(SUBSIDY, S(1))]);
  c.mine();
  assert!(name(&c, "carol.ltc").is_none());
  let _ = second;
}

#[test]
fn e6_e8_e9_e10_e13_e14_after_the_jubilee() {
  let c = Context::builder().jubilee(1).build();
  c.mine_n(12);
  let mut fund = 1usize;
  let mut next = || {
    fund += 1;
    (fund - 1, 0usize, 0u32)
  };
  // E6: reinscription after the jubilee: vindicated -> names and maps accept it
  let (h, t, v) = next();
  let first = c.send(&[(h, t, v, reveal(T, "unrelated"))], &[(SUBSIDY, S(1))]);
  c.mine();
  let (fh, fi) = c.pos(&first);
  c.send(&[(fh, fi, 0, reveal(T, "vind.ltc"))], &[(SUBSIDY, S(1))]);
  c.mine();
  assert_eq!(name(&c, "vind.ltc").unwrap()["inscription"]["vindicated"], true);
  // E8: two envelopes in input 0, each with pointer 15; outputs [10 S(2), rest S(3)]
  let script = |name: &str| {
    Inscription { content_type: Some(T.into()), body: Some(name.as_bytes().to_vec()), pointer: Some(vec![15]), ..Default::default() }
  };
  let s = script("bobby.ltc").append_reveal_script_to_builder(script("alice.ltc").append_reveal_script_to_builder(Builder::new())).into_bytes();
  let (h, t, v) = next();
  let r = c.send(&[(h, t, v, tapscript(s))], &[(10, S(2)), (SUBSIDY - 10, S(3))]);
  c.mine();
  for n in ["alice.ltc", "bobby.ltc"] {
    let rec = name(&c, n).unwrap_or_else(|| panic!("{n}"));
    assert_eq!(rec["inscription"]["vindicated"], true);
    assert_eq!(loc(&rec), out(&r, 1, 5));
    assert_eq!(owner(&rec), hex(&S(3)));
  }
  // E9: pointer >= the outputs' sum: input start
  let (h, t, v) = next();
  let w = witness(Inscription { content_type: Some(T.into()), body: Some(b"e9.ltc".to_vec()), pointer: Some(Inscription::pointer_value(SUBSIDY)), ..Default::default() });
  let r = c.send(&[(h, t, v, w)], &[(10, S(2)), (SUBSIDY - 10, S(3))]);
  // E10: 9-byte pointer with a non-zero ninth byte
  let (h, t, v) = next();
  let w = witness(Inscription { content_type: Some(T.into()), body: Some(b"e10.ltc".to_vec()), pointer: Some(vec![15, 0, 0, 0, 0, 0, 0, 0, 1]), ..Default::default() });
  let r10 = c.send(&[(h, t, v, w)], &[(10, S(2)), (SUBSIDY - 10, S(3))]);
  c.mine();
  for (n, tx) in [("e9.ltc", r), ("e10.ltc", r10)] {
    let rec = name(&c, n).unwrap();
    assert_eq!(rec["inscription"]["vindicated"], true);
    assert_eq!(loc(&rec), out(&tx, 0, 0), "{n}");
  }
  // E13: content type twice: first value used, not unbound
  let (h, t, v) = next();
  let w = envelope(&[&[1], b"text/plain", &[1], b"image/png", &[], b"e13.ltc"]);
  let r = c.send(&[(h, t, v, w)], &[(SUBSIDY, S(2))]);
  // E14 (D1): pointer twice: the reference keeps it bound and lands it at the first pointer
  let (h, t, v) = next();
  let w = envelope(&[&[1], b"text/plain", &[2], &[15], &[2], &[3], &[], b"e14.ltc"]);
  let r14 = c.send(&[(h, t, v, w)], &[(10, S(2)), (SUBSIDY - 10, S(3))]);
  c.mine();
  let rec = name(&c, "e13.ltc").unwrap();
  assert_eq!(loc(&rec), out(&r, 0, 0));
  assert_eq!(rec["inscription"]["vindicated"], true);
  let rec = name(&c, "e14.ltc").expect("D1: registered like the reference");
  assert_eq!(loc(&rec), out(&r14, 1, 5));
  assert_eq!(rec["inscription"]["vindicated"], true);
}

#[test]
fn e11_e12_unbound() {
  let c = Context::funded(6);
  // E11: the input carrying the envelope is worth 0
  let src = coins(&c, &[0]);
  c.send(&[at(&c, &src, 0, reveal(T, "zero.ltc")), at(&c, &src, 1, Vec::new())], &[(SUBSIDY, S(1))]);
  // E12: tag 66
  let w = envelope(&[&[1], b"text/plain", &[66], &[1], &[], b"even.ltc"]);
  c.inscribe_w(w, &S(1));
  let n = c.inscribe(T, "after.ltc", &S(1));
  c.mine();
  assert!(name(&c, "zero.ltc").is_none());
  assert!(name(&c, "even.ltc").is_none());
  // the numbers went on: E11 got a number (cursed? no: 0 value is not a curse), E12 a cursed one
  let rec = name(&c, "after.ltc").unwrap();
  assert_eq!(rec["inscription"]["id"], Context::id_of(&n, 0));
  assert_eq!(rec["inscription"]["number"], 1);
  assert_eq!(rec["inscription"]["sequence"], 2);
}

#[test]
fn e15_e16_e17_burned_and_untrackable() {
  let c = Context::funded(10);
  let ret = vec![0x6a, 0x01, 0x07];
  // E15: OP_RETURN: burned; a deploy there is valid with the OP_RETURN script as deployer; a name has no owner
  c.inscribe(T, r#"{"p":"ltc-20","op":"deploy","tick":"burn","max":"10"}"#, &ret);
  c.inscribe(T, "burned.ltc", &ret);
  // E16: MWEB peg-in script: untrackable
  let mut peg = vec![0x59, 0x20];
  peg.extend([5; 32]);
  let u = c.inscribe(T, "peg.ltc", &peg);
  // E17: a 10 001-byte script: burned
  let long = vec![0x51; 10_001];
  c.inscribe(T, "long.ltc", &long);
  let h = c.mine();
  let d = c.ok("ltc20_activity_on_block", json!({"block_height": h}));
  assert_eq!(d[0]["deployer_pkScript"], hex(&ret));
  let rec = name(&c, "burned.ltc").unwrap();
  assert_eq!((rec["inscription"]["owner"].clone(), loc(&rec)), (Value::Null, json!("Burned")));
  let rec = name(&c, "peg.ltc").unwrap();
  assert_eq!((rec["inscription"]["owner"].clone(), loc(&rec)), (Value::Null, json!("Untrackable")));
  assert_eq!(loc(&name(&c, "long.ltc").unwrap()), json!("Burned"));
  // a later spend of the peg-in output is not followed
  c.spend(&u, 0, &[(SUBSIDY, S(4))]);
  c.mine();
  assert_eq!(loc(&name(&c, "peg.ltc").unwrap()), json!("Untrackable"));
  assert!(c.ok("ltcnames_events", json!({"pkscript": hex(&S(4))}))["data"].as_array().unwrap().is_empty());
}

#[test]
fn e18_n10_fee_items_lost_or_landed() {
  let c = Context::funded(8);
  // E18: created straight into the fee; the coinbase claims only the subsidy: lost
  let (h, t, v) = c.fund();
  c.send(&[(h, t, v, reveal(T, "lost.ltc"))], &[]);
  c.mine_cb(&[(SUBSIDY, S(9))]);
  let rec = name(&c, "lost.ltc").unwrap();
  assert_eq!((rec["inscription"]["owner"].clone(), loc(&rec)), (Value::Null, json!("Lost")));
  // N10: a registered name spent as fee lands in the coinbase output
  let n = c.inscribe(T, "feed.ltc", &S(1));
  c.mine();
  c.spend(&n, 0, &[]);
  let h = c.mine_cb(&[(SUBSIDY, S(9)), (SUBSIDY, S(10))]);
  let rec = name(&c, "feed.ltc").unwrap();
  assert_eq!(owner(&rec), hex(&S(10)));
  c.assert_rows(Plugin::Names, h, &[]);
  // ... or is lost when the coinbase does not claim it
  let n2 = c.inscribe(T, "gone.ltc", &S(1));
  c.mine();
  c.spend(&n2, 0, &[]);
  c.mine_cb(&[(SUBSIDY, S(9))]);
  let rec = name(&c, "gone.ltc").unwrap();
  assert_eq!((rec["inscription"]["owner"].clone(), loc(&rec)), (Value::Null, json!("Lost")));
}

#[test]
fn e19_e20_e21_envelope_parsing() {
  let c = Context::funded(8);
  let env = |b: Builder| b.push_opcode(OP_FALSE).push_opcode(OP_IF).push_slice(b"ord").push_slice([1]).push_slice(T);
  // E19: OP_0 OP_0 OP_IF ...: stutter -> cursed
  let s = env(Builder::new().push_opcode(OP_FALSE)).push_slice([]).push_slice(b"stutter.ltc").push_opcode(OP_ENDIF).into_bytes();
  c.inscribe_w(tapscript(s), &S(1));
  // control: the same without the extra OP_0
  let s = env(Builder::new()).push_slice([]).push_slice(b"plain.ltc").push_opcode(OP_ENDIF).into_bytes();
  c.inscribe_w(tapscript(s), &S(1));
  // E20: OP_5 as a field: pushnum -> cursed; OP_CHECKSIG: no inscription
  let s = env(Builder::new()).push_opcode(0x55).push_slice([1]).push_slice([]).push_slice(b"pushnum.ltc").push_opcode(OP_ENDIF).into_bytes();
  c.inscribe_w(tapscript(s), &S(1));
  let s = env(Builder::new()).push_opcode(OP_CHECKSIG).push_slice([]).push_slice(b"checksig.ltc").push_opcode(OP_ENDIF).into_bytes();
  c.inscribe_w(tapscript(s), &S(1));
  // E21: no OP_ENDIF
  let s = env(Builder::new()).push_slice([]).push_slice(b"open.ltc").into_bytes();
  c.inscribe_w(tapscript(s), &S(1));
  c.mine();
  assert!(name(&c, "stutter.ltc").is_none());
  let plain = name(&c, "plain.ltc").unwrap();
  // the stutter and pushnum ones are cursed (-1, -2), checksig and open are no inscriptions at all
  assert_eq!(plain["inscription"]["number"], 0);
  assert!(name(&c, "pushnum.ltc").is_none());
  assert!(name(&c, "checksig.ltc").is_none());
  assert!(name(&c, "open.ltc").is_none());
  let n = c.inscribe(T, "next.ltc", &S(1));
  c.mine();
  let rec = name(&c, "next.ltc").unwrap();
  assert_eq!((rec["inscription"]["number"].clone(), rec["inscription"]["sequence"].clone()), (json!(1), json!(3)));
  let _ = n;
}

#[test]
fn e22_protocol_parent_bytes() {
  use chaind_protocols::engine::protocol_parent;
  let txid = [7u8; 32];
  let with = |rest: &[u8]| [txid.as_slice(), rest].concat();
  let id = |i: u32| Some(chaind_ord::inscriptions::InscriptionId { txid, index: i });
  assert_eq!(protocol_parent(&with(&[1])), id(16_777_216));
  assert_eq!(protocol_parent(&with(&[2, 1])), id(33_619_968));
  assert_eq!(protocol_parent(&with(&[1, 0])), None);
  assert_eq!(protocol_parent(&with(&[0, 0, 0, 0])), id(0));
  assert_eq!(protocol_parent(&with(&[0, 0, 0, 1])), id(1));
  assert_eq!(protocol_parent(&with(&[1, 0, 0, 0])), id(16_777_216));
  assert_eq!(protocol_parent(&with(&[])), id(0));
  assert_eq!(protocol_parent(&with(&[1, 2, 3, 4, 5])), None);
  assert_eq!(protocol_parent(&txid[..31]), None);
}

#[test]
fn e23_parents_spent_by_the_reveal_only() {
  let c = Context::funded(10);
  c.inscribe(T, r#"{"p":"ltc-20","op":"deploy","tick":"pare","max":"100","dec":"0"}"#, &S(1));
  let p = c.inscribe(T, "parent", &S(1));
  c.mine();
  let mint = |parent: Vec<u8>| {
    witness(Inscription { content_type: Some(T.into()), body: Some(br#"{"p":"ltc-20","op":"mint","tick":"pare","amt":"1"}"#.to_vec()), parents: vec![parent], ..Default::default() })
  };
  // spent by the reveal (input 1): reported as parent of an ordinary token's mint
  let (fh, ft, fv) = c.fund();
  let (ph, pi) = c.pos(&p);
  c.send(&[(fh, ft, fv, mint(p.to_vec())), (ph, pi, 0, Vec::new())], &[(SUBSIDY, S(1)), (SUBSIDY, S(1))]);
  // not spent by the reveal
  c.inscribe_w(mint(p.to_vec()), &S(1));
  // created in the same transaction: the reveal names its own second envelope (txid does not cover the witness)
  let (fh, ft, fv) = c.fund();
  let base = c.tx(fh, ft).txid.0;
  let probe = raw_tx(&[(base, fv, Vec::new(), vec![vec![1]])], &[(SUBSIDY, S(1))]).txid.0;
  let mut own = probe.to_vec();
  own.push(1);
  let s = Inscription { content_type: Some(T.into()), body: Some(br#"{"p":"ltc-20","op":"mint","tick":"pare","amt":"1"}"#.to_vec()), parents: vec![own], ..Default::default() }
    .append_reveal_script_to_builder(Builder::new());
  let s = Inscription { content_type: Some(T.into()), body: Some(b"child".to_vec()), ..Default::default() }.append_reveal_script_to_builder(s).into_bytes();
  let same = c.send(&[(fh, ft, fv, tapscript(s))], &[(SUBSIDY, S(1))]);
  assert_eq!(same, probe);
  let h = c.mine();
  let ev = c.ok("ltc20_activity_on_block", json!({"block_height": h}));
  let parents: Vec<&str> = ev.as_array().unwrap().iter().map(|e| e["parent_id"].as_str().unwrap()).collect();
  assert_eq!(parents, [Context::id_of(&p, 0).as_str(), "", ""]);
}
