//! Atomic Swaps mit HTLC und Secret (Plan /state/log/swap-plan-2026-12-08.md, v3; Nutzer 2026-12-08).
//!
//! Ablauf: A (Maker) stellt ein Angebot auf ARCADE ("SWAP" 01 01). B (Taker) nimmt an, nachdem eine Push-Probe A
//! erreicht hat: B erzeugt das Secret S (H = SHA256(S)), sperrt m Coins y im HTLC_B (Empfaenger A, Refund B, lange
//! Frist T_B = 2d + 2 h) und schreibt die Zustimmung ("SWAP" 01 02) mit der Sperre. A sperrt dann n Coins x im HTLC_A
//! (Empfaenger B, Refund A, kurze Frist T_A = d) und signiert vorab sein Abholen von HTLC_B (ohne S) und seinen Refund.
//! B holt HTLC_A mit S ab; die Box liest S und sendet A's vorab signiertes Abholen. Refunds sendet die Box nach Ablauf.
//! Wer zuerst sperrt, haelt das Secret - sonst koennte der Secret-Halter abholen, ohne selbst zu sperren.
//!
//! Die Box haelt nie einen Schluessel: sie baut Transaktionen, der Browser signiert (SIGHASH_ALL ueber Ausgaben), die
//! Box prueft jede Signatur und setzt nur das Secret ein. Ketten: tARC, tLTC, tBTC, seit 2026-12-09 auch echte Coins:
//! Kotia (eigener Knoten) und Pepecoin (geliehen) - dort liest chainwatch.rs die Bloecke selbst. Nur Spieler derselben Arcade, hoechstens ein offenes Angebot je Maker.
//!
//! HTLC (alle Ketten gleich): IF SIZE 32 EQUALVERIFY SHA256 <H> EQUALVERIFY <Empfaenger> ELSE <T> CLTV DROP <Refund>
//! ENDIF CHECKSIG. ARCADE, Pepecoin und Kotia als P2SH (kein SegWit), tLTC/tBTC als P2WSH. T ist eine Blockhoehe
//! (ARCADE kennt nur Hoehen-Sperren).

use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use crate::App;

// ------------------------------------------------------------------ Ketten, Fristen

pub struct Ch {
    pub id: u8,
    pub net: &'static str,
    /// Sekunden je Block (Ziel)
    pub spacing: u64,
    /// Bestaetigungen, bevor die Gegenseite handeln darf
    pub confs: u64,
}

pub const CHAINS: [Ch; 5] = [
    Ch { id: 1, net: "arctest", spacing: 150, confs: 3 },
    Ch { id: 2, net: "ltctest", spacing: 150, confs: 3 },
    Ch { id: 3, net: "btctest", spacing: 600, confs: 2 },
    // echte Coins: mehr Bestaetigungen. Kotia: 140 s gemessen (letzte 5000 Bloecke, 2026-12-09)
    Ch { id: 4, net: "main", spacing: 60, confs: 10 },
    Ch { id: 5, net: "kot", spacing: 140, confs: 10 },
];

pub fn ch(net: &str) -> Option<&'static Ch> {
    CHAINS.iter().find(|c| c.net == net)
}

pub fn ch_id(id: u8) -> Option<&'static Ch> {
    CHAINS.iter().find(|c| c.id == id)
}

/// Mindestfrist d_min des Makers und Frist d des Takers (Stunden)
pub const D_MIN: u16 = 2;
pub const D_MAX: u16 = 48;
/// ein Angebot gilt hoechstens 7 Tage (in ARCADE-Bloecken mit Aufschlag)
pub const VALID_MAX_BLOCKS: u32 = (7 * 86_400 / 150) + 100;
/// A muss so bald nach der Annahme sperren
pub const LOCK_A_WITHIN: u64 = 2 * 3600;
/// erreichbar: letztes Lebenszeichen hoechstens so alt (Nutzer: 3 h)
pub const REACH: u64 = 3 * 3600;
/// "online jetzt": Tab hat sich so kurz vorher gemeldet
pub const ONLINE: u64 = 90;
/// B darf nur abholen, wenn bis T_A noch so viel Zeit ist
pub const REDEEM_MARGIN: u64 = 3600;

/// Bloecke fuer `secs` Sekunden, mit 25 % Aufschlag
pub fn blocks_for(c: &Ch, secs: u64) -> u64 {
    (secs * 5 / 4).div_ceil(c.spacing)
}
pub fn t_b_secs(d: u16) -> u64 {
    (2 * d as u64 + 2) * 3600
}
pub fn t_a_secs(d: u16) -> u64 {
    d as u64 * 3600
}
/// Abstand zwischen dem Ende von T_A und T_B: max(4 h, d/2)
pub fn margin(d: u16) -> u64 {
    (4 * 3600).max(d as u64 * 1800)
}
/// Darf A sperren? Bis T_B muss mindestens die Dauer von T_A plus Abstand bleiben.
pub fn a_may_lock(cy: &Ch, cx: &Ch, t_b: u64, height_y: u64, d: u16) -> bool {
    let rem = t_b.saturating_sub(height_y) * cy.spacing;
    rem >= blocks_for(cx, t_a_secs(d)) * cx.spacing + margin(d)
}

// ------------------------------------------------------------------ Skript, Adressen

fn push(s: &mut Vec<u8>, d: &[u8]) {
    match d.len() {
        0 => s.push(0),
        1..=75 => {
            s.push(d.len() as u8);
            s.extend_from_slice(d);
        }
        76..=255 => {
            s.extend_from_slice(&[0x4c, d.len() as u8]);
            s.extend_from_slice(d);
        }
        _ => {
            s.push(0x4d);
            s.extend_from_slice(&(d.len() as u16).to_le_bytes());
            s.extend_from_slice(d);
        }
    }
}

fn scriptnum(n: u32) -> Vec<u8> {
    let mut v = Vec::new();
    let mut x = n as u64;
    while x > 0 {
        v.push((x & 0xff) as u8);
        x >>= 8;
    }
    if v.last().is_some_and(|b| b & 0x80 != 0) {
        v.push(0);
    }
    v
}

/// Das HTLC-Skript
pub fn htlc_script(h: &[u8; 32], recv: &[u8], refund: &[u8], lock: u32) -> Vec<u8> {
    let mut s = vec![0x63, 0x82, 0x01, 0x20, 0x88, 0xa8];
    push(&mut s, h);
    s.push(0x88);
    push(&mut s, recv);
    s.push(0x67);
    if (1..=16).contains(&lock) {
        s.push(0x50 + lock as u8);
    } else {
        push(&mut s, &scriptnum(lock));
    }
    s.extend_from_slice(&[0xb1, 0x75]);
    push(&mut s, refund);
    s.extend_from_slice(&[0x68, 0xac]);
    s
}

pub fn segwit(net: &str) -> bool {
    matches!(net, "ltctest" | "btctest")
}

/// Echte Coins (kein Testnet)
pub fn real(net: &str) -> bool {
    matches!(net, "main" | "kot")
}

/// Kotia: jede Transaktion traegt eine Zeit, auch im Signatur-Hash
fn timed(net: &str) -> bool {
    crate::wallets::params(net).is_some_and(|p| p.format.tx_time)
}

/// Ist die Kette hier offen? Geliehene nur, solange der Betreiber sie leiht
fn open(net: &str) -> bool {
    net == crate::arc::NET || crate::wallets::own_port(net).is_some() || crate::wallets::borrow_on(net)
}

/// Das Ausgabe-Skript eines HTLC: P2SH (ARCADE) bzw. P2WSH
pub fn out_script(net: &str, script: &[u8]) -> Vec<u8> {
    if segwit(net) {
        [vec![0x00, 0x20], crate::sha256(script).to_vec()].concat()
    } else {
        [vec![0xa9, 0x14], crate::hash160(script).to_vec(), vec![0x87]].concat()
    }
}

const BECH: &[u8] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";

pub fn bech32_encode(hrp: &str, ver: u8, prog: &[u8]) -> String {
    let mut d = vec![ver];
    let (mut acc, mut bits) = (0u32, 0u32);
    for b in prog {
        acc = ((acc << 8) | *b as u32) & 0xffff;
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            d.push(((acc >> bits) & 31) as u8);
        }
    }
    if bits > 0 {
        d.push(((acc << (5 - bits)) & 31) as u8);
    }
    let mut v: Vec<u8> = hrp.bytes().map(|c| c >> 5).collect();
    v.push(0);
    v.extend(hrp.bytes().map(|c| c & 31));
    v.extend(&d);
    v.extend([0u8; 6]);
    let pm = crate::wallets::polymod(&v) ^ if ver == 0 { 1 } else { 0x2bc8_30a3 };
    for i in 0..6 {
        d.push(((pm >> (5 * (5 - i))) & 31) as u8);
    }
    format!("{hrp}1{}", d.iter().map(|x| BECH[*x as usize] as char).collect::<String>())
}

/// Die Adresse eines HTLC auf der Kette
pub fn htlc_address(net: &str, script: &[u8]) -> Option<String> {
    let p = crate::wallets::params(net)?;
    if segwit(net) {
        Some(bech32_encode(p.bech32_hrp?, 0, &crate::sha256(script)))
    } else {
        Some(crate::b58check(p.p2sh_version, &crate::hash160(script)))
    }
}

// ------------------------------------------------------------------ Nutzlast auf ARCADE: "SWAP" 01 op ...

pub const MAGIC: &[u8] = b"SWAP";
const VER: u8 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rec {
    /// A: gibt n von x, bekommt m von y; Mindestfrist dmin (h); Schluessel; gilt bis ARCADE-Hoehe exp
    Offer { x: u8, n: u64, y: u8, m: u64, dmin: u16, pubk: [u8; 33], exp: u32 },
    /// B: nimmt an; H, Frist d, Schluessel, die Sperre auf y (txid, vout, Hoehe T_B)
    Take { offer: [u8; 32], h: [u8; 32], d: u16, pubk: [u8; 33], lock: [u8; 32], vout: u32, t: u32 },
    /// A zieht zurueck (nur offen)
    Cancel { offer: [u8; 32] },
}

pub fn encode(r: &Rec) -> Vec<u8> {
    let mut v = MAGIC.to_vec();
    v.push(VER);
    match r {
        Rec::Offer { x, n, y, m, dmin, pubk, exp } => {
            v.push(1);
            v.push(*x);
            v.extend_from_slice(&n.to_be_bytes());
            v.push(*y);
            v.extend_from_slice(&m.to_be_bytes());
            v.extend_from_slice(&dmin.to_be_bytes());
            v.extend_from_slice(pubk);
            v.extend_from_slice(&exp.to_be_bytes());
        }
        Rec::Take { offer, h, d, pubk, lock, vout, t } => {
            v.push(2);
            v.extend_from_slice(offer);
            v.extend_from_slice(h);
            v.extend_from_slice(&d.to_be_bytes());
            v.extend_from_slice(pubk);
            v.extend_from_slice(lock);
            v.extend_from_slice(&vout.to_be_bytes());
            v.extend_from_slice(&t.to_be_bytes());
        }
        Rec::Cancel { offer } => {
            v.push(3);
            v.extend_from_slice(offer);
        }
    }
    v
}

pub fn parse(d: &[u8]) -> Option<Rec> {
    if d.len() < 6 || &d[..4] != MAGIC || d[4] != VER {
        return None;
    }
    let b = &d[6..];
    let a32 = |at: usize| -> Option<[u8; 32]> { b.get(at..at + 32)?.try_into().ok() };
    let a33 = |at: usize| -> Option<[u8; 33]> { b.get(at..at + 33)?.try_into().ok() };
    let u64at = |at: usize| -> Option<u64> { Some(u64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?)) };
    let u32at = |at: usize| -> Option<u32> { Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?)) };
    let u16at = |at: usize| -> Option<u16> { Some(u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?)) };
    match d[5] {
        1 if b.len() == 1 + 8 + 1 + 8 + 2 + 33 + 4 => Some(Rec::Offer {
            x: b[0],
            n: u64at(1)?,
            y: b[9],
            m: u64at(10)?,
            dmin: u16at(18)?,
            pubk: a33(20)?,
            exp: u32at(53)?,
        }),
        2 if b.len() == 32 + 32 + 2 + 33 + 32 + 4 + 4 => Some(Rec::Take {
            offer: a32(0)?,
            h: a32(32)?,
            d: u16at(64)?,
            pubk: a33(66)?,
            lock: a32(99)?,
            vout: u32at(131)?,
            t: u32at(135)?,
        }),
        3 if b.len() == 32 => Some(Rec::Cancel { offer: a32(0)? }),
        _ => None,
    }
}

fn pubkey_ok(p: &[u8]) -> bool {
    p.len() == 33 && (p[0] == 2 || p[0] == 3) && k256::PublicKey::from_sec1_bytes(p).is_ok()
}

/// Regeln des Ledgers fuer ein Angebot (arcgit.rs): die Ketten, Betraege, Fristen
pub fn offer_ok(x: u8, n: u64, y: u8, m: u64, dmin: u16, pubk: &[u8], exp: u32, h: u32) -> bool {
    ch_id(x).is_some() && ch_id(y).is_some() && x != y && n > 0 && m > 0 && (D_MIN..=D_MAX).contains(&dmin) && pubkey_ok(pubk) && exp > h && exp <= h + VALID_MAX_BLOCKS
}

pub fn take_ok(d: u16, dmin: u16, pubk: &[u8]) -> bool {
    d >= dmin && d <= D_MAX && pubkey_ok(pubk)
}

// ------------------------------------------------------------------ Transaktionen: Signatur-Hash, Zusammenbau

fn varint(n: usize) -> Vec<u8> {
    crate::varint(n)
}

fn txid_le(display: &str) -> Result<Vec<u8>, String> {
    let mut b = hex::decode(display).map_err(|_| "txid is not hex".to_string())?;
    if b.len() != 32 {
        return Err("txid has the wrong length".into());
    }
    b.reverse();
    Ok(b)
}

fn outputs_bytes(tx: &Value) -> Result<Vec<u8>, String> {
    let outs = tx["outputs"].as_array().ok_or("no outputs")?;
    let mut o = varint(outs.len());
    for x in outs {
        let s = hex::decode(x["script"].as_str().unwrap_or("")).map_err(|_| "output script is not hex")?;
        o.extend_from_slice(&x["value"].as_u64().ok_or("output value")?.to_le_bytes());
        o.extend(varint(s.len()));
        o.extend_from_slice(&s);
    }
    Ok(o)
}

/// Die eine Eingabe der Ausgabe-Transaktion: (txid LE, vout, Betrag, sequence)
fn input0(tx: &Value) -> Result<(Vec<u8>, u32, u64, u32), String> {
    let ins = tx["inputs"].as_array().ok_or("no inputs")?;
    if ins.len() != 1 {
        return Err("a swap spend has exactly one input".into());
    }
    let i = &ins[0];
    Ok((txid_le(i["txid"].as_str().unwrap_or(""))?, i["vout"].as_u64().ok_or("vout")? as u32, i["amount"].as_u64().ok_or("amount")?, i["sequence"].as_u64().unwrap_or(0xffff_ffff) as u32))
}

fn legacy_ser(tx: &Value, script_sig: &[u8]) -> Result<Vec<u8>, String> {
    let (t, v, _, seq) = input0(tx)?;
    let mut o = (tx["version"].as_u64().unwrap_or(1) as u32).to_le_bytes().to_vec();
    if let Some(t) = tx["time"].as_u64() {
        o.extend_from_slice(&(t as u32).to_le_bytes());
    }
    o.extend(varint(1));
    o.extend_from_slice(&t);
    o.extend_from_slice(&v.to_le_bytes());
    o.extend(varint(script_sig.len()));
    o.extend_from_slice(script_sig);
    o.extend_from_slice(&seq.to_le_bytes());
    o.extend(outputs_bytes(tx)?);
    o.extend_from_slice(&(tx["locktime"].as_u64().unwrap_or(0) as u32).to_le_bytes());
    Ok(o)
}

/// Signatur-Hash (SIGHASH_ALL) der einen Eingabe: Legacy (P2SH, scriptCode = HTLC-Skript) bzw. BIP143 (P2WSH)
pub fn sighash(tx: &Value, script: &[u8], seg: bool) -> Result<[u8; 32], String> {
    if !seg {
        let mut pre = legacy_ser(tx, script)?;
        pre.extend_from_slice(&1u32.to_le_bytes());
        return Ok(crate::dsha(&pre));
    }
    let (t, v, amount, seq) = input0(tx)?;
    let op = [t, v.to_le_bytes().to_vec()].concat();
    let outs = outputs_bytes(tx)?;
    let mut pre = (tx["version"].as_u64().unwrap_or(2) as u32).to_le_bytes().to_vec();
    pre.extend_from_slice(&crate::dsha(&op));
    pre.extend_from_slice(&crate::dsha(&seq.to_le_bytes()));
    pre.extend_from_slice(&op);
    pre.extend(varint(script.len()));
    pre.extend_from_slice(script);
    pre.extend_from_slice(&amount.to_le_bytes());
    pre.extend_from_slice(&seq.to_le_bytes());
    pre.extend_from_slice(&crate::dsha(&outs[varint(tx["outputs"].as_array().map_or(0, |a| a.len())).len()..]));
    pre.extend_from_slice(&(tx["locktime"].as_u64().unwrap_or(0) as u32).to_le_bytes());
    pre.extend_from_slice(&1u32.to_le_bytes());
    Ok(crate::dsha(&pre))
}

/// Pruefen: `sig` (DER + 0x01) ist eine gueltige Low-S-Signatur von `pubk` ueber `h`
pub fn sig_ok(h: &[u8; 32], sig: &[u8], pubk: &[u8]) -> bool {
    use k256::ecdsa::signature::hazmat::PrehashVerifier;
    let Some((&1, der)) = sig.split_last() else { return false };
    let Ok(s) = k256::ecdsa::Signature::from_der(der) else { return false };
    if s.normalize_s().is_some() {
        return false; // hohes S: nicht standard
    }
    let Ok(vk) = k256::ecdsa::VerifyingKey::from_sec1_bytes(pubk) else { return false };
    vk.verify_prehash(h, &s).is_ok()
}

/// Die fertige Ausgabe-Transaktion: Abholen (mit S) bzw. Refund (ohne S); hex
pub fn assemble(tx: &Value, script: &[u8], sig: &[u8], secret: Option<&[u8]>, seg: bool) -> Result<String, String> {
    if !seg {
        let mut ss = Vec::new();
        push(&mut ss, sig);
        match secret {
            Some(s) => {
                push(&mut ss, s);
                ss.push(0x51); // OP_1
            }
            None => ss.push(0x00),
        }
        push(&mut ss, script);
        return Ok(hex::encode(legacy_ser(tx, &ss)?));
    }
    let (t, v, _, seq) = input0(tx)?;
    let mut o = (tx["version"].as_u64().unwrap_or(2) as u32).to_le_bytes().to_vec();
    o.extend_from_slice(&[0x00, 0x01]);
    o.extend(varint(1));
    o.extend_from_slice(&t);
    o.extend_from_slice(&v.to_le_bytes());
    o.push(0); // leeres scriptSig
    o.extend_from_slice(&seq.to_le_bytes());
    o.extend(outputs_bytes(tx)?);
    let items: Vec<&[u8]> = match secret {
        Some(s) => vec![sig, s, &[1u8][..], script],
        None => vec![sig, &[][..], script],
    };
    o.extend(varint(items.len()));
    for it in items {
        o.extend(varint(it.len()));
        o.extend_from_slice(it);
    }
    o.extend_from_slice(&(tx["locktime"].as_u64().unwrap_or(0) as u32).to_le_bytes());
    Ok(hex::encode(o))
}

/// Das Secret aus einer Abhol-Transaktion lesen: das 32-Byte-Element, dessen SHA256 = H ist
pub fn find_secret(raw: &[u8], net: &str, h: &[u8; 32]) -> Option<[u8; 32]> {
    let p = crate::wallets::params(net)?;
    let t = arcade_chain::Tx::parse_with(raw, &p.format).ok()?;
    for i in &t.inputs {
        let mut items: Vec<Vec<u8>> = i.witness.clone();
        // scriptSig: die Pushes auslesen
        let s = &i.script_sig;
        let mut pos = 0;
        while pos < s.len() {
            let op = s[pos] as usize;
            pos += 1;
            let len = match op {
                1..=75 => op,
                0x4c => {
                    let l = *s.get(pos)? as usize;
                    pos += 1;
                    l
                }
                0x4d => {
                    let l = u16::from_le_bytes(s.get(pos..pos + 2)?.try_into().ok()?) as usize;
                    pos += 2;
                    l
                }
                _ => continue,
            };
            items.push(s.get(pos..pos + len)?.to_vec());
            pos += len;
        }
        for it in items {
            if it.len() == 32 && crate::sha256(&it) == *h {
                return it.try_into().ok();
            }
        }
    }
    None
}

/// Gebuehrensatz der Swaps (je 1000 vByte). Pepecoin: 0.01 PEP/kB, die empfohlene Gebuehr der Dogecoin-Familie - mit
/// der Mindestgebuehr fuers Weiterleiten (0.001) kann eine Transaktion liegen bleiben, und hier laeuft eine Frist.
pub fn rate(net: &str) -> u64 {
    if net == "main" { 1_000_000 } else { crate::wallets::fee_policy(net).0 }
}

/// Gebuehr einer Ausgabe-Transaktion: 3 x Satz (Plan S4), geschaetzte Groesse
pub fn spend_fee(net: &str) -> u64 {
    let per_kb = rate(net);
    let size: u64 = if segwit(net) { 170 } else { 380 };
    3 * (size * per_kb).div_ceil(1000)
}

pub fn dust(net: &str) -> u64 {
    crate::wallets::fee_policy(net).1
}

/// Die Ausgabe-Transaktion eines HTLC (unsigniert): an `to_script`, Refund mit nLockTime = T
pub fn spend_tx(net: &str, lock: &Value, to_script: &str, refund: bool) -> Result<Value, String> {
    let value = lock["value"].as_u64().ok_or("lock value")?;
    let fee = spend_fee(net);
    let out = value.checked_sub(fee).filter(|v| *v >= dust(net)).ok_or("the locked amount does not cover the fee")?;
    let mut tx = json!({
        "version": if segwit(net) { 2 } else { 1 },
        "locktime": if refund { lock["t"].as_u64().unwrap_or(0) } else { 0 },
        "inputs": [{"txid": lock["txid"], "vout": lock["vout"], "amount": value, "sequence": 0xffff_fffeu32, "script": lock["script"]}],
        "outputs": [{"value": out, "script": to_script}],
        "fee": fee, "chain": net, "seg": segwit(net),
    });
    if timed(net) {
        // nie vor der Sperre (Kotia: eine Ausgabe darf nicht aelter sein als ihr Eingang)
        tx["time"] = json!(now().max(lock["at"].as_u64().unwrap_or(0)));
    }
    Ok(tx)
}

// ------------------------------------------------------------------ Ketten fragen

fn rpc(net: &str, method: &str, params: Value) -> Result<Value, String> {
    if net == crate::arc::NET {
        return crate::arc::one(method, params);
    }
    let port = crate::wallets::own_port(net).ok_or("no own node for this chain")?;
    crate::wallets::share_rpc(port, method, params)
}

pub fn height(net: &str) -> Result<u64, String> {
    if crate::chainwatch::follows(net) {
        return crate::chainwatch::height(net);
    }
    rpc(net, "getblockcount", json!([]))?.as_u64().ok_or_else(|| "no height".to_string())
}

/// Ein Coin: (txid, vout, Wert, Bestaetigungen); ARCADE: nur bestaetigte, im Mempool ausgegebene fehlen
fn coins(net: &str, addr: &str) -> Result<Vec<(String, u32, u64, u64)>, String> {
    let r = rpc(net, "getaddresscoins", json!([addr]))?;
    Ok(r["coins"].as_array().cloned().unwrap_or_default().iter().filter(|c| c["spent_in_mempool"].is_null()).filter_map(|c| {
        Some((c["txid"].as_str()?.to_string(), c["vout"].as_u64()? as u32, c["value"].as_u64().or_else(|| c["sats"].as_u64())?, c["confirmations"].as_u64().unwrap_or(0)))
    }).collect())
}

/// Wer eine Ausgabe ausgab: (txid, Hoehe)
fn spender(net: &str, txid: &str, vout: u32) -> Result<Option<(String, Option<u64>)>, String> {
    let r = rpc(net, "getspender", json!([txid, vout]))?;
    Ok(r["txid"].as_str().map(|t| (t.to_string(), r["height"].as_u64())))
}

fn rawtx(net: &str, txid: &str, h: Option<u64>) -> Result<Vec<u8>, String> {
    if crate::chainwatch::follows(net) {
        return crate::chainwatch::spender_raw(net, txid).ok_or_else(|| "no transaction".to_string());
    }
    let r = if net == crate::arc::NET { rpc(net, "getrawtransaction", json!([txid]))? } else { rpc(net, "getrawtransaction", json!([txid, h]))? };
    let s = r.as_str().or_else(|| r["hex"].as_str()).ok_or("no transaction")?;
    hex::decode(s).map_err(|_| "transaction is not hex".to_string())
}

fn broadcast(net: &str, hexs: &str) -> Result<String, String> {
    if net == crate::arc::NET {
        return crate::arcwrite::broadcast(hexs);
    }
    if crate::wallets::own_port(net).is_none() {
        return crate::borrow::send_all(net, hexs);
    }
    Ok(rpc(net, "sendrawtransaction", json!([hexs]))?.as_str().unwrap_or("").to_string())
}

fn watch(net: &str, addr: &str) {
    if crate::chainwatch::follows(net) {
        return; // schon vor dem Senden angemeldet (locksend)
    }
    if net != crate::arc::NET {
        if let Err(e) = rpc(net, "watchaddress", json!([addr])) {
            crate::log(&format!("Swap: watchaddress {net} nicht moeglich ({e}) - der Waechter liest Coins und eigene Sendungen"));
        }
    }
}

// ------------------------------------------------------------------ Zustand der Box

#[derive(Default)]
struct St {
    /// je Angebot (txid) der lokale Stand: Sperren, vorab signierte Transaktionen, Secret, gesendet, Benachrichtigt
    local: serde_json::Map<String, Value>,
    /// Bau einer Sperre: Zahlungs-Angebot -> {offer, side, net, script, t, value, address, h, d, pub}
    pend_lock: HashMap<String, Value>,
    /// gebaute Ausgabe-Transaktionen: (Angebot, Art) -> {tx, script, pub, seg, net, lock}
    pend_spend: HashMap<(String, String), Value>,
    /// Lebenszeichen je ARCADE-Adresse (Sekunden)
    seen: HashMap<String, u64>,
    /// Proben: id -> {offer, by, maker, at, acked}
    probes: HashMap<String, Value>,
    /// Push-Abos je ARCADE-Adresse
    push: serde_json::Map<String, Value>,
    /// letzte Beobachtung der Sperren je Angebot (Waechter)
    obs: HashMap<String, Value>,
    loaded: bool,
}

fn st() -> std::sync::MutexGuard<'static, St> {
    static S: OnceLock<Mutex<St>> = OnceLock::new();
    let mut g = S.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if !g.loaded && crate::appnets::state_ready() {
        g.loaded = true;
        let rd = |n: &str| std::fs::read_to_string(crate::appnets::state_path(n)).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()).and_then(|v| v.as_object().cloned()).unwrap_or_default();
        g.local = rd("swaps.json");
        g.push = rd("push.json");
    }
    g
}

fn save_file(name: &str, v: &serde_json::Map<String, Value>) {
    if !crate::appnets::state_ready() {
        return;
    }
    let p = crate::appnets::state_path(name);
    let tmp = p.with_extension("new");
    if std::fs::write(&tmp, Value::Object(v.clone()).to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

fn save_local(g: &St) {
    save_file("swaps.json", &g.local);
}

fn now() -> u64 {
    crate::now()
}

fn rnd() -> String {
    let mut b = [0u8; 12];
    getrandom::getrandom(&mut b).ok();
    hex::encode(b)
}

/// Lebenszeichen eines angemeldeten Kontos (jede Anfrage der Seite)
pub fn seen(addr: &str) {
    if let Some(a) = crate::home::arc_address(addr) {
        st().seen.insert(a, now());
    }
}

fn last_seen(g: &St, addr: &str) -> u64 {
    g.seen.get(addr).copied().unwrap_or(0)
}

fn has_push(g: &St, addr: &str) -> bool {
    g.push.get(addr).and_then(|v| v.as_array()).is_some_and(|a| !a.is_empty())
}

// ------------------------------------------------------------------ Web Push

fn vapid() -> Option<&'static crate::webpush::Vapid> {
    static V: OnceLock<Option<crate::webpush::Vapid>> = OnceLock::new();
    V.get_or_init(|| match crate::webpush::Vapid::load_or_create(&crate::appnets::state_path("vapid.json")) {
        Ok(v) => Some(v),
        Err(e) => {
            crate::log(&format!("Swap: VAPID-Schluessel nicht moeglich: {e}"));
            None
        }
    })
    .as_ref()
}

fn subject() -> String {
    static S: OnceLock<String> = OnceLock::new();
    S.get_or_init(|| format!("https://{}", std::env::var("ADMIN_PUBLIC_HOST").unwrap_or_else(|_| "liteworlds.quest".into()))).clone()
}

/// Eine Benachrichtigung an alle Geraete einer ARCADE-Adresse; Anzahl angenommener
fn notify(addr: &str, kind: &str, title: &str, body: &str, offer: &str, ttl: u32) -> (usize, String) {
    let Some(v) = vapid() else { return (0, String::new()) };
    let subs = st().push.get(addr).and_then(|x| x.as_array().cloned()).unwrap_or_default();
    let id = rnd();
    {
        // vor dem Senden eintragen: die Quittung des Service Workers kann schneller sein als die letzte Zustellung
        let mut g = st();
        let t = now();
        g.probes.retain(|_, p| t.saturating_sub(p["at"].as_u64().unwrap_or(0)) <= 86_400);
        g.probes.insert(id.clone(), json!({"maker": addr, "kind": kind, "offer": offer, "at": t, "acked": Value::Null}));
    }
    let payload = json!({"t": kind, "id": id, "title": title, "body": body, "offer": offer, "url": "/#wallet"}).to_string();
    let mut ok = 0;
    let mut gone = Vec::new();
    for s in &subs {
        let sub = crate::webpush::Subscription {
            endpoint: s["endpoint"].as_str().unwrap_or("").to_string(),
            p256dh: s["p256dh"].as_str().unwrap_or("").to_string(),
            auth: s["auth"].as_str().unwrap_or("").to_string(),
        };
        match crate::webpush::send(v, &sub, payload.as_bytes(), ttl, &subject()) {
            Ok(c) if (200..300).contains(&c) => ok += 1,
            Ok(404) | Ok(410) => gone.push(sub.endpoint.clone()),
            Ok(c) => crate::log(&format!("Swap: Push abgelehnt ({c})")),
            Err(e) => crate::log(&format!("Swap: Push nicht gesendet: {e}")),
        }
    }
    if !gone.is_empty() {
        let mut g = st();
        if let Some(a) = g.push.get_mut(addr).and_then(|x| x.as_array_mut()) {
            a.retain(|s| !gone.iter().any(|e| s["endpoint"].as_str() == Some(e.as_str())));
        }
        let p = g.push.clone();
        drop(g);
        save_file("push.json", &p);
    }
    (ok, id)
}

/// Push-Abo eintragen (Browser: PushSubscription.toJSON())
pub fn subscribe(account: &str, b: &Value) -> Result<Value, (u16, String)> {
    let me = crate::home::arc_address(account).ok_or((400, "no ARCADE address".to_string()))?;
    let ep = b["endpoint"].as_str().unwrap_or("");
    let (p, a) = (b["keys"]["p256dh"].as_str().or(b["p256dh"].as_str()).unwrap_or(""), b["keys"]["auth"].as_str().or(b["auth"].as_str()).unwrap_or(""));
    if !ep.starts_with("https://") || ep.len() > 1000 || p.is_empty() || a.is_empty() || p.len() > 200 || a.len() > 100 {
        return Err((400, "that is not a push subscription".into()));
    }
    let mut g = st();
    let list = g.push.entry(me.clone()).or_insert_with(|| json!([]));
    let arr = list.as_array_mut().unwrap();
    arr.retain(|s| s["endpoint"].as_str() != Some(ep));
    arr.push(json!({"endpoint": ep, "p256dh": p, "auth": a, "at": now()}));
    while arr.len() > 5 {
        arr.remove(0);
    }
    g.seen.insert(me, now());
    let snap = g.push.clone();
    drop(g);
    save_file("push.json", &snap);
    Ok(json!({"ok": true}))
}

pub fn unsubscribe(account: &str, b: &Value) -> Result<Value, (u16, String)> {
    let me = crate::home::arc_address(account).ok_or((400, "no ARCADE address".to_string()))?;
    let ep = b["endpoint"].as_str().unwrap_or("");
    let mut g = st();
    if let Some(a) = g.push.get_mut(&me).and_then(|x| x.as_array_mut()) {
        a.retain(|s| s["endpoint"].as_str() != Some(ep));
    }
    let snap = g.push.clone();
    drop(g);
    save_file("push.json", &snap);
    Ok(json!({"ok": true}))
}

/// Der Service Worker meldet: Push angekommen (ohne Anmeldung; die id ist zufaellig und kurzlebig)
pub fn ack(b: &Value) -> Value {
    let id = b["id"].as_str().unwrap_or("");
    let mut g = st();
    let mut who = None;
    if let Some(p) = g.probes.get_mut(id) {
        p["acked"] = json!(now());
        who = p["maker"].as_str().map(String::from);
    }
    if let Some(addr) = who {
        if g.push.contains_key(&addr) {
            g.seen.insert(addr, now());
        }
    }
    json!({"ok": true})
}

pub fn vapid_public() -> Option<String> {
    vapid().map(|v| v.public_b64url())
}

// ------------------------------------------------------------------ Ansicht

fn unit(net: &str) -> String {
    crate::wallets::chain_params()["chains"].as_array().and_then(|a| a.iter().find(|c| c["chain"] == net).and_then(|c| c["unit"].as_str().map(String::from))).unwrap_or_else(|| net.to_string())
}

fn chain_name(net: &str) -> &'static str {
    match net {
        "arctest" => "ARCADE Testnet",
        "ltctest" => "Litecoin Testnet",
        "btctest" => "Bitcoin Testnet",
        "main" => "Pepecoin",
        "kot" => "Kotia",
        _ => "?",
    }
}

fn fmt(s: u64) -> String {
    crate::fmt_pep(s)
}

fn row_net(row: &Value, k: &str) -> &'static str {
    ch_id(row[k].as_u64().unwrap_or(0) as u8).map_or("?", |c| c.net)
}

/// Was ein Swap gerade ist, aus Ledger, lokalem Stand und Beobachtung
fn describe(g: &St, row: &Value, me: &str, arc_h: u64) -> Value {
    let id = row["id"].as_str().unwrap_or("").to_string();
    let maker = row["maker"].as_str().unwrap_or("");
    let take = &row["take"];
    let taker = take["taker"].as_str().unwrap_or("");
    let loc = g.local.get(&id).cloned().unwrap_or(Value::Null);
    let obs = g.obs.get(&id).cloned().unwrap_or(Value::Null);
    let role = if maker == me { "maker" } else if taker == me || loc["b"]["taker"].as_str() == Some(me) { "taker" } else { "viewer" };
    let (x, y) = (row_net(row, "x"), row_net(row, "y"));
    let (n, m) = (row["n"].as_u64().unwrap_or(0), row["m"].as_u64().unwrap_or(0));
    let side = |s: &str| -> Value {
        let l = &loc["locks"][s];
        if l.is_null() {
            return Value::Null;
        }
        let o = &obs[s];
        let net = l["net"].as_str().unwrap_or("");
        let c = ch(net);
        let h = obs["h"][net].as_u64().unwrap_or(0);
        let t = l["t"].as_u64().unwrap_or(0);
        json!({"chain": net, "name": chain_name(net), "unit": unit(net), "address": l["address"], "value": l["value"], "amount": fmt(l["value"].as_u64().unwrap_or(0)),
               "txid": l["txid"], "vout": l["vout"], "t": t, "height": h, "blocks_left": t.saturating_sub(h),
               "secs_left": c.map_or(0, |c| t.saturating_sub(h) * c.spacing), "confs": o["confs"], "state": o["state"].as_str().unwrap_or("pending"),
               "spent_by": o["spent_by"], "need_confs": c.map_or(0, |c| c.confs)})
    };
    let (a, b) = (side("a"), side("b"));
    let state = row["state"].as_str().unwrap_or("open");
    let secret = loc["secret"].as_str().is_some();
    let locked = |v: &Value| !v.is_null() && matches!(v["state"].as_str(), Some("pending") | Some("locked"));
    let refunded = |v: &Value| v["state"] == "refunded";
    let step = if state == "open" && loc["b"].is_null() {
        1
    } else if a.is_null() {
        2
    } else if !secret {
        3
    } else if locked(&b) {
        4
    } else {
        5
    };
    let exp = row["exp"].as_u64().unwrap_or(0);
    let mut next = Value::Null;
    if role == "maker" && state == "open" && exp > arc_h {
        next = json!("cancel");
    }
    if role == "maker" && state == "taken" && a.is_null() && b["state"] == "locked" {
        let late = now().saturating_sub(row["take"]["t"].as_u64().unwrap_or(0)) > LOCK_A_WITHIN;
        let ok = b["confs"].as_u64().unwrap_or(0) >= b["need_confs"].as_u64().unwrap_or(99)
            && ch(y).zip(ch(x)).is_some_and(|(cy, cx)| a_may_lock(cy, cx, b["t"].as_u64().unwrap_or(0), b["height"].as_u64().unwrap_or(u64::MAX), take["d"].as_u64().unwrap_or(0) as u16));
        next = if late { json!("too_late") } else if ok { json!("lock") } else { json!("wait_b") };
    }
    if role == "taker" && !a.is_null() && !secret && a["state"] == "locked" {
        let ok = a["confs"].as_u64().unwrap_or(0) >= a["need_confs"].as_u64().unwrap_or(99) && a["secs_left"].as_u64().unwrap_or(0) >= REDEEM_MARGIN;
        next = if ok { json!("redeem") } else if a["secs_left"].as_u64().unwrap_or(0) < REDEEM_MARGIN { json!("too_late") } else { json!("wait_a") };
    }
    // B hat gesperrt, die Annahme steht aber noch nicht auf ARCADE (Tab geschlossen o. ae.): nachholen
    if role == "taker" && state == "open" && !b.is_null() && exp > arc_h {
        next = json!("take");
    }
    // fehlt eine vorab signierte Transaktion zu einer eigenen Sperre, ist sie nachzuholen
    let pre = &loc["pre"];
    if role == "maker" && !a.is_null() && (pre["refund_a"].is_null() || (!b.is_null() && pre["redeem_a"].is_null())) && !secret {
        next = json!("presign");
    }
    if role == "taker" && !b.is_null() && pre["refund_b"].is_null() {
        next = json!("presign");
    }
    let done = refunded(&a) || refunded(&b) || (secret && !locked(&b) && !locked(&a));
    let other = if role == "maker" { taker } else { maker };
    let (give, get) = if role == "taker" { ((y, m), (x, n)) } else { ((x, n), (y, m)) };
    let leg = |(net, v): (&str, u64)| json!({"chain": net, "name": chain_name(net), "unit": unit(net), "value": v, "amount": fmt(v)});
    json!({
        "id": id, "role": role, "state": state, "step": step, "next": next, "done": done,
        "with": crate::arcgit::tag_of_address(other).map(|t| format!("@{t}")).unwrap_or_else(|| other.to_string()),
        "maker_tag": crate::arcgit::tag_of_address(maker), "give": leg(give), "get": leg(get), "x": x, "y": y, "n": n, "m": m,
        "pub_maker": row["pub"], "pub_taker": take["pub"].as_str().or(loc["b"]["pub"].as_str()), "H": take["H"].as_str().or(loc["b"]["h"].as_str()),
        "dmin": row["dmin"], "d": take["d"], "exp": exp, "exp_secs": exp.saturating_sub(arc_h) * 150,
        "locks": {"a": a, "b": b}, "secret_known": secret, "sent": loc["sent"], "presigned": {"refund_a": !pre["refund_a"].is_null(), "refund_b": !pre["refund_b"].is_null(), "redeem_a": !pre["redeem_a"].is_null()},
        "active": locked(&a) || locked(&b),
    })
}

pub fn overview(_app: &App, account: &str) -> Value {
    let me = crate::home::arc_address(account).unwrap_or_default();
    let arc_h = crate::arcgit::height().unwrap_or(0) as u64;
    let rows = crate::arcgit::swap_rows();
    let g = st();
    let t = now();
    let mut offers = Vec::new();
    let mut mine = Vec::new();
    let mut open_mine = false;
    for row in &rows {
        let id = row["id"].as_str().unwrap_or("");
        let maker = row["maker"].as_str().unwrap_or("");
        let involved = maker == me || row["take"]["taker"].as_str() == Some(me.as_str()) || g.local.get(id).is_some_and(|l| l["b"]["taker"].as_str() == Some(me.as_str()));
        if involved {
            mine.push(describe(&g, row, &me, arc_h));
        }
        let open = row["state"] == "open" && row["exp"].as_u64().unwrap_or(0) > arc_h && !g.local.get(id).is_some_and(|l| !l["b"].is_null());
        if open && maker == me {
            open_mine = true;
        }
        if open {
            let seen = last_seen(&g, maker);
            let reachable = has_push(&g, maker) && t.saturating_sub(seen) <= REACH;
            if !reachable && maker != me {
                continue;
            }
            let (x, y) = (row_net(row, "x"), row_net(row, "y"));
            let (n, m) = (row["n"].as_u64().unwrap_or(0), row["m"].as_u64().unwrap_or(0));
            offers.push(json!({"id": id, "maker": crate::arcgit::tag_of_address(maker).map(|t| format!("@{t}")).unwrap_or_default(), "mine": maker == me, "pub": row["pub"],
                "give": {"chain": x, "name": chain_name(x), "unit": unit(x), "value": n, "amount": fmt(n)},
                "get": {"chain": y, "name": chain_name(y), "unit": unit(y), "value": m, "amount": fmt(m)},
                "dmin": row["dmin"], "exp_secs": row["exp"].as_u64().unwrap_or(0).saturating_sub(arc_h) * 150,
                "online": t.saturating_sub(seen) <= ONLINE, "reachable": reachable, "seen_secs": t.saturating_sub(seen)}));
        }
    }
    mine.sort_by_key(|s| std::cmp::Reverse((s["active"] == true, s["done"] == false)));
    let chains: Vec<Value> = CHAINS.iter().filter(|c| open(c.net)).map(|c| json!({"chain": c.net, "real": real(c.net), "borrowed": c.net != crate::arc::NET && crate::wallets::own_port(c.net).is_none(), "timed": timed(c.net), "rate": rate(c.net) as f64 / 1000.0, "id": c.id, "name": chain_name(c.net), "unit": unit(c.net), "spacing": c.spacing, "confs": c.confs,
        "height": g.obs.get("_h").and_then(|h| h[c.net].as_u64()), "fee": spend_fee(c.net), "dust": dust(c.net)})).collect();
    json!({
        "enabled": enabled(), "chains": chains, "vapid": drop_then(g, vapid_public), "arc_height": arc_h,
        "offers": offers, "mine": mine, "open_offer": open_mine,
        "push": has_push(&st(), &me), "limits": {"dmin": D_MIN, "dmax": D_MAX, "valid_hours_max": 7 * 24, "reach_secs": REACH},
        "tarc_fees": fmt(2 * 200_000 * 400 / 1000),
    })
}

fn drop_then<T>(g: std::sync::MutexGuard<'_, St>, f: impl FnOnce() -> T) -> T {
    drop(g);
    f()
}

/// Admin-Schalter "Atomic Swaps" (Reiter Apps, apps.json "swaps"), Vorgabe an (Nutzer: Testnet live)
pub fn enabled() -> bool {
    crate::apps::builtin_on("swaps")
}

// ------------------------------------------------------------------ API (angemeldet)

fn hex32(v: &Value, k: &str) -> Result<[u8; 32], (u16, String)> {
    hex::decode(v[k].as_str().unwrap_or("")).ok().and_then(|b| b.try_into().ok()).ok_or((400, format!("{k} must be 32 bytes hex")))
}

fn hex33(v: &Value, k: &str) -> Result<[u8; 33], (u16, String)> {
    let b: [u8; 33] = hex::decode(v[k].as_str().unwrap_or("")).ok().and_then(|b| b.try_into().ok()).ok_or((400, format!("{k} must be a compressed public key")))?;
    if !pubkey_ok(&b) {
        return Err((400, format!("{k} is not a valid public key")));
    }
    Ok(b)
}

fn amount(v: &Value) -> Option<u64> {
    crate::sendreq::parse_amount(v).filter(|n| *n > 0)
}

fn bad<T>(c: u16, e: impl Into<String>) -> Result<T, (u16, String)> {
    Err((c, e.into()))
}

/// Wieviel ein Maker auf `net` hat: ARCADE das Konto, sonst die bewiesenen Adressen (Wallet-Nachweise, A:// op 7)
fn maker_funds(app: &App, maker: &str, net: &str) -> Result<u64, String> {
    if net == crate::arc::NET {
        return Ok(crate::utxos(app, maker)?.iter().map(|c| c["sats"].as_u64().unwrap_or(0)).sum());
    }
    let p = crate::wallets::params(net).ok_or("unknown chain")?;
    let addrs: Vec<String> = crate::arcgit::proven(maker).into_iter().filter(|(k, ..)| k == p.key || k == net).map(|(_, a, _)| a).collect();
    if addrs.is_empty() {
        return Err(format!("the maker has no wallet proof on {} - their funds cannot be checked", chain_name(net)));
    }
    let mut sum = 0;
    for a in addrs {
        if !open(net) {
            return Err(format!("{} is not open on this arcade right now", chain_name(net)));
        }
        if crate::wallets::own_port(net).is_none() {
            // geliehen: erst lesen lassen; ein Fehler ist kein leeres Konto
            crate::wallets::read_borrowed(net, &a);
            sum += crate::wallets::coins_on(app, net, &a)
                .map_err(|e| format!("the maker's coins on {} are being read from the borrowed node - try again in a minute ({e})", chain_name(net)))?
                .iter().map(|c| c["sats"].as_u64().unwrap_or(0)).sum::<u64>();
            continue;
        }
        sum += crate::wallets::coins_on(app, net, &a).unwrap_or_default().iter().map(|c| c["sats"].as_u64().unwrap_or(0)).sum::<u64>();
    }
    Ok(sum)
}

fn row_of(id: &str) -> Result<Value, (u16, String)> {
    crate::arcgit::swap_row(id).ok_or((404, "this swap offer is not on the ARCADE chain (yet)".to_string()))
}

/// Das Zahlungs-Angebot fuer eine Sperre: ARCADE vom Konto (arcpay), sonst von `from` (wallets::pay_offer)
fn lock_offer(app: &App, account: &str, net: &str, from: &str, address: &str, script_out: &[u8], value: u64, fee: u64) -> Result<Value, (u16, String)> {
    if net == crate::arc::NET {
        let mut v = crate::arcpay::fund_outputs(app, account, vec![(value, hex::encode(script_out))], "#Swap lock")?;
        v["kind"] = json!("account");
        return Ok(v);
    }
    crate::wallets::pay_offer(app, account, net, from, address, value, false, fee).map_err(|e| (400, e))
}

pub fn api(app: &App, account: &str, method: &str, op: &str, query: &str, b: &Value) -> Result<Value, (u16, String)> {
    let me = crate::home::arc_address(account).ok_or((400, "no ARCADE address".to_string()))?;
    if method == "GET" && op.is_empty() {
        return Ok(overview(app, account));
    }
    if method == "GET" && op == "probe" {
        let id = query.split('&').find_map(|x| x.strip_prefix("id=")).unwrap_or("");
        let g = st();
        let p = g.probes.get(id).cloned().unwrap_or(Value::Null);
        return Ok(json!({"acked": !p["acked"].is_null(), "online": p["online"]}));
    }
    if method == "POST" && op == "push" {
        return subscribe(account, b);
    }
    if method == "POST" && op == "unpush" {
        return unsubscribe(account, b);
    }
    if !enabled() {
        return bad(409, "atomic swaps are switched off on this arcade");
    }
    let tag = crate::arcgit::tag_of_address(&me);
    match (method, op) {
        ("POST", "offer") => {
            if tag.is_none() {
                return bad(403, "a swap offer needs an @name: claim one first");
            }
            if !has_push(&st(), &me) {
                return bad(409, "turn on notifications first: a swap needs you to be reachable");
            }
            let arc_h = crate::arcgit::height().unwrap_or(0);
            if crate::arcgit::swap_rows().iter().any(|r| r["maker"] == me.as_str() && r["state"] == "open" && r["exp"].as_u64().unwrap_or(0) > arc_h as u64) {
                return bad(409, "you already have an open swap offer (one at a time for now): withdraw it first");
            }
            let (x, y) = (ch(b["give"]["chain"].as_str().unwrap_or("")).ok_or((400, "the chain you give is not open for swaps".to_string()))?, ch(b["get"]["chain"].as_str().unwrap_or("")).ok_or((400, "the chain you get is not open for swaps".to_string()))?);
            let (n, m) = (amount(&b["give"]["amount"]).ok_or((400, "the amount you give is unreadable".to_string()))?, amount(&b["get"]["amount"]).ok_or((400, "the amount you get is unreadable".to_string()))?);
            for (c, v) in [(x, n), (y, m)] {
                height(c.net).map_err(|e| (503, format!("{}: {e}", chain_name(c.net))))?;
                let least = spend_fee(c.net) + 2 * dust(c.net);
                if v < least {
                    return bad(400, format!("at least {} {} on {}", fmt(least), unit(c.net), chain_name(c.net)));
                }
            }
            let dmin = b["dmin"].as_u64().unwrap_or(6) as u16;
            let hours = b["valid_hours"].as_u64().unwrap_or(24).clamp(1, 7 * 24);
            let pubk = hex33(b, "pub")?;
            // der Browser nennt exp (sein Swap-Schluessel haengt daran: aus den Woertern wiederherstellbar), sonst aus der Dauer
            let exp = b["exp"].as_u64().map_or(arc_h + (hours * 3600 / 150) as u32, |e| e as u32);
            if !offer_ok(x.id, n, y.id, m, dmin, &pubk, exp, arc_h) {
                return bad(400, format!("the offer breaks a rule (two different chains, minimum time {D_MIN}-{D_MAX} h)"));
            }
            let have = maker_funds(app, &me, x.net).map_err(|e| (409, e))?;
            if have < n + spend_fee(x.net) {
                return bad(409, format!("you hold {} {} on {} - not enough to lock {}", fmt(have), unit(x.net), chain_name(x.net), fmt(n)));
            }
            let data = encode(&Rec::Offer { x: x.id, n, y: y.id, m, dmin, pubk, exp });
            crate::arcpay::fund(app, account, &crate::msgs::anydata_bytes(&data), "#Swap offer")
        }
        ("POST", "cancel") => {
            let id = b["offer"].as_str().unwrap_or("").to_ascii_lowercase();
            let row = row_of(&id)?;
            if row["maker"] != me.as_str() || row["state"] != "open" {
                return bad(409, "only your own open offer can be withdrawn");
            }
            let data = encode(&Rec::Cancel { offer: hex32(&json!({"o": id}), "o")? });
            crate::arcpay::fund(app, account, &crate::msgs::anydata_bytes(&data), "#Swap withdraw")
        }
        ("POST", "probe") => {
            let id = b["offer"].as_str().unwrap_or("").to_ascii_lowercase();
            let row = row_of(&id)?;
            let maker = row["maker"].as_str().unwrap_or("").to_string();
            if maker == me || row["state"] != "open" {
                return bad(409, "this offer cannot be taken");
            }
            let online = now().saturating_sub(last_seen(&st(), &maker)) <= ONLINE;
            let (sent, pid) = notify(&maker, "probe", "Swap request", "Someone wants to take your swap offer. Open the Arcade to follow it.", &id, 0);
            if let Some(p) = st().probes.get_mut(&pid) {
                p["by"] = json!(me);
                p["online"] = json!(online);
            }
            Ok(json!({"id": pid, "sent": sent, "online": online}))
        }
        ("POST", "lock") => lock(app, account, &me, tag.as_deref(), b),
        ("POST", "locksend") => locksend(app, account, &me, b),
        ("POST", "take") => {
            let id = b["offer"].as_str().unwrap_or("").to_ascii_lowercase();
            let row = row_of(&id)?;
            let loc = st().local.get(&id).cloned().unwrap_or(Value::Null);
            let l = &loc["locks"]["b"];
            if loc["b"]["taker"].as_str() != Some(me.as_str()) || l.is_null() {
                return bad(409, "lock your side first");
            }
            if row["state"] != "open" {
                return bad(409, "the offer is no longer open - your lock is refunded after its time");
            }
            let data = encode(&Rec::Take {
                offer: hex32(&json!({"o": id}), "o")?,
                h: hex32(&loc["b"], "h")?,
                d: loc["b"]["d"].as_u64().unwrap_or(0) as u16,
                pubk: hex33(&loc["b"], "pub")?,
                lock: hex32(l, "txid")?,
                vout: l["vout"].as_u64().unwrap_or(0) as u32,
                t: l["t"].as_u64().unwrap_or(0) as u32,
            });
            crate::arcpay::fund(app, account, &crate::msgs::anydata_bytes(&data), "#Swap take")
        }
        ("POST", "spendtx") => spendtx(app, &me, b),
        ("POST", "sign") => sign(&me, b),
        _ => bad(404, "unknown swap call"),
    }
}

/// Eine Sperre bauen (side "b": Taker beim Annehmen; side "a": Maker nach der Annahme)
fn lock(app: &App, account: &str, me: &str, tag: Option<&str>, b: &Value) -> Result<Value, (u16, String)> {
    let id = b["offer"].as_str().unwrap_or("").to_ascii_lowercase();
    let row = row_of(&id)?;
    let side = b["side"].as_str().unwrap_or("");
    let (x, y) = (ch(row_net(&row, "x")).ok_or((400, "chain".to_string()))?, ch(row_net(&row, "y")).ok_or((400, "chain".to_string()))?);
    let maker = row["maker"].as_str().unwrap_or("").to_string();
    let maker_pub = hex::decode(row["pub"].as_str().unwrap_or("")).unwrap_or_default();
    let fee = b["fee"].as_u64().unwrap_or(0);
    let from = b["from"].as_str().unwrap_or("");
    let (net, value, script, t, extra) = match side {
        "b" => {
            if tag.is_none() {
                return bad(403, "taking a swap needs an @name: claim one first");
            }
            if maker == me {
                return bad(409, "you cannot take your own offer");
            }
            let arc_h = crate::arcgit::height().unwrap_or(0) as u64;
            if row["state"] != "open" || row["exp"].as_u64().unwrap_or(0) <= arc_h {
                return bad(409, "this offer is no longer open");
            }
            if st().local.get(&id).is_some_and(|l| !l["b"].is_null() && l["b"]["taker"].as_str() != Some(me)) {
                return bad(409, "someone else is taking this offer right now");
            }
            // die Probe: A hat geantwortet (oder war gerade online), hoechstens 10 Minuten her
            let probed = st().probes.values().any(|p| p["offer"] == id.as_str() && p["by"] == me && now().saturating_sub(p["at"].as_u64().unwrap_or(0)) <= 600 && (!p["acked"].is_null() || p["online"] == true));
            if !probed {
                return bad(409, "the maker did not answer - they are not reachable right now");
            }
            if !has_push(&st(), me) {
                return bad(409, "turn on notifications first: a swap needs you to be reachable");
            }
            let have = maker_funds(app, &maker, x.net).map_err(|e| (409, e))?;
            if have < row["n"].as_u64().unwrap_or(0) + spend_fee(x.net) {
                return bad(409, "the maker does not hold enough coins for this offer right now");
            }
            let d = b["d"].as_u64().unwrap_or(0) as u16;
            if !take_ok(d, row["dmin"].as_u64().unwrap_or(99) as u16, &hex33(b, "pub")?) {
                return bad(400, format!("the time must be between the maker's minimum ({} h) and {D_MAX} h", row["dmin"]));
            }
            let h = hex32(b, "h")?;
            // beide Ketten muessen gerade lesbar sein, bevor jemand sperrt
            height(x.net).map_err(|e| (503, format!("{}: {e}", chain_name(x.net))))?;
            let hy = height(y.net).map_err(|e| (503, e))?;
            let t = (hy + blocks_for(y, t_b_secs(d))) as u32;
            let script = htlc_script(&h, &maker_pub, &hex33(b, "pub")?, t);
            (y.net, row["m"].as_u64().unwrap_or(0), script, t, json!({"h": hex::encode(h), "d": d, "pub": b["pub"], "taker": me}))
        }
        "a" => {
            if maker != me {
                return bad(403, "only the maker locks this side");
            }
            if row["state"] != "taken" {
                return bad(409, "the offer is not taken yet");
            }
            let take = &row["take"];
            if now().saturating_sub(take["t"].as_u64().unwrap_or(0)) > LOCK_A_WITHIN {
                return bad(409, "more than 2 hours since the offer was taken - the swap has lapsed, the taker's coins go back to them");
            }
            let ob = st().obs.get(&id).cloned().unwrap_or(Value::Null);
            if ob["b"]["state"] != "locked" || ob["b"]["confs"].as_u64().unwrap_or(0) < y.confs {
                return bad(409, format!("the taker's lock needs {} confirmations on {} first", y.confs, chain_name(y.net)));
            }
            let d = take["d"].as_u64().unwrap_or(0) as u16;
            let hy = height(y.net).map_err(|e| (503, e))?;
            if !a_may_lock(y, x, take["T"].as_u64().unwrap_or(0), hy, d) {
                return bad(409, "too late: the taker's lock would end too soon after yours - the swap lapses");
            }
            if st().local.get(&id).is_some_and(|l| !l["locks"]["a"].is_null()) {
                return bad(409, "your side is already locked");
            }
            let h: [u8; 32] = hex::decode(take["H"].as_str().unwrap_or("")).ok().and_then(|v| v.try_into().ok()).ok_or((500, "H".to_string()))?;
            let taker_pub = hex::decode(take["pub"].as_str().unwrap_or("")).unwrap_or_default();
            let hx = height(x.net).map_err(|e| (503, e))?;
            let t = (hx + blocks_for(x, t_a_secs(d))) as u32;
            let script = htlc_script(&h, &taker_pub, &maker_pub, t);
            (x.net, row["n"].as_u64().unwrap_or(0), script, t, Value::Null)
        }
        _ => return bad(400, "side is a or b"),
    };
    let address = htlc_address(net, &script).ok_or((500, "no address".to_string()))?;
    let so = out_script(net, &script);
    let v = lock_offer(app, account, net, from, &address, &so, value, fee)?;
    let pid = v["offer"].as_str().unwrap_or("").to_string();
    st().pend_lock.insert(pid, json!({"offer": id, "side": side, "net": net, "script": hex::encode(&script), "out": hex::encode(&so), "t": t, "value": value, "address": address, "extra": extra}));
    let mut v = v;
    v["lock"] = json!({"chain": net, "address": address, "script": hex::encode(&script), "t": t, "value": value});
    Ok(v)
}

/// Die signierte Sperre senden und merken
fn locksend(app: &App, account: &str, me: &str, b: &Value) -> Result<Value, (u16, String)> {
    let pid = b["offer"].as_str().unwrap_or("").to_string();
    let p = st().pend_lock.get(&pid).cloned().ok_or((404, "lock offer unknown (build it again)".to_string()))?;
    let net = p["net"].as_str().unwrap_or("").to_string();
    let tx = app.offers.lock().unwrap().get(&pid).map(|o| o.1.clone()).ok_or((404, "lock offer unknown (build it again)".to_string()))?;
    let vout = tx["outputs"].as_array().and_then(|a| a.iter().position(|o| o["script"] == p["out"])).ok_or((500, "the lock output is missing".to_string()))? as u32;
    if crate::chainwatch::follows(&net) {
        crate::chainwatch::watch(&net, p["out"].as_str().unwrap_or("")).map_err(|e| (503, format!("nothing sent: {e}")))?;
    }
    let txid = if net == crate::arc::NET {
        crate::send_offer(app, account, &json!({"offer": pid, "hex": b["hex"]}))?.0
    } else {
        crate::wallets::pay_send(app, account, &json!({"offer": pid, "hex": b["hex"]})).map_err(|e| (400, e))?["txid"].as_str().unwrap_or("").to_string()
    };
    let id = p["offer"].as_str().unwrap_or("").to_string();
    let side = p["side"].as_str().unwrap_or("").to_string();
    let lockv = json!({"net": net, "txid": txid, "vout": vout, "value": p["value"], "script": p["script"], "t": p["t"], "address": p["address"], "at": now(), "by": me});
    {
        let mut g = st();
        g.pend_lock.remove(&pid);
        let rec = g.local.entry(id.clone()).or_insert_with(|| json!({"locks": {}, "pre": {}, "sent": {}, "pushed": {}}));
        rec["locks"][&side] = lockv.clone();
        if side == "b" {
            rec["b"] = p["extra"].clone();
        }
        save_local(&g);
    }
    watch(&net, p["address"].as_str().unwrap_or(""));
    if net != crate::arc::NET && crate::wallets::own_port(&net).is_none() {
        // geliehen: pay_send gab sie EINEM Teiler, jetzt bekommen sie alle
        if let Err(e) = crate::borrow::send_all(&net, b["hex"].as_str().unwrap_or("")) {
            crate::log(&format!("Swap: Sperre an alle Teiler von {net}: {e}"));
        }
    }
    crate::log(&format!("Swap {}: Sperre {side} auf {net} gesendet: {txid}", &id[..12.min(id.len())]));
    Ok(json!({"txid": txid, "vout": vout, "lock": lockv}))
}

/// Welche Sperre und welcher Schluessel zu einer Ausgabe gehoeren
fn spend_plan(row: &Value, loc: &Value, me: &str, kind: &str) -> Result<(String, Value, Vec<u8>, bool), (u16, String)> {
    let maker = row["maker"].as_str().unwrap_or("");
    let take = &row["take"];
    let taker = take["taker"].as_str().or(loc["b"]["taker"].as_str()).unwrap_or("");
    let maker_pub = hex::decode(row["pub"].as_str().unwrap_or("")).unwrap_or_default();
    let taker_pub = hex::decode(take["pub"].as_str().or(loc["b"]["pub"].as_str()).unwrap_or("")).unwrap_or_default();
    // (Sperre, Schluessel, Refund?)
    let (side, pubk, refund) = match kind {
        "refund_a" if me == maker => ("a", maker_pub, true),
        "redeem_a" if me == maker => ("b", maker_pub, false), // A holt HTLC_B ab (vorab, ohne S)
        "refund_b" if me == taker => ("b", taker_pub, true),
        "redeem_b" if me == taker => ("a", taker_pub, false), // B holt HTLC_A ab (mit S)
        _ => return bad(403, "not your step"),
    };
    let l = loc["locks"][side].clone();
    if l.is_null() {
        return bad(409, "that lock does not exist yet");
    }
    Ok((side.to_string(), l, pubk, refund))
}

/// Eine Ausgabe-Transaktion zum Signieren bauen: {tx} (der Browser rechnet den Signatur-Hash selbst)
fn spendtx(app: &App, me: &str, b: &Value) -> Result<Value, (u16, String)> {
    let _ = app;
    let id = b["offer"].as_str().unwrap_or("").to_ascii_lowercase();
    let kind = b["kind"].as_str().unwrap_or("").to_string();
    let row = row_of(&id).or_else(|e| if kind == "refund_b" { Ok(json!({"id": id})) } else { Err(e) })?;
    let loc = st().local.get(&id).cloned().unwrap_or(Value::Null);
    let (_, l, pubk, refund) = spend_plan(&row, &loc, me, &kind)?;
    let net = l["net"].as_str().unwrap_or("").to_string();
    let p = crate::wallets::params(&net).ok_or((400, "chain".to_string()))?;
    let to = b["to"].as_str().unwrap_or("");
    let to_script = crate::wallets::script_to(p, to).map_err(|e| (400, e))?;
    if kind == "redeem_b" {
        let o = st().obs.get(&id).cloned().unwrap_or(Value::Null);
        let c = ch(&net).ok_or((400, "chain".to_string()))?;
        if o["a"]["state"] != "locked" || o["a"]["confs"].as_u64().unwrap_or(0) < c.confs {
            return bad(409, format!("the maker's lock needs {} confirmations first", c.confs));
        }
        let left = l["t"].as_u64().unwrap_or(0).saturating_sub(o["h"][&net].as_u64().unwrap_or(u64::MAX)) * c.spacing;
        if left < REDEEM_MARGIN {
            return bad(409, "too late to collect safely: the maker's lock ends within the hour - both sides get refunded");
        }
    }
    let tx = spend_tx(&net, &l, &to_script, refund).map_err(|e| (400, e))?;
    st().pend_spend.insert((id.clone(), kind.clone()), json!({"tx": tx, "script": l["script"], "pub": hex::encode(&pubk), "net": net}));
    Ok(json!({"tx": tx, "kind": kind, "lock": l}))
}

/// Die Signatur des Browsers pruefen und merken (vorab) bzw. sofort senden (B holt ab, mit S)
fn sign(me: &str, b: &Value) -> Result<Value, (u16, String)> {
    let id = b["offer"].as_str().unwrap_or("").to_ascii_lowercase();
    let kind = b["kind"].as_str().unwrap_or("").to_string();
    let p = st().pend_spend.get(&(id.clone(), kind.clone())).cloned().ok_or((404, "build the transaction first".to_string()))?;
    let net = p["net"].as_str().unwrap_or("").to_string();
    let script = hex::decode(p["script"].as_str().unwrap_or("")).unwrap_or_default();
    let pubk = hex::decode(p["pub"].as_str().unwrap_or("")).unwrap_or_default();
    let sig = hex::decode(b["sig"].as_str().unwrap_or("")).map_err(|_| (400, "sig is not hex".to_string()))?;
    let h = sighash(&p["tx"], &script, segwit(&net)).map_err(|e| (400, e))?;
    if !sig_ok(&h, &sig, &pubk) {
        return bad(400, "the signature does not check - nothing stored");
    }
    let _ = me;
    if kind != "redeem_b" {
        let mut g = st();
        let rec = g.local.entry(id.clone()).or_insert_with(|| json!({"locks": {}, "pre": {}, "sent": {}, "pushed": {}}));
        rec["pre"][&kind] = json!({"tx": p["tx"], "sig": hex::encode(&sig), "script": p["script"], "net": net});
        g.pend_spend.remove(&(id.clone(), kind.clone()));
        save_local(&g);
        return Ok(json!({"ok": true, "stored": kind}));
    }
    // B holt ab: S pruefen, senden, Secret merken, dann sofort A's vorab signiertes Abholen
    let row = row_of(&id)?;
    let hh: [u8; 32] = hex::decode(row["take"]["H"].as_str().unwrap_or("")).ok().and_then(|v| v.try_into().ok()).ok_or((500, "H".to_string()))?;
    let s = hex::decode(b["secret"].as_str().unwrap_or("")).map_err(|_| (400, "secret is not hex".to_string()))?;
    if s.len() != 32 || crate::sha256(&s) != hh {
        return bad(400, "that secret does not match this swap");
    }
    let raw = assemble(&p["tx"], &script, &sig, Some(&s), segwit(&net)).map_err(|e| (400, e))?;
    let txid = broadcast(&net, &raw).map_err(|e| (502, format!("the node refused it: {e}")))?;
    {
        let mut g = st();
        let rec = g.local.entry(id.clone()).or_insert_with(|| json!({"locks": {}, "pre": {}, "sent": {}, "pushed": {}}));
        rec["secret"] = json!(hex::encode(&s));
        rec["sent"]["redeem_b"] = json!(txid);
        g.pend_spend.remove(&(id.clone(), kind));
        save_local(&g);
    }
    crate::log(&format!("Swap {}: B holt ab ({net}): {txid}", &id[..12]));
    finish_maker(&id);
    Ok(json!({"ok": true, "txid": txid}))
}

/// A's vorab signiertes Abholen von HTLC_B mit dem Secret senden (einmal; der Waechter wiederholt bei Fehlern)
fn finish_maker(id: &str) -> Option<String> {
    let (pre, secret) = {
        let g = st();
        let r = g.local.get(id)?;
        if !r["sent"]["redeem_a"].is_null() {
            return None;
        }
        (r["pre"]["redeem_a"].clone(), hex::decode(r["secret"].as_str()?).ok()?)
    };
    if pre.is_null() {
        return None;
    }
    let net = pre["net"].as_str()?.to_string();
    let script = hex::decode(pre["script"].as_str()?).ok()?;
    let sig = hex::decode(pre["sig"].as_str()?).ok()?;
    let raw = assemble(&pre["tx"], &script, &sig, Some(&secret), segwit(&net)).ok()?;
    match broadcast(&net, &raw) {
        Ok(txid) => {
            let mut g = st();
            if let Some(r) = g.local.get_mut(id) {
                r["sent"]["redeem_a"] = json!(txid);
            }
            save_local(&g);
            crate::log(&format!("Swap {}: A's Abholen gesendet ({net}): {txid}", &id[..12]));
            Some(txid)
        }
        Err(e) => {
            crate::log(&format!("Swap {}: A's Abholen abgelehnt: {e}", &id[..12]));
            None
        }
    }
}

// ------------------------------------------------------------------ Waechter

/// Eine Sperre beobachten: {state: pending|locked|redeemed|refunded|spent, confs, spent_by}
fn observe(l: &Value, prev: &Value) -> Value {
    let net = l["net"].as_str().unwrap_or("");
    let (txid, vout) = (l["txid"].as_str().unwrap_or(""), l["vout"].as_u64().unwrap_or(0) as u32);
    let addr = l["address"].as_str().unwrap_or("");
    if crate::chainwatch::follows(net) {
        use crate::chainwatch::Seen;
        let script = hex::encode(out_script(net, &hex::decode(l["script"].as_str().unwrap_or("")).unwrap_or_default()));
        return match crate::chainwatch::look(net, &script, txid, vout, l["value"].as_u64().unwrap_or(0)) {
            None => prev.clone(),
            Some(Seen::Pending) => json!({"state": "pending", "confs": 0}),
            Some(Seen::Locked { confs }) => json!({"state": "locked", "confs": confs}),
            Some(Seen::Spent { by, height }) => json!({"state": "spent", "spent_by": by, "spent_height": height, "confs": prev["confs"]}),
        };
    }
    match coins(net, addr) {
        Ok(cs) => {
            if let Some(c) = cs.iter().find(|c| c.0 == txid && c.1 == vout) {
                return json!({"state": "locked", "confs": c.3});
            }
        }
        Err(_) => return prev.clone(),
    }
    match spender(net, txid, vout) {
        Ok(Some((t, h))) => json!({"state": "spent", "spent_by": t, "spent_height": h, "confs": prev["confs"]}),
        // nicht (mehr) unter den Coins und kein bekannter Spender: noch unbestaetigt (ARCADE zeigt nur Bestaetigte)
        // oder ausgegeben, ohne dass der Knoten es sagen kann
        _ if prev["state"] == "locked" => json!({"state": "spent", "confs": prev["confs"]}),
        _ => json!({"state": "pending", "confs": 0}),
    }
}

/// so tief vergraben gilt das Ausgeben einer Sperre als endgueltig (weniger als chainwatch KEEP)
const FINAL: u64 = 100;

/// Ausgegeben: Abholen (Secret) oder Refund? Nur was diese Box selbst gesendet hat, sonst bleibt es "spent"
fn name_spend(rec: &Value, ob: &mut Value) {
    if ob["state"] != "spent" {
        return;
    }
    let Some(by) = ob["spent_by"].as_str().map(str::to_string) else { return };
    let sent = |k: &str| rec["sent"][k].as_str() == Some(by.as_str());
    if sent("refund_a") || sent("refund_b") {
        ob["state"] = json!("refunded");
    } else if sent("redeem_a") || sent("redeem_b") {
        ob["state"] = json!("redeemed");
    }
}

/// Der Waechter hat die Adresse vergessen: die Sperre ist laengst ausgegeben, und zwar durch die Transaktion, die diese
/// Box dafuer gesendet hat (A holt Sperre b ab, B Sperre a). Ohne eine solche: unbekannt, nichts behaupten.
fn forgotten_end(rec: &Value, side: &str) -> Option<Value> {
    let (redeem, refund) = if side == "a" { ("redeem_b", "refund_a") } else { ("redeem_a", "refund_b") };
    [(redeem, "redeemed"), (refund, "refunded")].iter().find_map(|(k, state)| rec["sent"][*k].as_str().map(|t| json!({"state": state, "spent_by": t})))
}

/// Darf eine ausgegebene Sperre als abgeschlossen gelten? Aus dem Abholen von Sperre a kommt das Secret, mit dem A
/// Sperre b abholt: erst wenn es gespeichert ist (oder a an A zurueckging).
fn secret_safe(rec: &Value, side: &str, ob: &Value) -> bool {
    side != "a" || rec["secret"].is_string() || ob["state"] == "refunded"
}

/// Die Ausgabe-Skripte (hex) aller Sperren auf `net`, deren Ende noch nicht gemerkt ist
fn open_scripts(local: &serde_json::Map<String, Value>, net: &str) -> std::collections::BTreeSet<String> {
    let mut out = std::collections::BTreeSet::new();
    for rec in local.values() {
        for side in ["a", "b"] {
            let l = &rec["locks"][side];
            if l["net"] == net && rec["end"][side].is_null() {
                out.insert(hex::encode(out_script(net, &hex::decode(l["script"].as_str().unwrap_or("")).unwrap_or_default())));
            }
        }
    }
    out
}

/// Fuer den Block-Waechter: was er noch nicht vergessen darf
pub fn unfinished(net: &str) -> std::collections::BTreeSet<String> {
    open_scripts(&st().local, net)
}

/// Ist das Ausgeben tief genug vergraben, um es fuer immer zu merken?
fn is_final(ob: &Value, height: Option<u64>) -> bool {
    matches!(ob["state"].as_str(), Some("spent") | Some("redeemed") | Some("refunded"))
        && ob["spent_by"].is_string()
        && ob["spent_height"].as_u64().zip(height).is_some_and(|(s, h)| h >= s + FINAL)
}

fn tick() {
    let rows = crate::arcgit::swap_rows();
    let (local, prev_obs) = {
        let g = st();
        (g.local.clone(), g.obs.clone())
    };
    let mut heights = json!({});
    for c in &CHAINS {
        if let Ok(h) = height(c.net) {
            heights[c.net] = json!(h);
        }
    }
    let mut new_obs: HashMap<String, Value> = HashMap::new();
    new_obs.insert("_h".into(), heights.clone());
    for (id, rec) in &local {
        let row = rows.iter().find(|r| r["id"].as_str() == Some(id.as_str())).cloned().unwrap_or(Value::Null);
        let prev = prev_obs.get(id).cloned().unwrap_or(Value::Null);
        let mut o = json!({"h": heights});
        for side in ["a", "b"] {
            let l = &rec["locks"][side];
            if !l.is_null() {
                // einmal endgueltig ausgegeben bleibt es dabei, auch wenn der Waechter die Sperre spaeter vergisst
                if !rec["end"][side].is_null() {
                    o[side] = rec["end"][side].clone();
                    continue;
                }
                let net = l["net"].as_str().unwrap_or("");
                let mut ob = observe(l, &prev[side]);
                name_spend(rec, &mut ob);
                let mut end = is_final(&ob, heights[net].as_u64()) && secret_safe(rec, side, &ob);
                if ob["state"] == "pending" && crate::chainwatch::follows(net) {
                    let script = hex::encode(out_script(net, &hex::decode(l["script"].as_str().unwrap_or("")).unwrap_or_default()));
                    if let Some(e) = forgotten_end(rec, side).filter(|_| crate::chainwatch::forgot(net, &script)) {
                        ob = e;
                        end = true;
                    }
                }
                if end {
                    let mut g = st();
                    if let Some(r) = g.local.get_mut(id) {
                        r["end"][side] = ob.clone();
                    }
                    save_local(&g);
                    crate::log(&format!("Swap {}: Sperre {side} ({net}) endgueltig {}", &id[..12], ob["state"].as_str().unwrap_or("")));
                }
                o[side] = ob;
            }
        }
        // das Secret aus B's Abholen (wenn B es nicht ueber diese Box gesendet hat)
        if rec["secret"].is_null() && o["a"]["state"] == "spent" {
            if let (Some(t), Some(hh)) = (o["a"]["spent_by"].as_str(), row["take"]["H"].as_str().and_then(|h| hex::decode(h).ok()).and_then(|v| <[u8; 32]>::try_from(v).ok())) {
                let net = rec["locks"]["a"]["net"].as_str().unwrap_or("");
                if let Ok(raw) = rawtx(net, t, o["a"]["spent_height"].as_u64()) {
                    if let Some(s) = find_secret(&raw, net, &hh) {
                        let mut g = st();
                        if let Some(r) = g.local.get_mut(id) {
                            r["secret"] = json!(hex::encode(s));
                        }
                        save_local(&g);
                        crate::log(&format!("Swap {}: Secret aus der Kette gelesen", &id[..12]));
                    }
                }
            }
        }
        new_obs.insert(id.clone(), o.clone());
        // A's Abholen, sobald das Secret da ist (solange HTLC_B gesperrt ist)
        if o["b"]["state"] == "locked" || o["b"]["state"] == "pending" {
            let has_secret = st().local.get(id).is_some_and(|r| !r["secret"].is_null() && r["sent"]["redeem_a"].is_null());
            if has_secret {
                finish_maker(id);
            }
        }
        // Refunds nach Ablauf der Frist
        for (side, kind) in [("a", "refund_a"), ("b", "refund_b")] {
            let l = &rec["locks"][side];
            if l.is_null() || o[side]["state"] != "locked" || !rec["sent"][kind].is_null() || rec["pre"][kind].is_null() {
                continue;
            }
            let net = l["net"].as_str().unwrap_or("");
            if heights[net].as_u64().unwrap_or(0) < l["t"].as_u64().unwrap_or(u64::MAX) {
                continue;
            }
            let pre = &rec["pre"][kind];
            let (Ok(script), Ok(sig)) = (hex::decode(pre["script"].as_str().unwrap_or("")), hex::decode(pre["sig"].as_str().unwrap_or(""))) else { continue };
            let Ok(raw) = assemble(&pre["tx"], &script, &sig, None, segwit(net)) else { continue };
            match broadcast(net, &raw) {
                Ok(txid) => {
                    let mut g = st();
                    if let Some(r) = g.local.get_mut(id) {
                        r["sent"][kind] = json!(txid);
                    }
                    save_local(&g);
                    crate::log(&format!("Swap {}: Refund {side} gesendet ({net}): {txid}", &id[..12]));
                    let who = if side == "a" { row["maker"].as_str() } else { row["take"]["taker"].as_str().or(rec["b"]["taker"].as_str()) };
                    if let Some(w) = who {
                        notify(w, "refund", "Swap refunded", "Your locked coins went back to you.", id, 3600);
                    }
                }
                Err(e) => crate::log(&format!("Swap {}: Refund {side} abgelehnt: {e}", &id[..12])),
            }
        }
        // Benachrichtigungen bei Wechseln
        let pushed = |k: &str| st().local.get(id).is_some_and(|r| r["pushed"][k] == true);
        let mark = |k: &str| {
            let mut g = st();
            if let Some(r) = g.local.get_mut(id) {
                r["pushed"][k] = json!(true);
            }
            save_local(&g);
        };
        if row["state"] == "taken" && rec["locks"]["a"].is_null() && o["b"]["state"] == "locked" && !pushed("taken") {
            if let Some(m) = row["maker"].as_str() {
                notify(m, "taken", "Swap offer taken", "Your swap offer was taken. Lock your side now - you have up to 2 hours.", id, 2 * 3600);
            }
            mark("taken");
        }
        if !rec["locks"]["a"].is_null() && o["a"]["state"] == "locked" && rec["secret"].is_null() && !pushed("alocked") {
            let need = ch(rec["locks"]["a"]["net"].as_str().unwrap_or("")).map_or(1, |c| c.confs);
            if o["a"]["confs"].as_u64().unwrap_or(0) >= need {
                if let Some(t) = row["take"]["taker"].as_str() {
                    notify(t, "collect", "Collect your swap", "The other side has locked. Collect your coins now.", id, 6 * 3600);
                }
                mark("alocked");
            }
        }
    }
    st().obs = new_obs;
}

/// Der Waechter: alle 20 Sekunden
pub fn run() {
    loop {
        if enabled() {
            tick();
        }
        std::thread::sleep(std::time::Duration::from_secs(20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use k256::ecdsa::SigningKey;

    fn key(n: u8) -> (SigningKey, Vec<u8>) {
        let sk = SigningKey::from_slice(&[n; 32]).unwrap();
        let pk = sk.verifying_key().to_encoded_point(true).as_bytes().to_vec();
        (sk, pk)
    }

    fn sign_h(sk: &SigningKey, h: &[u8; 32]) -> Vec<u8> {
        let (sig, _) = sk.sign_prehash_recoverable(h).unwrap();
        let sig = sig.normalize_s().unwrap_or(sig);
        let mut v = sig.to_der().as_bytes().to_vec();
        v.push(1);
        v
    }

    /// Dieselben Werte rechnet der Browser (web/arcade/swap.js, mit node --jitless nachgerechnet 2026-12-08):
    /// Skript, Ausgabe-Skripte und beide Signatur-Hashes muessen Byte fuer Byte gleich sein
    #[test]
    fn browser_computes_the_same() {
        let pk = |n: u8| key(n).1;
        let s = htlc_script(&[1; 32], &pk(1), &pk(2), 13_100);
        assert_eq!(hex::encode(&pk(1)), "031b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f");
        assert_eq!(hex::encode(&s), "6382012088a82001010101010101010101010101010101010101010101010101010101010101018821031b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f67022c33b17521024d4b6cd1361032ca9bd2aeb9d900aa4d45d9ead80ac9423374c451a7254d076668ac");
        assert_eq!(hex::encode(out_script("arctest", &s)), "a914df218be0a3383796adaf46ccdef01d80406c6c0f87");
        assert_eq!(hex::encode(out_script("ltctest", &s)), "0020ff5ec5a32e4807b895620c37360a25333dc5f7120084dc3afa71fbe4e088b3f1");
        let tx = |seg: bool| json!({"version": if seg { 2 } else { 1 }, "locktime": 13_100, "inputs": [{"txid": "03".repeat(32), "vout": 1, "amount": 10_000_000u64, "sequence": 0xffff_fffeu32, "script": hex::encode(&s)}],
            "outputs": [{"value": 9_990_000u64, "script": format!("0014{}", "11".repeat(20))}]});
        assert_eq!(hex::encode(sighash(&tx(false), &s, false).unwrap()), "daedb620ba18b55c761aae2e443ac30e400cc42c4f7ee52f28205329de82e735");
        assert_eq!(hex::encode(sighash(&tx(true), &s, true).unwrap()), "de107eefd0b3ff9d59e91231f74aaa13e8caa56a25d6910ef015f38f0f557151");
        // Kotia: die Zeit steht nach der Version, auch im Signatur-Hash (Browser 2026-12-09)
        let mut kt = tx(false);
        kt["time"] = json!(1_796_000_000u64);
        assert_eq!(hex::encode(sighash(&kt, &s, false).unwrap()), "e86c367802c14c14e1ea5b69bc50269268e21f1a1ac66bab1210baa8ad88a4e7");
        // und die Signatur des Browsers (noble, Schluessel 2 x 32) nimmt die Box an
        let sig = hex::decode("304402203944d2b057673c8d9d0ff0c65c3327ccddd1c35fefc39645102c5dc1df9450e70220465500593f58abe3b5931329e62e204488eccf902745ac40a2072bf3d0b9fc7401").unwrap();
        assert!(sig_ok(&sighash(&tx(true), &s, true).unwrap(), &sig, &pk(2)));
    }
    #[test]
    fn payloads_round_trip() {
        let (_, pk) = key(3);
        let pubk: [u8; 33] = pk.clone().try_into().unwrap();
        for r in [
            Rec::Offer { x: 1, n: 5_000_000, y: 2, m: 123_456, dmin: 6, pubk, exp: 14_000 },
            Rec::Take { offer: [7; 32], h: [9; 32], d: 8, pubk, lock: [1; 32], vout: 1, t: 2_900_000 },
            Rec::Cancel { offer: [5; 32] },
        ] {
            let e = encode(&r);
            assert!(crate::MARKER.len() + crate::msgs::anydata_bytes(&e).len() <= 1028);
            assert_eq!(parse(&e), Some(r));
        }
        assert_eq!(parse(b"SWAP\x01\x01short"), None);
        assert_eq!(parse(b"INSC\x01\x01"), None);
        assert!(offer_ok(1, 1, 2, 1, 6, &pk, 101, 100));
        assert!(!offer_ok(1, 1, 1, 1, 6, &pk, 101, 100)); // dieselbe Kette
        assert!(!offer_ok(1, 1, 2, 1, 1, &pk, 101, 100)); // Frist zu kurz
        assert!(!offer_ok(1, 1, 2, 1, 6, &pk, 100 + VALID_MAX_BLOCKS + 1, 100));
        assert!(take_ok(6, 6, &pk) && !take_ok(5, 6, &pk) && !take_ok(49, 6, &pk));
    }

    #[test]
    fn a_finished_swap_stays_finished() {
        let rec = json!({"sent": {"redeem_a": "aa", "redeem_b": "bb"}});
        let mut ob = json!({"state": "spent", "spent_by": "aa", "spent_height": 1000, "confs": 3});
        name_spend(&rec, &mut ob);
        assert_eq!(ob["state"], "redeemed");
        assert!(!is_final(&ob, None) && !is_final(&ob, Some(1099)) && is_final(&ob, Some(1100)));
        // im Mempool ausgegeben oder noch gesperrt: nie endgueltig
        assert!(!is_final(&json!({"state": "spent", "spent_by": "aa", "spent_height": null}), Some(9999)));
        assert!(!is_final(&json!({"state": "locked", "confs": 500}), Some(9999)));
        // vergessen: jede Sperre mit der Transaktion, die sie ausgab; ohne eigene Sendung keine Behauptung
        assert_eq!(forgotten_end(&rec, "b").unwrap(), json!({"state": "redeemed", "spent_by": "aa"}));
        assert_eq!(forgotten_end(&rec, "a").unwrap(), json!({"state": "redeemed", "spent_by": "bb"}));
        assert_eq!(forgotten_end(&json!({"sent": {"refund_b": "cc"}}), "b").unwrap()["state"], "refunded");
        assert!(forgotten_end(&json!({"sent": {"refund_b": "cc"}}), "a").is_none());
        assert!(forgotten_end(&json!({"sent": {}}), "b").is_none());
        // ein Stand ohne "end" (vor dieser Fassung) nimmt es auf
        let mut old = rec.clone();
        old["end"]["b"] = ob;
        assert_eq!(old["end"]["b"]["state"], "redeemed");
        assert!(old["end"]["a"].is_null());
    }

    #[test]
    fn a_lock_is_held_until_the_secret_is_stored() {
        let spent = json!({"state": "spent", "spent_by": "bb", "spent_height": 1});
        assert!(!secret_safe(&json!({}), "a", &spent));
        assert!(secret_safe(&json!({"secret": "07"}), "a", &spent));
        assert!(secret_safe(&json!({}), "a", &json!({"state": "refunded"})));
        assert!(secret_safe(&json!({}), "b", &spent));
        let script = htlc_script(&[1; 32], &key(1).1, &key(2).1, 1_600_000);
        let out = hex::encode(out_script("main", &script));
        let mut local = serde_json::Map::new();
        local.insert("x".into(), json!({"locks": {"a": {"net": "main", "script": hex::encode(&script)}}}));
        assert!(open_scripts(&local, "main").contains(&out));
        assert!(open_scripts(&local, "kot").is_empty());
        local["x"]["end"]["a"] = spent;
        assert!(open_scripts(&local, "main").is_empty());
    }

    #[test]
    fn timing_rules() {
        let (a, l, b) = (ch("arctest").unwrap(), ch("ltctest").unwrap(), ch("btctest").unwrap());
        assert_eq!(blocks_for(a, 3600), 30);
        assert_eq!(blocks_for(b, 3600), 8);
        // frisch angenommen: d = 6 -> T_B = 14 h * 1.25; A darf sperren
        let t_b = 1000 + blocks_for(l, t_b_secs(6));
        assert!(a_may_lock(l, a, t_b, 1000, 6));
        // 7 Stunden spaeter nicht mehr (17.5 h - 7 h < 7.5 h + 4 h)
        assert!(!a_may_lock(l, a, t_b, 1000 + 7 * 24, 6));
        assert!(a_may_lock(l, b, 1000 + blocks_for(l, t_b_secs(2)), 1000, 2));
    }

    #[test]
    fn addresses() {
        let s = htlc_script(&[1; 32], &key(1).1, &key(2).1, 13_100);
        assert_eq!(s.len(), 6 + 33 + 1 + 34 + 1 + 3 + 2 + 34 + 2);
        let a = htlc_address("ltctest", &s).unwrap();
        assert!(a.starts_with("tltc1q") && a.len() == 64, "{a}");
        // die Adresse liest sich wieder als P2WSH dieses Skripts
        let p = crate::wallets::params("ltctest").unwrap();
        assert_eq!(crate::wallets::script_to(p, &a).unwrap(), hex::encode(out_script("ltctest", &s)));
        let b = htlc_address("btctest", &s).unwrap();
        assert!(b.starts_with("tb1q"), "{b}");
        let c = htlc_address("arctest", &s).unwrap();
        let pa = crate::wallets::params("arctest").unwrap();
        assert_eq!(crate::wallets::script_to(pa, &c).unwrap(), hex::encode(out_script("arctest", &s)));
        assert_eq!(scriptnum(128), vec![0x80, 0]);
        assert_eq!(scriptnum(13_100), vec![0x2c, 0x33]);
    }

    /// ARCADE: Abholen mit S und Refund nach T laufen durch die Skript-Pruefung der Kette (arcade-arc)
    #[test]
    fn arcade_spends_verify() {
        use arcade_arc::script::{verify_input, Rules};
        let (sk_r, pk_r) = key(11);
        let (sk_f, pk_f) = key(12);
        let secret = [42u8; 32];
        let h = crate::sha256(&secret);
        let script = htlc_script(&h, &pk_r, &pk_f, 500);
        let lock = json!({"txid": hex::encode([3u8; 32]), "vout": 0, "value": 10_000_000u64, "script": hex::encode(&script), "t": 500});
        let to = crate::p2pkh_script(&crate::hash160(&pk_r));
        let coin = out_script("arctest", &script);
        let run = |tx: &Value, sig: &[u8], s: Option<&[u8]>| {
            let raw = hex::decode(assemble(tx, &script, sig, s, false).unwrap()).unwrap();
            let t = arcade_chain::Tx::parse_with(&raw, &crate::arc::params().format).unwrap();
            let mut checks = 0;
            verify_input(&t, 0, &coin, &mut checks, Rules::ALL)
        };
        let tx = spend_tx("arctest", &lock, &to, false).unwrap();
        let hs = sighash(&tx, &script, false).unwrap();
        let sig = sign_h(&sk_r, &hs);
        assert!(sig_ok(&hs, &sig, &pk_r));
        assert!(run(&tx, &sig, Some(&secret)).is_ok());
        assert!(run(&tx, &sig, Some(&[43u8; 32])).is_err());
        let mut long = secret.to_vec();
        long.push(0);
        assert!(run(&tx, &sig, Some(&long)).is_err());
        // Refund: nur mit dem Refund-Schluessel und nLockTime >= T
        let rtx = spend_tx("arctest", &lock, &to, true).unwrap();
        let rs = sign_h(&sk_f, &sighash(&rtx, &script, false).unwrap());
        assert!(run(&rtx, &rs, None).is_ok());
        let wrong = sign_h(&sk_r, &sighash(&rtx, &script, false).unwrap());
        assert!(run(&rtx, &wrong, None).is_err());
        let mut early = rtx.clone();
        early["locktime"] = json!(499);
        let es = sign_h(&sk_f, &sighash(&early, &script, false).unwrap());
        assert!(run(&early, &es, None).is_err());
        // das Secret liest sich aus der Abhol-Transaktion
        let raw = hex::decode(assemble(&tx, &script, &sig, Some(&secret), false).unwrap()).unwrap();
        assert_eq!(find_secret(&raw, "arctest", &h), Some(secret));
    }

    /// Pepecoin und Kotia (P2SH): Abholen und Refund laufen durch Bitcoin Cores Skript-Pruefung mit den Regeln der Kette;
    /// Kotia mit der Zeit im Signatur-Hash
    #[test]
    fn pepecoin_and_kotia_spends_verify() {
        let (sk_r, pk_r) = key(31);
        let (sk_f, pk_f) = key(32);
        let secret = [5u8; 32];
        let h = crate::sha256(&secret);
        let script = htlc_script(&h, &pk_r, &pk_f, 1_600_000);
        let to = crate::p2pkh_script(&crate::hash160(&pk_r));
        // P2SH, DERSIG, CLTV; Kotia dazu LOW_S und NULLDUMMY (chains/kot/src/kotia.rs script_flags)
        for (net, flags) in [("main", 1u32 | 1 << 2 | 1 << 9), ("kot", 1 | 1 << 2 | 1 << 3 | 1 << 4 | 1 << 9 | 1 << 29)] {
            let lock = json!({"txid": hex::encode([4u8; 32]), "vout": 1, "value": 500_000_000u64, "script": hex::encode(&script), "t": 1_600_000, "at": 1_796_000_000u64});
            let coin = out_script(net, &script);
            assert_eq!(coin.len(), 23);
            let p = crate::wallets::params(net).unwrap();
            assert_eq!(crate::wallets::script_to(p, &htlc_address(net, &script).unwrap()).unwrap(), hex::encode(&coin));
            let check = |tx: &Value, sig: &[u8], s: Option<&[u8]>| -> bool {
                let raw = hex::decode(assemble(tx, &script, sig, s, segwit(net)).unwrap()).unwrap();
                let t = arcade_chain::Tx::parse_with(&raw, &p.format).unwrap();
                assert_eq!(t.time.is_some(), net == "kot");
                match t.time {
                    Some(time) => {
                        let mut plain = t.clone();
                        plain.time = None;
                        bitcoinconsensus::verify_with_flags_and_tx_time(&coin, 500_000_000, &plain.encode_legacy(), 0, flags, time).is_ok()
                    }
                    None => bitcoinconsensus::verify_with_flags(&coin, 500_000_000, &raw, None, 0, flags).is_ok(),
                }
            };
            let tx = spend_tx(net, &lock, &to, false).unwrap();
            assert_eq!(tx["version"], 1);
            let sig = sign_h(&sk_r, &sighash(&tx, &script, false).unwrap());
            assert!(check(&tx, &sig, Some(&secret)), "{net}: collect");
            assert!(!check(&tx, &sig, Some(&[8u8; 32])), "{net}: wrong secret");
            let rtx = spend_tx(net, &lock, &to, true).unwrap();
            let rs = sign_h(&sk_f, &sighash(&rtx, &script, false).unwrap());
            assert!(check(&rtx, &rs, None), "{net}: refund");
            let mut early = rtx.clone();
            early["locktime"] = json!(1_599_999);
            let es = sign_h(&sk_f, &sighash(&early, &script, false).unwrap());
            assert!(!check(&early, &es, None), "{net}: refund too early");
            let wrong = sign_h(&sk_r, &sighash(&rtx, &script, false).unwrap());
            assert!(!check(&rtx, &wrong, None), "{net}: refund with the other key");
            let raw = hex::decode(assemble(&tx, &script, &sig, Some(&secret), false).unwrap()).unwrap();
            assert!(raw.len() <= 380, "{net}: {} bytes, the fee counts 380", raw.len());
            assert_eq!(find_secret(&raw, net, &h), Some(secret));
        }
    }

    /// tLTC/tBTC: Abholen und Refund laufen durch die Skript-Pruefung von Bitcoin Core (libbitcoinconsensus, P2WSH, BIP143)
    #[test]
    fn segwit_spends_verify() {
        let (sk_r, pk_r) = key(21);
        let (sk_f, pk_f) = key(22);
        let secret = [7u8; 32];
        let h = crate::sha256(&secret);
        let script = htlc_script(&h, &pk_r, &pk_f, 3_000_000);
        let lock = json!({"txid": hex::encode([4u8; 32]), "vout": 1, "value": 50_000u64, "script": hex::encode(&script), "t": 3_000_000});
        let to = format!("0014{}", hex::encode(crate::hash160(&pk_r)));
        let coin = out_script("ltctest", &script);
        let check = |tx: &Value, sig: &[u8], s: Option<&[u8]>| -> bool {
            let raw = hex::decode(assemble(tx, &script, sig, s, true).unwrap()).unwrap();
            bitcoinconsensus::verify_with_flags(&coin, 50_000, &raw, None, 0, bitcoinconsensus::VERIFY_ALL_PRE_TAPROOT).is_ok()
        };
        let tx = spend_tx("ltctest", &lock, &to, false).unwrap();
        let sig = sign_h(&sk_r, &sighash(&tx, &script, true).unwrap());
        assert!(check(&tx, &sig, Some(&secret)));
        assert!(!check(&tx, &sig, Some(&[8u8; 32])));
        let rtx = spend_tx("ltctest", &lock, &to, true).unwrap();
        let rs = sign_h(&sk_f, &sighash(&rtx, &script, true).unwrap());
        assert!(check(&rtx, &rs, None));
        let raw = hex::decode(assemble(&tx, &script, &sig, Some(&secret), true).unwrap()).unwrap();
        assert_eq!(find_secret(&raw, "ltctest", &h), Some(secret));
    }
}
