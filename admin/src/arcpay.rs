//! Eigene Schreibvorgaenge eines Kontos auf der ARCADE-Chain (Plan Kotia/ARCADE Schritt 7): Nachrichten,
//! Schluessel-Ankuendigungen. Wie claim/senden auf der Heimat: die Box baut die UNSIGNIERTE Transaktion (Coins nur von
//! der ARCADE-Adresse des Kontos = derselbe Schluessel), der Browser signiert (crypto.js signTx), die Box prueft, dass
//! genau das Angebot zurueckkommt, und reicht nur diese Transaktion bei den Teilern der Kette ein (arcwrite.rs
//! broadcast). Die Box hat keine Schluessel und behaelt keine Kopie einer Nachricht.
//!
//! Eine Nutzlast = eine Class-C-Ausgabe ("arcd" + AnyData + Nutzlast, hoechstens 1028 Bytes wie arcade-v1
//! ARCADE_CLASS_C_MAX), Gebuehr je angefangenem kB das Doppelte des Mindestsatzes (wie v1 send_payloads_arc).
//! Damit zwei Nachrichten kurz nacheinander nicht dieselben Coins nehmen: was diese Box gerade eingereicht hat, gilt
//! als verbraucht, und sein Wechselgeld als verfuegbar, bis der Ledger (arcgit.rs) den Block kennt.

use std::sync::{Mutex, OnceLock};

use serde_json::{json, Value};

use crate::{now, App};

const CLASS_C_MAX: usize = 4 + 1024;
const FEE_PER_KB: u64 = 2 * arcade_arc::params::MIN_FEE_PER_KB;
const DUST: u64 = arcade_arc::params::DUST;
/// wie arcade-v1 crates/arcaded/src/claims.rs FEE_PER_KB, DUST
const CLAIM_FEE_PER_KB: u64 = 1_000_000;
const CLAIM_DUST: u64 = 1_000_000;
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

/// Die verfuegbaren Coins eines Skripts auf ARCADE: (txid, vout, Wert)
fn coins(script_hex: &str) -> Vec<(String, u32, u64)> {
    let script = hex::decode(script_hex).unwrap_or_default();
    let mut all = crate::arcgit::coins_of(&script);
    let mut s = sent().lock().unwrap();
    let t = now();
    s.retain(|x| x.at + PENDING_FOR > t);
    for x in s.iter().filter(|x| x.script == script_hex) {
        all.retain(|c| !x.spent.iter().any(|(id, n)| *id == c.0 && *n == c.1));
    }
    for x in s.iter().filter(|x| x.script == script_hex) {
        if let Some(c) = &x.change {
            let spent_later = s.iter().any(|y| y.spent.iter().any(|(id, n)| *id == c.0 && *n == c.1));
            if !spent_later && !all.iter().any(|a| a.0 == c.0 && a.1 == c.1) {
                all.push(c.clone());
            }
        }
    }
    all
}

/// Unsignierte Transaktion von der ARCADE-Adresse des Kontos `account` (jede Form desselben Schluessels) mit einer
/// Class-C-Ausgabe "arcd" + `data` (AnyData-Kopf schon vorn). Als Angebot gemerkt (wie fund(): send_offer sendet es).
pub fn fund(app: &App, account: &str, data: &[u8], label: &str) -> Result<Value, (u16, String)> {
    build(app, account, data, label, FEE_PER_KB, DUST, None)
}

/// Ein @name-Claim auf ARCADE (Plan names-nur-arcade): `data` = AnyData-Kopf + "INSC" 01 03 + Name, ohne "arcd".
/// Gebuehr und Mindestrest wie arcade-v1 claims.rs (0.01 je kB, 0.01).
pub fn fund_claim(app: &App, account: &str, data: &[u8], tag: &str) -> Result<Value, (u16, String)> {
    build(app, account, data, tag, CLAIM_FEE_PER_KB, CLAIM_DUST, Some(tag))
}

/// Die eingereichten, noch nicht im Ledger stehenden Claims dieses Namens (txids), von dieser Box
pub fn pending_claims(tag: &str) -> Vec<String> {
    let t = now();
    sent().lock().unwrap().iter().filter(|x| x.at + PENDING_FOR > t && x.claim.as_deref() == Some(tag)).map(|x| x.txid.clone()).collect()
}

fn build(app: &App, account: &str, data: &[u8], label: &str, fee_per_kb: u64, dust: u64, claim: Option<&str>) -> Result<Value, (u16, String)> {
    if crate::MARKER.len() + data.len() > CLASS_C_MAX {
        return Err((400, format!("too long for one ARCADE transaction ({} bytes, at most {})", data.len(), CLASS_C_MAX - crate::MARKER.len())));
    }
    let h = crate::home::key_hash(account).ok_or((400, "P2PKH addresses only".to_string()))?;
    let arc = crate::home::arc_address(account).ok_or((400, "no ARCADE address".to_string()))?;
    let mine = crate::p2pkh_script(&h);
    let op = hex::encode(crate::arcwrite::op_return(&[crate::MARKER, data].concat()));
    let out_size = 8 + crate::varint(op.len() / 2).len() as u64 + op.len() as u64 / 2;
    let mut list = coins(&mine);
    list.sort_by_key(|c| std::cmp::Reverse(c.2));
    let (mut inputs, mut total, mut fee) = (Vec::new(), 0u64, 0u64);
    for c in &list {
        inputs.push(json!({"txid": c.0, "vout": c.1, "script": mine, "amount": c.2}));
        total += c.2;
        fee = (10 + inputs.len() as u64 * 148 + out_size + 34).div_ceil(1000) * fee_per_kb;
        if total >= fee + dust {
            break;
        }
    }
    if inputs.is_empty() || total < fee + dust {
        let t = |v: u64| format!("{}.{:08}", v / crate::COIN, v % crate::COIN);
        return Err((400, format!("Not enough tARC on {arc} (ARCADE, the same key as your account): about {} tARC needed, {} there.", t((fee + dust).max(fee_per_kb)), t(total))));
    }
    let outputs = vec![json!({"value": 0, "script": op}), json!({"value": total - fee, "script": mine})];
    let tx = json!({"version": 1, "locktime": 0, "inputs": inputs, "outputs": outputs, "fee": fee, "chain": crate::arc::NET, "from": arc, "claim": claim});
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
    let script = tx["outputs"].as_array().and_then(|o| o.last()).and_then(|o| o["script"].as_str()).unwrap_or("").to_string();
    let change = tx["outputs"].as_array().and_then(|o| o.last().map(|c| (o.len() - 1, c["value"].as_u64().unwrap_or(0))))
        .filter(|(_, v)| *v > 0).map(|(n, v)| (txid.clone(), n as u32, v));
    sent().lock().unwrap().push(Sent { at: now(), txid: txid.clone(), claim: tx["claim"].as_str().map(str::to_string), script, spent: got.0, change });
    Ok(txid)
}

#[cfg(test)]
mod tests {
    use super::*;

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
