//! Litecoin mainnet addresses of output scripts (spec 1.1.4, display only) and the way the queries read an address
//! or a script (spec 6.3).

use chaind_core::addr::{base58check_decode, base58check_encode, segwit_decode, segwit_encode};

pub const P2PKH: u8 = 48;
pub const P2SH: u8 = 50;
/// The old P2SH version, accepted as input
pub const P2SH_OLD: u8 = 5;
pub const HRP: &str = "ltc";

/// The MWEB boundary scripts: 34 bytes, OP_8 or OP_9, a 32-byte push
pub fn is_boundary(s: &[u8]) -> bool {
  s.len() == 34 && (s[0] == 0x58 || s[0] == 0x59) && s[1] == 0x20
}

/// Unspendable: OP_RETURN first or longer than 10 000 bytes
pub fn is_unspendable(s: &[u8]) -> bool {
  s.first() == Some(&0x6a) || s.len() > 10_000
}

/// The address of a script: P2PKH, P2SH, any witness program (v0..v16, 2..40 bytes) except the MWEB boundary scripts
pub fn address_of(s: &[u8]) -> Option<String> {
  match s {
    [0x76, 0xa9, 20, .., 0x88, 0xac] if s.len() == 25 => Some(base58check_encode(P2PKH, &s[3..23])),
    [0xa9, 20, .., 0x87] if s.len() == 23 => Some(base58check_encode(P2SH, &s[2..22])),
    _ if is_boundary(s) => None,
    [v, n, ..] if (*v == 0 || (0x51..=0x60).contains(v)) && (2..=40).contains(n) && s.len() == 2 + usize::from(*n) => {
      segwit_encode(HRP, if *v == 0 { 0 } else { v - 0x50 }, &s[2..])
    }
    _ => None,
  }
}

/// address_of or ""
pub fn wallet(s: &[u8]) -> String {
  address_of(s).unwrap_or_default()
}

/// The address only for the standard kinds P2PKH, P2SH, P2WPKH, P2WSH, P2TR (ltc20_ticker_holders)
pub fn standard_address(s: &[u8]) -> Option<String> {
  let standard = matches!(s, [0x76, 0xa9, 20, .., 0x88, 0xac] if s.len() == 25)
    || matches!(s, [0xa9, 20, .., 0x87] if s.len() == 23)
    || matches!(s, [0x00, 20, ..] if s.len() == 22)
    || matches!(s, [0x00, 32, ..] if s.len() == 34)
    || matches!(s, [0x51, 32, ..] if s.len() == 34);
  if standard {
    address_of(s)
  } else {
    None
  }
}

/// The script of an address: base58 P2PKH/P2SH (incl. version 5), bech32/bech32m with hrp "ltc"
pub fn script_of_address(a: &str) -> Option<Vec<u8>> {
  if let Some((hrp, ver, prog)) = segwit_decode(a) {
    if hrp != HRP {
      return None;
    }
    let mut s = vec![if ver == 0 { 0 } else { 0x50 + ver }, prog.len() as u8];
    s.extend(prog);
    return Some(s);
  }
  let (v, pl) = base58check_decode(a)?;
  if pl.len() != 20 {
    return None;
  }
  match v {
    P2PKH => {
      let mut s = vec![0x76, 0xa9, 20];
      s.extend(&pl);
      s.extend([0x88, 0xac]);
      Some(s)
    }
    P2SH | P2SH_OLD => {
      let mut s = vec![0xa9, 20];
      s.extend(&pl);
      s.push(0x87);
      Some(s)
    }
    _ => None,
  }
}

pub fn hex(b: &[u8]) -> String {
  const H: &[u8; 16] = b"0123456789abcdef";
  let mut s = String::with_capacity(b.len() * 2);
  for x in b {
    s.push(H[usize::from(x >> 4)] as char);
    s.push(H[usize::from(x & 15)] as char);
  }
  s
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
  if s.len() % 2 != 0 || !s.is_ascii() {
    return None;
  }
  (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
}

/// A query's "address" (wins when non-empty) or "pkscript" (hex); an address that is hex is taken as a script
pub fn script_of_query(address: Option<&str>, pkscript: Option<&str>) -> Option<Vec<u8>> {
  match address.filter(|a| !a.is_empty()) {
    Some(a) => script_of_address(a).or_else(|| unhex(a)),
    None => unhex(pkscript?),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn kinds() {
    let pkh = [vec![0x76, 0xa9, 20], vec![1; 20], vec![0x88, 0xac]].concat();
    let a = address_of(&pkh).unwrap();
    assert!(a.starts_with('L'));
    assert_eq!(script_of_address(&a).unwrap(), pkh);
    let wpkh = [vec![0, 20], vec![7; 20]].concat();
    let a = address_of(&wpkh).unwrap();
    assert!(a.starts_with("ltc1q"));
    assert_eq!(script_of_address(&a).unwrap(), wpkh);
    // non-standard v0 length still has an address
    assert!(address_of(&[0, 3, 1, 2, 3]).is_some());
    // boundary scripts have none
    let peg = [vec![0x59, 0x20], vec![9; 32]].concat();
    assert!(is_boundary(&peg) && address_of(&peg).is_none());
    assert!(address_of(&[0x6a]).is_none());
    assert!(standard_address(&[0, 3, 1, 2, 3]).is_none());
    // P2SH, also the old version 5
    let sh = [vec![0xa9, 20], vec![3; 20], vec![0x87]].concat();
    assert!(address_of(&sh).unwrap().starts_with('M'));
    assert_eq!(script_of_address(&base58check_encode(5, &[3; 20])).unwrap(), sh);
  }
}
