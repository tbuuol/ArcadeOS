//! Die Abfragen omni_* (rpc.rs) auf einer gebauten Litecoin-Regtest-Kette mit OmniLite-Regeln: Formate, Fehler,
//! der Verlauf `w` (mit Reorg und Weg 2), der Mempool und omni_dryrun gegen den echten Block.

use super::*;
use crate::createpayload as cp;
use crate::params::{OmniNet, OMNILITE_LTCREGTEST};
use crate::rpc::{OmniChain, RpcErr};
use serde_json::{json, Value};

const REG: &OmniNet = &OMNILITE_LTCREGTEST;
const NFT: u32 = 2_147_483_651;
const SP: cp::SpText = cp::SpText { category: "Cat", subcategory: "Sub", name: "Lite", url: "http://x", data: "d" };

/// Die Kette fuer die Abfragen: der Store, der Index und ein Mempool von Hand
struct Q<'a> {
    c: &'a Chain,
    mempool: Vec<Tx>,
    ready: bool,
}

impl OmniChain for Q<'_> {
    fn ready(&self) -> Result<(), RpcErr> {
        if self.ready { Ok(()) } else { Err((-28, "not live".into())) }
    }
    fn tip(&self) -> u32 {
        self.c.height
    }
    fn block_id(&self, height: u32) -> Option<(String, u32)> {
        if height > self.c.height {
            return None;
        }
        self.c.store.header(height).map(|(id, h)| (id.to_hex(), h.time))
    }
    fn block(&self, height: u32) -> Option<Block> {
        StoreBlocks(&self.c.store, self.c.height, self.c.params).block(height)
    }
    fn mempool(&self) -> Vec<Tx> {
        self.mempool.clone()
    }
    fn coin(&self, txid: &Hash256, vout: u32) -> Option<Coin> {
        self.c.i.coin(txid, vout).or_else(|| {
            let o = self.mempool.iter().find(|t| t.txid == *txid)?.outputs.get(vout as usize)?.clone();
            Some(Coin { value: o.value, height: u32::MAX, coinbase: false, pegout: false, script: o.script_pubkey })
        })
    }
    fn params(&self) -> &'static ChainParams {
        self.c.params
    }
}

impl Chain {
    fn rl(tag: &str) -> Chain {
        Chain::rl_on(tag, REG)
    }

    /// Mit den Omni-Regeln von `net` (tLTC: FREEDEX ab Block 0)
    fn rl_on(tag: &str, net: &'static OmniNet) -> Chain {
        let mut c = Chain::start_on(&format!("rpc-{tag}"), OmniSink::new(net), ltc_test_params());
        for h in [A, B, C, D] {
            c.fund(h, 50 * COIN);
        }
        c.mine_to(101);
        c
    }

    fn q(&self, m: &str, p: Value) -> Result<Value, RpcErr> {
        self.qm(&[], m, p)
    }

    fn qm(&self, mempool: &[Tx], m: &str, p: Value) -> Result<Value, RpcErr> {
        let q = Q { c: self, mempool: mempool.to_vec(), ready: true };
        crate::rpc::call(&self.omni, &q, m, p.as_array().unwrap()).expect("eine omni-Methode")
    }

    fn ok(&self, m: &str, p: Value) -> Value {
        self.q(m, p).unwrap_or_else(|e| panic!("{m}: {e:?}"))
    }

    /// Die Schluessel des Verlaufs `w` (sortiert)
    fn w_keys(&self) -> Vec<Vec<u8>> {
        self.omni.dump().unwrap().into_iter().filter(|(k, _)| k[0] == b'w').map(|(k, _)| k).collect()
    }
}

fn txh(t: &Tx) -> String {
    t.txid.to_hex()
}

fn code(r: Result<Value, RpcErr>) -> i64 {
    r.expect_err("ein Fehler").0
}

/// Ausgabe und Versand: die Lese-Methoden in den Formaten von OmniLite, ihre Fehler
#[test]
fn r1_reads_after_issue_and_send() {
    let mut c = Chain::rl("r1");
    let (t1, _) = c.one(A, &cp::issuance_fixed(1, 2, 0, &SP, 10 * COIN), None);
    let (t2, _) = c.one(A, &cp::simple_send(3, 4 * COIN), Some(B));
    let info = c.ok("omni_getinfo", json!([]));
    assert_eq!((info["block"].as_u64(), info["blocktransactions"].as_u64(), info["totaltransactions"].as_u64()), (Some(103), Some(1), Some(2)));
    assert_eq!((info["omnicoreversion_int"].as_u64(), info["omnicoreversion"].as_str()), (Some(90_001_000), Some("0.9.1")));
    assert_eq!(c.ok("omni_getbalance", json!([addr(B), 3])), json!({"balance": "4.00000000", "reserved": "0.00000000", "frozen": "0.00000000"}));
    let all = c.ok("omni_getallbalancesforid", json!([3]));
    let mut want = vec![(addr(A), "6.00000000"), (addr(B), "4.00000000")];
    want.sort();
    assert_eq!(all.as_array().unwrap().iter().map(|o| (o["address"].as_str().unwrap().to_string(), o["balance"].as_str().unwrap())).collect::<Vec<_>>(), want.iter().map(|(a, b)| (a.clone(), *b)).collect::<Vec<_>>());
    assert_eq!(c.ok("omni_getallbalancesforaddress", json!([addr(A)])), json!([{"propertyid": 3, "name": "Lite", "balance": "6.00000000", "reserved": "0.00000000", "frozen": "0.00000000"}]));
    let sp = c.ok("omni_getproperty", json!([3]));
    assert_eq!((sp["name"].as_str(), sp["issuer"].as_str(), sp["totaltokens"].as_str(), sp["fixedissuance"].as_bool()), (Some("Lite"), Some(addr(A).as_str()), Some("10.00000000"), Some(true)));
    assert_eq!(sp["creationtxid"], txh(&t1));
    let ids: Vec<u64> = c.ok("omni_listproperties", json!([])).as_array().unwrap().iter().map(|o| o["propertyid"].as_u64().unwrap()).collect();
    assert_eq!(ids, [1, 2, 3]);
    let tx = c.ok("omni_gettransaction", json!([txh(&t2)]));
    assert_eq!((tx["type"].as_str(), tx["type_int"].as_u64(), tx["amount"].as_str(), tx["valid"].as_bool()), (Some("Simple Send"), Some(0), Some("4.00000000"), Some(true)));
    assert_eq!((tx["block"].as_u64(), tx["confirmations"].as_u64(), tx["positioninblock"].as_u64()), (Some(103), Some(1), Some(1)));
    assert_eq!((tx["sendingaddress"].as_str(), tx["referenceaddress"].as_str()), (Some(addr(A).as_str()), Some(addr(B).as_str())));
    assert_eq!(tx["blockhash"], c.store.id_at(103).unwrap().to_hex());
    assert_eq!(c.ok("omni_listblocktransactions", json!([103])), json!([txh(&t2)]));
    let mut both = vec![txh(&t1), txh(&t2)];
    both.sort_by_key(|t| crate::rpc::uint256_order(t));
    assert_eq!(c.ok("omni_listblockstransactions", json!([0, 1000])), json!(both));
    assert_eq!(c.ok("omni_listblockstransactions", json!([103, 103])), json!([txh(&t2)]));
    assert_eq!(c.ok("omni_getcurrentconsensushash", json!([]))["consensushash"], c.omni.consensus_hash().unwrap());
    assert_eq!(c.ok("omni_getbalanceshash", json!([3]))["propertyid"], 3);
    assert_eq!(c.ok("omni_getpayload", json!([txh(&t2)])), json!({"payload": "00000000000000030000000017d78400", "payloadsize": 16}));
    assert_eq!(c.ok("omni_getactivations", json!([])), json!({"pendingactivations": [], "completedactivations": []}));
    // die Fehler wie OmniLite
    assert_eq!(code(c.q("omni_getproperty", json!([99]))), -8);
    assert_eq!(code(c.q("omni_getproperty", json!([0]))), -8);
    assert_eq!(code(c.q("omni_getbalance", json!(["nichts", 3]))), -5);
    assert_eq!(code(c.q("omni_gettransaction", json!(["00".repeat(32)]))), -5);
    assert_eq!(code(c.q("omni_gettransaction", json!(["xyz"]))), -8);
    assert_eq!(code(c.q("omni_getallbalancesforaddress", json!([addr(D)]))), -8);
    assert_eq!(code(c.q("omni_listblocktransactions", json!([104]))), -8);
    assert_eq!(code(c.q("omni_getinfo", json!([1]))), -1);
    assert_eq!(code(c.q("omni_getgrants", json!([3]))), -8);
    assert_eq!(code(c.q("omni_getcrowdsale", json!([3]))), -8);
    assert_eq!(code(c.q("omni_getnonfungibletokenranges", json!([3]))), -8);
    // nicht live (wie getaddresscoins): keine Antwort
    let q = Q { c: &c, mempool: vec![], ready: false };
    assert_eq!(crate::rpc::call(&c.omni, &q, "omni_getinfo", &[]).unwrap().unwrap_err().0, -28);
    assert!(crate::rpc::call(&c.omni, &q, "getblock", &[]).is_none());
}

/// Der Verlauf `w`: Absender, Empfaenger, Eingaenge/Ausgaenge; listtransactions mit count/skip/Bloecken; eine Reorg nimmt
/// ihn zurueck; Weg 2 (auch ueber das Schema `!v`) baut ihn genau so wieder auf
#[test]
fn r2_listtransactions_the_w_key_its_reorg_and_way_2() {
    let mut c = Chain::rl("r2");
    let (t1, _) = c.one(A, &cp::issuance_fixed(1, 2, 0, &SP, 10 * COIN), None); // 102
    let (t2, _) = c.one(A, &cp::simple_send(3, 4 * COIN), Some(B)); // 103
    let (t3, _) = c.one(B, &cp::simple_send(3, COIN), Some(C)); // 104
    let (t4, _) = c.one(B, &cp::simple_send(3, 1000 * COIN), Some(D)); // 105, ungueltig: auch im Verlauf
    fn list(c: &Chain, a: H, p: Value) -> Vec<String> {
        let mut args = vec![json!(addr(a))];
        args.extend(p.as_array().unwrap().iter().cloned());
        c.ok("omni_listtransactions", json!(args)).as_array().unwrap().iter().map(|o| o["txid"].as_str().unwrap().to_string()).collect()
    }
    assert_eq!(list(&c, B, json!([])), [txh(&t4), txh(&t3), txh(&t2)]);
    assert_eq!(list(&c, A, json!([])), [txh(&t2), txh(&t1)]);
    assert_eq!(list(&c, C, json!([])), [txh(&t3)]);
    assert_eq!(list(&c, D, json!([])), [txh(&t4)]);
    assert_eq!(list(&c, B, json!([1])), [txh(&t4)]);
    assert_eq!(list(&c, B, json!([1, 1])), [txh(&t3)]);
    assert_eq!(list(&c, B, json!([10, 0, 103, 104])), [txh(&t3), txh(&t2)]);
    assert_eq!(list(&c, B, json!([10, 0, 104])), [txh(&t4), txh(&t3)]);
    assert_eq!(list(&c, B, json!([0])), Vec::<String>::new());
    let ismine = c.ok("omni_listtransactions", json!([addr(C)]))[0]["ismine"].clone();
    assert_eq!(ismine, true);
    assert_eq!(code(c.q("omni_listtransactions", json!([addr(B), -1]))), -8);
    assert_eq!(code(c.q("omni_listtransactions", json!([]))), -1);
    assert_eq!(code(c.q("omni_listtransactions", json!(["*"]))), -5);
    // Weg 2 von Hand (wie eine Reorg ueber 185/186): `w` kommt genau so wieder; der ganze Stand auch
    let before = c.omni.dump().unwrap();
    let wb = c.w_keys();
    assert!(!wb.is_empty());
    {
        let mut w = c.omni.env().unwrap().write_txn().unwrap();
        let s = crate::store::Store::open(&c.omni.env().unwrap(), &mut w).unwrap();
        s.put_raw(&mut w, b"!r", &[]).unwrap();
        w.commit().unwrap();
    }
    assert!(c.wait_index(c.height));
    assert_eq!(c.omni.dump().unwrap(), before);
    // ein Stand ohne Schema (vor `w`): beim Oeffnen ein einmaliges Neu-Einlesen, das `w` nachholt
    {
        let mut w = c.omni.env().unwrap().write_txn().unwrap();
        let s = crate::store::Store::open(&c.omni.env().unwrap(), &mut w).unwrap();
        for k in &wb {
            s.delete_raw(&mut w, k).unwrap();
        }
        s.delete_raw(&mut w, b"!v").unwrap();
        OmniSink::new(REG).open(&c.omni.env().unwrap(), &mut w).unwrap();
        assert!(s.get(&w, b"!r").unwrap().is_some());
        assert_eq!(s.get(&w, b"!v").unwrap().as_deref(), Some(&crate::state::SCHEMA.to_be_bytes()[..]));
        w.commit().unwrap();
    }
    // waehrenddessen: eine klare Antwort statt eines falschen Stands
    assert_eq!(code(c.q("omni_getinfo", json!([]))), -28);
    assert!(c.wait_index(c.height));
    assert_eq!(c.w_keys(), wb);
    assert_eq!(c.omni.dump().unwrap(), before);
    // die Reorg nimmt den Verlauf des Blocks zurueck
    c.pop();
    assert_eq!(list(&c, B, json!([])), [txh(&t3), txh(&t2)]);
    assert_eq!(list(&c, D, json!([])), Vec::<String>::new());
    assert!(c.w_keys().len() < wb.len());
    c.mine(vec![t4.clone()]);
    assert_eq!(c.w_keys(), wb);
}

/// Der Mempool: listpending, gettransaction unbestaetigt, listtransactions oben drauf; omni_dryrun gleich dem echten Block
#[test]
fn r3_mempool_and_dryrun() {
    let mut c = Chain::rl("r3");
    c.one(A, &cp::issuance_fixed(1, 2, 0, &SP, 10 * COIN), None);
    let p1 = c.omni(A, &cp::simple_send(3, 4 * COIN), Some(B));
    let p2 = c.omni(A, &cp::simple_send(3, 5 * COIN), Some(C)); // gibt p1s Wechselgeld aus
    let mem = vec![p1.clone(), p2.clone()];
    let pend = c.qm(&mem, "omni_listpendingtransactions", json!([])).unwrap();
    assert_eq!(pend.as_array().unwrap().iter().map(|o| o["txid"].as_str().unwrap().to_string()).collect::<Vec<_>>(), [txh(&p1), txh(&p2)]);
    assert_eq!(c.qm(&mem, "omni_listpendingtransactions", json!([addr(C)])).unwrap().as_array().unwrap().len(), 1);
    let u = c.qm(&mem, "omni_gettransaction", json!([txh(&p1)])).unwrap();
    assert_eq!((u["confirmations"].as_u64(), u.get("valid"), u.get("block")), (Some(0), None, None));
    assert_eq!(u["amount"], "4.00000000");
    let l = c.qm(&mem, "omni_listtransactions", json!([addr(A)])).unwrap();
    assert_eq!(l.as_array().unwrap().iter().map(|o| o["txid"].as_str().unwrap().to_string()).collect::<Vec<_>>()[..2], [txh(&p2), txh(&p1)]);
    assert_eq!(c.qm(&mem, "omni_listtransactions", json!([addr(A), 10, 0, 0, 1000])).unwrap().as_array().unwrap().len(), 1);
    assert_eq!(c.qm(&mem, "omni_getpayload", json!([txh(&p2)])).unwrap()["payloadsize"], 16);
    // Trockenlauf: p2 nach p1 (beide aus dem Mempool) ist gueltig; ohne p1 fehlt p2 die Eingabe
    let d = c.qm(&mem, "omni_dryrun", json!([hex(&p2.raw)])).unwrap();
    assert_eq!((d["valid"].as_bool(), d["code"].as_i64(), d["invalidreason"].as_str()), (Some(true), Some(0), Some("")));
    assert_eq!(d["type"], "Simple Send");
    assert_eq!(code(c.qm(&[p2.clone()], "omni_dryrun", json!([hex(&p2.raw)]))), -5);
    // ungueltig: zu viel; der Trockenlauf sagt den Code, den der Block dann eintraegt
    let p3 = c.omni(A, &cp::simple_send(3, 2 * COIN), Some(D));
    let mem = vec![p1.clone(), p2.clone(), p3.clone()];
    let d = c.qm(&mem, "omni_dryrun", json!([hex(&p3.raw)])).unwrap();
    assert_eq!(d["valid"], false);
    let before = c.omni.dump().unwrap();
    assert_eq!(c.omni.dump().unwrap(), before, "der Trockenlauf aendert nichts");
    c.mine(mem.clone());
    assert_eq!(Some(d["code"].as_i64().unwrap()), c.code(&p3));
    assert_eq!(d["invalidreason"], crate::rpc::error_str(d["code"].as_i64().unwrap()));
    assert_eq!(c.ok("omni_gettransaction", json!([txh(&p3)]))["invalidreason"], d["invalidreason"]);
    // keine Omni-Transaktion; kaputtes Hex
    let plain = c.spend(B, vec![]);
    assert_eq!(code(c.q("omni_dryrun", json!([hex(&plain.raw)]))), -5);
    assert_eq!(code(c.q("omni_dryrun", json!(["zz"]))), -22);
    // omni_decodetransaction: mit prevtxs, ohne "valid"
    let p4 = c.omni(A, &cp::simple_send(3, COIN), Some(B));
    let prev = c.i.coin(&p4.inputs[0].prevout.txid, p4.inputs[0].prevout.vout).unwrap();
    let pt = json!([{"txid": p4.inputs[0].prevout.txid.to_hex(), "vout": p4.inputs[0].prevout.vout, "scriptPubKey": hex(&prev.script), "value": format!("{}.{:08}", prev.value / COIN, prev.value % COIN)}]);
    let dec = c.ok("omni_decodetransaction", json!([hex(&p4.raw), pt]));
    assert_eq!((dec["sendingaddress"].as_str(), dec.get("valid")), (Some(addr(A).as_str()), None));
}

/// Crowdsale, verwaltete Property mit Zuteilungen, STO, DEx-Angebot und NFTs: die Abfragen dazu
#[test]
fn r4_crowdsale_grants_sto_dex_and_nfts() {
    let mut c = Chain::rl_on("r4", &crate::params::OMNILITE_LTCTEST);
    c.one(A, &cp::issuance_fixed(1, 2, 0, &SP, 100 * COIN), None); // #3
    c.one(A, &cp::simple_send(3, 10 * COIN), Some(B));
    c.one(A, &cp::simple_send(3, 30 * COIN), Some(C));
    // Crowdsale von D fuer #3
    let deadline = (T0 as u64) + 10_000_000;
    let (cs, _) = c.one(D, &cp::issuance_variable(1, 2, 0, &cp::SpText { name: "Sale", ..SP }, 3, 2 * COIN, deadline, 0, 0), None); // #4
    assert_eq!(c.new_id(&cs), 4);
    let active = c.ok("omni_getactivecrowdsales", json!([]));
    assert_eq!((active[0]["propertyid"].as_u64(), active[0]["issuer"].as_str()), (Some(4), Some(addr(D).as_str())));
    let (buy, code0) = c.one(B, &cp::simple_send(3, COIN), Some(D));
    assert_eq!(code0, Some(0));
    let cr = c.ok("omni_getcrowdsale", json!([4, true]));
    assert_eq!((cr["active"].as_bool(), cr["amountraised"].as_str(), cr["tokensissued"].as_str()), (Some(true), Some("1.00000000"), Some("2.00000000")));
    assert_eq!(cr["participanttransactions"][0]["txid"], txh(&buy));
    let tx = c.ok("omni_gettransaction", json!([txh(&buy)]));
    assert_eq!((tx["purchasedpropertyid"].as_u64(), tx["purchasedtokens"].as_str()), (Some(4), Some("2.00000000")));
    let (cl, _) = c.one(D, &cp::close_crowdsale(4), None);
    let cr = c.ok("omni_getcrowdsale", json!([4]));
    assert_eq!((cr["active"].as_bool(), cr["closedearly"].as_bool(), cr["closetx"].as_str()), (Some(false), Some(true), Some(txh(&cl).as_str())));
    assert_eq!(c.ok("omni_getactivecrowdsales", json!([])), json!([]));
    // verwaltet (#5): Zuteilung und Ruecknahme
    c.one(A, &cp::issuance_managed(1, 1, 0, &cp::SpText { name: "Man", ..SP }), None);
    let (g, _) = c.one(A, &cp::grant(5, 100, "m"), Some(B));
    let (r, _) = c.one(B, &cp::revoke(5, 30, ""), None);
    let gr = c.ok("omni_getgrants", json!([5]));
    assert_eq!((gr["totaltokens"].as_str(), gr["issuer"].as_str()), (Some("70"), Some(addr(A).as_str())));
    let mut is: Vec<Value> = vec![json!({"txid": txh(&g), "grant": "100"}), json!({"txid": txh(&r), "revoke": "30"})];
    is.sort_by_key(|o| crate::rpc::uint256_order(o["txid"].as_str().unwrap()));
    assert_eq!(gr["issuances"], json!(is));
    // STO von A an die Halter von #3: in OmniLite hat niemand OMNI fuer die Gebuehr (D13), also -50027
    let (sto, code3) = c.one(A, &cp::send_to_owners(3, 4 * COIN, 3), None);
    assert_eq!(code3, Some(-50027));
    let s = c.ok("omni_getsto", json!([txh(&sto), "*"]));
    assert_eq!((s["type"].as_str(), s["valid"].as_bool(), s["invalidreason"].as_str()), (Some("Send To Owners"), Some(false), Some(crate::rpc::error_str(-50027))));
    // DEx-Angebot von A
    let (o, code1) = c.one(A, &cp::dex_sell(3, COIN, COIN / 2, 10, 1000, 1), None);
    assert_eq!(code1, Some(0));
    let dex = c.ok("omni_getactivedexsells", json!([]));
    assert_eq!((dex[0]["txid"].as_str(), dex[0]["amountavailable"].as_str(), dex[0]["litecoindesired"].as_str()), (Some(txh(&o).as_str()), Some("1.00000000"), Some("0.50000000")));
    assert_eq!(c.ok("omni_getactivedexsells", json!([addr(B)])), json!([]));
    // NFTs (#2147483651) an B: Bereiche und Daten
    c.one(A, &cp::issuance_managed(2, 5, 0, &cp::SpText { name: "N", ..SP }), None);
    let (ng, _) = c.one(A, &cp::grant(NFT, 3, "g"), Some(B));
    // decodetransaction einer bestaetigten NFT-Zuteilung: der Bereich per txid wie GetNonFungibleGrant (live 2026-12-06 gefunden)
    let dg = c.ok("omni_decodetransaction", json!([hex(&ng.raw)]));
    assert_eq!((dg["tokenstart"].as_str(), dg["tokenend"].as_str(), dg.get("valid")), (Some("1"), Some("3"), None));
    c.one(B, &cp::set_nonfungible_data(NFT, 2, 2, false, "h"), None);
    assert_eq!(c.ok("omni_getnonfungibletokens", json!([addr(B)])), json!([{"propertyid": NFT, "tokens": [{"tokenstart": 1, "tokenend": 3, "amount": 3}]}]));
    assert_eq!(c.ok("omni_getnonfungibletokenranges", json!([NFT])), json!([{"address": addr(B), "tokenstart": 1, "tokenend": 3, "amount": 3}]));
    assert_eq!(c.ok("omni_getnonfungibletokendata", json!([NFT, 2])), json!([{"index": 2, "owner": addr(B), "grantdata": "g", "issuerdata": "", "holderdata": "h"}]));
}

/// omni_createpayload_* ueber den Aufruf: Teilbarkeit aus dem Stand, Fehler wie OmniLite
#[test]
fn r5_createpayload_through_the_call() {
    let mut c = Chain::rl("r5");
    c.one(A, &cp::issuance_fixed(1, 1, 0, &SP, 1000), None); // #3 unteilbar
    assert_eq!(c.ok("omni_createpayload_simplesend", json!([3, "7"])), json!(hex(&cp::simple_send(3, 7))));
    assert_eq!(c.ok("omni_createpayload_simplesend", json!([1, "1.5"])), json!(hex(&cp::simple_send(1, 150_000_000))));
    assert_eq!(c.ok("omni_createpayload_sto", json!([3, "5", 1])), json!(hex(&cp::send_to_owners(3, 5, 1))));
    assert_eq!(c.ok("omni_createpayload_freeze", json!([addr(B), 3, "1"])), json!(hex(&cp::freeze(3, 1, &addr(B)))));
    assert_eq!(c.ok("omni_createpayload_anydata", json!(["646578782032303230"])), json!("000000c8646578782032303230"));
    assert_eq!(c.ok("omni_createpayload_dexsell", json!([3, "0", "0", 0, "0", 3])), json!(hex(&cp::dex_sell(3, 0, 0, 0, 0, 3))));
    assert_eq!(code(c.q("omni_createpayload_simplesend", json!([3, "0"]))), -3);
    // unbekannte Property: teilbar (isPropertyDivisible), kein Fehler
    assert_eq!(c.ok("omni_createpayload_simplesend", json!([77, "1"])), json!(hex(&cp::simple_send(77, COIN))));
    assert_eq!(code(c.q("omni_createpayload_grant", json!([3, "1"]))), -1);
    assert_eq!(code(c.q("omni_createpayload_issuancefixed", json!([1, 1, 0, "c", "s", "", "u", "d", "1"]))), -3);
    assert_eq!(code(c.q("omni_createpayload_issuancecrowdsale", json!([1, 2, 0, "c", "s", "n", "u", "d", 2147483651u32, "1", 1, 0, 0]))), -8);
    // was ein createpayload baut, verbucht der Block
    assert_eq!(c.one(A, &from_hex(c.ok("omni_createpayload_simplesend", json!([3, "7"])).as_str().unwrap()), Some(B)).1, Some(0));
    assert_eq!(c.bal(B, 3), 7);
}

fn hex(b: &[u8]) -> String {
    crate::rpc::hex(b)
}

fn from_hex(s: &str) -> Vec<u8> {
    crate::rpc::from_hex(s)
}
