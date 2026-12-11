//! BRC-20, BRC2.0, SNS and .bitmap on Bitcoin (user 2026-12-11; rules /state/log/brc20-spec-2026-12-11.md) through the
//! real index, with a stand-in EVM (common::Fake).
mod common;
use chaind_protocols::addr::unhex;
use chaind_protocols::hash::sha256;
use chaind_protocols::prog::MODULE_SCRIPT;
use chaind_protocols::store::Plugin;
use common::*;
use serde_json::{json, Value};

const T: &str = "text/plain";
const L: Plugin = Plugin::Ltc20;
const N: Plugin = Plugin::Names;
const M: Plugin = Plugin::Litemaps;
const E18: u128 = 1_000_000_000_000_000_000;

fn id(txid: &Txid) -> String {
  Context::id_of(txid, 0)
}

fn module() -> Vec<u8> {
  unhex(MODULE_SCRIPT).unwrap()
}

/// (overall, available) 18-scaled, or None
fn bal(c: &Context, tick: &str, s: &[u8]) -> Option<(String, String)> {
  let v = c.rpc("brc20_get_current_balance_of_wallet", json!({"ticker": tick, "pkscript": hex(s)})).ok()?;
  Some((v["overall_balance"].as_str()?.to_string(), v["available_balance"].as_str()?.to_string()))
}

fn e18(n: u128) -> String {
  (n * E18).to_string()
}

fn ticker(c: &Context, tick: &str) -> Option<Value> {
  c.rpc("brc20_ticker", json!({"ticker": tick})).ok()
}

/// A reveal that names `parent` (a mined inscription at output `vout` of tx `parent_tx`) and spends it
fn child(c: &Context, body: &str, parent: &Txid, parent_tx: &Txid, vout: u32, owner: &[u8]) -> Txid {
  let w = witness(chaind_ord::inscriptions::Inscription {
    content_type: Some(T.into()),
    body: Some(body.as_bytes().to_vec()),
    parents: vec![parent.to_vec()],
    ..Default::default()
  });
  let (fh, ft, fv) = c.fund();
  let (ph, pp) = c.pos(parent_tx);
  c.send(&[(fh, ft, fv, w), (ph, pp, vout, Vec::new())], &[(SUBSIDY, owner.to_vec()), (SUBSIDY, owner.to_vec())])
}

/// hex(sha256(bytes(hex(sha256(original || salt || pkscript))))) (brc20-spec B17)
fn predeploy_hash(original: &str, salt: &[u8], pk: &[u8]) -> String {
  let inner = hex(&sha256(&[original.as_bytes(), salt, pk].concat()));
  hex(&sha256(&unhex(&inner).unwrap()))
}

#[test]
fn b1_tag_prefixes_and_four_bytes() {
  let c = Context::funded_btc(8);
  c.inscribe(T, r#"{"p":"ltc-20","op":"deploy","tick":"ordi","max":"100","dec":"0"}"#, &S(1));
  let d = c.inscribe(T, r#"{"p":"brc-20","op":"deploy","tick":"ORDI","max":"100","lim":"10","dec":"0"}"#, &S(1));
  let h = c.mine();
  c.assert_rows(L, h, &[format!("deploy-inscribe;{};{};ordi;ORDI;100;0;10;false", id(&d), hex(&S(1)))]);
  assert_eq!(c.ok("brc20_db_version", Value::Null), json!(8));
  let names = chaind_protocols::rpc::methods(chaind_protocols::Chain::Bitcoin);
  assert!(names.contains(&"brc20_block_height".to_string()) && names.contains(&"sns_claim".to_string()) && names.contains(&"bitmap_claim".to_string()));
  assert!(!names.iter().any(|m| m.starts_with("ltc")), "Litecoin's names are not served on Bitcoin");
  assert_eq!(c.ok("brc20_block_height", Value::Null), json!(h));
  // addresses in testnet4 form
  let v = c.ok("brc20_event", json!({"inscription_id": id(&d)}));
  assert!(v.to_string().contains("tb1q"), "{v}");
  // every block finalised in the EVM, also without its transactions: no EVM transaction so far
  assert!(c.fake().calls().is_empty(), "{:?}", c.fake().calls());
  // the state identities name Bitcoin's rules (user 2026-12-11), not Litecoin's
  let s = [c.ok("brc20_state_hash", Value::Null), c.ok("sns_state_hash", Value::Null), c.ok("bitmap_state_hash", Value::Null)];
  let all = format!("{} {} {}", s[0], s[1], s[2]);
  for want in ["\"protocol_tag\":\"brc-20\"", "\"ticker_bytes\":[4,5,6]", "\"suffix\":\".bitmap\"", "\"all_domains\":true"] {
    assert!(all.contains(want), "{want} missing in {all}");
  }
  for want in ["\"id\":\"brc20\"", "\"id\":\"sns\"", "\"id\":\"bitmap\""] {
    assert!(all.contains(want), "{want} missing in {all}");
  }
  let e = c.ok("brc20_events", json!({"address": "tb1qqyqszqgpqyqszqgpqyqszqgpqyqszqgpw0yxjz", "ticker": "ordi"})).to_string();
  assert!(e.contains("\"protocol\":\"brc20\"") && e.contains("\"event_id\":\"brc20:"), "{e}");
  assert!(all.contains("\"index_ruleset\":\"bitcoin-ord-"), "{all}");
  for not in ["\"ltc-20\"", "\".ltc\"", "\".litemap\"", "unicode-16", "\"ltc20\"", "ltc_names", "litemaps", "litecoin"] {
    assert!(!all.contains(not), "{not} in {all}");
  }
}

#[test]
fn b2_nul_escape_and_ticker_bytes() {
  let c = Context::funded_btc(12);
  for body in [
    // the escape text \u0000 anywhere disqualifies the whole inscription
    r#"{"p":"brc-20","op":"deploy","tick":"nul1","max":"10","x":"\u0000"}"#,
    // 5 bytes need self_mint "true"
    r#"{"p":"brc-20","op":"deploy","tick":"fivee","max":"10"}"#,
    // 6 bytes need a predeploy (no salt, no parent)
    r#"{"p":"brc-20","op":"deploy","tick":"sixsix","max":"10"}"#,
    // 6 bytes only of [a-z0-9-]
    r#"{"p":"brc-20","op":"deploy","tick":"six_ix","max":"10"}"#,
    r#"{"p":"brc-20","op":"deploy","tick":"abc","max":"10"}"#,
    // max 0 without self-mint
    r#"{"p":"brc-20","op":"deploy","tick":"zero","max":"0"}"#,
  ] {
    c.inscribe(T, body, &S(1));
  }
  let h = c.mine();
  c.assert_rows(L, h, &[]);
  let d = c.inscribe(T, r#"{"p":"brc-20","op":"deploy","tick":"FIVEE","max":"0","dec":"0","self_mint":"true"}"#, &S(1));
  let h = c.mine();
  let max = "18446744073709551615";
  c.assert_rows(L, h, &[format!("deploy-inscribe;{};{};fivee;FIVEE;{max};0;{max};true", id(&d), hex(&S(1)))]);
}

#[test]
fn b3_predeploy_and_six_byte_deploy() {
  let c = Context::funded_btc(12);
  let salt = [0x0a, 0x0b];
  let hash = predeploy_hash("abcdef", &salt, &S(1));
  // a predeploy needs no tick; its predeployer is the creation script
  let p = c.inscribe(T, &format!(r#"{{"p":"brc-20","op":"predeploy","hash":"{hash}"}}"#), &S(1));
  let hp = c.mine();
  c.assert_rows(L, hp, &[format!("predeploy-inscribe;{};{};{hash};{hp}", id(&p), hex(&S(1)))]);
  c.mine();
  let body = r#"{"p":"brc-20","op":"deploy","tick":"abcdef","max":"1000","dec":"0","salt":"0A0b"}"#;
  // two blocks after the predeploy: too early
  let a = child(&c, body, &p, &p, 0, &S(1));
  let h = c.mine();
  assert_eq!(h, hp + 2);
  c.assert_rows(L, h, &[]);
  // a wrong salt three blocks after: invalid; the right one a block later: valid (the parent moved to output 1)
  let wrong = child(&c, &body.replace("0A0b", "0a0c"), &p, &a, 1, &S(1));
  let h = c.mine();
  c.assert_rows(L, h, &[]);
  let d = child(&c, body, &p, &wrong, 1, &S(1));
  let h = c.mine();
  c.assert_rows(L, h, &[format!("deploy-inscribe;{};{};abcdef;abcdef;1000;0;1000;false", id(&d), hex(&S(1)))]);
  // a 6-byte ticker mints like any other
  let m = c.inscribe(T, r#"{"p":"brc-20","op":"mint","tick":"ABCDEF","amt":"7"}"#, &S(2));
  let h = c.mine();
  c.assert_rows(L, h, &[format!("mint-inscribe;{};{};abcdef;ABCDEF;7;", id(&m), hex(&S(2)))]);
  assert_eq!(bal(&c, "abcdef", &S(2)), Some((e18(7), e18(7))));
}

/// A token "ordi" (dec 0, max 1000) with 500 minted to S(1)
fn minted(c: &Context) {
  c.inscribe(T, r#"{"p":"brc-20","op":"deploy","tick":"ordi","max":"1000","dec":"0"}"#, &S(1));
  c.mine();
  c.inscribe(T, r#"{"p":"brc-20","op":"mint","tick":"ordi","amt":"500"}"#, &S(1));
  c.mine();
}

#[test]
fn b4_deposit_withdraw_and_prog_balances() {
  let c = Context::funded_btc(14);
  minted(&c);
  let tr = c.inscribe(T, r#"{"p":"brc-20","op":"transfer","tick":"ordi","amt":"200"}"#, &S(1));
  c.mine();
  // the transfer onto the module script: a deposit for S(1)
  let mv = c.spend(&tr, 0, &[(SUBSIDY, module())]);
  let h = c.mine();
  let s1 = hex(&S(1));
  c.assert_rows(L, h, &[format!("transfer-transfer;{};{s1};{MODULE_SCRIPT};ordi;ordi;200", id(&tr))]);
  assert_eq!(c.fake().calls(), vec![format!("deposit;{s1};ordi;{};{h};0;{}", 200 * E18, id(&tr)), format!("finalise;{h};1")]);
  let _ = mv;
  assert_eq!(bal(&c, "ordi", &S(1)), Some((e18(300), e18(300))));
  assert_eq!(bal(&c, "ordi", &module()), Some((e18(200), e18(200))));
  // the module script is no holder
  assert_eq!(ticker(&c, "ordi").unwrap()["holders"], 1);
  let list = c.ok("brc20_ticker_holders", json!({"ticker": "ordi"}));
  assert_eq!(list["holders"].as_array().unwrap().len(), 1, "{list}");
  // OPI reads the EVM block numbered as the Bitcoin block: the deposit's token events count one block later
  assert_eq!(ticker(&c, "ordi").unwrap()["prog_holders"], 0);
  let h2 = c.mine();
  assert_eq!(ticker(&c, "ordi").unwrap()["prog_holders"], 1);
  let act = c.ok("brc20_get_hash_of_all_activity", json!({"block_height": h2}));
  assert_eq!(act["block_trace_hash"], format!("{h2:064x}"));
  assert_eq!(act["cumulative_trace_hash"].as_str().unwrap().len(), 64);
  // the balance hash: classic rows, then prog;<wallet>;<ticker>;<amount>
  let mut rows = vec![format!("{MODULE_SCRIPT};ordi;{};{}", e18(200), e18(200)), format!("{s1};ordi;{};{}", e18(300), e18(300))];
  rows.sort();
  rows.push(format!("prog;{};ordi;{}", Fake::wallet(&s1), 200 * E18));
  let want = chaind_protocols::hash::rows_hash(&rows);
  assert_eq!(c.ok("brc20_get_hash_of_all_current_balances", Value::Null)["current_balances_hash"], want);

  // withdraw 50 to S(2): the module pays S(2)
  let w = c.inscribe(T, r#"{"p":"brc20-module","op":"withdraw","tick":"ORDI","amt":"50","module":"BRC20PROG"}"#, &S(1));
  let h = c.mine();
  c.assert_rows(L, h, &[format!("brc20prog-withdraw-inscribe;{};{s1};ordi;ORDI;50", id(&w))]);
  c.spend(&w, 0, &[(SUBSIDY, S(2))]);
  let h = c.mine();
  c.assert_rows(L, h, &[format!("brc20prog-withdraw-transfer;{};{s1};{};ordi;ORDI;50", id(&w), hex(&S(2)))]);
  assert_eq!(bal(&c, "ordi", &module()), Some((e18(150), e18(150))));
  assert_eq!(bal(&c, "ordi", &S(2)), Some((e18(50), e18(50))));
  // a withdraw the EVM refuses: the row, no balance change
  let w2 = c.inscribe(T, r#"{"p":"brc20-module","op":"withdraw","tick":"ordi","amt":"900","module":"BRC20PROG"}"#, &S(1));
  c.mine();
  c.spend(&w2, 0, &[(SUBSIDY, S(3))]);
  let h = c.mine();
  c.assert_rows(L, h, &[format!("brc20prog-withdraw-transfer;{};{s1};{};ordi;ordi;900", id(&w2), hex(&S(3)))]);
  assert_eq!(bal(&c, "ordi", &S(3)), None);
  assert_eq!(bal(&c, "ordi", &module()), Some((e18(150), e18(150))));
  // onto an OP_RETURN script: the row, no EVM call
  let w3 = c.inscribe(T, r#"{"p":"brc20-module","op":"withdraw","tick":"ordi","amt":"10","module":"BRC20PROG"}"#, &S(1));
  c.mine();
  let n = c.fake().calls().len();
  c.spend(&w3, 0, &[(SUBSIDY, vec![0x6a])]);
  let h = c.mine();
  c.assert_rows(L, h, &[format!("brc20prog-withdraw-transfer;{};{s1};6a;ordi;ordi;10", id(&w3))]);
  assert_eq!(c.fake().calls().len(), n);
  // without "module":"BRC20PROG" not even an inscribe row
  c.inscribe(T, r#"{"p":"brc20-module","op":"withdraw","tick":"ordi","amt":"10"}"#, &S(1));
  let h = c.mine();
  c.assert_rows(L, h, &[]);
}

#[test]
fn b5_prog_inscriptions() {
  let c = Context::funded_btc(12);
  let s1 = hex(&S(1));
  let body = r#"{"p":"brc20-prog","op":"deploy","d":"0x6080"}"#;
  let d = c.inscribe(T, body, &S(1));
  let call = c.inscribe(T, r#"{"p":"brc20-prog","op":"c","c":"0x0000000000000000000000000000000000000001","d":"0x01"}"#, &S(1));
  // call without c or i, both d and b, an unknown op: nothing
  c.inscribe(T, r#"{"p":"brc20-prog","op":"call","d":"0x01"}"#, &S(1));
  c.inscribe(T, r#"{"p":"brc20-prog","op":"deploy","d":"0x01","b":"AQ=="}"#, &S(1));
  c.inscribe(T, r#"{"p":"brc20-prog","op":"burn","d":"0x01"}"#, &S(1));
  let t = c.inscribe(T, r#"{"p":"brc20-prog","op":"t","b":"AQ=="}"#, &S(1));
  let h = c.mine();
  c.assert_rows(
    L,
    h,
    &[
      format!("brc20prog-deploy-inscribe;{};{s1};0x6080;", id(&d)),
      format!("brc20prog-call-inscribe;{};{s1};0x0000000000000000000000000000000000000001;;0x01;", id(&call)),
      format!("brc20prog-transact-inscribe;{};{s1};;AQ==", id(&t)),
    ],
  );
  // to another script first: used up, nothing
  let away = c.spend(&t, 0, &[(SUBSIDY, S(2))]);
  // deploy and call onto the module script: rows, then the EVM, tx_idx counting
  let m1 = c.spend(&d, 0, &[(SUBSIDY, module())]);
  let m2 = c.spend(&call, 0, &[(SUBSIDY, module())]);
  let h = c.mine();
  let (t1, t2) = (chaind_ord::inscriptions::inscription_id::txid_hex(&m1), chaind_ord::inscriptions::inscription_id::txid_hex(&m2));
  let len = body.len();
  c.assert_rows(
    L,
    h,
    &[
      format!("brc20prog-deploy-transfer;{};{s1};{MODULE_SCRIPT};0x6080;;{len};{t1}", id(&d)),
      format!("brc20prog-call-transfer;{};{s1};{MODULE_SCRIPT};0x0000000000000000000000000000000000000001;;0x01;;{};{t2}", id(&call), r#"{"p":"brc20-prog","op":"c","c":"0x0000000000000000000000000000000000000001","d":"0x01"}"#.len()),
    ],
  );
  let calls = c.fake().calls();
  assert_eq!(calls.len(), 3, "{calls:?}");
  assert!(calls[0].starts_with(&format!("deploy;{s1};Some(\"0x6080\");None;{h};0;{}", id(&d))), "{calls:?}");
  assert!(calls[1].starts_with(&format!("call;{s1};Some(\"0x0000000000000000000000000000000000000001\");None;Some(\"0x01\");None;{h};1;")), "{calls:?}");
  assert_eq!(calls[2], format!("finalise;{h};2"));
  // a later move of the transact inscription onto the module script: used up already
  c.spend(&away, 0, &[(SUBSIDY, module())]);
  let h = c.mine();
  c.assert_rows(L, h, &[]);
}

#[test]
fn b6_sns_and_bitmap() {
  let c = Context::funded_btc(10);
  let a = c.inscribe(T, "Alice.SATS", &S(1));
  let b = c.inscribe(T, "bob.btc", &S(1));
  c.inscribe(T, ".btc", &S(1));
  c.inscribe(T, "alice.", &S(1));
  let h = c.mine();
  c.assert_rows(N, h, &[format!("register;{};alice.sats;sats", id(&a)), format!("register;{};bob.btc;btc", id(&b))]);
  let r = c.rpc("sns_claim", json!({"key": "alice.sats"}));
  assert!(r.is_ok(), "{r:?}");
  let m = c.inscribe(T, "5.bitmap", &S(1));
  c.inscribe(T, "6.litemap", &S(1));
  c.inscribe("text/plainx", "7.bitmap", &S(1));
  let h = c.mine();
  c.assert_rows(M, h, &[format!("inscribe;{};5", id(&m))]);
  assert!(c.rpc("bitmap_claim", json!({"key": "5"})).is_ok());
}

/// Ord up to the tip on Bitcoin: the last block only in the RAM layer, the EVM run for it and taken back when the
/// layer is built again (ordrun: prog_to_table before blocks above the disk)
#[test]
fn b7_ram_layer_and_evm() {
  let c = Context::funded_btc(10);
  let fake = std::sync::Arc::new(Fake::default());
  let o = c.own_btc("own", fake.clone());
  minted(&c);
  let tr = c.inscribe(T, r#"{"p":"brc-20","op":"transfer","tick":"ordi","amt":"200"}"#, &S(1));
  c.mine();
  c.spend(&tr, 0, &[(SUBSIDY, module())]);
  let top = c.mine();
  c.own_commit(&o, 1, top - 1);
  assert!(fake.calls().is_empty());
  c.own_layer(&o, top, top);
  // visible from one confirmation, through the layer
  let b = c.rpc_on(&o.proto, "brc20_get_current_balance_of_wallet", json!({"ticker": "ordi", "pkscript": MODULE_SCRIPT})).unwrap();
  assert_eq!(b["overall_balance"], e18(200));
  let deposits = |f: &Fake| f.calls().iter().filter(|x| x.starts_with("deposit;")).count();
  assert_eq!(deposits(&fake), 1);
  use chaind_protocols::prog::Prog;
  assert_eq!(fake.latest().unwrap(), chaind_protocols::prog::evm_height(top));
  // built again: the EVM goes back to the disk's block first, then runs the block once more
  c.own_layer(&o, top, top);
  assert_eq!(deposits(&fake), 2);
  assert_eq!(fake.latest().unwrap(), chaind_protocols::prog::evm_height(top));
}
