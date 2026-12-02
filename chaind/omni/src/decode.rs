//! Omni erkennen und auslesen: Klasse (A/B/C), Absender, Empfaenger (Referenz), Nutzlast - genau wie
//! parseTransaction() von OmniLite 0.18.1 / Omni Core (omnicore.cpp), Spezifikation /state/log/omni-decoder-spec.md
//! (Abschnitte 1-4; die Felder je Typ stehen in payload.rs).
//!
//! Was hier hineinkommt: die Transaktion, die Muenzen, die ihre Eingaenge ausgeben (Skript und Betrag, in der
//! Reihenfolge der Eingaenge, so wie der chaind-Index sie beim Eintragen kennt), die Hoehe und das Omni-Netz.

use crate::base58;
use crate::params::OmniNet;
use arcade_chain::Tx;
use std::collections::BTreeMap;

/// Die Groesse eines Class-A-Pakets, eines Class-B-Pakets, die Pakete hoechstens
const PACKET_SIZE_CLASS_A: usize = 19;
const PACKET_SIZE: usize = 31;
const MAX_PACKETS: usize = 255;
/// So viel Nutzlast hoechstens (MAX_PACKETS * PACKET_SIZE; mehr wird abgeschnitten)
pub const MAX_PAYLOAD: usize = MAX_PACKETS * PACKET_SIZE;
/// Die Marke am Anfang des ersten Pushs eines Class-C-OP_RETURN
pub const MARKER: &[u8; 4] = b"omni";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    A,
    B,
    C,
}

/// Was der Parser liefert
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parsed {
    /// Eine Omni-Transaktion (rc 0): weiter zum Auslesen der Felder (payload.rs)
    Omni(Found),
    /// Class A ohne gueltiges Datenpaket (rc 1): moeglicherweise eine DEx-Zahlung
    DexPayment { sender: String, fee: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub class: Class,
    pub sender: String,
    /// die Referenz (Empfaenger), leer wenn keine
    pub reference: String,
    /// die Nutzlast: Class C genau, Class B 30 Bytes je Paket (mit Fuellbytes), Class A 19 Bytes
    pub payload: Vec<u8>,
    /// Summe aller Eingaenge minus Summe aller Ausgaenge
    pub fee: u64,
}

// ------------------------------------------------------------------ Skripte

/// Was SafeSolver in einem Skript erkennt (omnicore/script.cpp)
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Kind {
    P2pkh([u8; 20]),
    P2sh([u8; 20]),
    Multisig,
    NullData,
    /// erkannt, aber nie zulaessig (P2PK, Segwit v0)
    Other,
}

/// Ein Opcode mit seinen Daten (Pushes) und wo es weitergeht
fn get_op(s: &[u8], at: usize) -> Option<(u8, &[u8], usize)> {
    let op = *s.get(at)?;
    let (n, start) = match op {
        0x00..=0x4b => (op as usize, at + 1),
        0x4c => (*s.get(at + 1)? as usize, at + 2),
        0x4d => (u16::from_le_bytes(s.get(at + 1..at + 3)?.try_into().ok()?) as usize, at + 3),
        0x4e => (u32::from_le_bytes(s.get(at + 1..at + 5)?.try_into().ok()?) as usize, at + 5),
        _ => return Some((op, &[], at + 1)),
    };
    let data = s.get(start..start.checked_add(n)?)?;
    Some((op, data, start + n))
}

/// Alle Opcodes; None bei einem abgeschnittenen Push
fn ops(s: &[u8]) -> Option<Vec<(u8, &[u8])>> {
    let mut v = Vec::new();
    let mut at = 0;
    while at < s.len() {
        let (op, d, next) = get_op(s, at)?;
        v.push((op, d));
        at = next;
    }
    Some(v)
}

/// Die Daten-Pushes (Opcodes 0x00..=0x4e, OP_0 als leerer Push), wie GetScriptPushes; None wenn das Skript nicht liest
pub(crate) fn script_pushes(s: &[u8], skip_first: bool) -> Option<Vec<Vec<u8>>> {
    let mut v: Vec<Vec<u8>> = ops(s)?.into_iter().filter(|(op, _)| *op <= 0x4e).map(|(_, d)| d.to_vec()).collect();
    if skip_first && !v.is_empty() {
        v.remove(0);
    }
    Some(v)
}

/// OP_0 und OP_1..OP_16 als Zahl
fn small_int(op: u8) -> Option<u8> {
    match op {
        0x00 => Some(0),
        0x51..=0x60 => Some(op - 0x50),
        _ => None,
    }
}

/// SafeSolver: None = nicht standard
pub(crate) fn kind(s: &[u8]) -> Option<Kind> {
    if s.len() == 23 && s[0] == 0xa9 && s[1] == 0x14 && s[22] == 0x87 {
        return Some(Kind::P2sh(s[2..22].try_into().unwrap()));
    }
    // Witness-Programm: v0 mit 20 oder 32 Bytes ist erkannt (nie zulaessig), alles andere nicht standard
    if (4..=42).contains(&s.len()) && (s[0] == 0x00 || (0x51..=0x60).contains(&s[0])) && s[1] as usize + 2 == s.len() {
        return (s[0] == 0x00 && (s.len() == 22 || s.len() == 34)).then_some(Kind::Other);
    }
    if s.len() >= 2 && s[0] == 0x6a {
        let rest = ops(&s[1..])?;
        return rest.iter().all(|(op, _)| *op <= 0x60).then_some(Kind::NullData);
    }
    let o = ops(s)?;
    // P2PK: <33..65 Bytes> OP_CHECKSIG
    if o.len() == 2 && o[0].0 <= 0x4e && (33..=65).contains(&o[0].1.len()) && o[1].0 == 0xac {
        return Some(Kind::Other);
    }
    if s.len() == 25 && s[0] == 0x76 && s[1] == 0xa9 && s[2] == 0x14 && s[23] == 0x88 && s[24] == 0xac {
        return Some(Kind::P2pkh(s[3..23].try_into().unwrap()));
    }
    // MULTISIG: m <Schluessel 33..65>... n OP_CHECKMULTISIG, 1 <= m <= n == Schluessel
    if o.len() >= 4 && o[o.len() - 1].0 == 0xae {
        let m = small_int(o[0].0)?;
        let n = small_int(o[o.len() - 2].0)?;
        let keys = &o[1..o.len() - 2];
        if keys.iter().all(|(op, d)| *op <= 0x4e && (33..=65).contains(&d.len())) && m >= 1 && n >= 1 && m <= n && keys.len() == n as usize {
            return Some(Kind::Multisig);
        }
    }
    None
}

/// Core's MatchMultisig (fuer die Class-B-Schluessel): gueltige Schluesselgroessen und -praefixe
fn core_multisig_keys(s: &[u8]) -> Option<Vec<Vec<u8>>> {
    let o = ops(s)?;
    if o.len() < 4 || o[o.len() - 1].0 != 0xae {
        return None;
    }
    let m = match o[0].0 {
        0x51..=0x60 => o[0].0 - 0x50,
        _ => return None,
    };
    let n = match o[o.len() - 2].0 {
        0x51..=0x60 => o[o.len() - 2].0 - 0x50,
        _ => return None,
    };
    let keys = &o[1..o.len() - 2];
    let valid = |d: &[u8]| (d.len() == 33 && (d[0] == 2 || d[0] == 3)) || (d.len() == 65 && matches!(d[0], 4 | 6 | 7));
    if keys.len() != n as usize || n < m || !keys.iter().all(|(op, d)| *op <= 0x4e && valid(d)) {
        return None;
    }
    Some(keys.iter().map(|(_, d)| d.to_vec()).collect())
}

// ------------------------------------------------------------------ Adressen

impl OmniNet {
    fn input_allowed(&self, k: &Kind, height: u32) -> bool {
        match k {
            Kind::P2pkh(_) => true,
            Kind::P2sh(_) => height >= self.scripthash_block,
            _ => false,
        }
    }

    /// IsAllowedOutputType; `nulldata` = NULLDATA_BLOCK, wie es gerade gilt (Feature 1 kann es aendern, Etappe 3d)
    fn output_allowed(&self, k: &Kind, height: u32, nulldata: i64) -> bool {
        match k {
            Kind::P2pkh(_) | Kind::Multisig => true,
            Kind::P2sh(_) => height >= self.scripthash_block,
            Kind::NullData => height as i64 >= nulldata,
            Kind::Other => false,
        }
    }

    /// Die Adresse eines P2PKH-/P2SH-Skripts (P2SH in der Form, die Omni schreibt: OmniLite M/Q)
    pub(crate) fn address(&self, k: &Kind) -> Option<String> {
        match k {
            Kind::P2pkh(h) => Some(base58::encode_check(self.p2pkh, h)),
            Kind::P2sh(h) => Some(base58::encode_check(self.p2sh, h)),
            _ => None,
        }
    }

    /// Ist das Skript ein P2PKH an die Exodus-Adresse (nur so zaehlt Exodus bei der Klasse)?
    fn is_exodus_p2pkh(&self, k: &Kind) -> bool {
        let (v, h) = self.exodus_hash();
        matches!(k, Kind::P2pkh(x) if v == self.p2pkh && *x == h)
    }
}

/// ExtractDestination + EncodeDestination (Omni Core script/standard.cpp 45-56, 156-198) fuer die DEx-Zahlung: P2PKH,
/// P2SH und P2PK (gueltige Schluesselgroesse, als P2PKH des Schluessels). Segwit-Ziele (bech32) und alles andere: None;
/// ein bech32-Ziel kann nie ein Verkaeufer sein, weil Absender nur P2PKH/P2SH sind (Spezifikation 3c §11).
pub(crate) fn destination(net: &OmniNet, s: &[u8]) -> Option<String> {
    let p2pk = |n: usize| s.len() == n + 2 && s[0] as usize == n && s[n + 1] == 0xac;
    let valid_size = |k: &[u8]| match k[0] {
        2 | 3 => k.len() == 33,
        4 | 6 | 7 => k.len() == 65,
        _ => false,
    };
    // Solver: P2SH zuerst (kind), dann P2PK, dann P2PKH
    if let Some(k @ Kind::P2sh(_)) = kind(s) {
        return net.address(&k);
    }
    for n in [65usize, 33] {
        if p2pk(n) {
            let key = &s[1..n + 1];
            return if valid_size(key) { net.address(&Kind::P2pkh(arcade_chain::hash::hash160(key))) } else { None };
        }
    }
    if s.len() == 25 && s[0] == 0x76 && s[1] == 0xa9 && s[2] == 0x14 && s[23] == 0x88 && s[24] == 0xac {
        return net.address(&Kind::P2pkh(s[3..23].try_into().unwrap()));
    }
    None
}

// ------------------------------------------------------------------ Parser

/// Die Klasse einer Transaktion (GetEncodingClass), None ohne Marke
pub fn class(net: &OmniNet, tx: &Tx, height: u32) -> Option<Class> {
    class_at(net, tx, height, net.nulldata_block as i64)
}

pub(crate) fn class_at(net: &OmniNet, tx: &Tx, height: u32, nd: i64) -> Option<Class> {
    let (mut exodus, mut multisig, mut opreturn, mut money) = (false, false, false, false);
    // die Kauf-Adresse zaehlt nur, wo sie nicht Exodus ist (moneyman); sonst ist sie schon "exodus"
    let sale = net.moneyman.is_some().then(|| crate::base58::decode_check(net.sale_address(height))).flatten();
    for o in &tx.outputs {
        let Some(k) = kind(&o.script_pubkey) else { continue };
        if !net.output_allowed(&k, height, nd) {
            continue;
        }
        match k {
            Kind::P2pkh(h) => {
                exodus |= net.is_exodus_p2pkh(&k);
                money |= sale.as_ref().is_some_and(|v| v[0] == net.p2pkh && v[1..] == h[..]);
            }
            Kind::Multisig => multisig = true,
            Kind::NullData => {
                if let Some(p) = script_pushes(&o.script_pubkey, false) {
                    if p.first().is_some_and(|f| f.len() >= 4 && f[..4] == MARKER[..]) {
                        opreturn = true;
                    }
                }
            }
            _ => {}
        }
    }
    if opreturn {
        Some(Class::C)
    } else if exodus && multisig {
        Some(Class::B)
    } else if exodus || money {
        Some(Class::A)
    } else {
        None
    }
}

/// Die SHA256-Kette der Class-B-Verschleierung (PrepareObfuscatedHashes): h[1] = SHA256(Absender),
/// h[j] = SHA256(GROSS-HEX(h[j-1]))
pub fn obfuscation_hashes(sender: &str, n: usize) -> Vec<[u8; 32]> {
    let mut v = Vec::with_capacity(n);
    let mut h = arcade_chain::hash::sha256(sender.as_bytes());
    for _ in 0..n {
        v.push(h);
        let hex: String = h.iter().map(|b| format!("{b:02X}")).collect();
        h = arcade_chain::hash::sha256(hex.as_bytes());
    }
    v
}

/// Die Class-C-Nutzlast einer Transaktion (alle OP_RETURN mit Marke, aneinandergehaengt, hoechstens MAX_PAYLOAD);
/// haengt nicht vom Absender ab
pub fn class_c_payload(net: &OmniNet, tx: &Tx, height: u32) -> Vec<u8> {
    class_c_payload_at(net, tx, height, net.nulldata_block as i64)
}

fn class_c_payload_at(net: &OmniNet, tx: &Tx, height: u32, nd: i64) -> Vec<u8> {
    let mut payload = Vec::new();
    for o in &tx.outputs {
        let Some(k) = kind(&o.script_pubkey) else { continue };
        if k != Kind::NullData || !net.output_allowed(&k, height, nd) {
            continue;
        }
        let Some(pushes) = script_pushes(&o.script_pubkey, false) else { continue };
        if !pushes.first().is_some_and(|f| f.len() >= 4 && f[..4] == MARKER[..]) {
            continue;
        }
        for (i, p) in pushes.iter().enumerate() {
            payload.extend_from_slice(if i == 0 { &p[4..] } else { p });
        }
    }
    payload.truncate(MAX_PAYLOAD);
    payload
}

/// Eine Transaktion lesen (parseTransaction). `spent[i]` = (Skript, Betrag) der Muenze, die Eingang i ausgibt.
/// None = kein Omni (keine Marke, ungueltiger Absender, Coinbase, ...).
pub fn parse(net: &OmniNet, tx: &Tx, spent: &[(Vec<u8>, u64)], height: u32) -> Option<Parsed> {
    parse_at(net, tx, spent, height, net.nulldata_block as i64)
}

/// parse mit dem NULLDATA_BLOCK, der gerade gilt (der Stand liest ihn je Transaktion, Feature 1)
pub fn parse_at(net: &OmniNet, tx: &Tx, spent: &[(Vec<u8>, u64)], height: u32, nd: i64) -> Option<Parsed> {
    if height < net.start {
        return None;
    }
    let class = class_at(net, tx, height, nd)?;
    // die Muenzen der Eingaenge muessen alle da sein (die Coinbase hat keine)
    if spent.len() != tx.inputs.len() || spent.is_empty() || tx.inputs.iter().all(|i| i.prevout.vout == u32::MAX && i.prevout.txid.0 == [0u8; 32]) {
        return None;
    }
    let in_all: u64 = spent.iter().map(|(_, v)| *v).sum();
    let out_all: u64 = tx.outputs.iter().map(|o| o.value).sum();
    let fee = in_all.wrapping_sub(out_all);
    // Absender: A/B die groesste Summe je Adresse (Gleichstand: der kleinste Adresstext), C der erste Eingang
    let sender = match class {
        Class::A | Class::B => {
            let mut sum: BTreeMap<String, u64> = BTreeMap::new();
            for (script, value) in spent {
                let k = kind(script)?;
                if !net.input_allowed(&k, height) {
                    return None;
                }
                *sum.entry(net.address(&k)?).or_default() += value;
            }
            let mut best = String::new();
            let mut max = 0u64;
            for (a, s) in &sum {
                if *s > max {
                    max = *s;
                    best = a.clone();
                }
            }
            if best.is_empty() {
                return None;
            }
            best
        }
        Class::C => {
            let k = kind(&spent[0].0)?;
            if !net.input_allowed(&k, height) {
                return None;
            }
            net.address(&k)?
        }
    };
    let exodus = net.exodus;
    // Kandidaten fuer die Referenz: P2PKH/P2SH-Ausgaenge (zulaessig), nicht an Exodus, in Reihenfolge
    let mut cand: Vec<(String, [u8; 20], u64)> = Vec::new();
    for o in &tx.outputs {
        let Some(k) = kind(&o.script_pubkey) else { continue };
        if !net.output_allowed(&k, height, nd) {
            continue;
        }
        let h = match k {
            Kind::P2pkh(h) | Kind::P2sh(h) => h,
            _ => continue,
        };
        let a = net.address(&k)?;
        if a != exodus {
            cand.push((a, h, o.value));
        }
    }
    let mut reference = String::new();
    let mut payload: Vec<u8> = Vec::new();
    match class {
        Class::A => {
            // Schritt 1: das Datenpaket (Bytes 1..9 des Hashs = 00..01 oder 00..02), hoechstens eins
            let mut data: Option<(usize, u8, u64)> = None;
            let mut data_addr = String::new();
            for (k, (a, h, v)) in cand.iter().enumerate() {
                if h[1..8] == [0u8; 7] && (h[8] == 1 || h[8] == 2) {
                    if data.is_none() {
                        data = Some((k, h[0], *v));
                        data_addr = a.clone();
                    } else {
                        data_addr.clear();
                        break;
                    }
                }
            }
            let mut ref_addr = String::new();
            if !data_addr.is_empty() {
                let (_, seq, dval) = data.unwrap();
                let want = seq.wrapping_add(1);
                for (a, h, _) in &cand {
                    if *a != data_addr && *a != exodus && h[0] == want {
                        if ref_addr.is_empty() {
                            ref_addr = a.clone();
                        } else {
                            ref_addr.clear();
                            break;
                        }
                    }
                }
                let exodus_values: Vec<u64> = tx
                    .outputs
                    .iter()
                    .filter(|o| matches!(kind(&o.script_pubkey), Some(Kind::P2pkh(_) | Kind::P2sh(_))))
                    .filter(|o| kind(&o.script_pubkey).as_ref().and_then(|k| net.address(k)).as_deref() == Some(exodus))
                    .map(|o| o.value)
                    .collect();
                if ref_addr.is_empty() {
                    for (a, _, v) in &cand {
                        if *a != data_addr && *a != exodus && dval == *v {
                            // (wie im C++: der innere Abbruch bei einem zweiten Treffer, die aeussere Schleife laeuft weiter)
                            for ev in &exodus_values {
                                if v == ev {
                                    if ref_addr.is_empty() {
                                        ref_addr = a.clone();
                                    } else {
                                        ref_addr.clear();
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if ref_addr.is_empty() {
                data_addr.clear();
            }
            if data_addr.is_empty() {
                return Some(Parsed::DexPayment { sender, fee });
            }
            reference = ref_addr;
            let (k, _, _) = data.unwrap();
            payload = cand[k].1[1..1 + PACKET_SIZE_CLASS_A].to_vec();
        }
        Class::B | Class::C => {
            if cand.len() == 1 {
                reference = cand[0].0.clone();
            } else {
                let mut change_seen = false;
                for (a, _, _) in &cand {
                    if *a == sender && !change_seen {
                        change_seen = true;
                        continue;
                    }
                    reference = a.clone();
                }
            }
            if class == Class::B {
                let mut keys: Vec<Vec<u8>> = Vec::new();
                for o in &tx.outputs {
                    if let Some(k) = core_multisig_keys(&o.script_pubkey) {
                        keys.extend(k.into_iter().skip(1));
                    }
                }
                keys.truncate(MAX_PACKETS);
                let hashes = obfuscation_hashes(&sender, keys.len());
                for (i, key) in keys.iter().enumerate() {
                    let mut p = [0u8; PACKET_SIZE];
                    p.copy_from_slice(&key[1..1 + PACKET_SIZE]);
                    for (j, b) in p.iter_mut().enumerate() {
                        *b ^= hashes[i][j];
                    }
                    payload.extend_from_slice(&p[1..]);
                }
            } else {
                payload = class_c_payload_at(net, tx, height, nd);
            }
        }
    }
    Some(Parsed::Omni(Found { class, sender, reference, payload, fee }))
}
