//! App-Index (Pepecoin-Testnet): die Regeln liegen in arcrules (apps.rs), den Index fuehrt chaind (arcade.rs). Hier nur
//! die Fragen an chaind (cx.rs), unter den Namen, die die anderen Teile dieser Box schon benutzen.

pub use arcrules::apps::*;
#[cfg(test)]
use arcrules::tx::Txid;
#[cfg(test)]
use sha2::{Digest, Sha256};

fn app() -> &'static crate::App {
    crate::cx::app()
}

pub fn inscription(txid: &str) -> Option<Insc> {
    crate::cx::inscription(app(), txid)
}

pub fn by_number(n: u64) -> Option<(String, Insc)> {
    crate::cx::by_number(app(), n)
}

/// Die App-Karten (je Ersteller und Name die neueste)
pub fn cards() -> Vec<Card> {
    crate::cx::cards(app())
}

/// (gelesen bis Block, Inschriften, unfertige)
pub fn progress() -> (u32, u64, usize) {
    let v = crate::cx::info(app());
    (v["height"].as_u64().unwrap_or(0) as u32, v["inscriptions"].as_u64().unwrap_or(0), v["pending"].as_u64().unwrap_or(0) as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cards_as_the_arcades_read_them() {
        let c = parse_card(r#"{"app": {"name": "  Video   Call ", "wallet": true, "cover": "AB", "play": "00000000000000000000000000000000000000000000000000000000000000aa"}}"#).unwrap();
        assert_eq!(c["name"], "Video Call");
        assert_eq!(c["wallet"], true);
        assert_eq!(c["cover"], "");
        assert_eq!(c["play"].as_str().unwrap().len(), 64);
        assert!(parse_card(r#"{"game": {"name": ""}}"#).is_none());
        assert!(parse_card(r#"{"game": "x"}"#).is_none());
        assert!(parse_card("not json").is_none());
        assert_eq!(app_key("nAbc", "Ghost Fleet!"), "app:nAbc:ghost-fleet");
    }

    #[test]
    fn pieces_assemble_and_are_checked() {
        let content = b"<html>hello app</html>".to_vec();
        let js = r#"{"app":{"name":"Hello"}}"#;
        let ct = b"text/html";
        let mut man = (content.len() as u32).to_be_bytes().to_vec();
        man.extend_from_slice(&Sha256::digest(&content));
        man.push(ct.len() as u8);
        man.extend_from_slice(ct);
        man.extend_from_slice(&(js.len() as u16).to_be_bytes());
        man.extend_from_slice(js.as_bytes());
        // two pieces: the manifest with the first 10 bytes (countdown 1), the rest (countdown 0), arriving in reverse
        let mut first = man.clone();
        first.extend_from_slice(&content[..10]);
        let mut ix = Idx::default();
        ix.piece("nCreator", [7; 8], 0, &content[10..], "t0".into(), 5, 1);
        assert!(ix.cards.is_empty());
        ix.piece("nCreator", [7; 8], 1, &first, "t1".into(), 6, 3);
        assert_eq!(ix.cards.len(), 1);
        assert_eq!(ix.cards[0].txid, "t1");
        assert_eq!(ix.cards[0].game["name"], "Hello");
        // a set whose content does not match its sha256 is no inscription
        let mut ix = Idx::default();
        let mut bad = first.clone();
        *bad.last_mut().unwrap() ^= 1;
        ix.piece("n", [1; 8], 0, &content[10..], "a".into(), 5, 1);
        ix.piece("n", [1; 8], 1, &bad, "b".into(), 5, 2);
        assert!(ix.cards.is_empty() && ix.inscriptions == 0);
        // the chunk header
        let mut d = b"INSC\x01\x01".to_vec();
        d.extend_from_slice(&[9; 8]);
        d.extend_from_slice(&3u16.to_be_bytes());
        d.extend_from_slice(&2u16.to_be_bytes());
        d.extend_from_slice(b"hi\0\0\0");
        assert_eq!(chunk(&d), Some(([9; 8], 3, &b"hi"[..])));
    }
}

#[cfg(test)]
mod transfer_tests {
    use super::*;

    /// Eine Transaktion wie die, die das App-Fenster nach dem Ja signiert: Input von `pubkey` (scriptSig <sig> <pubkey>),
    /// die Ausgaben aus sendreq::outputs und Wechselgeld an den Absender
    fn raw_tx(pubkey: &[u8; 33], outs: &[(u64, String)]) -> Vec<u8> {
        let mut t = 1u32.to_le_bytes().to_vec();
        t.push(1);
        t.extend_from_slice(&[0x11; 32]);
        t.extend_from_slice(&0u32.to_le_bytes());
        let mut sig = vec![71u8];
        sig.extend_from_slice(&[0x30; 71]);
        sig.push(33);
        sig.extend_from_slice(pubkey);
        t.push(sig.len() as u8);
        t.extend_from_slice(&sig);
        t.extend_from_slice(&0xffff_ffffu32.to_le_bytes());
        t.push(outs.len() as u8);
        for (v, s) in outs {
            let s = hex::decode(s).unwrap();
            t.extend_from_slice(&v.to_le_bytes());
            t.push(s.len() as u8);
            t.extend_from_slice(&s);
        }
        t.extend_from_slice(&0u32.to_le_bytes());
        t
    }

    fn held_by(owner: &str) -> Insc {
        Insc { ctype: "text/html".into(), total: 1, sha: [0; 32], creator: owner.into(), h: 1, pieces: vec![], piece_h: vec![], number: 7, owner: owner.into(), json: String::new(), pos: 0 }
    }

    #[test]
    fn built_transfer_moves_the_inscription_to_the_recipient() {
        let pk = [2u8; 33];
        let sender = crate::b58check(crate::PKH, &crate::hash160(&pk));
        let to = crate::b58check(crate::PKH, &[9u8; 20]);
        let piece = format!("{}{}", "ab".repeat(31), "01");
        let marker = crate::msgs::marker();
        let own = crate::p2pkh_script(&crate::hash160(&pk));

        // mit Wechselgeld an den Absender (der Normalfall von fund())
        let mut outs = crate::sendreq::outputs("inscription", &to, 0, &piece).unwrap();
        outs.push((5 * crate::COIN, own.clone()));
        let raw = raw_tx(&pk, &outs);
        let tx = crate::utxo::parse_tx(&raw).unwrap();
        assert_eq!(reference(&tx, &sender, &marker), Some(to.clone()));
        let mut ix = Idx::default();
        ix.insc.insert(piece.clone(), held_by(&sender));
        ix.apply(&tx, &marker, 10, 1, &mut |_, _| None);
        assert_eq!(ix.insc[&piece].owner, to);

        // ohne Wechselgeld
        let outs = crate::sendreq::outputs("inscription", &to, 0, &piece).unwrap();
        let raw = raw_tx(&pk, &outs);
        let tx = crate::utxo::parse_tx(&raw).unwrap();
        let mut ix = Idx::default();
        ix.insc.insert(piece.clone(), held_by(&sender));
        ix.apply(&tx, &marker, 10, 1, &mut |_, _| None);
        assert_eq!(ix.insc[&piece].owner, to);

        // wer nicht besitzt, uebertraegt nichts
        let mut ix = Idx::default();
        ix.insc.insert(piece.clone(), held_by("nSomebodyElse"));
        ix.apply(&tx, &marker, 10, 1, &mut |_, _| None);
        assert_eq!(ix.insc[&piece].owner, "nSomebodyElse");
    }
}

#[cfg(test)]
mod swap_tests {
    use super::*;

    fn key(n: u8) -> ([u8; 33], String) {
        let pk = k256::SecretKey::from_slice(&[n; 32]).unwrap().public_key();
        let b: [u8; 33] = k256::elliptic_curve::sec1::ToEncodedPoint::to_encoded_point(&pk, true).as_bytes().try_into().unwrap();
        let a = crate::b58check(crate::PKH, &crate::hash160(&b));
        (b, a)
    }

    /// Inputs (Pubkey; prev txid [i+1; 32]:0), Ausgaben wie angegeben
    fn raw_tx(signers: &[[u8; 33]], outs: &[(u64, String)]) -> Vec<u8> {
        let mut t = 1u32.to_le_bytes().to_vec();
        t.push(signers.len() as u8);
        for (i, pk) in signers.iter().enumerate() {
            t.extend_from_slice(&[i as u8 + 1; 32]);
            t.extend_from_slice(&0u32.to_le_bytes());
            let mut sig = vec![71u8];
            sig.extend_from_slice(&[0x30; 71]);
            sig.push(33);
            sig.extend_from_slice(pk);
            t.push(sig.len() as u8);
            t.extend_from_slice(&sig);
            t.extend_from_slice(&0xffff_ffffu32.to_le_bytes());
        }
        t.push(outs.len() as u8);
        for (v, s) in outs {
            let s = hex::decode(s).unwrap();
            t.extend_from_slice(&v.to_le_bytes());
            t.push(s.len() as u8);
            t.extend_from_slice(&s);
        }
        t.extend_from_slice(&0u32.to_le_bytes());
        t
    }

    fn held(owner: &str) -> Insc {
        Insc { ctype: "image/png".into(), total: 1, sha: [0; 32], creator: owner.into(), h: 1, pieces: vec![], piece_h: vec![], number: 1, owner: owner.into(), json: String::new(), pos: 0 }
    }

    fn pay(addr: &str, v: u64) -> (u64, String) {
        (v, crate::utxo::script_of(&crate::utxo::key_of(addr).unwrap()))
    }

    fn class_c(data: &[u8]) -> (u64, String) {
        let mut d = crate::MARKER.to_vec();
        d.extend_from_slice(&[0, 0, 0, 0xc8]);
        d.extend_from_slice(data);
        (0, crate::op_return_script(&d))
    }

    const X: &str = "1111111111111111111111111111111111111111111111111111111111111111";
    const Y: &str = "2222222222222222222222222222222222222222222222222222222222222222";
    const C: u64 = crate::COIN;

    /// Ein Index mit den Inschriften, und was die Inputs ausgeben (Adressen der Signierer, Betraege)
    fn run(owners: &[(&str, &str)], signers: &[(&[u8; 33], &str, u64)], outs: &[(u64, String)], h: u32) -> Idx {
        let mut ix = Idx::default();
        for (t, o) in owners {
            ix.insc.insert(t.to_string(), held(o));
        }
        let pks: Vec<[u8; 33]> = signers.iter().map(|s| *s.0).collect();
        let raw = raw_tx(&pks, outs);
        let tx = crate::utxo::parse_tx(&raw).unwrap();
        let prev: Vec<(String, u64)> = signers.iter().map(|s| (s.1.to_string(), s.2)).collect();
        let mut look = |t: &Txid, _n: u32| prev.get(t[0] as usize - 1).map(|(a, v)| (Some(a.clone()), *v));
        ix.apply(&tx, &crate::msgs::marker(), h, 1, &mut look);
        ix
    }

    #[test]
    fn swap_inscription_for_coins() {
        let ((spk, s), (bpk, b)) = (key(1), key(2));
        let d = swap_data(&Leg::Insc(X.into()), &Leg::Coins(5 * C)).unwrap();
        assert_eq!(parse_swap(&d[6..]), Some((Leg::Insc(X.into()), Leg::Coins(5 * C))));
        // der Verkaeufer bekommt 5 PEP mehr, als er hineinsteckt (1 PEP Input)
        let outs = vec![class_c(&d), pay(&s, 6 * C), pay(&b, 4 * C)];
        let ix = run(&[(X, &s)], &[(&spk, &s, C), (&bpk, &b, 10 * C)], &outs, 1_500_000);
        assert_eq!(ix.insc[X].owner, b);
        // zu wenig: netto nur 4 PEP fuer den Verkaeufer -> nichts bewegt sich
        let outs = vec![class_c(&d), pay(&s, 5 * C), pay(&b, 5 * C)];
        let ix = run(&[(X, &s)], &[(&spk, &s, C), (&bpk, &b, 10 * C)], &outs, 1_500_000);
        assert_eq!(ix.insc[X].owner, s);
    }

    #[test]
    fn swap_refuses_the_wrong_party() {
        let ((spk, s), (bpk, b), (_, other)) = (key(1), key(2), key(3));
        let d = swap_data(&Leg::Insc(X.into()), &Leg::Insc(Y.into())).unwrap();
        let outs = vec![class_c(&d), pay(&s, C)];
        // richtig: beide Inschriften wechseln
        let ix = run(&[(X, &s), (Y, &b)], &[(&spk, &s, C), (&bpk, &b, C)], &outs, 1_500_000);
        assert_eq!((ix.insc[X].owner.as_str(), ix.insc[Y].owner.as_str()), (b.as_str(), s.as_str()));
        // Y gehoert nicht dem Kaeufer: keine Seite bewegt sich
        let ix = run(&[(X, &s), (Y, &other)], &[(&spk, &s, C), (&bpk, &b, C)], &outs, 1_500_000);
        assert_eq!((ix.insc[X].owner.as_str(), ix.insc[Y].owner.as_str()), (s.as_str(), other.as_str()));
        // X gehoert nicht dem Verkaeufer (erster Input)
        let ix = run(&[(X, &other), (Y, &b)], &[(&spk, &s, C), (&bpk, &b, C)], &outs, 1_500_000);
        assert_eq!(ix.insc[X].owner, other);
        assert_eq!(ix.insc[Y].owner, b);
        // nur der Verkaeufer hat signiert: kein Kaeufer
        let ix = run(&[(X, &s), (Y, &b)], &[(&spk, &s, C), (&spk, &s, C)], &outs, 1_500_000);
        assert_eq!(ix.insc[X].owner, s);
    }

    #[test]
    fn bundle_both_ways_and_only_by_its_parties() {
        let ((apk, a), (bpk, b), (opk, other)) = (key(1), key(2), key(3));
        let d = bundle_data(&a, &b, &[Leg::Insc(X.into())], &[Leg::Insc(Y.into()), Leg::Coins(2 * C)]).unwrap();
        let p = parse_bundle(&d[6..]).unwrap();
        assert_eq!((p.a.as_str(), p.b.as_str(), p.give.len(), p.take.len()), (a.as_str(), b.as_str(), 1, 2));
        // Class B, verschleiert mit b (groesster Einsatz), b ist NICHT der erste Input
        let mut outs = crate::msgs::class_b_outputs(&b, &bpk, &d).unwrap();
        outs.push(pay(&a, 3 * C)); // a: 1 PEP hinein, 3 PEP heraus -> netto 2 PEP
        let at = BUNDLES_FROM;
        let ix = run(&[(X, &a), (Y, &b)], &[(&apk, &a, C), (&bpk, &b, 10 * C)], &outs, at);
        assert_eq!((ix.insc[X].owner.as_str(), ix.insc[Y].owner.as_str()), (b.as_str(), a.as_str()));
        // vor dem ersten Buendel-Block nicht gelesen
        let ix = run(&[(X, &a), (Y, &b)], &[(&apk, &a, C), (&bpk, &b, 10 * C)], &outs, at - 1);
        assert_eq!(ix.insc[X].owner, a);
        // ein Dritter hat mit signiert: abgewiesen
        let ix = run(&[(X, &a), (Y, &b)], &[(&apk, &a, C), (&bpk, &b, 10 * C), (&opk, &other, C)], &outs, at);
        assert_eq!(ix.insc[X].owner, a);
        assert_eq!(ix.insc[Y].owner, b);
        // b hat nicht signiert: abgewiesen
        let mut outs2 = crate::msgs::class_b_outputs(&a, &apk, &d).unwrap();
        outs2.push(pay(&a, 3 * C));
        let ix = run(&[(X, &a), (Y, &b)], &[(&apk, &a, C)], &outs2, at);
        assert_eq!(ix.insc[X].owner, a);
        // Coins zu knapp (a bekommt netto 1 statt 2 PEP)
        let mut outs3 = crate::msgs::class_b_outputs(&b, &bpk, &d).unwrap();
        outs3.push(pay(&a, 2 * C));
        let ix = run(&[(X, &a), (Y, &b)], &[(&apk, &a, C), (&bpk, &b, 10 * C)], &outs3, at);
        assert_eq!(ix.insc[Y].owner, b);
    }
}
