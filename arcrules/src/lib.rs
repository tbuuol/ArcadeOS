//! The arcade's chain rules, one copy for chaind (its index pass) and arcadeos-admin (building transactions):
//! raw blocks and transactions, @names (tags.py), messages (arcm), inscriptions, app cards, transfers, swaps and
//! bundles (dogecoin-arcade rules, own code; moved here from arcadeos-admin unchanged).

pub mod apps;
pub mod msgs;
pub mod names;
pub mod tx;

use ripemd::Ripemd160;
use sha2::{Digest, Sha256};

pub const PKH: u8 = 113; // Pepecoin-Testnet P2PKH
pub const P2SH: u8 = 196;
pub const ACTIVATION: u64 = 1_496_133; // dogecoin-arcade config.py TESTNET.activation_height
pub const MARKER: &[u8] = b"arcd"; // config.py MARKER (Class C: OP_RETURN marker || payload)
pub const ANYDATA: u16 = 200; // payload.py AnyData (Omni head: version u16 BE, type u16 BE)
pub const INSC: &[u8] = b"INSC"; // inscriptions.py MAGIC, VERSION 1
pub const KIND_CLAIM: u8 = 3;
pub const KIND_TRANSFER: u8 = 4;
pub const COIN: u64 = 100_000_000;
pub const RESERVED: &[&str] = &[
    "admin", "administrator", "arcade", "dogecoinarcade", "support", "help", "official", "system", "root",
    "moderator", "mod", "staff", "team", "pepecoin", "dogecoin", "null", "none", "anonymous", "me", "you",
];

pub fn sha256(b: &[u8]) -> [u8; 32] {
    Sha256::digest(b).into()
}
pub fn dsha(b: &[u8]) -> [u8; 32] {
    sha256(&sha256(b))
}
pub fn hash160(b: &[u8]) -> [u8; 20] {
    Ripemd160::digest(sha256(b)).into()
}
pub fn b58check(version: u8, payload: &[u8]) -> String {
    let mut v = vec![version];
    v.extend_from_slice(payload);
    let c = dsha(&v);
    v.extend_from_slice(&c[..4]);
    bs58::encode(v).into_string()
}
/// Address of an output script (P2PKH and P2SH only, as the arcades accept as a sender)
pub fn script_address(spk: &[u8]) -> Option<String> {
    if spk.len() == 25 && spk[0] == 0x76 && spk[1] == 0xa9 && spk[2] == 0x14 && spk[23] == 0x88 && spk[24] == 0xac {
        return Some(b58check(PKH, &spk[3..23]));
    }
    if spk.len() == 23 && spk[0] == 0xa9 && spk[1] == 0x14 && spk[22] == 0x87 {
        return Some(b58check(P2SH, &spk[2..22]));
    }
    None
}
/// @name rules (tags.py)
pub fn validate_tag(input: &str) -> Result<String, String> {
    let t = input.trim().trim_start_matches('@').to_lowercase();
    if t.len() < 2 {
        return Err("Ein @name braucht mindestens 2 Zeichen.".into());
    }
    if t.len() > 24 {
        return Err("Ein @name hat hoechstens 24 Zeichen.".into());
    }
    if !t.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_') {
        return Err("Nur Kleinbuchstaben, Ziffern und _ (kein Bindestrich, kein Punkt).".into());
    }
    if RESERVED.contains(&t.as_str()) {
        return Err(format!("@{t} ist reserviert (wirkt offiziell)."));
    }
    Ok(t)
}
/// (kind, tag) from the OP_RETURN data, if it is a valid tag entry
pub fn parse_tag_data(d: &[u8]) -> Option<(u8, String)> {
    let p = d.strip_prefix(MARKER)?;
    if p.len() < 4 + 7 || u16::from_be_bytes([p[2], p[3]]) != ANYDATA {
        return None;
    }
    let a = &p[4..];
    if &a[..4] != INSC || a[4] != 1 || !(a[5] == KIND_CLAIM || a[5] == KIND_TRANSFER) {
        return None;
    }
    let len = a[6] as usize;
    let raw = a.get(7..7 + len)?;
    let tag = std::str::from_utf8(raw).ok()?;
    match validate_tag(tag) {
        Ok(t) if t == tag => Some((a[5], t)),
        _ => None,
    }
}
/// Data of the first push after OP_RETURN
pub fn op_return_data(spk: &[u8]) -> Option<Vec<u8>> {
    if spk.first() != Some(&0x6a) || spk.len() < 2 {
        return None;
    }
    let (n, at) = match spk[1] {
        n @ 1..=75 => (n as usize, 2),
        0x4c => (*spk.get(2)? as usize, 3),
        _ => return None,
    };
    spk.get(at..at + n).map(|s| s.to_vec())
}
/// OP_RETURN with one data push: up to 75 bytes direct length, above OP_PUSHDATA1 (0x4c)
pub fn op_return_script(d: &[u8]) -> String {
    if d.len() <= 75 {
        format!("6a{:02x}{}", d.len(), hex::encode(d))
    } else {
        format!("6a4c{:02x}{}", d.len(), hex::encode(d))
    }
}

/// An address in 21 bytes (0 = P2PKH / 1 = P2SH, hash160), for compact tables; None if it is not one of those
pub fn addr21(a: &str) -> Option<[u8; 21]> {
    let v = bs58::decode(a).into_vec().ok()?;
    if v.len() != 25 || dsha(&v[..21])[..4] != v[21..] {
        return None;
    }
    let mut k = [0u8; 21];
    k[0] = match v[0] {
        PKH => 0,
        P2SH => 1,
        _ => return None,
    };
    k[1..].copy_from_slice(&v[1..21]);
    Some(k)
}

/// The address of 21 bytes (addr21)
pub fn addr_of21(k: &[u8]) -> String {
    b58check(if k[0] == 0 { PKH } else { P2SH }, &k[1..21])
}
