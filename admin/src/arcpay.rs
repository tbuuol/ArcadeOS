//! Alle Schreibvorgaenge eines Kontos auf ARCADE, der Heimat (Plan arcade-heimat Schritt 2): Zahlungen an @name oder
//! Adresse, Uebertragungen von Inschriften, @name-Claims, Nachrichten, Schluessel-Ankuendigungen. Die Box baut die
//! UNSIGNIERTE Transaktion (Coins nur von der ARCADE-Adresse des Kontos), der Browser signiert (crypto.js signTx), die
//! Box prueft, dass genau das Angebot zurueckkommt, und reicht nur diese Transaktion beim eigenen Knoten ein
//! (arcwrite.rs broadcast). Die Box hat keine Schluessel und behaelt keine Kopie einer Nachricht.
//!
//! Alles wie arcade-v1 (Stand 2026-11-30) auf ARCADE baut (arcade-wallet tx.rs plan_spend/plan_send/build_claim,
//! arcaded msgsvc.rs send_payloads_arc, walletsvc.rs, claims.rs fees_of): Gebuehr das Doppelte des Mindestsatzes je kB
//! ANTEILIG (fee_for_size: ARCADE zaehlt nicht je angefangenem kB), Groesse geschaetzt wie estimate_size
//! (10 + 148 je Eingabe + 9 + Skript je Ausgabe, Wechselgeld mit 25 Bytes mitgezaehlt), Mindestrest arcade_arc DUST.
//! Eine Nutzlast wie v1 arcade_outputs: Class C ("arcd" + AnyData + Nutzlast), wenn das hoechstens ARCADE_CLASS_C_MAX
//! = 1028 Bytes sind, sonst Class B (Marker + 1-aus-3-Multisig mit dem Schluessel des Kontos, je 0.01, bis 255*30).
//! Ein @name-Claim wie build_claim: hoechstens 80 Bytes, Wechselgeld immer (Eingaben - Gebuehr).
//! Damit zwei Sendungen kurz nacheinander nicht dieselben Coins nehmen: was diese Box gerade eingereicht hat, gilt
//! als verbraucht, und sein Wechselgeld als verfuegbar (unbestaetigt), bis der Ledger (arcgit.rs) den Block kennt.

use std::sync::{Mutex, OnceLock};

use serde_json::{json, Value};

use crate::{now, App};

/// v1 tx.rs ARCADE_CLASS_C_MAX
const CLASS_C_MAX: usize = 4 + 1024;
/// v1 build_claim: ein Claim ist immer Class C bis 80 Bytes
const CLAIM_MAX: usize = 80;
/// v1 auf ARCADE: 2 * MIN_FEE_PER_KB je kB anteilig, DUST
const FEE_PER_KB: u64 = 2 * arcade_arc::params::MIN_FEE_PER_KB;
const DUST: u64 = arcade_arc::params::DUST;
/// so lange gelten eingereichte Transaktionen als unterwegs (danach zaehlt nur der Ledger)
const PENDING_FOR: u64 = 3 * 3600;

/// Eingereicht, noch nicht sicher im Ledger: (wann, txid, @name eines Claims, Skript, verbrauchte Coins, Wechselgeld)
struct Sent {
    at: u64,
    txid: String,
    claim: Option<String>,
    script: String,
    spent: Vec<(String, u32)>,
    change: Option<(String, u32, u64)>,
}

fn sent() -> &'static Mutex<Vec<Sent>> {
    static S: OnceLock<Mutex<Vec<Sent>>> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// Die verfuegbaren Coins eines Skripts auf ARCADE zum Ausgeben: (txid, vout, Wert) - wie v1 plan_spend nur bestaetigte
/// Coins und das eigene Wechselgeld, nicht fremde unbestaetigte Eingaenge
fn coins(script_hex: &str) -> Vec<(String, u32, u64)> {
    coins_of(script_hex, false).into_iter().map(|c| (c.0, c.1, c.2)).collect()
}

/// Was der eigene ARCADE-Knoten im Mempool hat: txid -> (verbrauchte Ausgaben, Ausgaben (Wert, Skript hex)); hoechstens
/// alle 5 s neu gefragt, jede Transaktion nur einmal geholt
type MpTx = (Vec<(String, u32)>, Vec<(u64, String)>);
fn mempool() -> std::collections::HashMap<String, MpTx> {
    static M: OnceLock<Mutex<(u64, std::collections::HashMap<String, MpTx>)>> = OnceLock::new();
    let m = M.get_or_init(Default::default);
    let mut g = m.lock().unwrap();
    if g.0 + 5 > now() {
        return g.1.clone();
    }
    g.0 = now();
    let Ok(ids) = crate::arc::call(&[("getrawmempool".to_string(), json!([]))]) else { return g.1.clone() };
    let ids: Vec<String> = ids[0]["r"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_string)).collect();
    g.1.retain(|k, _| ids.contains(k));
    let new: Vec<String> = ids.into_iter().filter(|t| !g.1.contains_key(t)).take(500).collect();
    if !new.is_empty() {
        let calls: Vec<(String, Value)> = new.iter().map(|t| ("getrawtransaction".to_string(), json!([t]))).collect();
        if let Ok(answers) = crate::arc::call(&calls) {
            for (t, a) in new.iter().zip(answers) {
                let Some(raw) = a["r"].as_str().and_then(|h| hex::decode(h).ok()) else { continue };
                let Ok(tx) = arcade_chain::Tx::parse_with(&raw, &crate::arc::params().format) else { continue };
                g.1.insert(t.clone(), (tx.inputs.iter().map(|i| (i.prevout.txid.to_hex(), i.prevout.vout)).collect(),
                    tx.outputs.iter().map(|o| (o.value, hex::encode(&o.script_pubkey))).collect()));
            }
        }
    }
    g.1.clone()
}

/// Die Coins eines Kontos auf ARCADE zum Anzeigen: (txid, vout, Wert, im Ledger = bestaetigt). Aus dem eigenen Ledger,
/// ohne das, was im Mempool schon ausgegeben wird, plus das Wechselgeld eigener Sendungen und eingehende Coins aus dem
/// Mempool (unbestaetigt) - so ist die Liste live, nicht erst mit dem naechsten Block.
pub fn account_coins(script_hex: &str) -> Vec<(String, u32, u64, bool)> {
    coins_of(script_hex, true)
}

/// Gilt gemerktes Wechselgeld noch? Nur solange seine Transaktion wartet (oder der Ledger ihren Block noch nicht gelesen
/// hat). Steht sie im Ledger, zaehlt allein der: dasselbe Konto kann das Wechselgeld ueber eine andere Arcade ausgegeben
/// haben (2026-12-09, Swap: "missing_coin"). Kennt der Knoten sie nicht mehr, gibt es das Wechselgeld nicht.
/// `a` = Antwort von gettxheight ({"r": ...} / {"e": ...}), None = kein Knoten.
fn change_counts(a: Option<&Value>, ledger: Option<u32>) -> bool {
    match a.and_then(|a| a.get("r")) {
        None => true,
        Some(r) if r.is_null() => false,
        Some(r) => r["height"].as_u64().is_none_or(|h| ledger.is_none_or(|l| h > u64::from(l))),
    }
}

/// Die Transaktionen eigener Sendungen, deren Wechselgeld nicht mehr gilt (change_counts)
fn stale_change(script_hex: &str) -> Vec<String> {
    let ids: Vec<String> = sent().lock().unwrap().iter().filter(|x| x.script == script_hex && x.change.is_some()).map(|x| x.txid.clone()).collect();
    if ids.is_empty() {
        return ids;
    }
    // erst der Stand des Ledgers, dann der Knoten: coins_of liest den Ledger danach, er ist also mindestens so weit
    let ledger = crate::arcgit::height();
    let calls: Vec<(String, Value)> = ids.iter().map(|t| ("gettxheight".to_string(), json!([t]))).collect();
    let answers = crate::arc::call(&calls).unwrap_or_default();
    ids.into_iter().enumerate().filter(|(i, _)| !change_counts(answers.get(*i), ledger)).map(|(_, t)| t).collect()
}

fn coins_of(script_hex: &str, incoming: bool) -> Vec<(String, u32, u64, bool)> {
    let stale = stale_change(script_hex);
    let script = hex::decode(script_hex).unwrap_or_default();
    let mut all: Vec<(String, u32, u64, bool)> = crate::arcgit::coins_of(&script).into_iter().map(|c| (c.0, c.1, c.2, true)).collect();
    let mut s = sent().lock().unwrap();
    let t = now();
    s.retain(|x| x.at + PENDING_FOR > t);
    for x in s.iter().filter(|x| x.script == script_hex) {
        all.retain(|c| !x.spent.iter().any(|(id, n)| *id == c.0 && *n == c.1));
    }
    for x in s.iter().filter(|x| x.script == script_hex) {
        if let Some(c) = x.change.as_ref().filter(|_| !stale.contains(&x.txid)) {
            let spent_later = s.iter().any(|y| y.spent.iter().any(|(id, n)| *id == c.0 && *n == c.1));
            if !spent_later && !all.iter().any(|a| a.0 == c.0 && a.1 == c.1) {
                all.push((c.0.clone(), c.1, c.2, false));
            }
        }
    }
    drop(s);
    // der Mempool des eigenen Knotens: was dort ausgegeben wird, ist weg; was dort an dieses Skript geht, kommt dazu
    let mp = mempool();
    all.retain(|c| !mp.values().any(|(ins, _)| ins.iter().any(|(id, n)| *id == c.0 && *n == c.1)));
    if incoming {
        for (txid, (_, outs)) in &mp {
            for (n, (v, sc)) in outs.iter().enumerate() {
                let spent = mp.values().any(|(ins, _)| ins.iter().any(|(id, k)| id == txid && *k == n as u32));
                if sc == script_hex && !spent && !all.iter().any(|a| a.0 == *txid && a.1 == n as u32) {
                    all.push((txid.clone(), n as u32, *v, false));
                }
            }
        }
    }
    all
}

/// Unsignierte Transaktion von der ARCADE-Adresse des Kontos `account` (jede Form desselben Schluessels) mit einer
/// Class-C-Ausgabe "arcd" + `data` (AnyData-Kopf schon vorn). Als Angebot gemerkt (wie fund(): send_offer sendet es).
pub fn fund(app: &App, account: &str, data: &[u8], label: &str) -> Result<Value, (u16, String)> {
    fund_with(app, account, data, None, label)
}

/// Wie `fund`, aber wie v1 arcade_outputs: passt "arcd" + `data` nicht in ARCADE_CLASS_C_MAX, wird es Class B mit
/// `pubkey` (komprimiert, der Schluessel der Konto-Adresse) als erstem Multisig-Schluessel.
pub fn fund_with(app: &App, account: &str, data: &[u8], pubkey: Option<&[u8]>, label: &str) -> Result<Value, (u16, String)> {
    build(app, account, payload_outputs(account, data, pubkey)?, label, None)
}

/// Die Ausgaben einer Nutzlast: Class C, wenn sie passt, sonst (mit Schluessel) Class B
fn payload_outputs(account: &str, data: &[u8], pubkey: Option<&[u8]>) -> Result<Vec<(u64, String)>, (u16, String)> {
    let Some(pk) = pubkey.filter(|_| crate::MARKER.len() + data.len() > CLASS_C_MAX) else {
        return Ok(vec![(0, data_output(data, CLASS_C_MAX)?)]);
    };
    let h = crate::home::key_hash(account).ok_or((400, "P2PKH addresses only".to_string()))?;
    if pk.len() != 33 || crate::hash160(pk) != h {
        return Err((400, "the public key does not belong to this account".into()));
    }
    let from = crate::home::arc_address(account).ok_or((400, "no ARCADE address".to_string()))?;
    crate::msgs::class_b_payload(&from, pk, data).map_err(|e| (400, e))
}

/// Unsignierte Transaktion von der ARCADE-Adresse des Kontos mit diesen Ausgaben (Wert, Skript hex): eine Zahlung, eine
/// Uebertragung einer Inschrift (v1 walletsvc: Datenausgabe, dann DUST an den Empfaenger, Wechselgeld zuletzt).
pub fn fund_outputs(app: &App, account: &str, outs: Vec<(u64, String)>, label: &str) -> Result<Value, (u16, String)> {
    build(app, account, outs, label, None)
}

/// Die Class-C-Ausgabe "arcd" + `data`, hoechstens `max` Bytes
fn data_output(data: &[u8], max: usize) -> Result<String, (u16, String)> {
    if crate::MARKER.len() + data.len() > max {
        return Err((400, format!("too long for one ARCADE transaction ({} bytes, at most {})", data.len(), max - crate::MARKER.len())));
    }
    Ok(hex::encode(crate::arcwrite::op_return(&[crate::MARKER, data].concat())))
}

/// Ein @name-Claim auf ARCADE (Plan names-nur-arcade): `data` = AnyData-Kopf + "INSC" 01 03 + Name, ohne "arcd".
/// Wie v1 build_claim mit den ARCADE-Saetzen aus claims.rs fees_of (ARCADE ist in v1 nicht node.params).
pub fn fund_claim(app: &App, account: &str, data: &[u8], tag: &str) -> Result<Value, (u16, String)> {
    build(app, account, vec![(0, data_output(data, CLAIM_MAX)?)], tag, Some(tag))
}

/// v1 tx.rs estimate_size + fee_for_size (ARCADE: anteilig); `lens` = Skriptlaengen aller Ausgaben samt Wechselgeld
fn fee_for(n_in: usize, lens: &[usize]) -> u64 {
    let size = 10 + 148 * n_in + lens.iter().map(|l| 9 + l).sum::<usize>();
    (size as u64 * FEE_PER_KB).div_ceil(1000)
}

/// Die eingereichten, noch nicht im Ledger stehenden Claims dieses Namens (txids), von dieser Box
pub fn pending_claims(tag: &str) -> Vec<String> {
    let t = now();
    sent().lock().unwrap().iter().filter(|x| x.at + PENDING_FOR > t && x.claim.as_deref() == Some(tag)).map(|x| x.txid.clone()).collect()
}

/// Coins nur von der ARCADE-Adresse des Kontos (groesste zuerst), bis Ausgaben + Gebuehr + Mindestrest gedeckt sind;
/// der Rest geht zurueck, wenn er nicht unter dem Mindestrest liegt (sonst wird er Gebuehr) - v1 plan_spend. Ein
/// Claim (v1 build_claim) braucht Gebuehr + Mindestrest und gibt den Rest immer zurueck. Welche Ausgabe das
/// Wechselgeld ist, steht im Angebot ("change"), damit send() es als verfuegbar merkt.
fn build(app: &App, account: &str, outs: Vec<(u64, String)>, label: &str, claim: Option<&str>) -> Result<Value, (u16, String)> {
    let h = crate::home::key_hash(account).ok_or((400, "P2PKH addresses only".to_string()))?;
    let arc = crate::home::arc_address(account).ok_or((400, "no ARCADE address".to_string()))?;
    let mine = crate::p2pkh_script(&h);
    let need: u64 = outs.iter().map(|o| o.0).sum();
    let lens: Vec<usize> = outs.iter().map(|o| o.1.len() / 2).chain(std::iter::once(25)).collect();
    let mut list = coins(&mine);
    list.sort_by_key(|c| std::cmp::Reverse(c.2));
    let (mut inputs, mut total) = (Vec::new(), 0u64);
    for c in &list {
        inputs.push(json!({"txid": c.0, "vout": c.1, "script": mine, "amount": c.2}));
        total += c.2;
        if total >= need + fee_for(inputs.len(), &lens) + DUST {
            break;
        }
    }
    let fee = fee_for(inputs.len().max(1), &lens);
    // v1: ein Claim braucht Gebuehr + Mindestrest, alles andere Ausgaben + Gebuehr
    let short = if claim.is_some() { total < fee + DUST } else { total < need + fee };
    if inputs.is_empty() || short {
        let t = |v: u64| format!("{}.{:08}", v / crate::COIN, v % crate::COIN);
        return Err((400, format!("Not enough tARC on {arc}: about {} tARC needed, {} there.", t(need + fee + DUST), t(total))));
    }
    let mut outputs: Vec<Value> = outs.iter().map(|(v, s)| json!({"value": v, "script": s})).collect();
    let rest = total - need - fee;
    let change = (claim.is_some() || rest >= DUST).then(|| {
        outputs.push(json!({"value": rest, "script": mine}));
        outputs.len() - 1
    });
    let fee = total - outputs.iter().map(|o| o["value"].as_u64().unwrap_or(0)).sum::<u64>();
    let tx = json!({"version": 1, "locktime": 0, "inputs": inputs, "outputs": outputs, "fee": fee, "chain": crate::arc::NET, "from": arc, "claim": claim, "change": change});
    let mut id = [0u8; 8];
    getrandom::getrandom(&mut id).ok();
    let id = hex::encode(id);
    let mut offers = app.offers.lock().unwrap();
    if offers.len() > 200 {
        offers.clear();
    }
    offers.insert(id.clone(), (label.to_string(), tx.clone(), account.to_string()));
    Ok(json!({"offer": id, "tx": tx, "chain": crate::arc::NET}))
}

/// Ein Angebot auf ARCADE senden (aus send_offer): genau das Angebot, dann bei den Teilern einreichen
pub fn send(tx: &Value, hexs: &str) -> Result<String, (u16, String)> {
    let raw = hex::decode(hexs.trim()).map_err(|_| (400, "transaction unreadable: not hex".to_string()))?;
    let t = arcade_chain::Tx::parse_with(&raw, &crate::arc::params().format).map_err(|_| (400, "transaction unreadable".to_string()))?;
    if t.raw.len() != raw.len() || t.version != 1 || t.lock_time != 0 {
        return Err((400, "That is not the offered transaction - nothing sent.".into()));
    }
    let got = (t.inputs.iter().map(|i| (i.prevout.txid.to_hex(), i.prevout.vout)).collect::<Vec<_>>(),
        t.outputs.iter().map(|o| (o.value, hex::encode(&o.script_pubkey))).collect::<Vec<_>>(), t.time);
    if !crate::is_offered(tx, &got) {
        return Err((400, "That is not the offered transaction - nothing sent.".into()));
    }
    let txid = crate::arcwrite::broadcast(hexs.trim()).map_err(|e| (502, format!("the ARCADE chain refused it: {e}")))?;
    let txid = if txid.is_empty() { t.txid.to_hex() } else { txid };
    // die Coins des Kontos: sein P2PKH-Skript (die Eingaben); das Wechselgeld steht im Angebot
    let script = tx["inputs"][0]["script"].as_str().unwrap_or("").to_string();
    let change = tx["change"].as_u64().and_then(|n| tx["outputs"][n as usize]["value"].as_u64().map(|v| (txid.clone(), n as u32, v))).filter(|c| c.2 > 0);
    sent().lock().unwrap().push(Sent { at: now(), txid: txid.clone(), claim: tx["claim"].as_str().map(str::to_string), script, spent: got.0, change });
    Ok(txid)
}

/// Die Hoehen dieser Transaktionen beim eigenen ARCADE-Knoten (gettxheight): txid -> Some(Hoehe) im Block, None
/// wartend; unbekannte fehlen. Ohne Knoten: leer.
pub fn tx_heights(txids: &[String]) -> std::collections::HashMap<String, Option<u64>> {
    let calls: Vec<(String, Value)> = txids.iter().map(|t| ("gettxheight".to_string(), json!([t]))).collect();
    let Ok(answers) = crate::arc::call(&calls) else { return Default::default() };
    txids.iter().zip(answers).filter_map(|(t, a)| {
        let r = a.get("r")?;
        (!r.is_null()).then(|| (t.clone(), r["height"].as_u64()))
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// v1 arcade_outputs: bis 1028 Bytes Class C, darueber Class B - Marker und Datenschluessel genau wie v1
    /// (arcl/extract.rs = v1 extract.rs class_b_marker/class_b_keys), je 0.01, eigener Schluessel zuerst
    #[test]
    fn class_b_like_v1_above_class_c_max() {
        let sk = k256::SecretKey::from_slice(&[5u8; 32]).unwrap();
        let pk = k256::elliptic_curve::sec1::ToEncodedPoint::to_encoded_point(&sk.public_key(), true).as_bytes().to_vec();
        let account = crate::home::address(&crate::hash160(&pk));
        let small = crate::msgs::anydata_bytes(&vec![1u8; 1024 - 4]);
        let outs = payload_outputs(&account, &small, Some(&pk)).unwrap();
        assert_eq!(outs.len(), 1);
        assert!(outs[0].1.starts_with("6a"));
        let big = crate::msgs::anydata_bytes(&(0..3000u32).map(|i| (i * 7) as u8).collect::<Vec<_>>());
        assert!(payload_outputs(&account, &big, None).is_err(), "ohne Schluessel kein Class B");
        assert!(payload_outputs(&account, &big, Some(&[2u8; 33])).is_err(), "fremder Schluessel");
        let outs = payload_outputs(&account, &big, Some(&pk)).unwrap();
        let keys = crate::arcl::extract::class_b_keys(&big, &account);
        assert_eq!(outs.len(), 1 + keys.len().div_ceil(2));
        assert!(outs.iter().all(|o| o.0 == 1_000_000));
        let m = crate::home::decode(&crate::arcl::extract::class_b_marker(crate::arc::params())).unwrap().1;
        assert_eq!(outs[0].1, format!("76a914{}88ac", hex::encode(m)));
        let mut i = 0;
        for o in &outs[1..] {
            let s = hex::decode(&o.1).unwrap();
            assert_eq!(&s[..2], &[0x51, 33]);
            assert_eq!(&s[2..35], &pk[..]);
            let n = (s.len() - 35 - 2) / 34;
            assert_eq!(s[s.len() - 2], 0x51 + n as u8);
            assert_eq!(*s.last().unwrap(), 0xae);
            for j in 0..n {
                let k = &s[35 + 34 * j + 1..35 + 34 * j + 34];
                assert_eq!(&k[..32], &keys[i][..32], "Datenschluessel {i} wie v1");
                assert!(k256::PublicKey::from_sec1_bytes(k).is_ok());
                i += 1;
            }
        }
        assert_eq!(i, keys.len());
        let too_big = crate::msgs::anydata_bytes(&vec![0u8; 255 * 30]);
        assert!(payload_outputs(&account, &too_big, Some(&pk)).is_err());
    }

    #[test]
    fn fees_like_v1_on_arcade() {
        // v1 estimate_size(1, [25, 25]) = 10 + 148 + 34 + 34 = 226 Bytes, fee_for_size anteilig bei 0.002 je kB
        assert_eq!(fee_for(1, &[25, 25]), 226 * 200);
        assert_eq!(fee_for(2, &[40, 25]), (10 + 296 + 49 + 34) * 200);
        assert_eq!(FEE_PER_KB, 200_000);
        assert_eq!(DUST, 100_000);
        assert_eq!(crate::home::home().fee_per_kb, FEE_PER_KB);
        assert_eq!(crate::home::home().dust, DUST);
    }

    #[test]
    fn change_counts_only_until_the_ledger_has_it() {
        let at = |h: Value| json!({"r": {"height": h}});
        assert!(change_counts(None, Some(100)), "no node: as before");
        assert!(change_counts(Some(&json!({"e": [-1, "x"]})), Some(100)));
        assert!(change_counts(Some(&at(Value::Null)), Some(100)), "waiting");
        assert!(change_counts(Some(&at(json!(101))), Some(100)), "in a block the ledger has not read");
        assert!(!change_counts(Some(&at(json!(100))), Some(100)), "the ledger knows it: only the ledger counts");
        assert!(!change_counts(Some(&json!({"r": null})), Some(100)), "the node no longer knows it");
    }

    #[test]
    fn sent_coins_are_taken_and_change_offered_until_the_ledger_knows() {
        let s = "76a914".to_string() + &"07".repeat(20) + "88ac";
        sent().lock().unwrap().push(Sent { at: now(), txid: "t1".into(), claim: None, script: s.clone(), spent: vec![("aa".repeat(32), 0)], change: Some(("bb".repeat(32), 1, 5000)) });
        let c = coins(&s);
        assert_eq!(c, vec![("bb".repeat(32), 1, 5000)]);
        // das Wechselgeld weiter ausgegeben: nicht mehr da, das neue Wechselgeld schon
        sent().lock().unwrap().push(Sent { at: now(), txid: "t2".into(), claim: Some("bob".into()), script: s.clone(), spent: vec![("bb".repeat(32), 1)], change: Some(("cc".repeat(32), 1, 4000)) });
        assert_eq!(coins(&s), vec![("cc".repeat(32), 1, 4000)]);
        assert_eq!(pending_claims("bob"), vec!["t2".to_string()]);
        assert!(pending_claims("alice").is_empty());
    }
}
