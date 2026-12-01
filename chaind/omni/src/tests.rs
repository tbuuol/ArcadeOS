//! Testfaelle aus dem C++ von OmniLite (test/omnicore: obfuscation_tests, create_payload_tests, parsing_b/c_tests,
//! sender_*) und eigene fuer testnet4

use crate::base58;
use crate::decode::{class, obfuscation_hashes, parse, Class, Parsed};
use crate::params::{OmniNet, OMNILITE_LTC, OMNI_BTCTEST4};
use crate::payload::{interpret, Body};
use arcade_chain::Tx;

fn hex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

fn p2pkh(h: [u8; 20]) -> Vec<u8> {
    let mut s = vec![0x76, 0xa9, 20];
    s.extend(h);
    s.extend([0x88, 0xac]);
    s
}

fn p2sh(h: [u8; 20]) -> Vec<u8> {
    let mut s = vec![0xa9, 20];
    s.extend(h);
    s.push(0x87);
    s
}

fn opreturn(pushes: &[&[u8]]) -> Vec<u8> {
    let mut s = vec![0x6a];
    for p in pushes {
        s.push(p.len() as u8);
        s.extend(*p);
    }
    s
}

/// Eine Transaktion mit n Eingaengen (beliebige Vorgaenger) und diesen Ausgaengen, echt serialisiert und gelesen
fn tx(n_in: usize, outputs: &[(u64, Vec<u8>)]) -> Tx {
    let mut v = 1i32.to_le_bytes().to_vec();
    v.push(n_in as u8);
    for i in 0..n_in {
        v.extend([i as u8 + 1; 32]);
        v.extend(0u32.to_le_bytes());
        v.push(0);
        v.extend(0xffff_ffffu32.to_le_bytes());
    }
    v.push(outputs.len() as u8);
    for (val, s) in outputs {
        v.extend(val.to_le_bytes());
        v.push(s.len() as u8);
        v.extend(s);
    }
    v.extend(0u32.to_le_bytes());
    Tx::parse(&v).unwrap()
}

fn addr(net: &OmniNet, h: [u8; 20]) -> String {
    base58::encode_check(net.p2pkh, &h)
}

fn exodus(net: &OmniNet) -> Vec<u8> {
    p2pkh(net.exodus_hash().1)
}

const LTC: &OmniNet = &OMNILITE_LTC;
const H: u32 = 2_100_000;

#[test]
fn obfuscation_chain_as_omni() {
    let h = obfuscation_hashes("1CdighsfdfRcj4ytQSskZgQXbUEamuMUNF", 4);
    let up = |x: &[u8; 32]| x.iter().map(|b| format!("{b:02X}")).collect::<String>();
    assert_eq!(up(&h[0]), "1D9A3DE5C2E22BF89A1E41E6FEDAB54582F8A0C3AE14394A59366293DD130C59");
    assert_eq!(up(&h[1]), "0800ED44F1300FB3A5980ECFA8924FEDB2D5FDBEF8B21BBA6526B4FD5F9C167C");
    assert_eq!(up(&h[2]), "7110A59D22D5AF6A34B7A196DAE7CCC0F27354B34E257832B9955611A9D79B06");
    assert_eq!(up(&h[3]), "AA3F890D32864BEA31EE9BD57D2247D8F8CE07B5ABAED9372F0B8999D28DB963");
}

#[test]
fn payloads_of_every_type_read_as_the_cpp_wrote_them() {
    let i = |h: &str| interpret(LTC, &hex(h)).unwrap().body;
    assert_eq!(i("00000000000000010000000005f5e100"), Body::SimpleSend { property: 1, amount: 100_000_000 });
    assert_eq!(i("00010003000000010000000005f5e10000000003"), Body::SendToOwners { property: 1, amount: 100_000_000, distribution_property: Some(3) });
    assert_eq!(i("0000000402"), Body::SendAll { ecosystem: 2 });
    assert_eq!(
        i("00010014000000010000000005f5e1000000000001312d000a000000000000271001"),
        Body::DexSellOffer { property: 1, amount_for_sale: 100_000_000, amount_desired: 20_000_000, block_time_limit: 10, min_fee: 10_000, subaction: Some(1) }
    );
    assert_eq!(i("00000016000000010000000007bfa480"), Body::DexAccept { property: 1, amount: 130_000_000 });
    let fixed = "0000003201000100000000436f6d70616e69657300426974636f696e204d696e696e67005175616e74756d204d696e6572006275696c6465722e62697477617463682e636f000000000000000f4240";
    match i(fixed) {
        Body::CreateFixed { sp, amount } => {
            assert_eq!((sp.ecosystem, sp.prop_type, sp.prev_prop_id, amount), (1, 1, 0, 1_000_000));
            assert_eq!((sp.category.as_slice(), sp.name.as_slice(), sp.url.as_slice(), sp.data.as_slice()), (&b"Companies"[..], &b"Quantum Miner"[..], &b"builder.bitwatch.co"[..], &b""[..]));
        }
        b => panic!("{b:?}"),
    }
    let crowd = "0000003301000100000000436f6d70616e69657300426974636f696e204d696e696e67005175616e74756d204d696e6572006275696c6465722e62697477617463682e636f000000000001000000000000006400000001ccd403f00a0c";
    match i(crowd) {
        Body::CreateCrowdsale { property_desired, tokens_per_unit, deadline, early_bird, issuer_percentage, .. } => {
            assert_eq!((property_desired, tokens_per_unit, deadline, early_bird, issuer_percentage), (1, 100, 7_731_414_000, 10, 12));
        }
        b => panic!("{b:?}"),
    }
    assert_eq!(i("0000003500000009"), Body::CloseCrowdsale { property: 9 });
    assert_eq!(
        i("000000370000000800000000000003e84669727374204d696c6573746f6e6520526561636865642100"),
        Body::Grant { property: 8, amount: 1000, data: b"First Milestone Reached!".to_vec() }
    );
    assert_eq!(i("000000460000000d"), Body::ChangeIssuer { property: 13 });
    assert_eq!(i("0000004700000004"), Body::EnableFreezing { property: 4 });
    assert_eq!(i("0000004800000004"), Body::DisableFreezing { property: 4 });
    assert_eq!(
        i("000000b90000000400000000000003e8305c0bc5abc545e8c7387934507bcd20ea0fcb2ff2"),
        Body::Freeze { property: 4, amount: 1000, address: "LTceXoduS2cetpWJSe47M25i5oKjEccN1h".into() }
    );
    assert_eq!(i("000000c8646578782032303230"), Body::AnyData { data: hex("646578782032303230") });
    assert_eq!(i("fffffffd0001"), Body::Deactivation { feature: 1 });
    assert_eq!(i("fffffffe00010005a550000003e7"), Body::Activation { feature: 1, activation_block: 370_000, min_client_version: 999 });
    assert_eq!(i("ffffffff0001000493e07465737400"), Body::Alert { alert_type: 1, expiry: 300_000, message: b"test".to_vec() });
    // zu kurz, unbekannt, MetaDEx nur bei Omni Core, Freeze mit P2SH-Version 50 (nur 5 ist erlaubt)
    assert!(interpret(LTC, &hex("000000000000000100")).is_none());
    assert!(interpret(LTC, &hex("0000006300000001")).is_none());
    let metadex = hex("0000001900000001000000000000000a000000020000000000000005");
    assert!(interpret(LTC, &metadex).is_none());
    assert!(matches!(interpret(&OMNI_BTCTEST4, &metadex).unwrap().body, Body::MetaDexTrade { property: 1, amount: 10, desired_property: 2, desired_amount: 5 }));
    assert!(interpret(LTC, &hex("000000b90000000400000000000003e8325c0bc5abc545e8c7387934507bcd20ea0fcb2ff2")).is_none());
}

#[test]
fn class_c_sender_is_the_first_input_and_the_reference_the_last_non_change_output() {
    let a = [1u8; 20];
    let b = [2u8; 20];
    let c = [3u8; 20];
    let pay = hex("00000000000000010000000005f5e100");
    let mut data = b"omni".to_vec();
    data.extend(&pay);
    // [sender (Wechselgeld, uebersprungen), b, OP_RETURN, c] -> c; Absender = erster Eingang
    let t = tx(2, &[(10, p2pkh(a)), (5, p2pkh(b)), (0, opreturn(&[&data])), (5, p2pkh(c))]);
    let spent = vec![(p2pkh(a), 100), (vec![0x00, 20].into_iter().chain([9u8; 20]).collect(), 50)];
    assert_eq!(class(LTC, &t, H), Some(Class::C));
    let Some(Parsed::Omni(f)) = parse(LTC, &t, &spent, H) else { panic!() };
    assert_eq!((f.sender.clone(), f.reference.clone(), f.payload.clone(), f.fee), (addr(LTC, a), addr(LTC, c), pay.clone(), 130));
    // nur ein Kandidat: er ist die Referenz, auch wenn er der Absender ist
    let t1 = tx(1, &[(10, p2pkh(a)), (0, opreturn(&[&data]))]);
    let Some(Parsed::Omni(f)) = parse(LTC, &t1, &spent[..1], H) else { panic!() };
    assert_eq!(f.reference, addr(LTC, a));
    // erster Eingang Native Segwit: kein Omni
    assert!(parse(LTC, &t, &[spent[1].clone(), spent[0].clone()], H).is_none());
    // vor dem Start und vor NULLDATA_BLOCK: nichts
    assert!(parse(LTC, &t, &spent, 2_010_499).is_none());
    // die Marke ueber zwei Pushes verteilt: kein Class C
    let split = tx(1, &[(0, opreturn(&[b"om", b"ni", &pay]))]);
    assert_eq!(class(LTC, &split, H), None);
    // mehrere OP_RETURN mit Marke: aneinandergehaengt, auch weitere Pushes
    let two = tx(1, &[(0, opreturn(&[b"omni", &pay[..8]])), (0, opreturn(&[b"xx"])), (0, opreturn(&[b"omni\x00\x00", &pay[8..]]))]);
    let Some(Parsed::Omni(f)) = parse(LTC, &two, &spent[..1], H) else { panic!() };
    let mut want = pay[..8].to_vec();
    want.extend([0, 0]);
    want.extend(&pay[8..]);
    assert_eq!(f.payload, want);
    // P2SH-Absender in OmniLites Form (Version 50, "M...")
    let Some(Parsed::Omni(f)) = parse(LTC, &t, &[(p2sh(a), 1), spent[1].clone()], H) else { panic!() };
    assert!(f.sender.starts_with('M'), "{}", f.sender);
}

/// Ein Class-B-Paket wie der Encoder von OmniLite (encoding.cpp): 02 || (seq || 30 Bytes Daten) XOR h[seq] || 1 Byte
fn class_b_outputs(sender: &str, payload: &[u8], redeem: [u8; 33]) -> Vec<Vec<u8>> {
    let chunks: Vec<&[u8]> = payload.chunks(30).collect();
    let hashes = obfuscation_hashes(sender, chunks.len());
    let mut keys = Vec::new();
    for (i, c) in chunks.iter().enumerate() {
        let mut p = [0u8; 31];
        p[0] = i as u8 + 1;
        p[1..1 + c.len()].copy_from_slice(c);
        for (j, b) in p.iter_mut().enumerate() {
            *b ^= hashes[i][j];
        }
        let mut k = vec![0x02];
        k.extend(p);
        k.push(0x01);
        keys.push(k);
    }
    // je Ausgang 1-aus-n mit dem Schluessel des Absenders zuerst, bis zu zwei Datenschluessel
    keys.chunks(2)
        .map(|ks| {
            let mut s = vec![0x51, 33];
            s.extend(redeem);
            for k in ks {
                s.push(33);
                s.extend(k);
            }
            s.push(0x50 + 1 + ks.len() as u8);
            s.push(0xae);
            s
        })
        .collect()
}

#[test]
fn class_b_payload_comes_back_and_the_sender_is_the_biggest_sum() {
    let net = &OMNI_BTCTEST4;
    let (a, b, r) = ([5u8; 20], [6u8; 20], [7u8; 20]);
    let sender = addr(net, b);
    let payload = hex("00000000000000010000000005f5e1000000003200000000000000000000000000000000000000");
    let mut outs: Vec<(u64, Vec<u8>)> = vec![(1000, exodus(net))];
    for s in class_b_outputs(&sender, &payload, [3u8; 33]) {
        outs.push((1000, s));
    }
    outs.push((1000, p2pkh(r)));
    let t = tx(3, &outs);
    // b hat 60+50 > a mit 100
    let spent = vec![(p2pkh(a), 100), (p2pkh(b), 60), (p2pkh(b), 50)];
    assert_eq!(class(net, &t, 170_000), Some(Class::B));
    let Some(Parsed::Omni(f)) = parse(net, &t, &spent, 170_000) else { panic!() };
    assert_eq!((f.class, f.sender.clone(), f.reference.clone()), (Class::B, sender, addr(net, r)));
    // 30 Bytes je Paket, Fuellbytes inklusive
    assert_eq!(f.payload.len(), payload.len().div_ceil(30) * 30);
    assert_eq!(&f.payload[..payload.len()], &payload[..]);
    // Gleichstand: der kleinere Adresstext
    let tie = vec![(p2pkh(a), 50), (p2pkh(b), 50)];
    let Some(Parsed::Omni(f)) = parse(net, &t, &[tie[0].clone(), tie[1].clone(), (p2pkh(r), 0)], 170_000) else { panic!() };
    let (x, y) = (addr(net, a), addr(net, b));
    assert_eq!(f.sender, if x < y { x } else { y });
    // ein Native-Segwit-Eingang: Class B ungueltig
    let seg: Vec<u8> = vec![0x00, 20].into_iter().chain([9u8; 20]).collect();
    assert!(parse(net, &t, &[spent[0].clone(), spent[1].clone(), (seg, 10)], 170_000).is_none());
    // vor dem Start von Omni testnet4: nichts
    assert!(parse(net, &t, &spent, 163_999).is_none());
}

#[test]
fn coinbase_and_plain_transactions_are_not_omni() {
    let t = tx(1, &[(10, p2pkh([1; 20]))]);
    assert!(parse(LTC, &t, &[(p2pkh([2; 20]), 20)], H).is_none());
    let mut data = b"omni".to_vec();
    data.extend(hex("00000000000000010000000005f5e100"));
    let t = tx(1, &[(0, opreturn(&[&data]))]);
    assert!(parse(LTC, &t, &[], H).is_none(), "no spent coins (coinbase)");
}
