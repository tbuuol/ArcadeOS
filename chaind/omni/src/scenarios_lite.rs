//! Plan-Schritt 7: der Regelsatz OmniLite 0.18.1 durch den echten Index-Durchlauf (chaind_ltc::run), auf Litecoin-Regtest
//! (ltcregtest: Aktivieren durch jeden, Nutzer 2026-12-02) und mit den tLTC-Parametern (ltctest: alles ab Block 0,
//! Aktivieren durch niemand) auf gebauten Bloecken. Erwartete Werte aus /state/log/omni-omnilite-spec.md (D1-D18, §3, §4).
//! In OmniLite hat niemand OMNI oder TOMNI (kein Exodus-Verkauf, D13).

use super::s3c::*;
use super::s3d::*;
use super::*;
use crate::params::{OmniNet, OMNILITE_LTCREGTEST, OMNILITE_LTCTEST};

const REG: &OmniNet = &OMNILITE_LTCREGTEST;
const NFT: u32 = 2_147_483_651;

impl Chain {
    /// Eine Litecoin-Regtest-Kette mit Omni nach `net`; A-D haben LTC, die Kette steht an 101 (Omni-Start)
    fn lite(tag: &str, net: &'static OmniNet) -> Chain {
        let mut c = Chain::start_on(&format!("lite-{tag}"), OmniSink::new(net), ltc_test_params());
        for h in [A, B, C, D] {
            c.fund(h, 50 * COIN);
        }
        c.mine_to(101);
        c
    }

    /// Hat der Omni-Stand einen Schluessel mit diesem ersten Byte?
    fn has_key(&self, first: u8) -> bool {
        self.omni.dump().unwrap().iter().any(|(k, _)| k[0] == first)
    }
}

/// Der erwartete Konsens-Hash nach OmniLite: Guthaben ohne metadex_reserve (D16), dann 1, 2 und die Properties
fn lite_hash(c: &Chain, exodus: &str, pairs: &[(H, u32)], created: &[(u32, H)]) -> String {
    use sha2::{Digest, Sha256};
    let mut bal: Vec<(String, u32, [i64; 4])> = pairs.iter().map(|(h, p)| (addr(*h), *p, c.tally(*h, *p))).filter(|x| x.2 != [0; 4]).collect();
    bal.sort();
    let mut s = String::new();
    for (a, p, t) in bal {
        assert_eq!(t[3], 0);
        s += &format!("{a}|{p}|{}|{}|{}", t[0], t[1], t[2]);
    }
    s += &format!("1|{exodus}2|{exodus}");
    for (id, h) in created {
        s += &format!("{id}|{}", addr(*h));
    }
    Sha256::digest(s.as_bytes()).iter().rev().map(|b| format!("{b:02x}")).collect()
}

/// D16: Ausgabe, Versand und der Konsens-Hash ohne MetaDEx-Feld
#[test]
fn lt1_issue_send_and_the_hash_without_metadex_reserve() {
    let mut c = Chain::lite("lt1", REG);
    let (t, code) = c.one(A, &p_fixed(0, 1, 2, "Lite", 1000), None);
    assert_eq!((code, c.new_id(&t)), (Some(0), 3));
    assert_eq!(c.one(A, &p_send(3, 400), Some(B)).1, Some(0));
    assert_eq!((c.bal(A, 3), c.bal(B, 3)), (600, 400));
    assert_eq!(c.omni.consensus_hash().unwrap(), lite_hash(&c, REG.exodus, &[(A, 3), (B, 3)], &[(3, A)]));
}

/// D1: MetaDEx 25-28 und Delegierte 73/74 gibt es nicht: nicht lesbar, nicht verbucht (wie ein unbekannter Typ)
#[test]
fn lt2_metadex_and_delegates_do_not_exist() {
    let mut c = Chain::lite("lt2", REG);
    c.one(A, &p_managed(0, 1, 1, "Man"), None); // #3
    for p in [p_trade(0, 25, 3, 1, 4, 1), p_trade(0, 26, 3, 1, 4, 1), p_pair(3, 4), p_eco(1), p_prop(0, 73, 3), p_prop(0, 74, 3)] {
        let (t, code) = c.one(A, &p, Some(B));
        assert_eq!(code, None, "Typ {}", u16::from_be_bytes([p[2], p[3]]));
        assert!(c.omni.transaction(&t.txid.to_hex()).unwrap().is_none());
    }
    assert!(!c.has_key(b'm') && !c.has_key(b'D'));
}

/// D7: die NFT-Codes -85xxx (Spezifikation §4)
#[test]
fn lt3_nft_codes() {
    let mut c = Chain::lite("lt3", REG);
    let (t, _) = c.one(A, &p_managed(0, 2, 5, "N"), None);
    assert_eq!(c.new_id(&t), NFT);
    assert_eq!(c.one(A, &p_grant(NFT, 10, ""), None).1, Some(0));
    assert_eq!(c.one(A, &p_grant(NFT, 5, ""), Some(B)).1, Some(0)); // 11-15 an B
    let (t, _) = c.one(A, &p_fixed(0, 2, 1, "Fungible", 100), None);
    let fung = c.new_id(&t);
    // isPropertyNonFungible bei 0, 56, 70: -85021
    assert_eq!(c.one(A, &p_send(NFT, 1), Some(B)).1, Some(-85021));
    assert_eq!(c.one(A, &p_amount(0, 56, NFT, 1), None).1, Some(-85021));
    assert_eq!(c.one(A, &p_prop(0, 70, NFT), Some(B)).1, Some(-85021));
    // 5
    let mut v1 = p_nsend(NFT, 1, 1);
    v1[1] = 1;
    assert_eq!(c.one(A, &v1, Some(B)).1, Some(-85023));
    assert_eq!(c.one(A, &p_nsend(fung, 1, 1), Some(B)).1, Some(-85024));
    assert_eq!(c.one(A, &p_nsend(NFT, 0, 5), Some(B)).1, Some(-85025));
    assert_eq!(c.one(A, &p_nsend(NFT, 1, 1 << 63), Some(B)).1, Some(-85026));
    assert_eq!(c.one(A, &p_nsend(NFT, 5, 3), Some(B)).1, Some(-85027));
    assert_eq!(c.one(C, &p_nsend(NFT, 1, 1), Some(B)).1, Some(-85032));
    assert_eq!(c.one(A, &p_nsend(NFT, 11, 11), Some(C)).1, Some(-85033));
    // 201
    let mut v1 = p_ndata(0, NFT, 1, 1, 0, "x");
    v1[1] = 1;
    assert_eq!(c.one(A, &v1, None).1, Some(-85023));
    assert_eq!(c.one(A, &p_ndata(0, fung, 1, 1, 0, "x"), None).1, Some(-85024));
    assert_eq!(c.one(A, &p_ndata(0, NFT, 5, 3, 0, "x"), None).1, Some(-85027));
    assert_eq!(c.one(B, &p_ndata(0, NFT, 1, 1, 0, "x"), None).1, Some(-85030));
    // Herausgeber-Daten vor Feature 18 (Regtest: aus) ohne Pruefung des Absenders, wie Omni Core
    assert_eq!(c.one(B, &p_ndata(0, NFT, 1, 1, 1, "b"), None).1, Some(0));
    assert_eq!(c.nval(NFT, 1, b'I'), "b");
    assert_eq!(c.one(A, &p_nsend(NFT, 1, 10), Some(C)).1, Some(0));
}

/// D2, D3, D5, D8, D8a: Feature 18 (Send-All ueberspringt NFTs, Herausgeber-Daten nur vom Herausgeber), die Werte beim
/// Deaktivieren (18: 999999, sonst 100000000), unbekannte Features und OMNICORE_VERSION 90001000
#[test]
fn lt4_feature_18_deactivation_values_and_the_version() {
    let mut c = Chain::lite("lt4", REG);
    c.one(A, &p_managed(0, 2, 5, "N"), None); // NFT
    assert_eq!(c.one(A, &p_grant(NFT, 5, ""), Some(B)).1, Some(0));
    let (t, _) = c.one(A, &p_fixed(0, 2, 1, "Fungible", 100), None);
    let fung = c.new_id(&t);
    assert_eq!(c.one(A, &p_send(fung, 40), Some(B)).1, Some(0));
    // vor 18: Send-All bewegt auch das NFT-Guthaben (wie Omni Core)
    assert_eq!(c.one(B, &p_send_all(0, 2), Some(C)).1, Some(0));
    assert_eq!((c.bal(C, NFT), c.bal(C, fung), c.bal(B, NFT)), (5, 40, 0));
    // 18 aktivieren; danach bleibt das NFT-Guthaben stehen
    c.activate(18);
    assert_eq!(c.one(C, &p_send_all(0, 2), Some(D)).1, Some(0));
    assert_eq!((c.bal(C, NFT), c.bal(C, fung), c.bal(D, fung), c.bal(D, NFT)), (5, 0, 40, 0));
    // nur NFTs: nichts zu senden
    assert_eq!(c.one(C, &p_send_all(0, 2), Some(D)).1, Some(-83055));
    // Herausgeber-Daten: nur noch der Herausgeber
    assert_eq!(c.one(B, &p_ndata(0, NFT, 1, 1, 1, "b"), None).1, Some(-85031));
    assert_eq!(c.one(A, &p_ndata(0, NFT, 1, 1, 1, "a"), None).1, Some(0));
    assert_eq!(c.nval(NFT, 1, b'I'), "a");
    // Deaktivieren: 18 -> 999999, 16 -> 100000000; danach ist 54 mit NFT -85020
    assert_eq!(c.one(A, &p_deact(18), None).1, Some(0));
    assert_eq!(c.one(A, &p_deact(16), None).1, Some(0));
    assert_eq!((c.acts()["params"]["18"].as_i64(), c.acts()["params"]["16"].as_i64()), (Some(999_999), Some(100_000_000)));
    assert_eq!(c.one(A, &p_managed(0, 2, 5, "N2"), None).1, Some(-85020));
    // Features, die OmniLite nicht kennt (Omni Core: 5 = DEXMATH, 17 = Delegierte): Aktivierung "unsupported", keine
    // Deaktivierung
    for f in [5u16, 17] {
        let ab = c.height + 1 + 7;
        let (t, code) = c.one(A, &p_act(65535, f, ab, 999), None);
        assert_eq!((code, c.rec(&t)["unsupported"].as_bool()), (Some(0), Some(true)), "Feature {f}");
        assert_eq!(c.one(A, &p_deact(f), None).1, Some(-9054));
    }
    // OMNICORE_VERSION 90001000: eine Aktivierung, die 90001001 braucht, ist nicht unterstuetzt; 90001000 schon
    let ab = c.height + 1 + 7;
    let (t, _) = c.one(A, &p_act(65535, 10, ab, 90_001_001), None);
    assert_eq!(c.rec(&t)["unsupported"].as_bool(), Some(true));
    let ab = c.height + 1 + 7;
    let (t, _) = c.one(A, &p_act(65535, 14, ab, 90_001_000), None);
    assert!(c.rec(&t)["unsupported"].is_null());
}

/// D9-D12: keine Gebuehren und Schwellen (STO scheitert an der OMNI-Gebuehr, kein `T`), kein Grant-Nebeneffekt,
/// Crowdsale-Kreuzung immer verboten, DEx-Angebot ueber dem Guthaben immer abgelehnt
#[test]
fn lt5_no_fees_no_grant_effects_no_crossover_and_dexmath() {
    let mut c = Chain::lite("lt5", REG);
    c.one(A, &p_managed(0, 1, 1, "Man"), None); // #3
    c.one(C, &p_crowd(0, 1, 1, "Sale", 3, 2, c.time as u64 + 10_000_000, 0, 0), None); // #4
    // Omni Core (ohne GRANTEFFECTS) liesse A an der Crowdsale von C teilnehmen; OmniLite nicht
    let (t, code) = c.one(A, &p_amount(0, 55, 3, 5), Some(C));
    assert_eq!(code, Some(0));
    assert!(c.rec(&t)["crowdsale"].is_null());
    assert_eq!((c.bal(C, 3), c.bal(A, 4)), (5, 0));
    // STO: v0 scheitert an der OMNI-Gebuehr, v1 ist auf Regtest nicht erlaubt (STOV1 100000000)
    c.one(A, &p_fixed(0, 1, 1, "Fix", 1000), None); // #5
    assert_eq!(c.one(A, &p_send(5, 10), Some(B)).1, Some(0));
    assert_eq!(c.one(A, &p_sto(0, 5, 100, None), None).1, Some(-50027));
    assert_eq!(c.one(A, &p_sto(1, 5, 100, Some(5)), None).1, Some(-50022));
    assert!(!c.has_key(b'T') && !c.has_key(b'F'), "keine Schwellen, kein Gebuehren-Topf");
    // Crowdsale im Test-Oekosystem fuer eine Property im Haupt-Oekosystem
    assert_eq!(c.one(B, &p_crowd(0, 2, 1, "X", 3, 2, c.time as u64 + 10_000_000, 0, 0), None).1, Some(-40050));
    // DEx auf Regtest: nur OMNI/TOMNI (FREEDEX 100000000); mehr anbieten als man hat: -10025 (immer DEXMATH)
    assert_eq!(c.one(A, &p_offer(1, 5, 10, 1000, 10, 0, Some(1)), None).1, Some(-70047));
    assert_eq!(c.one(A, &p_offer(1, OMNI, 10, 1000, 10, 0, Some(1)), None).1, Some(-10025));
}

/// D15: "unique" gehoert zum SP-Eintrag und geht mit einer Reorg zurueck (Omni Core: UE- bleibt)
#[test]
fn lt6_the_nft_flag_goes_back_with_a_reorg() {
    let mut c = Chain::lite("lt6", REG);
    let saved = c.utxo.clone();
    let (t, _) = c.one(A, &p_managed(0, 2, 5, "N"), None);
    assert_eq!(c.new_id(&t), NFT);
    c.pop();
    c.utxo = saved;
    let (t, _) = c.one(A, &p_managed(0, 2, 1, "F"), None);
    assert_eq!(c.new_id(&t), NFT);
    assert_eq!(c.omni.property(NFT).unwrap().unwrap()["unique"].as_bool(), Some(false));
    assert_eq!(c.one(A, &p_grant(NFT, 10, ""), None).1, Some(0));
    assert_eq!(c.one(A, &p_send(NFT, 3), Some(B)).1, Some(0));
}

/// tLTC (§3): alles ab Block 0 (STO v1, Freeze ohne Wartezeit, FREEDEX, 18), Aktivieren/Deaktivieren/Hinweise durch
/// niemand (Nutzer 2026-12-02)
#[test]
fn lt7_tltc_parameters() {
    let mut c = Chain::lite("lt7", &OMNILITE_LTCTEST);
    assert_eq!(c.one(A, &p_act(65535, 10, c.height + 8, 999), None).1, Some(-9051));
    assert_eq!(c.one(A, &p_deact(16), None).1, Some(-9051));
    assert_eq!(c.one(A, &p_alert(1, 1000, "x"), None).1, Some(-9051));
    c.one(A, &p_managed(0, 1, 1, "Man"), None); // #3
    assert_eq!(c.one(A, &p_amount(0, 55, 3, 100), None).1, Some(0));
    assert_eq!(c.one(A, &p_send(3, 10), Some(B)).1, Some(0));
    // STO v1 ist erlaubt (scheitert erst an der Gebuehr)
    assert_eq!(c.one(A, &p_sto(1, 3, 10, Some(3)), None).1, Some(-50027));
    // Einfrieren ohne Wartezeit
    assert_eq!(c.one(A, &p_prop(0, 71, 3), None).1, Some(0));
    assert_eq!(c.one(A, &p_freeze(185, 3, 0, 111, B), None).1, Some(0));
    assert_eq!(c.one(B, &p_send(3, 1), Some(C)).1, Some(-9003));
    // FREEDEX: jede Property auf dem DEx
    assert_eq!(c.one(A, &p_offer(1, 3, 10, 1000, 10, 0, Some(1)), None).1, Some(0));
    // 18 von Anfang an: Herausgeber-Daten nur vom Herausgeber, Send-All ohne NFTs
    c.one(A, &p_managed(0, 2, 5, "N"), None);
    assert_eq!(c.one(A, &p_grant(NFT, 5, ""), Some(B)).1, Some(0));
    assert_eq!(c.one(B, &p_ndata(0, NFT, 1, 1, 1, "b"), None).1, Some(-85031));
    assert_eq!(c.one(B, &p_send_all(0, 2), Some(C)).1, Some(-83055));
    assert_eq!(c.bal(B, NFT), 5);
}

#[test]
fn lt_reserved_1_and_2_come_built_in_like_getsp() {
    let c = Chain::lite("ltres", REG);
    for id in [OMNI, TOMNI] {
        let p = c.omni.property(id).unwrap().unwrap();
        assert_eq!(p["issuer"].as_str(), Some(REG.exodus));
        assert_eq!((p["name"].as_str(), p["data"].as_str()), (Some("Reserved"), Some("Reserved")));
        assert_eq!((p["category"].as_str(), p["subcategory"].as_str(), p["url"].as_str()), (Some("N/A"), Some("N/A"), Some("N/A")));
        assert_eq!(p["txid"].as_str(), Some("0".repeat(64).as_str()));
        assert_eq!((p["fixed"].as_bool(), p["manual"].as_bool(), p["unique"].as_bool()), (Some(false), Some(false), Some(false)));
        assert_eq!(p["prop_type"].as_u64(), Some(2));
    }
    assert!(c.omni.property(3).unwrap().is_none());
}
