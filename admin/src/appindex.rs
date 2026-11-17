//! App-Index: die Apps der Arcades, aus der eigenen Pepecoin-Testnet-Chain gelesen (dogecoin-arcade games.py und
//! inscriptions.py: eine App ist eine Inschrift, die eine Seite ist - text/html - und in ihrem JSON-Feld ein
//! Objekt "app" oder "game" mit einem Namen traegt). Eigener Code; dieselben Regeln:
//!
//! - Inschriften kommen in Stuecken (AnyData, meist Class B): "INSC" 01 01 id(8) countdown(2) clen(2) body. Das
//!   Stueck mit dem hoechsten countdown traegt das Manifest (Groesse, sha256, Inhaltstyp, JSON). Je Absender und id
//!   zaehlt jedes countdown einmal. Fertig ist eine Inschrift, wenn alle Stuecke da sind; ihr Inhalt muss dann den
//!   sha256 des Manifests haben, sonst ist sie keine. Name: die txid des Manifest-Stuecks; Ersteller: der Absender.
//! - Eine Karte je Ersteller und Name (ohne Gross/Klein): die neueste ersetzt die aeltere.
//! - Alles auf der Chain sind Worte von irgendwem: Felder werden auf ihre Laenge gekuerzt, Kaputtes faellt weg.
//!
//! Ab ACTIVATION, Block fuer Block, mit Reorg-Erkennung; Stand in <state>/appindex.json. Was davon Nutzer sehen,
//! entscheidet der Betreiber (apps.rs: jede App zuerst AUS).

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::utxo::{batch, internal, read_block, shown, Txid};
use crate::{log, rpc, App, ACTIVATION};
pub use arcrules::apps::*;

const BATCH: u32 = 200;



pub fn inscription(txid: &str) -> Option<Insc> {
    idx().lock().unwrap().insc.get(txid).cloned()
}




fn idx() -> &'static Mutex<Idx> {
    static I: OnceLock<Mutex<Idx>> = OnceLock::new();
    I.get_or_init(Default::default)
}

// ------------------------------------------------------------------ Karten lesen (games.py parse)





/// Die aktuellen Karten: je Ersteller und Name die neueste
pub fn cards() -> Vec<Card> {
    let g = idx().lock().unwrap();
    let mut all = g.cards.clone();
    all.sort_by(|a, b| (b.h, b.pos).cmp(&(a.h, a.pos)));
    let mut seen = std::collections::HashSet::new();
    all.into_iter().filter(|c| seen.insert((c.creator.clone(), c.game["name"].as_str().unwrap_or("").to_lowercase()))).collect()
}

pub fn progress() -> (u32, u64, usize) {
    let g = idx().lock().unwrap();
    (g.height, g.inscriptions, g.pending.len())
}

// ------------------------------------------------------------------ Stuecke zusammensetzen




// ------------------------------------------------------------------ Ablauf


/// Ein Stueck weiterlesen, in `ix`; `path`: dorthin speichern (None beim Neulesen im Hintergrund)
fn step(app: &App, ix: &Mutex<Idx>, path: Option<&PathBuf>, marker: &[u8]) -> Result<bool, String> {
    let cfg = &app.cfg;
    let tip = rpc(cfg, "getblockcount", json!([]))?.as_u64().ok_or("getblockcount")? as u32;
    let height = {
        let mut g = ix.lock().unwrap();
        if g.hash == [0; 32] {
            let h = g.height;
            g.hash = internal(rpc(cfg, "getblockhash", json!([h]))?.as_str().unwrap_or(""))?;
        }
        if tip < g.height {
            let back = tip.saturating_sub(10).max(ACTIVATION as u32);
            g.rewind(back, crate::utxo::hash_at(cfg, back)?)?;
        }
        g.height
    };
    if tip <= height {
        return Ok(false);
    }
    let to = tip.min(height + BATCH);
    let hashes = batch(cfg, "getblockhash", (height + 1..=to).map(|h| json!([h])))?;
    let blocks = batch(cfg, "getblock", hashes.iter().map(|h| json!([h, false])))?;
    let mut g = ix.lock().unwrap();
    if g.height != height {
        return Ok(true);
    }
    let mut look = |t: &Txid, n: u32| prevout(cfg, t, n);
    let before = g.cards.len();
    for (i, b) in blocks.iter().enumerate() {
        let raw = hex::decode(b.as_str().unwrap_or("")).map_err(|e| e.to_string())?;
        let (hash, prev, txs) = read_block(&raw)?;
        let h = height + 1 + i as u32;
        if prev != g.hash {
            log(&format!("App-Index: Reorg bei Block {h}, lese die letzten Bloecke neu"));
            let to = h.saturating_sub(20).max(ACTIVATION as u32);
            g.rewind(to, crate::utxo::hash_at(cfg, to)?)?;
            return Ok(true);
        }
        for (pos, tx) in txs.iter().enumerate() {
            g.apply(tx, marker, h, pos as u32, &mut look);
        }
        g.height = h;
        g.hash = hash;
    }
    if let Some(path) = path {
        if g.cards.len() != before || g.height == tip || g.height % 10_000 < BATCH {
            g.save(path);
        }
    }
    Ok(g.height < tip)
}

/// Der eine Durchlauf (pass.rs): Stand laden; ohne die Hoehen der Stuecke (Fassung vor 5) von vorn
pub fn pass_init(path: &PathBuf) {
    let (loaded, version) = Idx::load(path);
    let ok = version == VERSION && loaded.insc.values().all(|i| i.piece_h.len() == i.pieces.len());
    *idx().lock().unwrap() = if ok { loaded } else {
        log("App-Index: lese im Durchlauf neu (Fassung 5: Hoehe jedes Stuecks)");
        Idx { height: ACTIVATION as u32 - 1, ..Default::default() }
    };
}

/// Der eine Durchlauf (pass.rs): diese Bloecke lesen (die schon gelesenen ueberspringen); true nach einem Reorg
pub fn pass_feed(app: &App, blocks: &[crate::pass::PBlock], path: &PathBuf, marker: &[u8]) -> Result<bool, String> {
    let mut g = idx().lock().unwrap();
    let before = g.cards.len();
    let mut read = false;
    for b in blocks {
        if b.h <= g.height {
            continue;
        }
        if b.h != g.height + 1 {
            return Err(format!("App-Index: Luecke vor Block {}", b.h));
        }
        if g.hash == [0; 32] {
            let h = g.height;
            g.hash = internal(rpc(&app.cfg, "getblockhash", json!([h]))?.as_str().unwrap_or(""))?;
        }
        if b.prev != g.hash {
            log(&format!("App-Index: Reorg bei Block {}, lese die letzten Bloecke neu", b.h));
            let to = b.h.saturating_sub(20).max(ACTIVATION as u32);
            g.rewind(to, crate::utxo::hash_at(&app.cfg, to)?)?;
            return Ok(true);
        }
        for t in &b.txs {
            g.apply(&t.tx, marker, b.h, t.pos, &mut |x: &Txid, n: u32| t.look(x, n));
        }
        g.height = b.h;
        g.hash = b.hash;
        read = true;
    }
    if read && (g.cards.len() != before || blocks.last().is_some_and(|b| b.h == g.height) || g.height % 10_000 < 500) {
        g.save(path);
    }
    Ok(false)
}

pub fn run(app: Arc<App>) {
    let path = app.cfg.state.join("appindex.json");
    let marker = crate::msgs::marker();
    let (loaded, version) = Idx::load(&path);
    *idx().lock().unwrap() = loaded;
    if version != VERSION {
        // alte Fassung: weiter zeigen, waehrend eine neue von vorn gelesen wird; dann tauschen
        log("App-Index: lese neu (Fassung 4: Tausch, Buendel, Uebertragungen)");
        let fresh = Mutex::new(Idx { height: ACTIVATION as u32 - 1, ..Default::default() });
        loop {
            match step(&app, &fresh, None, &marker) {
                Ok(true) => continue,
                Ok(false) => break,
                Err(e) => {
                    log(&format!("App-Index (neu lesen): {e}"));
                    std::thread::sleep(Duration::from_secs(20));
                }
            }
        }
        let fresh = fresh.into_inner().unwrap();
        fresh.save(&path);
        *idx().lock().unwrap() = fresh;
        log("App-Index: neu gelesen, Fassung 4 gilt");
    }
    let mut logged = false;
    loop {
        match step(&app, idx(), Some(&path), &marker) {
            Ok(true) => continue,
            Ok(false) => {
                if !logged {
                    let (h, n, _) = progress();
                    log(&format!("App-Index: bis Block {h} gelesen, {n} Inschriften, {} Apps", cards().len()));
                    logged = true;
                }
                std::thread::sleep(Duration::from_secs(10));
            }
            Err(e) => {
                log(&format!("App-Index: {e}"));
                std::thread::sleep(Duration::from_secs(20));
            }
        }
    }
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




/// Alle Inschriften (fuer die Lese-Schnittstellen r.rs): (txid, Inschrift), neueste zuerst
pub fn all_newest_first() -> Vec<(String, Insc)> {
    let g = idx().lock().unwrap();
    let mut v: Vec<(String, Insc)> = g.insc.iter().map(|(t, i)| (t.clone(), i.clone())).collect();
    v.sort_by(|a, b| b.1.number.cmp(&a.1.number));
    v
}

pub fn by_number(n: u64) -> Option<(String, Insc)> {
    let g = idx().lock().unwrap();
    g.insc.iter().find(|(_, i)| i.number == n).map(|(t, i)| (t.clone(), i.clone()))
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

// ------------------------------------------------------------------ Tausch und Buendel (inscriptions.py Swap, Bundle, Leg)












/// Ausgabe einer frueheren Transaktion (fuer `inputs`): ueber den Knoten
fn prevout(cfg: &crate::Cfg, t: &Txid, n: u32) -> Option<(Option<String>, u64)> {
    let hexs = rpc(cfg, "getrawtransaction", json!([shown(t), 0])).ok()?;
    let raw = hex::decode(hexs.as_str()?).ok()?;
    let tx = crate::utxo::parse_tx(&raw).ok()?;
    let (v, s) = tx.outs.get(n as usize)?;
    Some((out_addr(s), *v))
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

// ------------------------------------------------------------------ Probelauf fuer Tausche (trade.rs)


