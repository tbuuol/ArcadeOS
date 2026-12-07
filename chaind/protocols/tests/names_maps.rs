//! Spec 8.3 (names N1..N11) and 8.4 (maps M1..M5) through the real index.
mod common;
use chaind_protocols::store::Plugin;
use common::*;
use serde_json::{json, Value};

const T: &str = "text/plain";
const N: Plugin = Plugin::Names;
const M: Plugin = Plugin::Litemaps;

fn id(txid: &Txid) -> String {
  Context::id_of(txid, 0)
}

fn name(c: &Context, n: &str) -> Option<Value> {
  c.rpc("ltcnames_claim", json!({"key": n})).ok().map(|v| v["data"].clone())
}

fn map(c: &Context, n: u32) -> Option<Value> {
  c.rpc("litemaps_claim", json!({"key": n.to_string()})).ok().map(|v| v["data"].clone())
}

fn reg(n: &str, txid: &Txid) -> String {
  format!("register;{};{n};ltc", id(txid))
}

#[test]
fn n1_reference_duplicate_and_move() {
  let c = Context::funded(6);
  let a = c.inscribe(T, "Alice.LTC", &S(1));
  let h = c.mine();
  c.assert_rows(N, h, &[reg("alice.ltc", &a)]);
  c.inscribe(T, "{p:'sns',op:'reg',name:'alice.ltc',}", &S(2));
  let h = c.mine();
  c.assert_rows(N, h, &[]);
  let rec = name(&c, "alice.ltc").unwrap();
  assert_eq!(rec["inscription"]["id"], id(&a));
  assert_eq!(rec["inscription"]["owner"]["script"], hex(&S(1)));
  c.spend(&a, 0, &[(SUBSIDY, S(3))]);
  let h = c.mine();
  c.assert_rows(N, h, &[]);
  assert_eq!(name(&c, "alice.ltc").unwrap()["inscription"]["owner"]["script"], hex(&S(3)));
}

#[test]
fn n2_n3_n4_extraction() {
  let c = Context::funded(30);
  let cases: &[(&str, Option<&str>)] = &[
    ("{p:'sns',op:'reg',name:'alice.ltc',name:'other.ltc'}", Some("other.ltc")),
    (".ltc", Some(".ltc")),
    ("a.b.ltc", None),
    ("alice.btc", None),
    ("bob.ltc trailing words", Some("bob.ltc")),
    ("\tcarol.ltc\tignored", Some("carol.ltc")),
    ("a\u{1c}b.ltc", None),
    ("\"dave.ltc\"", None),
    ("[\"p\",\"op\",\"name\",\"erin.ltc\"]", None),
    ("{}", None),
    ("{p:'SNS',op:'reg',name:'x1.ltc'}", None),
    ("{p:'sns',op:'reg',name:42}", None),
    ("/* c */ {p:'sns',op:'reg',name:'x2.ltc'}", Some("x2.ltc")),
    ("{p:'sns',op:'reg',name:'x3.ltc',extra:NaN}", Some("x3.ltc")),
  ];
  let mut rows = Vec::new();
  for (body, want) in cases {
    let t = c.inscribe(T, body, &S(1));
    if let Some(n) = want {
      rows.push(reg(n, &t));
    }
  }
  let h = c.mine();
  c.assert_rows(N, h, &rows);
  assert!(name(&c, "x1.ltc").is_none());
  assert!(name(&c, "erin.ltc").is_none());
  assert!(name(&c, "dave.ltc").is_none());
}

#[test]
fn n5_n6_unicode() {
  let c = Context::funded(8);
  let a = c.inscribe(T, "ΑΒΣ.ltc", &S(1));
  let b = c.inscribe(T, "İ.ltc", &S(1));
  let d = c.inscribe(T, "名.ltc", &S(1));
  c.inscribe(T, "\u{feff}x alice.ltc", &S(1));
  let f = c.inscribe(T, "\u{feff}alice.ltc", &S(1));
  let h = c.mine();
  c.assert_rows(N, h, &[reg("αβσ.ltc", &a), reg("i\u{307}.ltc", &b), reg("名.ltc", &d), reg("\u{feff}alice.ltc", &f)]);
  assert!(name(&c, "alice.ltc").is_none());
}

#[test]
fn n7_namespaces() {
  let c = Context::funded(8);
  let a = c.inscribe(T, "{p:'sns',op:'ns',ns:'DEMO trailing'}", &S(1));
  c.inscribe(T, "{p:'sns',op:'ns',ns:'x.y'}", &S(1));
  c.inscribe(T, "{p:'sns',op:'ns',ns:'nu\\u0000l'}", &S(1));
  let h = c.mine();
  c.assert_rows(N, h, &[format!("ns_register;{};demo", id(&a))]);
  c.inscribe(T, "{p:'sns',op:'ns',ns:'demo'}", &S(1));
  let l = c.inscribe(T, r#"{"p":"sns","op":"ns","ns":"LTC"}"#, &S(1));
  let h = c.mine();
  c.assert_rows(N, h, &[format!("ns_register;{};ltc", id(&l))]);
  let ns = c.ok("ltcnames_get_registered_namespaces", Value::Null);
  let list: Vec<&str> = ns.as_array().unwrap().iter().map(|n| n["namespace"].as_str().unwrap()).collect();
  assert_eq!(list, ["demo", "ltc"]);
}

#[test]
fn n8_content_types() {
  let c = Context::funded(8);
  let b = c.inscribe("application/json", "bob.ltc", &S(1));
  c.inscribe("text/html", "html.ltc", &S(1));
  let p = c.inscribe("text/plain;charset=utf-8", "param.ltc", &S(1));
  let h = c.mine();
  c.assert_rows(N, h, &[reg("bob.ltc", &b), reg("param.ltc", &p)]);
}

#[test]
fn n9_cursed_and_vindicated() {
  // before the jubilee a reinscription is cursed
  let c = Context::funded(8);
  let first = c.inscribe(T, "unrelated", &S(1));
  c.mine();
  let (bh, bi) = c.pos(&first);
  c.send(&[(bh, bi, 0, reveal(T, "alice.ltc"))], &[(SUBSIDY, S(1))]);
  let h = c.mine();
  c.assert_rows(N, h, &[]);
  assert!(name(&c, "alice.ltc").is_none());
  // after the jubilee: vindicated -> registers
  let c = Context::builder().jubilee(1).build();
  c.mine_n(4);
  let first = c.send(&[(1, 0, 0, reveal(T, "unrelated"))], &[(SUBSIDY, S(1))]);
  c.mine();
  let (bh, bi) = c.pos(&first);
  let v = c.send(&[(bh, bi, 0, reveal(T, "alice.ltc"))], &[(SUBSIDY, S(1))]);
  let h = c.mine();
  c.assert_rows(N, h, &[reg("alice.ltc", &v)]);
  assert_eq!(name(&c, "alice.ltc").unwrap()["inscription"]["vindicated"], true);
}

#[test]
fn n11_word_length() {
  let c = Context::funded(6);
  let ok = format!("{}.ltc", "a".repeat(2044));
  let long = format!("{}.ltc", "b".repeat(2045));
  assert_eq!((ok.len(), long.len()), (2048, 2049));
  let t = c.inscribe(T, &ok, &S(1));
  c.inscribe(T, &long, &S(1));
  let h = c.mine();
  c.assert_rows(N, h, &[reg(&ok, &t)]);
}

#[test]
fn m1_m2_m3_claims() {
  let c = Context::funded(20);
  let h0 = c.height() + 1;
  let zero = c.inscribe(T, "0.litemap", &S(1));
  c.inscribe(T, "00.litemap", &S(1));
  c.inscribe(T, &format!("{}.litemap", h0 + 1), &S(1));
  c.inscribe(T, "1.litemap\n", &S(1));
  c.inscribe("application/json", "2.litemap", &S(1));
  let cs = c.inscribe("text/plain;charset=utf-8", "3.litemap", &S(1));
  let px = c.inscribe("text/plainx", "4.litemap", &S(1));
  c.inscribe(T, "123.LITEMAP", &S(1));
  c.inscribe(T, "4294967296.litemap", &S(1));
  c.inscribe(T, " 5.litemap", &S(1));
  let cur = c.inscribe(T, &format!("{h0}.litemap"), &S(1));
  let h = c.mine();
  assert_eq!(h, h0);
  c.assert_rows(
    M,
    h,
    &[
      format!("inscribe;{};0", id(&zero)),
      format!("inscribe;{};3", id(&cs)),
      format!("inscribe;{};4", id(&px)),
      format!("inscribe;{};{h0}", id(&cur)),
    ],
  );
  // the future claim stays invalid: no claim, and a new claim for that height is accepted later
  c.mine();
  assert!(map(&c, h0 + 1).is_none());
  let later = c.inscribe(T, &format!("{}.litemap", h0 + 1), &S(1));
  let h = c.mine();
  c.assert_rows(M, h, &[format!("inscribe;{};{}", id(&later), h0 + 1)]);
  let a3 = c.ok("litemaps_by_inscription", json!({"inscription_id": id(&zero)}));
  assert_eq!(a3, json!({"inscription_id": id(&zero), "inscription_number": 0, "block_height": h0, "litemap_number": 0}));
}

#[test]
fn m4_m5_first_wins_moves_and_burns() {
  let c = Context::funded(8);
  let a = c.inscribe(T, "5.litemap", &S(1));
  let b = c.inscribe(T, "5.litemap", &S(1));
  let h = c.mine();
  c.assert_rows(M, h, &[format!("inscribe;{};5", id(&a))]);
  // the second one is not tracked: its moves produce nothing anywhere
  let tracked = c.ok("ordmeta_status", Value::Null);
  let _ = tracked;
  assert!(c.ok("litemaps_by_inscription", json!({"inscription_id": id(&a)})).is_object());
  assert!(c.rpc("litemaps_by_inscription", json!({"inscription_id": id(&b)})).is_err());
  let m = c.spend(&a, 0, &[(SUBSIDY, S(4))]);
  c.mine();
  assert_eq!(map(&c, 5).unwrap()["inscription"]["owner"]["script"], hex(&S(4)));
  c.spend(&m, 0, &[(SUBSIDY, vec![0x6a])]);
  let h = c.mine();
  c.assert_rows(M, h, &[]);
  let rec = map(&c, 5).unwrap();
  assert_eq!((rec["inscription"]["owner"].clone(), rec["inscription"]["location"].clone()), (Value::Null, json!("Burned")));
  assert_eq!(rec["inscription"]["id"], id(&a));
  c.inscribe(T, "5.litemap", &S(1));
  let h = c.mine();
  c.assert_rows(M, h, &[]);
}
