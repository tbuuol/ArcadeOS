//! `src/inscriptions/inscription_id.rs` (ord-litecoin 0.29.1)

use std::fmt::{self, Display, Formatter};
use std::str::FromStr;

/// Txid in interner Byte-Reihenfolge (wie `Txid::to_byte_array`), angezeigt umgekehrt (wie Bitcoin)
pub type Txid = [u8; 32];

pub fn txid_hex(t: &Txid) -> String {
  t.iter().rev().map(|b| format!("{b:02x}")).collect()
}

/// `Txid::from_str` (hex-conservative): genau 64 Hex-Zeichen, gross/klein egal, umgekehrt eingelesen
pub fn txid_from_hex(s: &str) -> Result<Txid, String> {
  if s.len() != 64 {
    return Err(format!("invalid length {}", s.len()));
  }
  let mut t = [0u8; 32];
  for i in 0..32 {
    t[31 - i] = u8::from_str_radix(s.get(i * 2..i * 2 + 2).ok_or("invalid hex")?, 16).map_err(|e| e.to_string())?;
  }
  Ok(t)
}

#[derive(Debug, PartialEq, Copy, Clone, Hash, Eq, PartialOrd, Ord, Default)]
pub struct InscriptionId {
  pub txid: Txid,
  pub index: u32,
}

impl InscriptionId {
  pub fn from_value(value: &[u8]) -> Option<Self> {
    if value.len() < 32 {
      return None;
    }

    if value.len() > 32 + 4 {
      return None;
    }

    let (txid, index) = value.split_at(32);

    if let Some(last) = index.last() {
      // Accept fixed length encoding with 4 bytes (with potential trailing zeroes)
      // or variable length (no trailing zeroes)
      if index.len() != 4 && *last == 0 {
        return None;
      }
    }

    let txid: Txid = txid.try_into().unwrap();

    let index = [
      index.first().copied().unwrap_or_default(),
      index.get(1).copied().unwrap_or_default(),
      index.get(2).copied().unwrap_or_default(),
      index.get(3).copied().unwrap_or_default(),
    ];

    let index = u32::from_le_bytes(index);

    Some(Self { txid, index })
  }

  pub fn value(self) -> Vec<u8> {
    let index = self.index.to_le_bytes();
    let mut index_slice = index.as_slice();

    while index_slice.last().copied() == Some(0) {
      index_slice = &index_slice[0..index_slice.len() - 1];
    }

    self.txid.iter().chain(index_slice).copied().collect()
  }
}

impl Display for InscriptionId {
  fn fmt(&self, f: &mut Formatter) -> fmt::Result {
    write!(f, "{}i{}", txid_hex(&self.txid), self.index)
  }
}

#[derive(Debug)]
pub enum ParseError {
  Character(char),
  Length(usize),
  Separator(char),
  Txid(String),
  Index(std::num::ParseIntError),
}

impl FromStr for InscriptionId {
  type Err = ParseError;

  fn from_str(s: &str) -> Result<Self, Self::Err> {
    if let Some(char) = s.chars().find(|char| !char.is_ascii()) {
      return Err(ParseError::Character(char));
    }

    const TXID_LEN: usize = 64;
    const MIN_LEN: usize = TXID_LEN + 2;

    if s.len() < MIN_LEN {
      return Err(ParseError::Length(s.len()));
    }

    let txid = &s[..TXID_LEN];

    let separator = s.chars().nth(TXID_LEN).unwrap();

    if separator != 'i' {
      return Err(ParseError::Separator(separator));
    }

    let vout = &s[TXID_LEN + 1..];

    Ok(Self {
      txid: txid_from_hex(txid).map_err(ParseError::Txid)?,
      index: vout.parse().map_err(ParseError::Index)?,
    })
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::inscriptions::test_support::*;

  #[test]
  fn display() {
    assert_eq!(inscription_id(1).to_string(), "1111111111111111111111111111111111111111111111111111111111111111i1",);
    assert_eq!(InscriptionId { txid: txid(1), index: 0 }.to_string(), "1111111111111111111111111111111111111111111111111111111111111111i0",);
    assert_eq!(
      InscriptionId { txid: txid(1), index: 0xFFFFFFFF }.to_string(),
      "1111111111111111111111111111111111111111111111111111111111111111i4294967295",
    );
  }

  #[test]
  fn from_str() {
    assert_eq!("1111111111111111111111111111111111111111111111111111111111111111i1".parse::<InscriptionId>().unwrap(), inscription_id(1),);
    assert_eq!(
      "1111111111111111111111111111111111111111111111111111111111111111i4294967295".parse::<InscriptionId>().unwrap(),
      InscriptionId { txid: txid(1), index: 0xFFFFFFFF },
    );
  }

  #[test]
  fn from_str_bad_character() {
    assert!(matches!("→".parse::<InscriptionId>(), Err(ParseError::Character('→'))));
  }

  #[test]
  fn from_str_bad_length() {
    assert!(matches!("foo".parse::<InscriptionId>(), Err(ParseError::Length(3))));
  }

  #[test]
  fn from_str_bad_separator() {
    assert!(matches!(
      "0000000000000000000000000000000000000000000000000000000000000000x0".parse::<InscriptionId>(),
      Err(ParseError::Separator('x'))
    ));
  }

  #[test]
  fn from_str_bad_index() {
    assert!(matches!(
      "0000000000000000000000000000000000000000000000000000000000000000ifoo".parse::<InscriptionId>(),
      Err(ParseError::Index(_))
    ));
  }

  #[test]
  fn from_str_bad_txid() {
    assert!(matches!(
      "x000000000000000000000000000000000000000000000000000000000000000i0".parse::<InscriptionId>(),
      Err(ParseError::Txid(_))
    ));
  }
}
