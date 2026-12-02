//! Etappe 3c, Schritt 1: DEx, MetaDEx, Gebuehren-Topf und Schwellen auf Omni-Core-Regtest (DEXMATH, FREEDEX,
//! TRADEALLPAIRS, FEES aus). Erwartete Werte aus /state/log/omni-state-3c-spec.md §8 (X*, M*, F*); Szenarien mit
//! aktivierten Funktionen kommen mit den Aktivierungen in 3d (Entscheidung des Nutzers).

use super::*;
use serde_json::Value;

pub(super) fn p_offer(version: u16, prop: u32, amount: u64, desired: u64, window: u8, min_fee: u64, sub: Option<u8>) -> Vec<u8> {
    let mut p = hdr(version, 20);
    p.extend(prop.to_be_bytes());
    p.extend(amount.to_be_bytes());
    p.extend(desired.to_be_bytes());
    p.push(window);
    p.extend(min_fee.to_be_bytes());
    if let Some(s) = sub {
        p.push(s);
    }
    p
}

pub(super) fn p_accept(version: u16, prop: u32, amount: u64) -> Vec<u8> {
    let mut p = hdr(version, 22);
    p.extend(prop.to_be_bytes());
    p.extend(amount.to_be_bytes());
    p
}

pub(super) fn p_trade(version: u16, tx_type: u16, prop: u32, amount: u64, dprop: u32, damount: u64) -> Vec<u8> {
    let mut p = hdr(version, tx_type);
    p.extend(prop.to_be_bytes());
    p.extend(amount.to_be_bytes());
    p.extend(dprop.to_be_bytes());
    p.extend(damount.to_be_bytes());
    p
}

pub(super) fn p_pair(prop: u32, dprop: u32) -> Vec<u8> {
    let mut p = hdr(0, 27);
    p.extend(prop.to_be_bytes());
    p.extend(dprop.to_be_bytes());
    p
}

pub(super) fn p_eco(eco: u8) -> Vec<u8> {
    let mut p = hdr(0, 28);
    p.push(eco);
    p
}

pub(super) const F: u64 = 10_000;

impl Chain {
    pub(super) fn spend_fee(&mut self, from: H, outputs: Vec<(u64, Vec<u8>)>, fee: u64) -> Tx {
        let (txid, vout, v) = self.utxo[&from];
        let used: u64 = outputs.iter().map(|o| o.0).sum();
        let mut outs = outputs;
        let change = v - used - fee;
        outs.push((change, p2pkh(from)));
        let n = outs.len() as u32 - 1;
        let t = raw_tx(&[(txid, vout)], &outs, 0);
        self.utxo.insert(from, (t.txid, n, change));
        t
    }

    /// Class C mit gewaehlter Miner-Gebuehr, eigener Block
    pub(super) fn one_fee(&mut self, from: H, payload: &[u8], to: Option<H>, fee: u64) -> (Tx, Option<i64>) {
        let mut outs = vec![(0, opreturn_omni(payload))];
        if let Some(t) = to {
            outs.push((546, p2pkh(t)));
        }
        let t = self.spend_fee(from, outs, fee);
        self.mine(vec![t.clone()]);
        let code = self.code(&t);
        (t, code)
    }

    /// Class A ohne Paket (Exodus-Marke zuerst, dann die Zahlungen, der Rest zurueck), eigener Block
    pub(super) fn pay(&mut self, from: H, pays: &[(H, u64)]) -> Tx {
        let mut outs = vec![(546, p2pkh(NET_EXODUS()))];
        outs.extend(pays.iter().map(|(h, v)| (*v, p2pkh(*h))));
        let t = self.spend(from, outs);
        self.mine(vec![t.clone()]);
        t
    }

    pub(super) fn tally(&self, h: H, prop: u32) -> [i64; 4] {
        self.omni.tally(&addr(h), prop).unwrap()
    }

    pub(super) fn rec(&self, t: &Tx) -> Value {
        self.omni.transaction(&t.txid.to_hex()).unwrap().unwrap_or(Value::Null)
    }

    pub(super) fn offer(&self, h: H, prop: u32) -> Option<Value> {
        self.omni.offer(&addr(h), prop).unwrap()
    }

    pub(super) fn accept(&self, seller: H, prop: u32, buyer: H) -> Option<Value> {
        self.omni.accept(&addr(seller), prop, &addr(buyer)).unwrap()
    }
}

/// Der erwartete Konsens-Hash: Guthaben (alle vier Plaetze) der Paare, dann die DEx/MetaDEx-Zeilen, dann 1, 2 und
/// die angelegten Properties mit Herausgeber
pub(super) fn want_hash(c: &Chain, pairs: &[(H, u32)], middle: &str, created: &[(u32, H)]) -> String {
    use sha2::{Digest, Sha256};
    let mut bal: Vec<(String, u32, [i64; 4])> = pairs.iter().map(|(h, p)| (addr(*h), *p, c.tally(*h, *p))).filter(|x| x.2 != [0; 4]).collect();
    bal.sort();
    let mut s = String::new();
    for (a, p, t) in bal {
        s += &format!("{a}|{p}|{}|{}|{}|{}", t[0], t[1], t[2], t[3]);
    }
    s += middle;
    s += &format!("1|{e}2|{e}", e = NET.exodus);
    for (id, h) in created {
        s += &format!("{id}|{}", addr(*h));
    }
    Sha256::digest(s.as_bytes()).iter().rev().map(|b| format!("{b:02x}")).collect()
}

pub(super) const E11: i64 = 100_000_000_000;

// ------------------------------------------------------------------ DEx

#[test]
fn x3_offer_accept_pay_as_omni_calculate_fee() {
    let mut c = chain_with_buyer("x3");
    c.fund(B, 50 * COIN);
    let (o, code) = c.one(A, &p_offer(1, OMNI, COIN, COIN, 10, F, Some(1)), None);
    assert_eq!(code, Some(0));
    assert_eq!(c.rec(&o)["action"], "new");
    assert_eq!(c.tally(A, OMNI), [E11 - 100_000_000, 100_000_000, 0, 0]);
    let (_, code) = c.one_fee(B, &p_accept(0, OMNI, COIN), Some(A), F);
    assert_eq!(code, Some(0));
    assert_eq!(c.tally(A, OMNI), [E11 - 100_000_000, 0, 100_000_000, 0]);
    let p = c.pay(B, &[(A, COIN)]);
    let r = c.rec(&p);
    assert_eq!((r["type"].as_str(), r["purchases"][0]["valid"].as_bool(), r["purchases"][0]["amount"].as_i64()), (Some("dex_payment"), Some(true), Some(100_000_000)));
    assert_eq!(r["purchases"][0]["vout"], 1);
    assert!(c.omni.block_txs(c.height).unwrap().contains(&p.txid.to_hex()));
    assert_eq!(c.bal(B, OMNI), 100_000_000);
    assert_eq!(c.tally(A, OMNI), [E11 - 100_000_000, 0, 0, 0]);
    // Annahme und (alles verkauft) Angebot weg: keine DEx-Zeilen im Hash
    assert!(c.offer(A, OMNI).is_none() && c.accept(A, OMNI, B).is_none());
    assert_eq!(c.omni.consensus_hash().unwrap(), want_hash(&c, &[(A, OMNI), (A, TOMNI), (B, OMNI)], "", &[]));
}

#[test]
fn x4_legacy_math_partial_and_over_payment_and_the_hash_lines() {
    let mut c = chain_with_buyer("x4");
    c.fund(B, 50 * COIN);
    let (o, _) = c.one(A, &p_offer(1, OMNI, 1_000_000_000, COIN, 10, F, Some(1)), None);
    assert_eq!(c.tally(A, OMNI), [99_000_000_000, 1_000_000_000, 0, 0]);
    c.one_fee(B, &p_accept(0, OMNI, 400_000_000), Some(A), F);
    assert_eq!(c.tally(A, OMNI), [99_000_000_000, 600_000_000, 400_000_000, 0]);
    let p = c.pay(B, &[(A, 20_000_000)]);
    assert_eq!(c.rec(&p)["purchases"][0]["amount"], 200_000_000);
    assert_eq!(c.accept(A, OMNI, B).unwrap()["remaining"], 200_000_000);
    // 0,3 BTC kaufen 3 OMNI, gedeckelt auf den Rest 2: Annahme weg, Angebot bleibt (Verkaufs-Reserve 6)
    let p = c.pay(B, &[(A, 30_000_000)]);
    assert_eq!(c.rec(&p)["purchases"][0]["amount"], 200_000_000);
    assert!(c.accept(A, OMNI, B).is_none());
    assert!(c.offer(A, OMNI).is_some());
    assert_eq!((c.tally(A, OMNI), c.bal(B, OMNI)), ([99_000_000_000, 600_000_000, 0, 0], 400_000_000));
    // eine neue Annahme, 1 sat kauft 10 Einheiten
    let (_, code) = c.one_fee(B, &p_accept(0, OMNI, 100_000_000), Some(A), F);
    assert_eq!(code, Some(0));
    let ablock = c.height;
    c.pay(B, &[(A, 1)]);
    assert_eq!(c.bal(B, OMNI), 400_000_010);
    assert_eq!(c.accept(A, OMNI, B).unwrap()["remaining"], 99_999_990);
    let ot = o.txid.to_hex();
    let mid = format!("{ot}|{a}|1|1000000000|100000000|10000|10{ot}|{b}|100000000|99999990|{ablock}", a = addr(A), b = addr(B));
    assert_eq!(c.omni.consensus_hash().unwrap(), want_hash(&c, &[(A, OMNI), (A, TOMNI), (B, OMNI)], &mid, &[]));
}

#[test]
fn x5_accept_expires_at_the_end_of_block_plus_window_and_a_reorg_brings_it_back() {
    let mut c = chain_with_buyer("x5");
    c.fund(B, 50 * COIN);
    c.one(A, &p_offer(1, OMNI, 1_000_000_000, COIN, 10, F, Some(1)), None);
    c.one_fee(B, &p_accept(0, OMNI, 400_000_000), Some(A), F);
    let h = c.height;
    c.mine_to(h + 9);
    assert!(c.accept(A, OMNI, B).is_some());
    // Zahlung in h+10 zaehlt noch, am Ende von h+10 laeuft der Rest ab (zurueck ins selbe Angebot)
    let coins = c.utxo.clone();
    let p = c.pay(B, &[(A, 10_000_000)]);
    assert_eq!(c.height, h + 10);
    assert_eq!(c.rec(&p)["purchases"][0]["amount"], 100_000_000);
    assert!(c.accept(A, OMNI, B).is_none());
    assert_eq!((c.tally(A, OMNI), c.bal(B, OMNI)), ([99_000_000_000, 900_000_000, 0, 0], 100_000_000));
    // Reorg ueber h+10: Annahme mit altem Rest zurueck
    c.pop();
    c.utxo = coins;
    assert_eq!(c.accept(A, OMNI, B).unwrap()["remaining"], 400_000_000);
    assert_eq!((c.tally(A, OMNI), c.bal(B, OMNI)), ([99_000_000_000, 600_000_000, 400_000_000, 0], 0));
    c.mine(vec![]);
    assert_eq!(c.tally(A, OMNI), [99_000_000_000, 1_000_000_000, 0, 0]);
    // in h+11 kauft eine Zahlung nichts mehr (und wird nicht verbucht)
    let p = c.pay(B, &[(A, 10_000_000)]);
    assert!(c.rec(&p).is_null());
    assert_eq!(c.bal(B, OMNI), 0);
}

#[test]
fn x6_update_with_an_open_accept_pays_the_old_price_and_returns_to_balance() {
    let mut c = chain_with_buyer("x6");
    c.fund(B, 50 * COIN);
    c.one(A, &p_offer(1, OMNI, 1_000_000_000, COIN, 10, F, Some(1)), None);
    c.one_fee(B, &p_accept(0, OMNI, 400_000_000), Some(A), F);
    let h = c.height;
    let (u, code) = c.one(A, &p_offer(0, OMNI, 500_000_000, COIN, 10, F, None), None);
    assert_eq!((code, c.rec(&u)["action"].as_str()), (Some(0), Some("update")));
    assert_eq!(c.tally(A, OMNI), [99_100_000_000, 500_000_000, 400_000_000, 0]);
    assert_eq!(c.offer(A, OMNI).unwrap()["txid"], u.txid.to_hex());
    c.pay(B, &[(A, 10_000_000)]);
    assert_eq!(c.bal(B, OMNI), 100_000_000);
    assert_eq!(c.tally(A, OMNI), [99_100_000_000, 500_000_000, 300_000_000, 0]);
    c.mine_to(h + 10);
    assert!(c.accept(A, OMNI, B).is_none());
    assert_eq!(c.tally(A, OMNI), [99_400_000_000, 500_000_000, 0, 0]);
}

#[test]
fn x7_dex_codes() {
    let mut c = chain_with_buyer("x7");
    c.fund(B, 50 * COIN);
    c.fund(C, 50 * COIN);
    c.one(A, &p_fixed(0, 1, 1, "P3", 1000), None); // #3
    let t = |c: &mut Chain, p: Vec<u8>| c.one(A, &p, None).1;
    assert_eq!(t(&mut c, p_offer(0, 3, 1, 1, 10, 0, None)), Some(-70047));
    assert_eq!(t(&mut c, p_offer(0, 0, 1, 1, 10, 0, None)), Some(-70022));
    assert_eq!(t(&mut c, p_offer(2, OMNI, 1, 1, 10, 0, Some(1))), Some(-70022));
    assert_eq!(t(&mut c, p_offer(0, OMNI, 1 << 63, 1, 10, 0, None)), Some(-70023));
    assert_eq!(t(&mut c, p_offer(1, OMNI, 1000, 1000, 10, 0, Some(1))), Some(0));
    assert_eq!(t(&mut c, p_offer(1, OMNI, 1000, 1000, 10, 0, Some(1))), Some(-70048));
    assert_eq!(t(&mut c, p_offer(1, OMNI, 1000, 1000, 10, 0, Some(4))), Some(-70048));
    for sub in [0u8, 2, 3] {
        assert_eq!(t(&mut c, p_offer(1, TOMNI, 1000, 1000, 10, 0, Some(sub))), Some(-70049));
    }
    assert_eq!(t(&mut c, p_offer(0, TOMNI, 0, 1000, 10, 0, None)), Some(-70049));
    assert_eq!(t(&mut c, p_offer(1, TOMNI, 1000, 1000, 0, 0, Some(1))), Some(-10101));
    assert_eq!(t(&mut c, p_offer(1, TOMNI, 1000, 0, 10, 0, Some(1))), Some(-10101));
    // B hat kein OMNI: 0 verfuegbar, Betrag auf 0 angepasst, -10000
    let (o, code) = c.one(B, &p_offer(1, OMNI, 1, 1, 10, 0, Some(1)), None);
    assert_eq!((code, c.rec(&o)["amount"].as_i64()), (Some(-10000), Some(0)));
    // v0-Aenderung mit gewuenscht 0: ungueltig, aber das alte Angebot ist weg und die Reserve zurueck
    assert_eq!(c.tally(A, OMNI)[1], 1000);
    assert_eq!(t(&mut c, p_offer(0, OMNI, 500, 0, 10, 0, None)), Some(-10101));
    assert!(c.offer(A, OMNI).is_none());
    assert_eq!(c.tally(A, OMNI), [E11, 0, 0, 0]);
    // 22
    c.one(A, &p_offer(1, OMNI, 1_000_000_000, COIN, 10, F, Some(1)), None);
    assert_eq!(c.one_fee(B, &p_accept(0, OMNI, 0), Some(A), F).1, Some(-20023));
    assert_eq!(c.one_fee(B, &p_accept(0, TOMNI, 1), Some(A), F).1, Some(-20015));
    let (txid, vout, _) = c.utxo[&B];
    let raw = raw_tx(&[(txid, vout)], &[(0, opreturn_omni(&p_accept(0, OMNI, 1)))], 0);
    c.mine(vec![raw.clone()]);
    assert_eq!((c.code(&raw), c.rec(&raw)["receiver"].as_str()), (Some(-20015), Some("")));
    c.fund(B, 50 * COIN);
    assert_eq!(c.one_fee(B, &p_accept(1, OMNI, 1), Some(A), F).1, Some(-20022));
    assert_eq!(c.one_fee(C, &p_accept(0, OMNI, 1), Some(A), F - 1).1, Some(-20105));
    assert_eq!(c.one_fee(B, &p_accept(0, OMNI, 1_000_000_000), Some(A), F).1, Some(0));
    assert_eq!(c.one_fee(B, &p_accept(0, OMNI, 1), Some(A), F).1, Some(-20205));
    let (t20010, code) = c.one_fee(C, &p_accept(0, OMNI, 1), Some(A), F);
    assert_eq!((code, c.rec(&t20010)["amount"].as_i64()), (Some(-20010), Some(0)));
}

#[test]
fn x8_one_tx_pays_two_sellers_three_times() {
    let mut c = chain_with_buyer("x8");
    c.fund(B, 50 * COIN);
    c.fund(D, 50 * COIN);
    c.one(A, &p_send(OMNI, 1_000_000_000), Some(D));
    for s in [A, D] {
        assert_eq!(c.one(s, &p_offer(1, OMNI, 1_000_000_000, COIN, 10, F, Some(1)), None).1, Some(0));
        assert_eq!(c.one_fee(B, &p_accept(0, OMNI, 1_000_000_000), Some(s), F).1, Some(0));
    }
    let p = c.pay(B, &[(A, 50_000_000), (D, COIN), (A, 60_000_000)]);
    let r = c.rec(&p);
    let got: Vec<(i64, String, i64)> = r["purchases"].as_array().unwrap().iter().map(|x| (x["vout"].as_i64().unwrap(), x["seller"].as_str().unwrap().to_string(), x["amount"].as_i64().unwrap())).collect();
    assert_eq!(got, vec![(1, addr(A), 500_000_000), (2, addr(D), 1_000_000_000), (3, addr(A), 500_000_000)]);
    assert_eq!(c.bal(B, OMNI), 2_000_000_000);
    for s in [A, D] {
        assert!(c.offer(s, OMNI).is_none() && c.accept(s, OMNI, B).is_none());
    }
}

#[test]
fn x9_what_counts_as_a_payment() {
    let mut c = chain_with_buyer("x9");
    c.fund(B, 150 * COIN);
    c.one(A, &p_offer(1, OMNI, 1_000_000_000, COIN, 50, F, Some(1)), None);
    c.one_fee(B, &p_accept(0, OMNI, 1_000_000_000), Some(A), F);
    // Class C mit Paket und Ausgang an A: keine Zahlung
    c.one(B, &p_send(TOMNI, 1), Some(A));
    // ohne Marke: keine Zahlung
    let t = c.spend(B, vec![(10_000_000, p2pkh(A))]);
    c.mine(vec![t.clone()]);
    assert!(c.rec(&t).is_null());
    assert_eq!(c.accept(A, OMNI, B).unwrap()["remaining"], 1_000_000_000);
    // moneyman + A: Kauf und Zahlung
    let m = hash_of(NET.moneyman.unwrap().0);
    let t = c.spend(B, vec![(COIN, p2pkh(m)), (10_000_000, p2pkh(A))]);
    c.mine(vec![t.clone()]);
    assert_eq!(c.rec(&t)["purchases"][0]["amount"], 100_000_000);
    assert_eq!((c.bal(B, OMNI), c.bal(B, TOMNI)), (10_000_000_000 + 100_000_000, 10_000_000_000));
    // ein P2PK-Ausgang an A's Schluessel zaehlt als Zahlung an A (ExtractDestination); hier ein erfundener Schluessel
    // mit gueltiger Groesse, dessen hash160 nicht A ist: keine Zahlung an A
    let mut pk = vec![33u8, 2];
    pk.extend([7u8; 32]);
    pk.push(0xac);
    let t = c.spend(B, vec![(546, p2pkh(NET_EXODUS())), (10_000_000, pk)]);
    c.mine(vec![t.clone()]);
    assert!(c.rec(&t).is_null());
}

#[test]
fn x9b_p2pk_output_pays_the_p2pkh_of_its_key() {
    // Verkaeufer S ist die P2PKH-Adresse von hash160(Schluessel); die Zahlung geht an das P2PK-Skript
    let mut key = vec![2u8];
    key.extend([9u8; 32]);
    let s: H = arcade_chain::hash::hash160(&key);
    let mut c = chain_with_buyer("x9b");
    c.fund(B, 50 * COIN);
    c.fund(s, 50 * COIN);
    c.one(A, &p_send(OMNI, 1_000_000_000), Some(s));
    c.one(s, &p_offer(1, OMNI, 1_000_000_000, COIN, 10, F, Some(1)), None);
    c.one_fee(B, &p_accept(0, OMNI, 1_000_000_000), Some(s), F);
    let mut script = vec![33u8];
    script.extend(&key);
    script.push(0xac);
    let t = c.spend(B, vec![(546, p2pkh(NET_EXODUS())), (COIN, script)]);
    c.mine(vec![t.clone()]);
    assert_eq!(c.rec(&t)["purchases"][0]["seller"], addr(s));
    assert_eq!(c.bal(B, OMNI), 1_000_000_000);
}

#[test]
fn x10_without_freedex_a_cancelled_offer_can_still_be_paid() {
    let mut c = chain_with_buyer("x10");
    c.fund(B, 50 * COIN);
    c.one(A, &p_offer(1, OMNI, 1_000_000_000, COIN, 10, F, Some(1)), None);
    c.one_fee(B, &p_accept(0, OMNI, 400_000_000), Some(A), F);
    let (_, code) = c.one(A, &p_offer(1, OMNI, 0, 0, 0, 0, Some(3)), None);
    assert_eq!(code, Some(0));
    assert!(c.offer(A, OMNI).is_none());
    assert_eq!(c.tally(A, OMNI), [99_600_000_000, 0, 400_000_000, 0]);
    c.pay(B, &[(A, 40_000_000)]);
    assert_eq!(c.bal(B, OMNI), 400_000_000);
    assert_eq!(c.tally(A, OMNI), [99_600_000_000, 0, 0, 0]);
    assert!(c.accept(A, OMNI, B).is_none());
}

#[test]
fn x11_legacy_desired_wraps_like_uint64() {
    let mut c = chain_with_buyer("x11");
    c.fund(C, 150 * COIN);
    let t = c.buy(C, 100 * COIN);
    c.mine(vec![t]);
    assert_eq!(c.bal(C, TOMNI), 1_000_000_000_000);
    let (o, code) = c.one(C, &p_offer(1, TOMNI, 2_000_000_000_000, 1_000_000_000, 10, 0, Some(1)), None);
    assert_eq!((code, c.rec(&o)["amount"].as_i64()), (Some(0), Some(1_000_000_000_000)));
    let off = c.offer(C, TOMNI).unwrap();
    assert_eq!((off["amount"].as_i64(), off["desired"].as_i64()), (Some(1_000_000_000_000), Some(1_937_910)));
    assert_eq!(c.tally(C, TOMNI), [0, 1_000_000_000_000, 0, 0]);
}

// ------------------------------------------------------------------ MetaDEx

#[test]
fn m1_m2_metadex_prices_and_omni_on_one_side() {
    let mut c = chain_with_buyer("mx1");
    c.one(A, &p_fixed(0, 1, 1, "P3", 10_000_000), None); // #3 unteilbar
    c.one(A, &p_fixed(0, 1, 2, "P4", 1_000_000_000_000), None); // #4 teilbar 10000.0
    c.one(A, &p_fixed(0, 1, 1, "P5", 10_000_000), None); // #5
    let t = |c: &mut Chain, p: Vec<u8>| c.one(A, &p, None).1;
    assert_eq!(t(&mut c, p_trade(0, 25, OMNI, 1_000_000_000, 4, 10_000_000_000)), Some(0));
    assert_eq!(t(&mut c, p_trade(0, 25, OMNI, 1_000_000_000, 3, 100)), Some(0));
    assert_eq!(t(&mut c, p_trade(0, 25, 3, 10, OMNI, 10_000_000_000)), Some(0));
    assert_eq!(t(&mut c, p_trade(0, 25, 5, 10, 3, 100)), Some(-80035));
    assert_eq!(c.tally(A, OMNI), [98_000_000_000, 0, 0, 2_000_000_000]);
    assert_eq!(c.tally(A, 3), [9_999_990, 0, 0, 10]);
    assert_eq!(c.tally(A, 5), [10_000_000, 0, 0, 0]);
    assert_eq!(c.omni.orders().unwrap().len(), 3);
    // M2 (omni_metadexphase3): #3 gegen OMNI gueltig, #3 gegen #4 ohne Paar-Freigabe nicht
    assert_eq!(t(&mut c, p_trade(0, 25, 3, 20, OMNI, 110_000_000)), Some(0));
    assert_eq!(t(&mut c, p_trade(0, 25, 3, 20, 4, 445_000_000)), Some(-80035));
}

/// C verkauft 3 #3 fuer 10 OMNI-Einheiten, A verkauft 5 Einheiten fuer 1 #3: 1 gekauft, 4 bezahlt, beide bleiben offen
fn m4_setup(tag: &str) -> (Chain, Tx, Tx) {
    let mut c = chain_with_buyer(tag);
    c.fund(C, 50 * COIN);
    let (t, _) = c.one(C, &p_fixed(0, 1, 1, "Three", 3), None);
    assert_eq!(c.new_id(&t), 3);
    let (mc, code) = c.one(C, &p_trade(0, 25, 3, 3, OMNI, 10), None);
    assert_eq!(code, Some(0));
    let (ta, code) = c.one(A, &p_trade(0, 25, OMNI, 5, 3, 1), None);
    assert_eq!(code, Some(0));
    (c, mc, ta)
}

#[test]
fn m4_rounding_leaves_a_crossed_book_and_the_hash_lines() {
    let (c, mc, ta) = m4_setup("mx4");
    assert_eq!(c.tally(C, 3), [0, 0, 0, 2]);
    assert_eq!(c.tally(C, OMNI), [4, 0, 0, 0]);
    assert_eq!(c.tally(A, OMNI), [E11 - 5, 0, 0, 1]);
    assert_eq!(c.tally(A, 3), [1, 0, 0, 0]);
    let m = &c.rec(&ta)["matches"][0];
    assert_eq!((m["maker_txid"].as_str(), m["paid"].as_i64(), m["received"].as_i64()), (Some(mc.txid.to_hex().as_str()), Some(4), Some(1)));
    let mut lines = vec![
        (mc.txid.to_hex(), format!("{}|{}|3|3|1|10|2", mc.txid.to_hex(), addr(C))),
        (ta.txid.to_hex(), format!("{}|{}|1|5|3|1|1", ta.txid.to_hex(), addr(A))),
    ];
    lines.sort();
    let mid: String = lines.into_iter().map(|x| x.1).collect();
    assert_eq!(c.omni.consensus_hash().unwrap(), want_hash(&c, &[(A, OMNI), (A, TOMNI), (A, 3), (C, OMNI), (C, 3)], &mid, &[(3, C)]));
}

#[test]
fn m8_a_reorg_restores_the_maker_and_all_slots() {
    let (mut c, mc, _) = m4_setup("mx8");
    c.pop();
    assert_eq!(c.tally(C, 3), [0, 0, 0, 3]);
    assert_eq!(c.tally(C, OMNI), [0, 0, 0, 0]);
    assert_eq!(c.tally(A, OMNI), [E11, 0, 0, 0]);
    let o = c.omni.orders().unwrap();
    assert_eq!((o.len(), o[0]["txid"].as_str(), o[0]["remaining"].as_i64()), (1, Some(mc.txid.to_hex().as_str()), Some(3)));
}

#[test]
fn m5_best_price_first_then_block_then_position() {
    let mut c = chain_with_buyer("mx5");
    c.fund(B, 50 * COIN);
    c.one(A, &p_fixed(0, 1, 1, "P3", 1000), None); // #3
    c.one(A, &p_send(OMNI, 1000), Some(B));
    let (o1, _) = c.one(A, &p_trade(0, 25, 3, 10, OMNI, 20), None); // Preis 2
    let o2 = c.omni(A, &p_trade(0, 25, 3, 10, OMNI, 10), None); // Preis 1
    let o3 = c.omni(A, &p_trade(0, 25, 3, 10, OMNI, 10), None); // Preis 1, spaeter im Block
    c.mine(vec![o2.clone(), o3.clone()]);
    assert_eq!((c.code(&o2), c.code(&o3)), (Some(0), Some(0)));
    let (tb, code) = c.one(B, &p_trade(0, 25, OMNI, 15, 3, 15), None);
    assert_eq!(code, Some(0));
    let makers: Vec<String> = c.rec(&tb)["matches"].as_array().unwrap().iter().map(|m| m["maker_txid"].as_str().unwrap().to_string()).collect();
    assert_eq!(makers, vec![o2.txid.to_hex(), o3.txid.to_hex()]);
    let left: Vec<(String, i64)> = c.omni.orders().unwrap().iter().map(|o| (o["txid"].as_str().unwrap().to_string(), o["remaining"].as_i64().unwrap())).collect();
    // Buchreihenfolge: Preis 1 (o3 mit Rest 5) vor Preis 2 (o1)
    assert_eq!(left, vec![(o3.txid.to_hex(), 5), (o1.txid.to_hex(), 10)]);
    assert_eq!((c.bal(B, 3), c.bal(B, OMNI)), (15, 985));
    assert_eq!(c.tally(A, 3), [970, 0, 0, 15]);
}

#[test]
fn m6_cancels_and_a_reorg_reloads_the_book_like_omni_core() {
    let mut c = chain_with_buyer("mx6");
    c.fund(B, 50 * COIN);
    c.one(A, &p_fixed(0, 1, 1, "P3", 1000), None); // #3
    c.one(A, &p_fixed(0, 1, 1, "P4", 1000), None); // #4
    let (t, _) = c.one(A, &p_fixed(0, 2, 1, "T", 1000), None);
    let tid = c.new_id(&t);
    let t = |c: &mut Chain, from: H, p: Vec<u8>| c.one(from, &p, None).1;
    assert_eq!(t(&mut c, A, p_trade(0, 25, 3, 10, OMNI, 20)), Some(0));
    assert_eq!(t(&mut c, A, p_trade(0, 25, 3, 7, OMNI, 7)), Some(0));
    assert_eq!(t(&mut c, A, p_trade(0, 25, tid, 5, TOMNI, 5)), Some(0));
    assert_eq!(c.tally(A, 3), [983, 0, 0, 17]);
    // 26 zum Preis 1 fuer 2 (= 10 fuer 20): nur die erste
    assert_eq!(t(&mut c, A, p_trade(0, 26, 3, 1, OMNI, 2)), Some(0));
    assert_eq!(c.tally(A, 3), [993, 0, 0, 7]);
    assert_eq!(t(&mut c, A, p_trade(0, 26, 3, 1, OMNI, 3)), Some(-81020));
    assert_eq!(t(&mut c, A, p_trade(0, 26, 4, 1, OMNI, 2)), Some(-81021));
    assert_eq!(t(&mut c, A, p_pair(3, OMNI)), Some(0));
    assert_eq!(t(&mut c, A, p_pair(3, OMNI)), Some(-81030));
    assert_eq!(t(&mut c, A, p_eco(1)), Some(-81040));
    assert_eq!(t(&mut c, A, p_eco(2)), Some(0));
    assert_eq!((c.tally(A, 3), c.tally(A, tid)), ([1000, 0, 0, 0], [1000, 0, 0, 0]));
    assert_eq!(t(&mut c, A, p_eco(0)), Some(-80022));
    assert_eq!(t(&mut c, A, p_eco(3)), Some(-80021));
    assert_eq!(t(&mut c, B, p_trade(0, 26, 3, 1, OMNI, 2)), Some(-81020));
    assert_eq!(t(&mut c, B, p_pair(3, OMNI)), Some(-81030));
    // Omni Core laedt das Buch bei einer Reorg neu: leere Eintraege sind dann weg (-81021/-81031)
    c.mine(vec![]);
    c.pop();
    assert_eq!(t(&mut c, B, p_trade(0, 26, 3, 1, OMNI, 2)), Some(-81021));
    assert_eq!(t(&mut c, B, p_pair(3, OMNI)), Some(-81031));
}

#[test]
fn m7_trade_codes() {
    let mut c = chain_with_buyer("mx7");
    c.one(A, &p_fixed(0, 1, 1, "P3", 1000), None); // #3
    c.one(A, &p_fixed(0, 1, 1, "P4", 1000), None); // #4
    let (t, _) = c.one(A, &p_fixed(0, 2, 1, "T", 1000), None);
    let tid = c.new_id(&t);
    let (t, _) = c.one(A, &p_managed(0, 1, 5, "Nft"), None);
    let nft = c.new_id(&t);
    let t = |c: &mut Chain, p: Vec<u8>| c.one(A, &p, None).1;
    assert_eq!(t(&mut c, p_trade(1, 25, 3, 1, OMNI, 1)), Some(-80022));
    assert_eq!(t(&mut c, p_trade(0, 25, 0, 1, OMNI, 1)), Some(-80022));
    assert_eq!(t(&mut c, p_trade(0, 25, nft, 1, OMNI, 1)), Some(-82027));
    assert_eq!(t(&mut c, p_trade(0, 25, 3, 1, 3, 1)), Some(-80029));
    assert_eq!(t(&mut c, p_trade(0, 25, 3, 1, tid, 1)), Some(-80030));
    assert_eq!(t(&mut c, p_trade(0, 25, 99, 1, OMNI, 1)), Some(-80031));
    assert_eq!(t(&mut c, p_trade(0, 25, 3, 1, 99, 1)), Some(-80032));
    assert_eq!(t(&mut c, p_trade(0, 25, 3, 0, OMNI, 1)), Some(-80033));
    assert_eq!(t(&mut c, p_trade(0, 25, 3, 1 << 63, OMNI, 1)), Some(-80033));
    assert_eq!(t(&mut c, p_trade(0, 25, 3, 1, OMNI, 0)), Some(-80034));
    assert_eq!(t(&mut c, p_trade(0, 25, 3, 1, 4, 1)), Some(-80035));
    assert_eq!(t(&mut c, p_trade(0, 25, 3, 1001, OMNI, 1)), Some(-80025));
    c.omni.set_frozen(&addr(A), 3, true).unwrap();
    assert_eq!(t(&mut c, p_trade(0, 25, 3, 1, OMNI, 1)), Some(-9003));
    c.omni.set_frozen(&addr(A), 3, false).unwrap();
    assert_eq!(t(&mut c, p_trade(0, 25, 3, 1, OMNI, 1)), Some(0));
}

// ------------------------------------------------------------------ Schwellen und Gebuehren-Topf

#[test]
fn f5_thresholds_at_creation_and_not_taken_back_by_a_reorg() {
    let mut c = chain_with_buyer("fx5");
    let mut coins = c.utxo.clone();
    for (name, ty, n, want) in [("A", 1u16, 99_999u64, 1i64), ("B", 1, 10_000_000, 100), ("C", 2, 1_000_000_000_000, 10_000_000)] {
        coins = c.utxo.clone();
        let (t, _) = c.one(A, &p_fixed(0, 1, ty, name, n), None);
        assert_eq!(c.omni.threshold(c.new_id(&t)).unwrap(), want);
    }
    // ohne Dev-OMNI und ohne STO v0: die OMNI-Schwelle ist nie gesetzt
    assert_eq!(c.omni.threshold(OMNI).unwrap(), 0);
    c.pop();
    c.utxo = coins;
    assert_eq!(c.omni.threshold(5).unwrap(), 10_000_000, "wie Omni Cores Speicher: eine Reorg setzt nicht zurueck");
    assert!(c.omni.property(5).unwrap().is_none());
    // STO v0 setzt die OMNI-Schwelle (auch das Test-Oekosystem nicht: immer Property 1)
    c.fund(B, 50 * COIN);
    c.one(A, &p_send(3, 10), Some(B));
    assert_eq!(c.one(A, &p_sto(0, 3, 5, None), None).1, Some(0));
    assert_eq!(c.omni.threshold(OMNI).unwrap(), c.omni.units(OMNI).unwrap() / 100_000);
    assert_eq!(c.omni.threshold(TOMNI).unwrap(), 0);
}

#[test]
fn f5b_dev_omni_sets_the_omni_threshold_every_block() {
    let mut c = Chain::new("fx5b", true);
    c.fund(A, 50 * COIN);
    c.mine_to(101);
    assert_eq!(c.omni.threshold(OMNI).unwrap(), (c.omni.units(OMNI).unwrap() / 100_000).max(1));
    assert!(c.omni.units(OMNI).unwrap() > 0);
}
