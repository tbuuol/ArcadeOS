//! Etappe 3d, Schritt 1: eindeutige Tokens, Einfrieren, Delegierte, Typ 200, Aktivierungen/Deaktivierungen/Hinweise, die
//! Reorgs wie Omni Core, und die 3c-Szenarien, die eine Aktivierung brauchen. Erwartete Werte aus
//! /state/log/omni-state-3d-spec.md §11 (N*, Z*, G*, D1, A*, E*) und -3c-spec.md §8 (X1, X2, X10, X12, X13, M2, M3, F3, F4);
//! die Hoehen sind verschoben (unsere Kette kauft in Block 102).

use super::s3c::*;
use super::*;
use crate::params::OmniNet;
use serde_json::{json, Value};

const GG: H = [0x67; 20];
const NN: H = [0x6e; 20];
const EE: H = [0xe1; 20];
const FA: H = [0xfa; 20];
const SS: H = [0x53; 20];
const UU: H = [0x75; 20];
const NFT: u32 = 2_147_483_651;

fn hx(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

pub(super) fn p_nsend(prop: u32, s: u64, e: u64) -> Vec<u8> {
    let mut p = hdr(0, 5);
    p.extend(prop.to_be_bytes());
    p.extend(s.to_be_bytes());
    p.extend(e.to_be_bytes());
    p
}

pub(super) fn p_ndata(version: u16, prop: u32, s: u64, e: u64, ty: u8, data: &str) -> Vec<u8> {
    let mut p = hdr(version, 201);
    p.extend(prop.to_be_bytes());
    p.extend(s.to_be_bytes());
    p.extend(e.to_be_bytes());
    p.push(ty);
    p.extend(data.as_bytes());
    p.push(0);
    p
}

pub(super) fn p_grant(prop: u32, amount: u64, data: &str) -> Vec<u8> {
    let mut p = p_amount(0, 55, prop, amount);
    p.extend(data.as_bytes());
    p.push(0);
    p
}

pub(super) fn p_freeze(tx_type: u16, prop: u32, amount: u64, version_byte: u8, h: H) -> Vec<u8> {
    let mut p = hdr(0, tx_type);
    p.extend(prop.to_be_bytes());
    p.extend(amount.to_be_bytes());
    p.push(version_byte);
    p.extend(h);
    p
}

pub(super) fn p_act(version: u16, feature: u16, block: u32, min_version: u32) -> Vec<u8> {
    let mut p = hdr(version, 65534);
    p.extend(feature.to_be_bytes());
    p.extend(block.to_be_bytes());
    p.extend(min_version.to_be_bytes());
    p
}

pub(super) fn p_deact(feature: u16) -> Vec<u8> {
    let mut p = hdr(65535, 65533);
    p.extend(feature.to_be_bytes());
    p
}

pub(super) fn p_alert(alert_type: u16, expiry: u32, text: &str) -> Vec<u8> {
    let mut p = hdr(65535, 65535);
    p.extend(alert_type.to_be_bytes());
    p.extend(expiry.to_be_bytes());
    p.extend(text.as_bytes());
    p.push(0);
    p
}

impl Chain {
    /// Ein Netz mit anderen Parametern (etwa ohne berechtigte Absender)
    fn with_net(tag: &str, net: &'static OmniNet) -> Chain {
        Chain::start(tag, OmniSink::new(net).without_dev_omni())
    }

    /// Eine Transaktion in einem eigenen Block, der gleich wieder durch einen leeren ersetzt wird (eine Reorg); ihr Code
    fn one_orphaned(&mut self, from: H, payload: &[u8], to: Option<H>) -> Option<i64> {
        let saved = self.utxo.clone();
        let (_, code) = self.one(from, payload, to);
        self.pop();
        self.utxo = saved;
        self.mine(vec![]);
        code
    }

    /// 65534 von A, im naechsten Block, mit dem Aktivierungsblock +7 wie die Funktionstests: (Code, Aktivierungsblock)
    pub(super) fn act(&mut self, feature: u16, min_version: u32) -> (Option<i64>, u32) {
        let ab = self.height + 1 + 7;
        let (_, code) = self.one(A, &p_act(65535, feature, ab, min_version), None);
        (code, ab)
    }

    /// Feature aktivieren und bis zum Aktivierungsblock weiterbauen
    pub(super) fn activate(&mut self, feature: u16) {
        let (code, ab) = self.act(feature, 999);
        assert_eq!(code, Some(0), "Aktivierung {feature}");
        self.mine_to(ab);
    }

    pub(super) fn acts(&self) -> Value {
        self.omni.activations().unwrap()
    }

    pub(super) fn owners(&self, prop: u32) -> Vec<(i64, i64, String)> {
        self.omni.nft_ranges(prop, b'R').unwrap()
    }

    /// Der Wert des ersten Bereichs (Schluessel-Reihenfolge), der den Token enthaelt
    pub(super) fn nval(&self, prop: u32, id: i64, ty: u8) -> String {
        self.omni.nft_ranges(prop, ty).unwrap().into_iter().find(|(s, e, _)| id >= *s && id <= *e).map(|x| x.2).unwrap_or_default()
    }

    fn delegate(&self, prop: u32) -> String {
        self.omni.property(prop).unwrap().unwrap()["delegate"].as_str().unwrap().to_string()
    }
}

fn r(s: i64, e: i64, h: H) -> (i64, i64, String) {
    (s, e, addr(h))
}

// ------------------------------------------------------------------ NFT

/// N1 (omni_nonfungibletokens.py 27-397)
fn n1_setup(tag: &str) -> Chain {
    let mut c = chain_with_buyer(tag);
    for h in [GG, D, NN] {
        c.fund(h, 50 * COIN);
    }
    let (t, code) = c.one(A, &p_managed(0, 2, 5, "TESTTOKEN"), None);
    assert_eq!((code, c.new_id(&t)), (Some(0), NFT));
    let (t, code) = c.one(A, &p_grant(NFT, 100, ""), None);
    let rec = c.rec(&t);
    assert_eq!((code, rec["tokenstart"].as_i64(), rec["tokenend"].as_i64(), rec["grantdata"].as_str()), (Some(0), Some(1), Some(100), Some("")));
    assert_eq!(c.owners(NFT), vec![r(1, 100, A)]);
    assert_eq!(c.one(A, &p_grant(NFT, 1, "Test grantdata"), None).1, Some(0));
    assert_eq!(c.owners(NFT), vec![r(1, 101, A)]);
    let (t, _) = c.one(A, &p_grant(NFT, 99, "Different grantdata"), None);
    assert_eq!((c.rec(&t)["tokenstart"].as_i64(), c.rec(&t)["tokenend"].as_i64()), (Some(102), Some(200)));
    assert_eq!(c.owners(NFT), vec![r(1, 200, A)]);
    let (t, _) = c.one(A, &p_grant(NFT, 100, "Multiple grantdata"), Some(GG));
    assert_eq!((c.rec(&t)["tokenstart"].as_i64(), c.rec(&t)["tokenend"].as_i64()), (Some(201), Some(300)));
    assert_eq!(c.owners(NFT), vec![r(1, 200, A), r(201, 300, GG)]);
    assert_eq!((c.bal(A, NFT), c.bal(GG, NFT)), (200, 100));
    // ein Block, drei Sendungen
    let t1 = c.omni(A, &p_nsend(NFT, 1, 10), Some(D));
    let t2 = c.omni(A, &p_nsend(NFT, 101, 101), Some(D));
    let t3 = c.omni(GG, &p_nsend(NFT, 201, 210), Some(D));
    c.mine(vec![t1.clone(), t2.clone(), t3.clone()]);
    assert_eq!((c.code(&t1), c.code(&t2), c.code(&t3)), (Some(0), Some(0), Some(0)));
    assert_eq!(c.owners(NFT), vec![r(1, 10, D), r(11, 100, A), r(101, 101, D), r(102, 200, A), r(201, 210, D), r(211, 300, GG)]);
    assert_eq!((c.bal(A, NFT), c.bal(D, NFT), c.bal(GG, NFT)), (189, 21, 90));
    assert_eq!(c.one(A, &p_nsend(NFT, 101, 101), Some(D)).1, Some(-60026));
    assert_eq!(c.one(A, &p_nsend(NFT, 102, 111), Some(NN)).1, Some(0));
    assert_eq!(c.owners(NFT)[3..5], [r(102, 111, NN), r(112, 200, A)]);
    assert_eq!((c.bal(A, NFT), c.bal(NN, NFT)), (179, 10));
    // Halter-Daten (N), dann Herausgeber-Daten (A, ueberlappend)
    assert_eq!(c.one(NN, &p_ndata(0, NFT, 102, 102, 0, "Test holderdata"), None).1, Some(0));
    assert_eq!(c.one(NN, &p_ndata(0, NFT, 102, 111, 0, "New holderdata"), None).1, Some(0));
    assert_eq!(c.omni.nft_ranges(NFT, b'H').unwrap(), vec![(102, 111, "New holderdata".to_string())]);
    assert_eq!(c.one(NN, &p_ndata(0, NFT, 106, 106, 0, "Even newer holderdata"), None).1, Some(0));
    assert_eq!(
        c.omni.nft_ranges(NFT, b'H').unwrap(),
        vec![(102, 105, "New holderdata".to_string()), (106, 106, "Even newer holderdata".to_string()), (107, 111, "New holderdata".to_string())]
    );
    assert_eq!(c.one(A, &p_ndata(0, NFT, 106, 106, 1, "Test issuerdata"), None).1, Some(0));
    assert_eq!(c.one(A, &p_ndata(0, NFT, 101, 112, 1, "Different issuerdata"), None).1, Some(0));
    assert_eq!(c.omni.nft_ranges(NFT, b'I').unwrap(), vec![(101, 112, "Different issuerdata".to_string()), (106, 106, "Test issuerdata".to_string())]);
    assert_eq!(c.one(NN, &p_nsend(NFT, 106, 111), Some(D)).1, Some(0));
    c
}

#[test]
fn n1_nonfungible_tokens_like_the_functional_test() {
    let c = n1_setup("n1");
    assert_eq!(
        c.owners(NFT),
        vec![r(1, 10, D), r(11, 100, A), r(101, 101, D), r(102, 105, NN), r(106, 111, D), r(112, 200, A), r(201, 210, D), r(211, 300, GG)]
    );
    assert_eq!((c.bal(A, NFT), c.bal(D, NFT), c.bal(NN, NFT), c.bal(GG, NFT)), (179, 27, 4, 90));
    assert_eq!(c.omni.units(NFT).unwrap(), 300);
    assert_eq!((c.nval(NFT, 106, b'R'), c.nval(NFT, 106, b'G'), c.nval(NFT, 106, b'I'), c.nval(NFT, 106, b'H')), (addr(D), "Different grantdata".into(), "Different issuerdata".into(), "Even newer holderdata".into()));
    assert_eq!(c.nval(NFT, 111, b'H'), "New holderdata");
    assert_eq!(c.nval(NFT, 113, b'I'), "");
    assert_eq!((c.nval(NFT, 1, b'R'), c.nval(NFT, 1, b'G'), c.nval(NFT, 1, b'I'), c.nval(NFT, 1, b'H')), (addr(D), String::new(), String::new(), String::new()));
    assert_eq!((c.nval(NFT, 300, b'R'), c.nval(NFT, 300, b'G')), (addr(GG), "Multiple grantdata".into()));
}

#[test]
fn n2_n3_n5_send_data_and_grant_codes() {
    let mut c = n1_setup("n2");
    c.fund(EE, 50 * COIN);
    let (t, _) = c.one(A, &p_fixed(0, 2, 1, "Fungible", 1000), None);
    let fung = c.new_id(&t);
    // N3: 201
    assert_eq!(c.one(GG, &p_ndata(0, NFT, 1, 1, 1, "x"), None).1, Some(0), "Herausgeber-Daten ohne Pruefung");
    assert_eq!(c.nval(NFT, 1, b'I'), "x");
    assert_eq!(c.one(NN, &p_ndata(0, NFT, 300, 300, 2, "y"), None).1, Some(0));
    assert_eq!(c.nval(NFT, 300, b'I'), "y");
    assert_eq!(c.one(GG, &p_ndata(0, NFT, 1, 1, 0, "z"), None).1, Some(-60026));
    assert_eq!(c.one(A, &p_ndata(0, fung, 1, 1, 1, "z"), None).1, Some(-82027));
    assert_eq!(c.one(A, &p_ndata(1, NFT, 1, 1, 1, "z"), None).1, Some(-60022));
    // N2: 5
    let mut v1 = p_nsend(NFT, 1, 1);
    v1[1] = 1;
    assert_eq!(c.one(D, &v1, Some(A)).1, Some(-60022));
    assert_eq!(c.one(A, &p_nsend(fung, 1, 1), Some(D)).1, Some(-82027));
    for (s, e) in [(0, 5), (1, 1 << 63), (5, 3)] {
        assert_eq!(c.one(D, &p_nsend(NFT, s, e), Some(A)).1, Some(-60023));
    }
    assert_eq!(c.one(A, &p_nsend(NFT, 1, 10), Some(D)).1, Some(-60026));
    assert_eq!(c.one(D, &p_nsend(NFT, 11, 12), Some(A)).1, Some(-60026));
    assert_eq!(c.one(EE, &p_nsend(NFT, 300, 300), Some(A)).1, Some(-60025));
    let before = c.owners(NFT);
    assert_eq!(c.one(D, &p_nsend(NFT, 1, 10), None).1, Some(0), "an sich selbst");
    assert_eq!((c.owners(NFT), c.bal(D, NFT)), (before, 27));
    // N5: Zuteilungen und andere Typen auf der eindeutigen Property
    assert_eq!(c.one(GG, &p_grant(NFT, 1, ""), None).1, Some(-82043));
    assert_eq!(c.one(A, &p_grant(NFT, i64::MAX as u64 - 299, ""), None).1, Some(-82044));
    assert_eq!(c.one(D, &p_amount(0, 56, NFT, 1), None).1, Some(-82027));
    assert_eq!(c.one(A, &p_prop(0, 70, NFT), Some(GG)).1, Some(-82027));
    // Einfrieren geht auch auf einer eindeutigen Property; dann -9003
    assert_eq!(c.one(A, &p_prop(0, 71, NFT), None).1, Some(0));
    assert_eq!(c.one(A, &p_freeze(185, NFT, 0, 111, D), None).1, Some(0));
    assert_eq!(c.one(D, &p_nsend(NFT, 1, 1), Some(A)).1, Some(-9003));
}

#[test]
fn n4_send_all_moves_nft_tallies_but_not_ranges() {
    let mut c = n1_setup("n4");
    c.fund(EE, 50 * COIN);
    assert_eq!(c.one(D, &p_send_all(0, 2), Some(EE)).1, Some(0));
    assert_eq!((c.bal(EE, NFT), c.bal(D, NFT)), (27, 0));
    assert_eq!(c.nval(NFT, 1, b'R'), addr(D));
    assert_eq!(c.one(D, &p_nsend(NFT, 1, 1), Some(A)).1, Some(-60025));
    assert_eq!(c.one(EE, &p_nsend(NFT, 1, 1), Some(A)).1, Some(-60026));
}

#[test]
fn n6_a_normal_reorg_over_an_nft_grant_stops_the_index_like_omni_core() {
    let mut c = chain_with_buyer("n6");
    c.one(A, &p_managed(0, 2, 5, "T"), None);
    c.one(A, &p_grant(NFT, 10, ""), None);
    let saved = c.utxo.clone();
    assert_eq!(c.one(A, &p_grant(NFT, 5, "g"), Some(GG)).1, Some(0));
    c.pop();
    c.utxo = saved;
    // die NFT-Datenbank bleibt, das Guthaben ist zurueck
    assert_eq!(c.owners(NFT), vec![r(1, 10, A), r(11, 15, GG)]);
    assert_eq!((c.bal(GG, NFT), c.omni.units(NFT).unwrap()), (0, 10));
    let err = c.try_mine(vec![]).unwrap_err();
    assert!(err.contains("Failed sanity check on property 2147483651 (10 != 15)"), "{err}");
}

#[test]
fn n7_a_reorg_over_a_freeze_tx_rebuilds_the_nft_db() {
    let mut c = chain_with_buyer("n7");
    c.one(A, &p_managed(0, 2, 5, "T"), None);
    c.one(A, &p_grant(NFT, 10, "a"), None);
    let saved = c.utxo.clone();
    let t1 = c.omni(A, &p_grant(NFT, 5, "g"), Some(GG));
    let t2 = c.omni(A, &p_prop(0, 71, NFT), None);
    c.mine(vec![t1, t2]);
    c.pop();
    c.utxo = saved;
    c.mine(vec![]);
    assert_eq!(c.owners(NFT), vec![r(1, 10, A)]);
    assert_eq!(c.omni.nft_ranges(NFT, b'G').unwrap(), vec![(1, 10, "a".to_string())]);
    c.mine(vec![]);
}

// ------------------------------------------------------------------ Einfrieren

/// Z1 (omni_freeze.py 44-339)
#[test]
fn z1_freezing_like_the_functional_test_with_its_reorgs() {
    let mut c = chain_with_buyer("z1");
    c.fund(FA, 50 * COIN);
    let (t, _) = c.one(A, &p_managed(0, 1, 1, "TestProperty"), None);
    assert_eq!(c.new_id(&t), 3);
    assert_eq!(c.one(A, &p_amount(0, 55, 3, 1000), Some(FA)).1, Some(0));
    let fr = |c: &mut Chain, ty: u16| c.one(A, &p_freeze(ty, 3, 1234, 111, FA), None).1;
    let send = |c: &mut Chain, n: u64| c.one(FA, &p_send(3, n), Some(A)).1;
    assert_eq!(fr(&mut c, 185), Some(-82047));
    assert_eq!(c.one(A, &p_prop(0, 71, 3), None).1, Some(0));
    assert_eq!(c.omni.freezing(3).unwrap(), vec![c.height]);
    assert_eq!(fr(&mut c, 185), Some(0));
    assert!(c.omni.frozen(&addr(FA), 3).unwrap());
    assert_eq!(send(&mut c, 50), Some(-9003));
    assert_eq!(c.bal(FA, 3), 1000);
    assert_eq!(fr(&mut c, 186), Some(0));
    assert_eq!(send(&mut c, 50), Some(0));
    assert_eq!(c.bal(FA, 3), 950);
    assert_eq!(fr(&mut c, 185), Some(0));
    assert_eq!(c.one(A, &p_prop(0, 72, 3), None).1, Some(0));
    assert!(c.omni.freezing(3).unwrap().is_empty());
    assert!(!c.omni.frozen(&addr(FA), 3).unwrap());
    assert_eq!(send(&mut c, 30), Some(0));
    assert_eq!(c.bal(FA, 3), 920);
    assert_eq!(fr(&mut c, 185), Some(-82047));
    // Wartezeit (Feature 14)
    c.activate(14);
    let h71 = c.height + 1;
    assert_eq!(c.one(A, &p_prop(0, 71, 3), None).1, Some(0));
    assert_eq!(c.omni.freezing(3).unwrap(), vec![h71 + 10]);
    assert_eq!(fr(&mut c, 185), Some(-82047));
    c.mine_to(h71 + 9);
    assert_eq!(fr(&mut c, 185), Some(0), "ab liveBlock");
    assert_eq!(c.one(FA, &p_send_all(0, 1), Some(A)).1, Some(-83055));
    assert_eq!(c.bal(FA, 3), 920);
    // Reorg ueber ein 186: wieder eingefroren
    assert_eq!(c.one_orphaned(A, &p_freeze(186, 3, 1234, 111, FA), None), Some(0));
    assert!(c.omni.frozen(&addr(FA), 3).unwrap());
    assert_eq!(send(&mut c, 30), Some(-9003));
    assert_eq!(fr(&mut c, 186), Some(0));
    c.mine_to(c.height + 3);
    // Reorg ueber ein 185: nicht eingefroren
    assert_eq!(c.one_orphaned(A, &p_freeze(185, 3, 1234, 111, FA), None), Some(0));
    assert!(!c.omni.frozen(&addr(FA), 3).unwrap());
    assert_eq!(send(&mut c, 30), Some(0));
    assert_eq!(c.bal(FA, 3), 890);
    // Reorg ueber ein 72: wieder erlaubt und wieder eingefroren
    assert_eq!(fr(&mut c, 185), Some(0));
    assert_eq!(c.one_orphaned(A, &p_prop(0, 72, 3), None), Some(0));
    assert_eq!(c.omni.freezing(3).unwrap(), vec![h71 + 10]);
    assert!(c.omni.frozen(&addr(FA), 3).unwrap());
    assert_eq!(c.one(A, &p_prop(0, 72, 3), None).1, Some(0));
    assert!(c.omni.freezing(3).unwrap().is_empty());
    // Reorg ueber ein 71 mit Wartezeit: nie erlaubt
    assert_eq!(c.one_orphaned(A, &p_prop(0, 71, 3), None), Some(0));
    c.mine_to(c.height + 20);
    assert!(c.omni.freezing(3).unwrap().is_empty());
}

#[test]
fn z2_z3_freeze_codes_and_the_issuer_freezing_itself() {
    let mut c = chain_with_buyer("z2");
    c.fund(FA, 50 * COIN);
    c.one(A, &p_managed(0, 1, 1, "M"), None); // #3
    c.one(A, &p_fixed(0, 1, 1, "Fixed", 10), None); // #4
    c.one(A, &p_amount(0, 55, 3, 1000), Some(FA));
    assert_eq!(c.one(FA, &p_prop(0, 71, 3), None).1, Some(-82043));
    assert_eq!(c.one(A, &p_prop(0, 71, OMNI), None).1, Some(-82042));
    assert_eq!(c.one(A, &p_prop(0, 71, 4), None).1, Some(-82042));
    assert_eq!(c.one(A, &p_prop(0, 71, 99), None).1, Some(-82024));
    assert_eq!(c.one(A, &p_prop(1, 71, 3), None).1, Some(-82022));
    assert_eq!(c.one(A, &p_prop(0, 72, 3), None).1, Some(-82047));
    assert_eq!(c.one(A, &p_freeze(185, 3, 0, 111, FA), None).1, Some(-82047));
    assert_eq!(c.one(A, &p_prop(0, 71, 3), None).1, Some(0));
    assert_eq!(c.one(A, &p_prop(0, 71, 3), None).1, Some(-82049));
    assert_eq!(c.one(A, &p_freeze(186, 3, 0, 111, FA), None).1, Some(-82048));
    assert_eq!(c.one(A, &p_freeze(185, 3, 0, 111, FA), None).1, Some(0));
    assert_eq!(c.one(A, &p_freeze(185, 3, 0, 111, FA), None).1, Some(-82050));
    assert_eq!(c.one(A, &p_freeze(185, 3, 0, 0, FA), None).1, None, "Versionsbyte 0 auf Regtest: nicht lesbar");
    c.one(A, &p_prop(0, 73, 3), Some(D));
    assert_eq!(c.one(A, &p_freeze(186, 3, 0, 111, FA), None).1, Some(-82043), "mit Delegiertem nur er");
    // Z3: der Herausgeber friert sich selbst ein (ueber den Delegierten D)
    c.fund(D, 50 * COIN);
    assert_eq!(c.one(D, &p_freeze(185, 3, 0, 111, A), None).1, Some(0));
    assert_eq!(c.one(A, &p_amount(0, 55, 3, 1), None).1, Some(-9003));
    assert_eq!(c.one(A, &p_prop(0, 72, 3), None).1, Some(-9003));
    assert_eq!(c.one(A, &p_freeze(186, 3, 0, 111, A), None).1, Some(-9003));
    assert_eq!(c.one(D, &p_freeze(186, 3, 0, 111, A), None).1, Some(0), "der Delegierte kann");
}

#[test]
fn z4_disable_with_two_freezing_entries_stops_like_omni_core() {
    let mut c = chain_with_buyer("z4");
    c.one(A, &p_managed(0, 1, 1, "M"), None);
    c.activate(14);
    let h = c.height + 1;
    assert_eq!(c.one(A, &p_prop(0, 71, 3), None).1, Some(0));
    assert_eq!(c.one(A, &p_prop(0, 71, 3), None).1, Some(0), "noch nicht erlaubt: ein zweiter Eintrag");
    assert_eq!(c.omni.freezing(3).unwrap(), vec![h + 10, h + 11]);
    c.mine_to(h + 9);
    let t = c.omni(A, &p_prop(0, 72, 3), None);
    let err = c.try_mine(vec![t]).unwrap_err();
    assert!(err.contains("zweiter Eintrag"), "{err}");
}

#[test]
fn z5_disable_unfreezes_only_when_the_pair_is_the_last_one() {
    let mut c = chain_with_buyer("z5");
    c.one(A, &p_managed(0, 1, 1, "M3"), None);
    c.one(A, &p_managed(0, 1, 1, "M4"), None);
    c.one(A, &p_prop(0, 71, 3), None);
    c.one(A, &p_prop(0, 71, 4), None);
    let (x, y) = if addr(FA) < addr(UU) { (FA, UU) } else { (UU, FA) };
    // (x, #4) vor (y, #3): das aufgetaute Paar ist das letzte im Satz -> weiter (UB im C++, wie der Funktionstest)
    c.one(A, &p_freeze(185, 4, 0, 111, x), None);
    c.one(A, &p_freeze(185, 3, 0, 111, y), None);
    assert_eq!(c.one(A, &p_prop(0, 72, 3), None).1, Some(0));
    assert!(c.omni.frozen(&addr(x), 4).unwrap() && !c.omni.frozen(&addr(y), 3).unwrap());
    // (x, #3) vor (y, #4): auf das aufgetaute Paar folgt eins -> Omni Core haelt an
    c.one(A, &p_prop(0, 71, 3), None);
    c.one(A, &p_freeze(185, 3, 0, 111, x), None);
    c.one(A, &p_freeze(185, 4, 0, 111, y), None);
    let t = c.omni(A, &p_prop(0, 72, 3), None);
    let err = c.try_mine(vec![t]).unwrap_err();
    assert!(err.contains("isAddressFrozen"), "{err}");
}

// ------------------------------------------------------------------ Delegierte

/// G1 (omni_delegation.py 36-243), Hoehen verschoben
#[test]
fn g1_g2_delegation_like_the_functional_test_and_its_codes() {
    let mut c = chain_with_buyer("g1");
    for h in [D, SS, UU] {
        c.fund(h, 50 * COIN);
    }
    c.one(A, &p_managed(0, 1, 1, "Delegated"), None);
    c.one(A, &p_amount(0, 55, 3, 1000), Some(SS));
    assert_eq!(c.one(D, &p_amount(0, 55, 3, 1), Some(SS)).1, Some(-82043));
    let mut hist = Vec::new();
    let mut step = |c: &mut Chain, from: H, ty: u16, to: H, who: &str| {
        assert_eq!(c.one(from, &p_prop(0, ty, 3), Some(to)).1, Some(0), "{ty}");
        hist.push(json!([c.height, 1, who]));
    };
    step(&mut c, A, 73, D, &addr(D));
    assert_eq!(c.delegate(3), addr(D));
    step(&mut c, D, 74, D, "");
    assert_eq!(c.delegate(3), "");
    step(&mut c, A, 73, D, &addr(D));
    step(&mut c, A, 74, D, "");
    step(&mut c, A, 73, D, &addr(D));
    assert_eq!(c.one(A, &p_prop(0, 71, 3), None).1, Some(0));
    assert_eq!(c.one(D, &p_freeze(185, 3, 0, 111, SS), None).1, Some(0));
    assert_eq!(c.one(D, &p_freeze(186, 3, 0, 111, SS), None).1, Some(0));
    // abgelehnt, solange D Delegierter ist
    assert_eq!(c.one(UU, &p_prop(0, 73, 3), Some(D)).1, Some(-82043));
    assert_eq!(c.one(UU, &p_prop(0, 74, 3), Some(D)).1, Some(-82043));
    assert_eq!(c.one(A, &p_prop(0, 74, 3), Some(UU)).1, Some(-82046));
    assert_eq!(c.one(D, &p_prop(0, 74, 3), Some(UU)).1, Some(-82046));
    assert_eq!(c.one(D, &p_prop(0, 71, 3), None).1, Some(-82043));
    assert_eq!(c.one(D, &p_prop(0, 72, 3), None).1, Some(-82043));
    assert_eq!(c.one(A, &p_freeze(185, 3, 0, 111, SS), None).1, Some(-82043));
    assert_eq!(c.one(A, &p_amount(0, 55, 3, 1), Some(SS)).1, Some(-82043));
    assert_eq!(c.one(SS, &p_amount(0, 55, 3, 1), Some(SS)).1, Some(-82043));
    step(&mut c, D, 74, D, "");
    // ohne Delegierten
    assert_eq!(c.one(D, &p_prop(0, 74, 3), Some(D)).1, Some(-82043), "C++: weder Herausgeber noch Delegierter");
    assert_eq!(c.one(A, &p_prop(0, 74, 3), Some(D)).1, Some(-82046));
    assert_eq!(c.one(D, &p_freeze(185, 3, 0, 111, SS), None).1, Some(-82043));
    assert_eq!(c.one(D, &p_amount(0, 55, 3, 1), Some(SS)).1, Some(-82043));
    assert_eq!(c.one(A, &p_freeze(185, 3, 0, 111, SS), None).1, Some(0));
    assert_eq!(c.one(A, &p_freeze(186, 3, 0, 111, SS), None).1, Some(0));
    assert_eq!(c.one(A, &p_prop(0, 72, 3), None).1, Some(0));
    assert_eq!(c.one(A, &p_amount(0, 55, 3, 33), Some(SS)).1, Some(0));
    assert_eq!(c.one(SS, &p_amount(0, 56, 3, 1), None).1, Some(0));
    step(&mut c, A, 73, D, &addr(D));
    assert_eq!(c.one(D, &p_amount(0, 55, 3, 53), Some(SS)).1, Some(0));
    assert_eq!((c.bal(SS, 3), c.omni.units(3).unwrap()), (1085, 1085));
    assert_eq!(c.omni.property(3).unwrap().unwrap()["historical_delegates"], json!(hist));
    // G2
    // leer ist die Referenz erst ohne jeden Adress-Ausgang (sonst ist es das Wechselgeld)
    for ty in [73u16, 74] {
        let (txid, vout, _) = c.utxo[&A];
        let t = raw_tx(&[(txid, vout)], &[(0, opreturn_omni(&p_prop(0, ty, 3)))], 0);
        c.mine(vec![t.clone()]);
        assert_eq!(c.code(&t), Some(-82045));
        c.fund(A, 50 * COIN);
    }
    assert_eq!(c.one(A, &p_prop(1, 73, 3), Some(D)).1, Some(-82022));
    c.one(A, &p_fixed(0, 1, 1, "Fixed", 10), None); // #4
    assert_eq!(c.one(A, &p_prop(0, 73, 4), Some(D)).1, Some(-82042));
    assert_eq!(c.one(A, &p_prop(0, 70, 3), Some(UU)).1, Some(0));
    assert_eq!(c.delegate(3), addr(D), "der Delegierte bleibt");
    assert_eq!(c.one(A, &p_prop(0, 73, 3), Some(SS)).1, Some(-82043));
    assert_eq!(c.one(UU, &p_prop(0, 74, 3), Some(D)).1, Some(0));
}

#[test]
fn g3_a_normal_reorg_keeps_the_delegate_a_freeze_reorg_does_not() {
    let mut c = chain_with_buyer("g3");
    for h in [D, UU] {
        c.fund(h, 50 * COIN);
    }
    c.one(A, &p_managed(0, 1, 1, "M"), None);
    assert_eq!(c.one_orphaned(A, &p_prop(0, 73, 3), Some(D)), Some(0));
    // Omni Core: DE- wird nicht zurueckgenommen
    assert_eq!(c.delegate(3), addr(D));
    let (td, code) = c.one(D, &p_amount(0, 55, 3, 5), Some(D));
    assert_eq!(code, Some(0));
    let (ta, code) = c.one(A, &p_amount(0, 55, 3, 5), Some(D));
    assert_eq!(code, Some(-82043));
    // eine Reorg ueber ein (ungueltiges) 71 ist ein volles Neu-Einlesen der aktiven Kette (clear_all_state): der verwaiste
    // Delegierte ist weg, die Zuteilung von D wird ungueltig, die von A gueltig
    let saved = c.utxo.clone();
    assert_eq!(c.one(UU, &p_prop(0, 71, 3), None).1, Some(-82043));
    c.pop();
    c.utxo = saved;
    c.mine(vec![]);
    assert_eq!(c.delegate(3), "");
    assert_eq!((c.code(&td), c.code(&ta)), (Some(-82043), Some(0)));
    assert_eq!((c.bal(D, 3), c.omni.units(3).unwrap()), (5, 5));
}

#[test]
fn g4_a_freeze_reorg_right_after_the_normal_one_takes_the_delegate_back() {
    let mut c = chain_with_buyer("g4");
    for h in [D, UU] {
        c.fund(h, 50 * COIN);
    }
    c.one(A, &p_managed(0, 1, 1, "M"), None);
    // ein Block mit 73 und einem 71, beide zurueckgenommen: volles Neu-Einlesen, ohne Rest
    let saved = c.utxo.clone();
    let t1 = c.omni(A, &p_prop(0, 73, 3), Some(D));
    let t2 = c.omni(A, &p_prop(0, 71, 3), None);
    c.mine(vec![t1, t2]);
    assert_eq!(c.delegate(3), addr(D));
    c.pop();
    c.utxo = saved;
    c.mine(vec![]);
    assert_eq!(c.delegate(3), "");
    assert!(c.omni.freezing(3).unwrap().is_empty());
    assert_eq!(c.one(D, &p_amount(0, 55, 3, 5), Some(D)).1, Some(-82043));
}

// ------------------------------------------------------------------ Aktivierungen

fn two_props(tag: &str) -> Chain {
    let mut c = chain_with_buyer(tag);
    c.one(A, &p_fixed(0, 1, 1, "P3", 10_000_000), None); // #3 unteilbar
    c.one(A, &p_fixed(0, 1, 2, "P4", 1_000_000_000_000), None); // #4 teilbar 10000.0
    c
}

/// A1 (omni_deactivation.py 20-160)
#[test]
fn a1_deactivation_like_the_functional_test() {
    let mut c = two_props("a1");
    c.activate(8);
    assert_eq!(c.acts()["completed"][0]["feature"], 8);
    assert_eq!(c.one(A, &p_trade(0, 25, 3, 2000, 4, 100_000_000), None).1, Some(0));
    assert_eq!(c.tally(A, 3), [9_998_000, 0, 0, 2000]);
    assert_eq!(c.one(A, &p_deact(8), None).1, Some(0));
    assert_eq!(c.tally(A, 3), [10_000_000, 0, 0, 0]);
    assert!(c.omni.orders().unwrap().is_empty());
    assert_eq!(c.one(A, &p_trade(0, 25, 3, 2000, 4, 100_000_000), None).1, Some(-80035));
    assert_eq!(c.one(A, &p_trade(0, 25, 3, 2000, OMNI, 100_000_000), None).1, Some(0));
    assert_eq!(c.one(A, &p_trade(0, 25, 4, 200_000_000_000, OMNI, 100_000_000), None).1, Some(0));
    assert_eq!(c.one(A, &p_deact(2), None).1, Some(0));
    assert_eq!((c.tally(A, 3), c.tally(A, 4), c.tally(A, OMNI)), ([10_000_000, 0, 0, 0], [1_000_000_000_000, 0, 0, 0], [E11, 0, 0, 0]));
    assert!(c.omni.orders().unwrap().is_empty());
    assert_eq!(c.one(A, &p_trade(0, 25, 3, 2000, OMNI, 100_000_000), None).1, Some(-80022));
    assert_eq!(c.one(A, &p_trade(0, 25, OMNI, 100_000_000, 4, 100_000_000), None).1, Some(-80022));
    let a = c.acts();
    assert_eq!((a["params"]["8"].as_i64(), a["params"]["2"].as_i64()), (Some(999_999), Some(999_999)));
    let alerts = a["alerts"].as_array().unwrap();
    assert_eq!(alerts.len(), 2);
    assert!(alerts[0]["text"].as_str().unwrap().starts_with("An emergency deactivation of feature ID 8"));
}

#[test]
fn a2_activation_rules() {
    let mut c = two_props("a2");
    let at = |c: &mut Chain, f: u16, plus: u32| {
        let h = c.height + 1;
        c.one(A, &p_act(65535, f, h + plus, 0), None).1
    };
    assert_eq!(at(&mut c, 8, 4), Some(-9054));
    assert_eq!(at(&mut c, 8, 11), Some(-9054));
    assert_eq!(at(&mut c, 5, 5), Some(0));
    assert_eq!(at(&mut c, 9, 10), Some(0));
    assert_eq!(c.one(A, &p_act(65535, 8, 0x8000_0000, 0), None).1, Some(-9054), "int: negativ");
    assert_eq!(at(&mut c, 2, 7), Some(-9054), "schon aktiv");
    assert_eq!(at(&mut c, 8, 7), Some(0));
    let h = c.height + 1;
    assert_eq!(at(&mut c, 8, 9), Some(0), "neu angesetzt");
    let ab = h + 9;
    let a = c.acts();
    let p8: Vec<&Value> = a["pending"].as_array().unwrap().iter().filter(|p| p["feature"] == 8).collect();
    assert_eq!((p8.len(), p8[0]["block"].as_i64(), a["params"]["8"].as_i64()), (1, Some(ab as i64), Some(ab as i64)));
    assert_eq!(at(&mut c, 99, 7), Some(0), "unbekannt: gueltig");
    let a = c.acts();
    assert!(a["params"].get("99").is_none());
    assert!(a["alerts"].as_array().unwrap().iter().any(|x| x["text"].as_str().unwrap().contains("unsupported feature 99")));
    assert_eq!(c.one(A, &p_act(0, 8, c.height + 8, 0), None).1, Some(-9022));
    // ab dem Aktivierungsblock, nicht davor
    c.mine_to(ab - 2);
    assert_eq!(c.one(A, &p_trade(0, 25, 3, 20, 4, 445_000_000), None).1, Some(-80035));
    assert_eq!(c.height, ab - 1);
    assert_eq!(c.one(A, &p_trade(0, 25, 3, 20, 4, 445_000_000), None).1, Some(0));
    assert_eq!(at(&mut c, 8, 7), Some(-9054), "schon aktiv");
    assert!(c.acts()["completed"].as_array().unwrap().iter().any(|x| x["feature"] == 8));
}

#[test]
fn a2b_nobody_is_authorized_without_the_option() {
    static NOAUTH: OmniNet = OmniNet { activation_senders: &[], deactivation_senders: &[], alert_senders: &[], ..OMNI_BTCREGTEST };
    let mut c = Chain::with_net("a2b", &NOAUTH);
    c.fund(A, 50 * COIN);
    c.mine_to(101);
    assert_eq!(c.one(A, &p_act(65535, 8, c.height + 8, 0), None).1, Some(-9051));
    assert_eq!(c.one(A, &p_deact(2), None).1, Some(-9051));
    assert_eq!(c.one(A, &p_alert(1, 1000, "x"), None).1, Some(-9051));
}

#[test]
fn a3_deactivation_rules() {
    let mut c = two_props("a3");
    c.one(A, &p_fixed(0, 2, 1, "T", 100), None); // #2147483651
    let (code, _) = c.act(8, 0);
    assert_eq!(code, Some(0));
    assert_eq!(c.one(A, &p_deact(8), None).1, Some(-9054), "noch nicht aktiv");
    assert_eq!(c.one(A, &p_deact(99), None).1, Some(-9054));
    let t1 = c.omni(A, &p_deact(2), None);
    let t2 = c.omni(A, &p_trade(0, 25, 3, 10, OMNI, 10), None);
    c.mine(vec![t1.clone(), t2.clone()]);
    assert_eq!((c.code(&t1), c.code(&t2)), (Some(0), Some(-80022)));
    assert_eq!(c.one(A, &p_trade(0, 25, NFT, 10, TOMNI, 10), None).1, Some(0), "Test-Oekosystem immer");
    assert_eq!(c.act(2, 0).0, Some(0), "wieder aktivierbar");
}

#[test]
fn a4_deactivating_all_pairs_with_an_omni_order_stops_like_omni_core_hangs() {
    let mut c = two_props("a4");
    c.activate(8);
    c.one(A, &p_trade(0, 25, 3, 2000, 4, 100_000_000), None);
    c.one(A, &p_trade(0, 25, 3, 2000, OMNI, 100_000_000), None);
    let t = c.omni(A, &p_deact(8), None);
    let err = c.try_mine(vec![t]).unwrap_err();
    assert!(err.contains("SHUTDOWN_ALLPAIR"), "{err}");
}

#[test]
fn a5_orphaned_activation_stays_and_a_freeze_reorg_resets_it() {
    let mut c = two_props("a5");
    let ab = c.height + 1 + 7;
    assert_eq!(c.one_orphaned(A, &p_act(65535, 8, ab, 0), None), Some(0));
    // normale Reorg: bleibt (Omni Core haelt das im Speicher)
    assert_eq!(c.acts()["params"]["8"].as_i64(), Some(ab as i64));
    // eine Reorg ueber ein 71: volles Neu-Einlesen der aktiven Kette, die verwaiste Aktivierung ist weg
    let saved = c.utxo.clone();
    c.one(A, &p_prop(0, 71, 99), None);
    c.pop();
    c.utxo = saved;
    c.mine(vec![]);
    assert!(c.acts()["params"].get("8").is_none());
    assert!(c.acts()["pending"].as_array().unwrap().is_empty());
}

#[test]
fn a6_one_reorg_over_an_activation_and_a_freeze_tx_resets_it() {
    let mut c = two_props("a6");
    let ab = c.height + 1 + 7;
    let saved = c.utxo.clone();
    let t1 = c.omni(A, &p_act(65535, 8, ab, 0), None);
    let t2 = c.omni(A, &p_prop(0, 71, 99), None);
    c.mine(vec![t1, t2]);
    assert_eq!(c.acts()["params"]["8"].as_i64(), Some(ab as i64));
    c.pop();
    c.utxo = saved;
    c.mine(vec![]);
    assert!(c.acts()["params"].get("8").is_none());
    assert!(c.acts()["pending"].as_array().unwrap().is_empty());
    c.mine_to(ab);
    assert_eq!(c.one(A, &p_trade(0, 25, 3, 20, 4, 445_000_000), None).1, Some(-80035));
}

#[test]
fn e1_e2_e3_alerts_are_kept_and_never_stop_the_index() {
    let mut c = chain_with_buyer("e1");
    let (t, code) = c.one(A, &hx("ffffffff00033b9ac9ff436c69656e742076657273696f6e206f7574206f6620646174652074657374 2e00".replace(' ', "").as_str()), None);
    assert_eq!(code, Some(0));
    assert_eq!(c.rec(&t)["omnicore_would_stop"], true);
    let h0 = c.omni.consensus_hash().unwrap();
    let exp = c.height + 5;
    assert_eq!(c.one(A, &p_alert(1, exp, "bis Block"), None).1, Some(0));
    assert_eq!(c.one(A, &p_alert(0, 1, "Typ 0"), None).1, Some(0));
    let texts = |c: &Chain| c.acts()["alerts"].as_array().unwrap().iter().map(|x| x["text"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(texts(&c), vec!["Client version out of date test.", "bis Block"]);
    c.mine_to(exp - 1);
    assert_eq!(texts(&c).len(), 2);
    c.mine(vec![]);
    assert_eq!(texts(&c), vec!["Client version out of date test."]);
    assert_eq!(c.one(A, &p_alert(65535, 0, ""), None).1, Some(0));
    assert!(texts(&c).is_empty());
    assert_eq!(c.omni.consensus_hash().unwrap(), h0);
    // E3: min_client_version ueber OMNICORE_VERSION
    let (code, ab) = c.act(8, 110_000_001);
    assert_eq!(code, Some(0));
    assert!(texts(&c)[0].contains("unsupported feature 8"));
    c.mine_to(ab);
    let done = &c.acts()["completed"][0];
    assert_eq!((done["feature"].as_u64(), done["omnicore_would_stop"].as_bool()), (Some(8), Some(true)));
}

// ------------------------------------------------------------------ Reorg-Nachbildung: Schwellen, Buch-Eintraege

#[test]
fn r1_book_entry_codes_follow_a_freeze_reorg() {
    let mut c = chain_with_buyer("r1");
    c.one(A, &p_fixed(0, 1, 1, "P3", 1000), None);
    c.one(A, &p_trade(0, 25, 3, 10, OMNI, 20), None);
    assert_eq!(c.one(A, &p_pair(3, OMNI), None).1, Some(0));
    assert_eq!(c.one(A, &p_pair(3, OMNI), None).1, Some(-81030), "Eintrag besteht");
    // normale Reorg: das Buch kommt aus dem Stand (nur offene Orders) -> kein Eintrag
    c.mine(vec![]);
    c.pop();
    c.mine(vec![]);
    let (t, code) = c.one(A, &p_pair(3, OMNI), None);
    assert_eq!(code, Some(-81031));
    // Reorg ueber ein 71: das Neu-Einlesen saehe den Eintrag
    let saved = c.utxo.clone();
    c.one(A, &p_prop(0, 71, 99), None);
    c.pop();
    c.utxo = saved;
    c.mine(vec![]);
    assert_eq!((c.code(&t), c.rec(&t)["invalidreason"].as_str()), (Some(-81030), Some("Unknown MetaDEx (Cancel Pair) error")));
    assert_eq!(c.one(A, &p_pair(3, OMNI), None).1, Some(-81030));
}

// ------------------------------------------------------------------ 3c mit Aktivierungen

/// X1 (omni_dexversionsspec.py 51-186)
#[test]
fn x1_dex_versions_with_freedex() {
    let mut c = chain_with_buyer("x1");
    let (f1, f2, f3, f4) = ([0xf1; 20], [0xf2; 20], [0xf3; 20], [0xf4; 20]);
    for h in [f1, f2, f3, f4] {
        c.fund(h, 50 * COIN);
    }
    c.one(A, &p_fixed(0, 1, 2, "100000", 10_000_000_000_000), None);
    c.activate(15);
    c.one(A, &p_send(3, 50_000_000), Some(f1));
    c.one(A, &p_send(3, 30_000_000), Some(f2));
    let (o, code) = c.one(f1, &hx("00000014000000030000000002625a000000000004c4b4000f0000000000000064"), None);
    assert_eq!(code, Some(0));
    assert_eq!(c.tally(f1, 3), [10_000_000, 40_000_000, 0, 0]);
    let line = format!("{}|{}|3|40000000|80000000|100|15", o.txid.to_hex(), addr(f1));
    assert_eq!(c.omni.consensus_hash().unwrap(), want_hash(&c, &[(A, OMNI), (A, TOMNI), (A, 3), (f1, 3), (f2, 3)], &line, &[(3, A)]));
    assert_eq!(c.one(f2, &hx("00010014000000030000000000989680000000000098968014000000000000000001"), None).1, Some(0));
    assert_eq!(c.tally(f2, 3), [20_000_000, 10_000_000, 0, 0]);
    assert_eq!(c.one(f3, &hx("00010014000000030000000001c9c3800000000001c9c380070000000000000032"), None).1, None);
    assert_eq!(c.one(f4, &hx("000200140000000300000000000000010000000000000001ff000000000000000101"), None).1, Some(-70022));
}

/// X2 (omni_freedexspec.py 58-396), Auswahl
#[test]
fn x2_free_dex_offers_updates_cancels_and_an_accept() {
    let mut c = chain_with_buyer("x2");
    let (s2, s5, s6, a1) = ([0x52; 20], [0x55; 20], [0x56; 20], [0xa7; 20]);
    for h in [s2, s5, s6, a1, B] {
        c.fund(h, 50 * COIN);
    }
    c.one(A, &p_fixed(0, 1, 2, "100000", 10_000_000_000_000), None);
    c.activate(15);
    c.one(A, &p_send(3, 250_000_000), Some(s2));
    let (o, code) = c.one(s2, &p_offer(1, 3, 10_250_000_000, 5_000_000_000, 10, F, Some(1)), None);
    assert_eq!((code, c.rec(&o)["amount"].as_i64()), (Some(0), Some(250_000_000)));
    assert_eq!(c.offer(s2, 3).unwrap()["desired"].as_i64(), Some(121_951_220));
    assert_eq!(c.tally(s2, 3), [0, 250_000_000, 0, 0]);
    c.one(A, &p_send(3, 250_000_000), Some(s5));
    assert_eq!(c.one(s5, &p_offer(1, 3, 100_000_000, 20_000_000, 10, F, Some(1)), None).1, Some(0));
    assert_eq!(c.one(s5, &p_offer(1, 3, 150_000_000, 30_000_000, 10, F, Some(1)), None).1, Some(-70048));
    c.one(A, &p_send(3, 100_000_000), Some(s6));
    assert_eq!(c.one(s6, &p_offer(1, 3, 50_000_000, 50_000_000, 10, F, Some(1)), None).1, Some(0));
    assert_eq!(c.tally(s6, 3), [50_000_000, 50_000_000, 0, 0]);
    assert_eq!(c.one(s6, &p_offer(1, 3, 100_000_000, 200_000_000, 10, F, Some(2)), None).1, Some(0));
    assert_eq!(c.tally(s6, 3), [0, 100_000_000, 0, 0]);
    assert_eq!(c.one(s6, &p_offer(1, 3, 0, 0, 0, 0, Some(3)), None).1, Some(0));
    assert_eq!(c.tally(s6, 3), [100_000_000, 0, 0, 0]);
    assert!(c.offer(s6, 3).is_none());
    c.one(A, &p_send(3, 10_000_000), Some(a1));
    assert_eq!(c.one(a1, &p_offer(1, 3, 5_000_000, 7_000_000, 10, F, Some(1)), None).1, Some(0));
    let (t, code) = c.one_fee(B, &p_accept(0, 3, 5_000_000), Some(a1), F);
    assert_eq!((code, c.rec(&t)["sender"].as_str(), c.rec(&t)["reference"].as_str()), (Some(0), Some(addr(B).as_str()), Some(addr(a1).as_str())));
    assert_eq!(c.tally(a1, 3), [5_000_000, 0, 5_000_000, 0]);
}

/// X10, zweite Haelfte (FREEDEX an): eine Annahme eines zurueckgezogenen Angebots kann nicht mehr bezahlt werden
#[test]
fn x10b_with_freedex_a_cancelled_offer_cannot_be_paid() {
    let mut c = chain_with_buyer("x10b");
    c.fund(B, 50 * COIN);
    c.activate(15);
    c.one(A, &p_offer(1, OMNI, 1_000_000_000, COIN, 10, F, Some(1)), None);
    c.one_fee(B, &p_accept(0, OMNI, 400_000_000), Some(A), F);
    let ha = c.height;
    assert_eq!(c.one(A, &p_offer(1, OMNI, 0, 0, 0, 0, Some(3)), None).1, Some(0));
    assert_eq!(c.tally(A, OMNI), [99_600_000_000, 0, 400_000_000, 0]);
    let t = c.pay(B, &[(A, 40_000_000)]);
    assert!(c.omni.transaction(&t.txid.to_hex()).unwrap().is_none());
    assert_eq!(c.bal(B, OMNI), 0);
    c.mine_to(ha + 10);
    assert!(c.accept(A, OMNI, B).is_none());
    assert_eq!(c.tally(A, OMNI), [E11, 0, 0, 0]);
}

/// X12: die Hash-Zeile eines Angebots einer Test-Property (FREEDEX)
#[test]
fn x12_hash_line_of_a_test_ecosystem_offer() {
    let mut c = chain_with_buyer("x12");
    c.one(A, &p_fixed(0, 2, 1, "T", 1000), None);
    c.activate(15);
    let (o, code) = c.one(A, &p_offer(1, NFT, 100, 5000, 10, F, Some(1)), None);
    assert_eq!(code, Some(0));
    let line = format!("{}|{}-21474836|2147483651|100|5000|{F}|10", o.txid.to_hex(), addr(A));
    assert_eq!(c.omni.consensus_hash().unwrap(), want_hash(&c, &[(A, OMNI), (A, TOMNI), (A, NFT)], &line, &[(NFT, A)]));
}

/// X13: DEXMATH an
#[test]
fn x13_dexmath_rounds_up_and_refuses_more_than_the_balance() {
    let mut c = chain_with_buyer("x13");
    for h in [B, C] {
        c.fund(h, 50 * COIN);
    }
    c.activate(5);
    c.one(A, &p_send(OMNI, 10_000_000_000), Some(C));
    assert_eq!(c.one(A, &p_offer(1, OMNI, 1_000_000_000, 300_000_000, 10, F, Some(1)), None).1, Some(0));
    c.one_fee(B, &p_accept(0, OMNI, 1_000_000_000), Some(A), F);
    let t = c.pay(B, &[(A, 100_000_000)]);
    assert_eq!(c.rec(&t)["purchases"][0]["amount"].as_i64(), Some(333_333_334));
    assert_eq!(c.one(C, &p_offer(1, OMNI, 20_000_000_000, COIN, 10, F, Some(1)), None).1, Some(-10025));
    assert!(c.offer(C, OMNI).is_none());
}

/// M2 (omni_metadexphase3.py 42-91)
#[test]
fn m2_trading_all_pairs_after_activation() {
    let mut c = two_props("m2");
    assert_eq!(c.one(A, &p_trade(0, 25, 3, 20, OMNI, 110_000_000), None).1, Some(0));
    assert_eq!(c.one(A, &p_trade(0, 25, 3, 20, 4, 445_000_000), None).1, Some(-80035));
    c.activate(8);
    assert_eq!(c.one(A, &p_trade(0, 25, 3, 20, 4, 445_000_000), None).1, Some(0));
    assert_eq!(c.tally(A, 3)[METADEX_SLOT], 40);
}

const METADEX_SLOT: usize = 3;

/// M3 (omni_feecache.py 42-603), der Weg bis zur Ausschuettung und ihre Reorg
#[test]
fn m3_fee_cache_fills_and_distributes_to_omni_holders() {
    let mut c = chain_with_buyer("fee3d");
    let rs: [H; 4] = [[0x91; 20], [0x92; 20], [0x93; 20], [0x94; 20]];
    for (i, h) in rs.iter().enumerate() {
        c.one(A, &p_send(OMNI, 5_000_000_000 * (i as u64 + 1)), Some(*h));
    }
    c.one(A, &p_fixed(0, 1, 2, "P5", 1_000_000_000_000), None); // #3 (Omni Core #5)
    c.one(A, &p_fixed(0, 1, 2, "P6", 1_000_000_000_000), None); // #4 (Omni Core #6)
    assert_eq!(c.omni.threshold(4).unwrap(), 10_000_000);
    c.activate(9);
    c.activate(8);
    let pair = |c: &mut Chain, n6: u64, n5: u64| {
        assert_eq!(c.one(A, &p_trade(0, 25, 4, n6, 3, n5), None).1, Some(0));
        assert_eq!(c.one(A, &p_trade(0, 25, 3, n5, 4, n6), None).1, Some(0));
    };
    pair(&mut c, 2000, 100_000_000);
    assert_eq!((c.omni.fee_cache(4).unwrap(), c.bal(A, 4)), (1, 999_999_999_999));
    pair(&mut c, 10_000_000, 100_000_000);
    assert_eq!(c.omni.fee_cache(4).unwrap(), 5001);
    for _ in 0..5 {
        pair(&mut c, 3_996_000_000, 100_000_000);
    }
    assert_eq!((c.omni.fee_cache(4).unwrap(), c.bal(A, 4)), (9_995_001, 999_990_004_999));
    let saved = c.utxo.clone();
    let ta = c.omni(A, &p_trade(0, 25, 4, 9_999_999, 3, 80_000_000), None);
    let tb = c.omni(A, &p_trade(0, 25, 3, 80_000_000, 4, 9_999_999), None);
    let after = c.utxo.clone();
    let check = |c: &Chain| {
        assert_eq!(c.omni.fee_cache(4).unwrap(), 0);
        let got: Vec<i64> = rs.iter().map(|h| c.bal(*h, 4)).collect();
        assert_eq!(got, vec![500_000, 1_000_000, 1_500_000, 2_000_000]);
        assert_eq!(c.bal(A, 4), 999_995_000_000);
    };
    c.mine(vec![ta.clone(), tb.clone()]);
    check(&c);
    c.pop();
    c.utxo = saved;
    assert_eq!((c.omni.fee_cache(4).unwrap(), c.bal(rs[0], 4), c.bal(A, 4)), (9_995_001, 0, 999_990_004_999));
    c.utxo = after;
    c.mine(vec![ta, tb]);
    check(&c);
}

/// F3: ohne Dev-OMNI und ohne STO v0 ist die OMNI-Schwelle 0: die Gebuehr eines STO v1 geht gleich an die OMNI-Halter
#[test]
fn f3_stov1_omni_fee_without_dev_omni() {
    let mut c = chain_with_buyer("f3");
    c.fund(B, 50 * COIN);
    c.one(A, &p_send(OMNI, 10_000_000_000), Some(B));
    c.one(A, &p_fixed(0, 1, 1, "P3", 1000), None);
    c.one(A, &p_send(3, 100), Some(B));
    c.activate(10);
    let (t, code) = c.one(A, &p_sto(1, 3, 10, Some(3)), None);
    assert_eq!(code, Some(0));
    assert_eq!(c.rec(&t)["fee_distribution"]["total"].as_i64(), Some(1000));
    assert_eq!((c.bal(A, OMNI), c.bal(B, OMNI), c.omni.fee_cache(OMNI).unwrap()), (89_999_999_900, 10_000_000_100, 0));
    // mit einem STO v0 davor eine echte Schwelle
    c.one(A, &p_sto(0, 3, 10, None), None);
    assert!(c.omni.threshold(OMNI).unwrap() > 1000);
    c.one(A, &p_sto(1, 3, 10, Some(3)), None);
    assert_eq!(c.omni.fee_cache(OMNI).unwrap(), 1000);
}

/// F4: Gebuehr 0 bei einem Paar ohne OMNI
#[test]
fn f4_zero_fee_changes_nothing() {
    let mut c = two_props("f4");
    c.activate(9);
    c.activate(8);
    c.one(A, &p_trade(0, 25, 3, 1999, 4, 100_000_000), None);
    let (t, code) = c.one(A, &p_trade(0, 25, 4, 100_000_000, 3, 1999), None);
    assert_eq!(code, Some(0));
    assert_eq!(c.rec(&t)["matches"][0]["fee"].as_i64(), Some(0));
    assert_eq!((c.omni.fee_cache(3).unwrap(), c.bal(A, 3)), (0, 10_000_000));
}

// ------------------------------------------------------------------ Weg 1 = Weg 2

impl Chain {
    /// Ein frischer Index (Weg 1) ueber die Bloecke der aktiven Kette dieser Kette
    fn fresh_copy(&self, tag: &str) -> Chain {
        let mut f = Chain::new(tag, false);
        for h in 1..=self.height {
            let (id, header) = self.store.header(h).unwrap();
            f.store.put_header(h, &id, &header).unwrap();
            f.store.put_block(h, &self.store.block(h).unwrap()).unwrap();
        }
        f.progress.htip.store(self.height, std::sync::atomic::Ordering::SeqCst);
        f.progress.stored.store(self.height, std::sync::atomic::Ordering::SeqCst);
        assert!(f.wait_index(self.height));
        f.height = self.height;
        f
    }

    /// Der Omni-Stand ohne die gemerkten Eingaenge (I) und ohne die Schwellen (T, die Omni Core beim Neu-Einlesen stehen
    /// laesst)
    fn omni_dump(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.omni.dump().unwrap().into_iter().filter(|(k, _)| k[0] != b'I' && k[0] != b'T').collect()
    }
}

/// Nach einer Reorg ueber ein Einfrieren (Weg 2, in Stuecken) ist der Omni-Stand derselbe wie bei einem frischen Index
/// ueber die aktive Kette (Weg 1), obwohl vorher normale Reorgs Reste hinterlassen haben (Delegierter, Aktivierung, Buch)
#[test]
fn w1_reparse_after_a_freeze_reorg_equals_a_fresh_index() {
    let mut c = chain_with_buyer("w1");
    for h in [D, UU] {
        c.fund(h, 50 * COIN);
    }
    c.one(A, &p_managed(0, 1, 1, "M"), None); // #3
    c.one(A, &p_managed(0, 2, 5, "T"), None); // NFT
    assert_eq!(c.one(A, &p_grant(NFT, 10, "a"), None).1, Some(0));
    assert_eq!(c.one(A, &p_nsend(NFT, 3, 4), Some(D)).1, Some(0));
    c.one(A, &p_amount(0, 55, 3, 100), None);
    c.one(A, &p_trade(0, 25, 3, 10, OMNI, 20), None);
    // normale Reorgs: Reste bleiben (Delegierter, Aktivierung)
    assert_eq!(c.one_orphaned(A, &p_prop(0, 73, 3), Some(D)), Some(0));
    let ab = c.height + 1 + 7;
    assert_eq!(c.one_orphaned(A, &p_act(65535, 8, ab, 0), None), Some(0));
    assert_eq!(c.one(D, &p_amount(0, 55, 3, 7), Some(UU)).1, Some(0), "mit dem Rest-Delegierten");
    assert_eq!(c.delegate(3), addr(D));
    // Reorg ueber ein 71
    let saved = c.utxo.clone();
    assert_eq!(c.one(A, &p_prop(0, 71, 3), None).1, Some(0));
    c.pop();
    c.utxo = saved;
    c.mine(vec![]);
    c.one(A, &p_send(OMNI, 1000), Some(UU));
    let f = c.fresh_copy("w1f");
    assert_eq!(c.omni.consensus_hash().unwrap(), f.omni.consensus_hash().unwrap());
    assert_eq!(c.omni_dump(), f.omni_dump());
    assert_eq!(c.delegate(3), "");
    assert!(c.acts()["params"].get("8").is_none());
}
