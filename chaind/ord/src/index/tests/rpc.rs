//! Die Abfragen ord_* (crate::rpc) ueber den Test-Harness (echter chaind-ltc-Index): ord's tests/json_api.rs
//! (get_inscription, get_inscription_with_metaprotocol_and_properties, get_inscriptions, get_inscriptions_in_block,
//! get_output, get_block, get_status) sinngemaess in der Konfiguration ohne Sat-Index (ord's Wallet ersetzt durch
//! broadcast_tx), dazu Abweichung A (ausgegebene Ausgaenge mit Inscriptions), ord_content, Kinder/Eltern, Fehler.

use super::*;
use crate::properties::{Attributes, Properties};
use crate::rpc::{self, OrdChain, RpcErr};
use serde_json::{json, Value};
use std::time::SystemTime;

impl OrdChain for Context {
  fn ready(&self) -> Result<(), RpcErr> {
    Ok(())
  }
  fn tip(&self) -> u32 {
    self.i.indexed()
  }
  fn chain(&self) -> &'static str {
    match self.chain {
      Chain::Regtest => "regtest",
      Chain::Mainnet => "mainnet",
    }
  }
  fn block_hash(&self, height: u32) -> Option<Hash256> {
    self.store.id_at(height)
  }
  fn height_of(&self, hash: &Hash256) -> Option<u32> {
    (1..=self.tip()).find(|h| self.store.id_at(*h).as_ref() == Some(hash))
  }
  fn block(&self, height: u32) -> Option<Block> {
    StoreBlocks(&self.store).block(height)
  }
  fn unspent(&self, txid: &Txid, vout: u32) -> Option<(u64, Vec<u8>, u32)> {
    let s = self.state.borrow();
    if s.mempool.iter().flat_map(|t| &t.inputs).any(|i| i.prevout.txid.0 == *txid && i.prevout.vout == vout) {
      return None;
    }
    if let Some(c) = self.i.coin(&Hash256(*txid), vout) {
      return Some((c.value, c.script, self.tip() - c.height + 1));
    }
    let o = s.mempool.iter().find(|t| t.txid.0 == *txid)?.outputs.get(vout as usize)?.clone();
    Some((o.value, o.script_pubkey, 0))
  }
  fn in_index(&self, txid: &Txid, vout: u32) -> bool {
    self.i.coin(&Hash256(*txid), vout).is_some()
  }
  fn params(&self) -> &'static ChainParams {
    test_params()
  }
  fn address_index(&self) -> bool {
    self.addresses
  }
  fn address_outputs(&self, script: &[u8]) -> Vec<(Txid, u32, u64)> {
    self
      .i
      .utxos_of_script(script)
      .into_iter()
      .map(|(op, value, _, _)| (op[..32].try_into().unwrap(), u32::from_be_bytes(op[32..].try_into().unwrap()), value))
      .collect()
  }
  fn started(&self) -> SystemTime {
    SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_355_314_332)
  }
}

impl Context {
  pub(super) fn q(&self, m: &str, p: Value) -> Result<Value, RpcErr> {
    rpc::call(&self.ord, self, m, p.as_array().unwrap()).expect("eine ord-Methode")
  }

  pub(super) fn ok(&self, m: &str, p: Value) -> Value {
    self.q(m, p).unwrap_or_else(|e| panic!("{m}: {e:?}"))
  }

  pub(super) fn addr(&self, txid: &Txid, vout: u32) -> String {
    let s = self.state.borrow();
    let o = &s.blocks.iter().flatten().find(|t| &t.txid.0 == txid).unwrap().outputs[vout as usize];
    chaind_core::addr::address_of(test_params(), &o.script_pubkey).unwrap().1
  }
}

pub(super) fn txh(t: &Txid) -> String {
  crate::inscriptions::inscription_id::txid_hex(t)
}

pub(super) fn code(r: Result<Value, RpcErr>) -> i64 {
  r.expect_err("ein Fehler").0
}

/// json_api.rs get_inscription (ohne Sat-Index: keine Sat-Charms, sat null; Gebuehr 0 wie broadcast_tx)
#[test]
fn get_inscription() {
  let context = Context::builder().build();
  context.mine_blocks(1);

  let txid = context.broadcast_tx(TransactionTemplate {
    inputs: &[(1, 0, 0, inscription("text/plain;charset=utf-8", "foo").to_witness())],
    ..default()
  });
  context.mine_blocks(1);
  let id = InscriptionId { txid, index: 0 };

  let expected = json!({
    "address": context.addr(&txid, 0),
    "charms": [],
    "child_count": 0,
    "children": [],
    "content_length": 3,
    "content_type": "text/plain;charset=utf-8",
    "effective_content_type": "text/plain;charset=utf-8",
    "fee": 0,
    "height": 2,
    "id": id.to_string(),
    "metaprotocol": null,
    "next": null,
    "number": 0,
    "parents": [],
    "previous": null,
    "properties": {"gallery": [], "attributes": {"title": null, "traits": {}}},
    "rune": null,
    "sat": null,
    "satpoint": format!("{}:0:0", txh(&txid)),
    "timestamp": 2,
    "value": 50 * COIN_VALUE,
  });
  assert_eq!(context.ok("ord_inscription", json!([id.to_string()])), expected);
  // nach Nummer, als Zahl oder Text
  assert_eq!(context.ok("ord_inscription", json!([0])), expected);
  assert_eq!(context.ok("ord_inscription", json!(["0"])), expected);
  assert!(context.address_rltc(&expected));

  // die naechste: previous/next
  let txid2 = context.broadcast_tx(TransactionTemplate {
    inputs: &[(2, 0, 0, inscription("text/plain", "bar").to_witness())],
    ..default()
  });
  context.mine_blocks(1);
  let id2 = InscriptionId { txid: txid2, index: 0 };
  assert_eq!(context.ok("ord_inscription", json!([id.to_string()]))["next"], json!(id2.to_string()));
  assert_eq!(context.ok("ord_inscription", json!([1]))["previous"], json!(id.to_string()));

  // fehlt: null (ord: 404 mit Rumpf null); Sat ohne Sat-Index: nicht gefunden; Unsinn: Parameterfehler
  assert_eq!(context.ok("ord_inscription", json!([format!("{}i0", "00".repeat(32))])), Value::Null);
  assert_eq!(context.ok("ord_inscription", json!([7])), Value::Null);
  assert_eq!(code(context.q("ord_inscription", json!(["nvtdijuwxlp"]))), -5);
  assert_eq!(code(context.q("ord_inscription", json!(["Foo"]))), -8);
  assert_eq!(code(context.q("ord_inscription", json!([]))), -1);
}

impl Context {
  fn address_rltc(&self, v: &Value) -> bool {
    v["address"].as_str().is_some_and(|a| a.starts_with("rltc1q"))
  }
}

/// json_api.rs get_inscription_with_metaprotocol_and_properties (Titel als Properties-CBOR, Tag 17)
#[test]
fn get_inscription_with_metaprotocol_and_properties() {
  let context = Context::builder().build();
  context.mine_blocks(1);

  let properties = Properties {
    gallery: Vec::new(),
    attributes: Attributes { title: Some("bar".into()), traits: default() },
    txids: Vec::new(),
  };
  let cbor = minicbor::to_vec(&properties).unwrap();

  let witness = envelope(&[b"ord", &[1], b"text/plain;charset=utf-8", &[7], b"foo", &[17], &cbor, &[], b"FOO"]);
  let txid = context.broadcast_tx(TransactionTemplate { inputs: &[(1, 0, 0, witness)], ..default() });
  context.mine_blocks(1);

  let v = context.ok("ord_inscription", json!([InscriptionId { txid, index: 0 }.to_string()]));
  assert_eq!(v["metaprotocol"], json!("foo"));
  assert_eq!(v["properties"], json!({"gallery": [], "attributes": {"title": "bar", "traits": {}}}));
  assert_eq!(v["content_length"], json!(3));
}

/// json_api.rs get_inscriptions: 150 Inscriptions, Seiten zu 100
#[test]
fn get_inscriptions() {
  let context = Context::builder().build();

  let witness = envelope(&[b"ord", &[1], b"text/plain;charset=utf-8", &[], b"bar"]);

  let mut inscriptions = Vec::new();

  for i in 0..50 {
    context.mine_blocks(1);
    context.mine_blocks(1);
    context.mine_blocks(1);

    let txid = context.broadcast_tx(TransactionTemplate {
      inputs: &[(i * 3 + 1, 0, 0, witness.clone()), (i * 3 + 2, 0, 0, witness.clone()), (i * 3 + 3, 0, 0, witness.clone())],
      ..default()
    });

    inscriptions.push(InscriptionId { txid, index: 0 });
    inscriptions.push(InscriptionId { txid, index: 1 });
    inscriptions.push(InscriptionId { txid, index: 2 });
  }

  context.mine_blocks(1);

  let v = context.ok("ord_inscriptions", json!([]));
  assert_eq!(v["ids"].as_array().unwrap().len(), 100);
  assert_eq!(v["more"], json!(true));
  assert_eq!(v["page_index"], json!(0));
  // neueste zuerst
  assert_eq!(v["ids"][0], json!(inscriptions[149].to_string()));

  let v = context.ok("ord_inscriptions", json!([1]));
  assert_eq!(v["ids"].as_array().unwrap().len(), 50);
  assert_eq!(v["more"], json!(false));
  assert_eq!(v["page_index"], json!(1));
  assert_eq!(v["ids"][49], json!(inscriptions[0].to_string()));
}

/// json_api.rs get_inscriptions_in_block
#[test]
fn get_inscriptions_in_block() {
  let context = Context::builder().build();

  context.mine_blocks(10);

  let envelope = envelope(&[b"ord", &[1], b"text/plain;charset=utf-8", &[], b"bar"]);

  let txid = context.broadcast_tx(TransactionTemplate {
    inputs: &[(1, 0, 0, envelope.clone()), (2, 0, 0, envelope.clone()), (3, 0, 0, envelope.clone())],
    ..default()
  });

  context.mine_blocks(1);

  let _ = context.broadcast_tx(TransactionTemplate {
    inputs: &[(4, 0, 0, envelope.clone()), (5, 0, 0, envelope.clone())],
    ..default()
  });

  context.mine_blocks(1);

  let _ = context.broadcast_tx(TransactionTemplate { inputs: &[(6, 0, 0, envelope.clone())], ..default() });

  context.mine_blocks(1);

  let v = context.ok("ord_inscriptions_block", json!([11]));
  assert_eq!(
    v,
    json!({
      "ids": ([0, 1, 2].map(|index| InscriptionId { txid, index }.to_string())),
      "more": false,
      "page_index": 0,
    })
  );
  assert_eq!(context.ok("ord_inscriptions_block", json!([12]))["ids"].as_array().unwrap().len(), 2);
  assert_eq!(context.ok("ord_inscriptions_block", json!([10]))["ids"], json!([]));
  assert_eq!(context.ok("ord_inscriptions_block", json!([99]))["ids"], json!([]));
}

/// json_api.rs get_output (ohne Sat-Index: sat_ranges null), dann ausgegeben (Abweichung A), Mempool, Sonderfaelle
#[test]
fn get_output() {
  let context = Context::builder().build();
  context.mine_blocks(3);

  let envelope = envelope(&[b"ord", &[1], b"text/plain;charset=utf-8", &[], b"bar"]);

  let txid = context.broadcast_tx(TransactionTemplate {
    inputs: &[(1, 0, 0, envelope.clone()), (2, 0, 0, envelope.clone()), (3, 0, 0, envelope.clone())],
    ..default()
  });

  context.mine_blocks(1);

  let outpoint = format!("{}:0", txh(&txid));
  let addr = context.addr(&txid, 0);
  let script = {
    let s = context.state.borrow();
    let o = &s.blocks[4][1].outputs[0];
    o.script_pubkey.iter().map(|b| format!("{b:02x}")).collect::<String>()
  };
  let ids = [0, 1, 2].map(|index| InscriptionId { txid, index }.to_string());

  assert_eq!(
    context.ok("ord_output", json!([outpoint])),
    json!({
      "address": addr,
      "confirmations": 1,
      "indexed": true,
      "inscriptions": ids,
      "outpoint": outpoint,
      "runes": null,
      "sat_ranges": null,
      "script_pubkey": script,
      "spent": false,
      "transaction": txh(&txid),
      "value": 3 * 50 * COIN_VALUE,
    })
  );

  // im Mempool ausgegeben: gettxout sieht ihn nicht mehr -> aus der Tx, spent
  let spend = context.broadcast_tx(TransactionTemplate { inputs: &[(4, 1, 0, Witness::new())], ..default() });
  let v = context.ok("ord_output", json!([outpoint]));
  assert_eq!((v["spent"].clone(), v["indexed"].clone(), v["confirmations"].clone()), (json!(true), json!(true), json!(1)));
  // der neue Ausgang im Mempool: 0 Bestaetigungen, nicht im Index
  let v = context.ok("ord_output", json!([format!("{}:0", txh(&spend))]));
  assert_eq!((v["spent"].clone(), v["indexed"].clone(), v["confirmations"].clone()), (json!(false), json!(false), json!(0)));

  // bestaetigt ausgegeben: der Ausgang bleibt abfragbar (Ort X), ohne Inscriptions, die sind weitergezogen
  context.mine_blocks(2);
  let v = context.ok("ord_output", json!([outpoint]));
  assert_eq!(v["spent"], json!(true));
  assert_eq!(v["indexed"], json!(false));
  assert_eq!(v["confirmations"], json!(3));
  assert_eq!(v["value"], json!(3 * 50 * COIN_VALUE));
  assert_eq!(v["address"], json!(addr));
  assert_eq!(v["inscriptions"], json!([]));
  let v = context.ok("ord_output", json!([format!("{}:0", txh(&spend))]));
  assert_eq!(v["inscriptions"], json!(ids));
  assert_eq!((v["spent"].clone(), v["indexed"].clone(), v["confirmations"].clone()), (json!(false), json!(true), json!(2)));

  // ausgegebene Coinbase ohne Inscriptions: kein txindex -> nicht gefunden (Abweichung A)
  let cb = context.tx(1, 0).txid.0;
  assert_eq!(code(context.q("ord_output", json!([format!("{}:0", txh(&cb))]))), -5);
  // unverbrauchte Coinbase ohne Inscriptions: wie ord
  let cb7 = context.tx(6, 0).txid.0;
  let v = context.ok("ord_output", json!([format!("{}:0", txh(&cb7))]));
  assert_eq!((v["spent"].clone(), v["inscriptions"].clone()), (json!(false), json!([])));

  // Null-Outpoint: Wert 0, leeres Skript, indexed
  let v = context.ok("ord_output", json!([format!("{}:4294967295", "00".repeat(32))]));
  assert_eq!(
    v,
    json!({
      "address": null, "confirmations": 0, "indexed": true, "inscriptions": [],
      "outpoint": format!("{}:4294967295", "00".repeat(32)), "runes": null, "sat_ranges": null,
      "script_pubkey": "", "spent": false, "transaction": "00".repeat(32), "value": 0,
    })
  );

  assert_eq!(code(context.q("ord_output", json!(["xyz"]))), -8);
  assert_eq!(code(context.q("ord_output", json!([format!("{}:x", "00".repeat(32))]))), -8);
}

/// Die Inscription folgt ihrem Ausgang: address/value/satpoint aus der Tx, die sie haelt (Ort X)
#[test]
fn inscription_follows_its_output() {
  let context = Context::builder().build();
  context.mine_blocks(1);
  let txid = context.broadcast_tx(TransactionTemplate {
    inputs: &[(1, 0, 0, inscription("text/plain", "hi").to_witness())],
    ..default()
  });
  context.mine_blocks(1);
  let id = InscriptionId { txid, index: 0 }.to_string();

  let send = context.broadcast_tx(TransactionTemplate { inputs: &[(2, 1, 0, Witness::new())], fee: 1000, ..default() });
  context.mine_blocks(1);
  let v = context.ok("ord_inscription", json!([id]));
  assert_eq!(v["satpoint"], json!(format!("{}:0:0", txh(&send))));
  assert_eq!(v["address"], json!(context.addr(&send, 0)));
  assert_eq!(v["value"], json!(50 * COIN_VALUE - 1000));

  // als Gebuehr ausgegeben (kein Ausgang): landet in der Coinbase des naechsten Blocks
  let _ = context.broadcast_tx(TransactionTemplate { inputs: &[(3, 1, 0, Witness::new())], outputs: 0, fee: 50 * COIN_VALUE - 1000, ..default() });
  context.mine_blocks(1);
  let cb = context.tx(4, 0).txid.0;
  let v = context.ok("ord_inscription", json!([id]));
  assert_eq!(v["satpoint"], json!(format!("{}:0:{}", txh(&cb), 50 * COIN_VALUE)));
  assert_eq!(v["address"], json!(context.addr(&cb, 0)));
  assert_eq!(v["value"], json!(100 * COIN_VALUE - 1000));
  assert_eq!(v["charms"], json!([]));
}

/// Verlorene Inscription: satpoint auf dem Null-Outpoint, Charm "lost", address/value null
#[test]
fn lost_inscription_has_lost_charm() {
  let context = Context::builder().build();
  context.mine_blocks(1);
  let txid = context.broadcast_tx(TransactionTemplate {
    inputs: &[(1, 0, 0, inscription("text/plain", "hi").to_witness())],
    fee: 50 * COIN_VALUE,
    ..default()
  });
  context.mine_blocks_with_subsidy(1, 0);
  let v = context.ok("ord_inscription", json!([InscriptionId { txid, index: 0 }.to_string()]));
  assert_eq!(v["charms"], json!(["lost"]));
  assert_eq!(v["address"], Value::Null);
  assert_eq!(v["value"], Value::Null);
  assert_eq!(v["satpoint"], json!(format!("{}:4294967295:0", "00".repeat(32))));
}

/// ord_content: Inhalt, Encoding, Delegate, ohne Inhalt
#[test]
fn get_content() {
  let context = Context::builder().build();
  context.mine_blocks(3);

  let txid = context.broadcast_tx(TransactionTemplate {
    inputs: &[(1, 0, 0, envelope(&[b"ord", &[1], b"text/html", &[9], b"br", &[], b"\x01\x02"]))],
    ..default()
  });
  context.mine_blocks(1);
  let id = InscriptionId { txid, index: 0 };
  assert_eq!(
    context.ok("ord_content", json!([id.to_string()])),
    json!({"content_type": "text/html", "content_encoding": "br", "body": "0102"})
  );

  // Delegate: Inhalt des Delegates; effective_content_type ebenso
  let delegate = Inscription { delegate: Some(id.value()), ..default() };
  let txid2 = context.broadcast_tx(TransactionTemplate { inputs: &[(2, 0, 0, delegate.to_witness())], ..default() });
  context.mine_blocks(1);
  let id2 = InscriptionId { txid: txid2, index: 0 };
  assert_eq!(context.ok("ord_content", json!([id2.to_string()]))["body"], json!("0102"));
  let v = context.ok("ord_inscription", json!([id2.to_string()]));
  assert_eq!((v["content_type"].clone(), v["effective_content_type"].clone()), (Value::Null, json!("text/html")));

  // ohne Inhalt und ohne Typ
  let txid3 = context.broadcast_tx(TransactionTemplate { inputs: &[(3, 0, 0, envelope(&[b"ord"]))], ..default() });
  context.mine_blocks(1);
  assert_eq!(code(context.q("ord_content", json!([InscriptionId { txid: txid3, index: 0 }.to_string()]))), -5);
  // nur Inhalt: application/octet-stream
  let txid4 = context.broadcast_tx(TransactionTemplate { inputs: &[(4, 0, 0, envelope(&[b"ord", &[], b"x"]))], ..default() });
  context.mine_blocks(1);
  assert_eq!(
    context.ok("ord_content", json!([InscriptionId { txid: txid4, index: 0 }.to_string()])),
    json!({"content_type": "application/octet-stream", "content_encoding": null, "body": "78"})
  );
  assert_eq!(code(context.q("ord_content", json!([format!("{}i0", "00".repeat(32))]))), -5);
}

/// json_api.rs get_block (Regtest-Ziel 0x207fffff), per Hoehe und Hash
#[test]
fn get_block() {
  let context = Context::builder().build();
  context.mine_blocks(1);
  let txid = context.broadcast_tx(TransactionTemplate {
    inputs: &[(1, 0, 0, inscription("text/plain", "hi").to_witness())],
    ..default()
  });
  context.mine_blocks(2);

  let hash = context.store.id_at(2).unwrap().to_hex();
  let v = context.ok("ord_block", json!([2]));
  assert_eq!(v["hash"], json!(hash));
  assert_eq!(v["height"], json!(2));
  assert_eq!(v["best_height"], json!(3));
  assert_eq!(v["target"], json!(format!("7fffff{}", "0".repeat(58))));
  assert_eq!(v["inscriptions"], json!([InscriptionId { txid, index: 0 }.to_string()]));
  assert_eq!(v["runes"], json!([]));
  assert_eq!(context.ok("ord_block", json!([hash])), v);

  // die Transaktionen wie rust-bitcoin serde
  let tx = context.tx(2, 1);
  let input = &tx.inputs[0];
  assert_eq!(
    v["transactions"][1],
    json!({
      "version": 2,
      "lock_time": 0,
      "input": [{
        "previous_output": format!("{}:0", input.prevout.txid.to_hex()),
        "script_sig": "",
        "sequence": 4294967295u32,
        "witness": input.witness.iter().map(|w| w.iter().map(|b| format!("{b:02x}")).collect::<String>()).collect::<Vec<_>>(),
      }],
      "output": [{"value": 50 * COIN_VALUE, "script_pubkey": tx.outputs[0].script_pubkey.iter().map(|b| format!("{b:02x}")).collect::<String>()}],
    })
  );
  assert_eq!(v["transactions"].as_array().unwrap().len(), 2);

  assert_eq!(code(context.q("ord_block", json!([9]))), -5);
  assert_eq!(code(context.q("ord_block", json!(["00".repeat(32)]))), -5);
  assert_eq!(code(context.q("ord_block", json!(["x"]))), -8);
}

/// json_api.rs get_status (ohne Sat-/Runes-Index; started/uptime fest bzw. ausgeblendet)
#[test]
fn get_status() {
  let context = Context::builder().build();
  context.mine_blocks(1);
  let _ = context.broadcast_tx(TransactionTemplate {
    inputs: &[(1, 0, 0, inscription("text/plain", "hi").to_witness())],
    ..default()
  });
  context.mine_blocks(1);

  let mut v = context.ok("ord_status", json!([]));
  assert!(v["uptime"]["secs"].as_u64().unwrap() > 0);
  v["uptime"] = Value::Null;
  assert_eq!(
    v,
    json!({
      "address_index": false,
      "blessed_inscriptions": 1,
      "chain": "regtest",
      "cursed_inscriptions": 0,
      "height": 2,
      "initial_sync_time": {"secs": 0, "nanos": 0},
      "inscription_index": true,
      "inscriptions": 1,
      "json_api": true,
      "lost_sats": 0,
      "minimum_rune_for_next_block": crate::runes::Rune::minimum_at_height(Network::Regtest, crate::Height(3)).to_string(),
      "rune_index": false,
      "runes": 0,
      "sat_index": false,
      "started": "2012-12-12T12:12:12Z",
      "transaction_index": false,
      "unrecoverably_reorged": false,
      "uptime": null,
    })
  );
  assert_eq!(code(context.q("ord_status", json!([1]))), -1);
}

/// Kinder und Eltern (r::children_paginated, r::parents_paginated), ord_inscription mit child
#[test]
fn children_and_parents() {
  let context = Context::builder().build();
  context.mine_blocks(1);

  let parent_txid = context.broadcast_tx(TransactionTemplate {
    inputs: &[(1, 0, 0, inscription("text/plain", "hello").to_witness())],
    ..default()
  });
  context.mine_blocks(1);
  let parent = InscriptionId { txid: parent_txid, index: 0 };

  let txid = context.broadcast_tx(TransactionTemplate {
    inputs: &[(
      2,
      1,
      0,
      Inscription { content_type: Some("text/plain".into()), body: Some("child".into()), parents: vec![parent.value()], ..default() }
        .to_witness(),
    )],
    ..default()
  });
  context.mine_blocks(1);
  let child = InscriptionId { txid, index: 0 };

  assert_eq!(context.ok("ord_children", json!([parent.to_string()])), json!({"ids": [child.to_string()], "more": false, "page": 0}));
  assert_eq!(context.ok("ord_children", json!([parent.to_string(), 1])), json!({"ids": [], "more": false, "page": 1}));
  assert_eq!(context.ok("ord_parents", json!([child.to_string()])), json!({"ids": [parent.to_string()], "more": false, "page_index": 0}));
  assert_eq!(context.ok("ord_parents", json!([parent.to_string()]))["ids"], json!([]));

  let p = context.ok("ord_inscription", json!([parent.to_string()]));
  assert_eq!((p["child_count"].clone(), p["children"].clone()), (json!(1), json!([child.to_string()])));
  let c = context.ok("ord_inscription", json!([parent.to_string(), 0]));
  assert_eq!(c["id"], json!(child.to_string()));
  assert_eq!(c["parents"], json!([parent.to_string()]));
  assert_eq!(context.ok("ord_inscription", json!([parent.to_string(), 1])), Value::Null);

  assert_eq!(code(context.q("ord_children", json!([format!("{}i0", "00".repeat(32))]))), -5);
  assert_eq!(code(context.q("ord_parents", json!([format!("{}i0", "00".repeat(32))]))), -5);
}

/// Der Ort X wird bei einem Reorg mit zurueckgenommen
#[test]
fn tx_location_is_undone_on_reorg() {
  let context = Context::builder().build();
  context.mine_blocks(1);
  let txid = context.broadcast_tx(TransactionTemplate {
    inputs: &[(1, 0, 0, inscription("text/plain", "hi").to_witness())],
    ..default()
  });
  context.mine_blocks(1);
  let send = context.broadcast_tx(TransactionTemplate { inputs: &[(2, 1, 0, Witness::new())], ..default() });
  context.mine_blocks(1);
  assert_eq!(context.ord.transaction_location(&send).unwrap(), Some((3, 1)));
  context.invalidate_tip();
  assert_eq!(context.ord.transaction_location(&send).unwrap(), None);
  assert_eq!(context.ord.transaction_location(&txid).unwrap(), Some((2, 1)));
  let v = context.ok("ord_inscription", json!([InscriptionId { txid, index: 0 }.to_string()]));
  assert_eq!(v["satpoint"], json!(format!("{}:0:0", txh(&txid))));
}

/// Nur ord_*-Methoden
#[test]
fn not_an_ord_method() {
  let context = Context::builder().build();
  assert!(rpc::call(&context.ord, &context, "omni_getinfo", &[]).is_none());
  assert_eq!(rpc::METHODS.len(), 17);
}

// ------------------------------------------------------------------ Runen (Schritt 5c)

use crate::runes::{Etching, Rune, SpacedRune};

const RUNE: u128 = 99246114928149462;

impl Context {
  /// ord's Wallet-Etching (json_api.rs etch): Symbol '¢', Premine 1000, die Reveal-Tx traegt eine Inscription (die
  /// Eltern-Inscription der Rune) und im selben Leaf-Skript die Rune-Verpflichtung
  fn etch_with_parent(&self, rune: Rune) -> (Txid, RuneId) {
    let block_count = self.block_count();
    self.mine_blocks(1);
    self.broadcast_tx(TransactionTemplate { inputs: &[(block_count, 0, 0, Witness::new())], p2tr: true, ..default() });
    self.mine_blocks(Runestone::COMMIT_CONFIRMATIONS.into());

    let runestone = Runestone {
      etching: Some(Etching { rune: Some(rune), symbol: Some('¢'), premine: Some(1000), ..default() }),
      ..default()
    };
    let builder = script::Builder::new().push_slice(rune.commitment().as_slice()).push_opcode(0x75); // OP_DROP
    let mut witness = Witness::new();
    witness.push(inscription("text/plain", "rune").append_reveal_script(builder));
    witness.push([]);

    let txid = self.broadcast_tx(TransactionTemplate {
      inputs: &[(block_count + 1, 1, 0, witness)],
      op_return: Some(runestone.encipher()),
      outputs: 1,
      ..default()
    });
    self.mine_blocks(1);
    let block = u64::try_from(block_count + usize::from(Runestone::COMMIT_CONFIRMATIONS) + 1).unwrap();
    (txid, RuneId { block, tx: 1 })
  }
}

fn entry_json(id: RuneId, etching: &Txid, number: u64, rune: u128) -> Value {
  json!({
    "block": id.block,
    "burned": 0,
    "divisibility": 0,
    "etching": txh(etching),
    "mints": 0,
    "number": number,
    "premine": 1000,
    "spaced_rune": SpacedRune { rune: Rune(rune), spacers: 0 }.to_string(),
    "symbol": "¢",
    "terms": null,
    "timestamp": id.block,
    "turbo": false,
  })
}

/// json_api.rs get_runes: ord_rune nach Name, ord_runes (neueste zuerst); dazu Id- und Nummer-Abfrage und Fehler
#[test]
fn get_runes() {
  let context = Context::builder().arg("--index-runes").build();
  context.mine_blocks(3);

  let (a, a_id) = context.etch_with_parent(Rune(RUNE));
  let (b, b_id) = context.etch_with_parent(Rune(RUNE + 1));
  let (c, c_id) = context.etch_with_parent(Rune(RUNE + 2));
  context.mine_blocks(1);

  let name = |r: u128| SpacedRune { rune: Rune(r), spacers: 0 }.to_string();

  assert_eq!(
    context.ok("ord_rune", json!([name(RUNE)])),
    json!({
      "entry": entry_json(a_id, &a, 0, RUNE),
      "id": a_id.to_string(),
      "mintable": false,
      "parent": format!("{}i0", txh(&a)),
    })
  );

  assert_eq!(
    context.ok("ord_runes", json!([])),
    json!({
      "entries": [
        [c_id.to_string(), entry_json(c_id, &c, 2, RUNE + 2)],
        [b_id.to_string(), entry_json(b_id, &b, 1, RUNE + 1)],
        [a_id.to_string(), entry_json(a_id, &a, 0, RUNE)],
      ],
      "more": false,
      "next": null,
      "prev": null,
    })
  );

  // query::Rune: Id und Nummer
  assert_eq!(context.ok("ord_rune", json!([b_id.to_string()]))["id"], json!(b_id.to_string()));
  assert_eq!(context.ok("ord_rune", json!([1]))["id"], json!(b_id.to_string()));
  assert_eq!(context.ok("ord_rune", json!(["2"]))["id"], json!(c_id.to_string()));

  // unbekannte Rune: null (ord: 404 ohne Rumpf); unbekannte Id/Nummer: nicht gefunden; kaputte Abfrage: Parameter
  assert_eq!(context.ok("ord_rune", json!([name(RUNE + 3)])), Value::Null);
  assert_eq!(code(context.q("ord_rune", json!(["99:1"]))), -5);
  assert_eq!(code(context.q("ord_rune", json!([3]))), -5);
  assert_eq!(code(context.q("ord_rune", json!(["-1"]))), -8);
  assert_eq!(code(context.q("ord_rune", json!(["abc"]))), -8);
  assert_eq!(code(context.q("ord_rune", json!([]))), -1);
  assert_eq!(code(context.q("ord_runes", json!(["x"]))), -8);
  assert_eq!(context.ok("ord_runes", json!([1])), json!({"entries": [], "more": false, "next": null, "prev": 0}));

  // die Runen in den anderen Antworten: Ausgang, Block, Inscription
  assert_eq!(
    context.ok("ord_output", json!([format!("{}:0", txh(&a))]))["runes"],
    json!({ name(RUNE): {"amount": 1000, "divisibility": 0, "symbol": "¢"} })
  );
  assert_eq!(context.ok("ord_output", json!([format!("{}:1", txh(&a))]))["runes"], json!({}));
  assert_eq!(context.ok("ord_block", json!([a_id.block]))["runes"], json!([name(RUNE)]));
  assert_eq!(context.ok("ord_block", json!([a_id.block - 1]))["runes"], json!([]));
  assert_eq!(context.ok("ord_inscription", json!([format!("{}i0", txh(&a))]))["rune"], json!(name(RUNE)));
}

/// Ohne Runen-Index: ord_rune nicht gefunden, ord_runes leer, runes in ord_output null
#[test]
fn runes_without_rune_index() {
  let context = Context::builder().build();
  context.mine_blocks(1);
  assert_eq!(code(context.q("ord_rune", json!(["A"]))), -5);
  assert_eq!(context.ok("ord_runes", json!([])), json!({"entries": [], "more": false, "next": null, "prev": null}));
  let coinbase = context.tx(1, 0).txid.0;
  assert_eq!(context.ok("ord_output", json!([format!("{}:0", txh(&coinbase))]))["runes"], Value::Null);
  assert_eq!(context.ok("ord_status", json!([]))["rune_index"], json!(false));
}

/// json_api.rs get_status mit --index-runes: Hoehe 3, minimum_rune_for_next_block Rune(99239298574102199)
#[test]
fn get_status_with_runes() {
  let context = Context::builder().arg("--index-runes").build();
  context.mine_blocks(3);
  let v = context.ok("ord_status", json!([]));
  assert_eq!(v["height"], json!(3));
  assert_eq!(v["minimum_rune_for_next_block"], json!(Rune(99239298574102199).to_string()));
  assert_eq!(v["rune_index"], json!(true));
  assert_eq!(v["runes"], json!(0));

  context.etch_with_parent(Rune(RUNE));
  assert_eq!(context.ok("ord_status", json!([]))["runes"], json!(1));
}

/// Die Genesis-Rune auf LTC mainnet: u128-Werte (cap = u128::MAX) als JSON-Zahl wie ord's serde
#[test]
fn genesis_rune_json() {
  let context = Context::builder().chain(Chain::Mainnet).arg("--index-runes").build();
  let v = context.ok("ord_rune", json!(["1:0"]));
  assert_eq!(
    v,
    json!({
      "entry": {
        "block": 1,
        "burned": 0,
        "divisibility": 0,
        "etching": "0000000000000000000000000000000000000000000000000000000000000000",
        "mints": 0,
        "number": 0,
        "premine": 0,
        "spaced_rune": "UNCOMMON•GOODS",
        "symbol": "⧉",
        "terms": {
          "amount": 1,
          "cap": u128::MAX,
          "height": [2675600, 2675600 + 840000],
          "offset": [null, null],
        },
        "timestamp": 0,
        "turbo": true,
      },
      "id": "1:0",
      "mintable": false,
      "parent": null,
    })
  );
  assert!(serde_json::to_string(&v).unwrap().contains("\"cap\":340282366920938463463374607431768211455,"));
  assert_eq!(context.ok("ord_rune", json!(["UNCOMMON.GOODS"]))["id"], json!("1:0"));
  assert_eq!(context.ok("ord_rune", json!([0]))["id"], json!("1:0"));
}
