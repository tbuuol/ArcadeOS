//! RuneEntry und MintError (ord-litecoin 0.29.1 `src/index/entry.rs`, `src/runes.rs`). ord speichert RuneEntry als
//! redb-Tupel; hier ein eigenes festes Byte-Format mit denselben Feldern (Tests: Hin und zurueck, dazu ord's
//! mintable-/supply-Tests).

use crate::inscriptions::inscription_id::Txid;
use crate::runes::{Pile, Rune, RuneId, SpacedRune, Terms};
use std::fmt::{self, Display, Formatter};

#[derive(Debug, PartialEq)]
pub enum MintError {
  Cap(u128),
  End(u64),
  Start(u64),
  Unmintable,
}

impl Display for MintError {
  fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
    match self {
      MintError::Cap(cap) => write!(f, "limited to {cap} mints"),
      MintError::End(end) => write!(f, "mint ended on block {end}"),
      MintError::Start(start) => write!(f, "mint starts on block {start}"),
      MintError::Unmintable => write!(f, "not mintable"),
    }
  }
}

#[derive(Debug, PartialEq, Copy, Clone)]
pub struct RuneEntry {
  pub block: u64,
  pub burned: u128,
  pub divisibility: u8,
  pub etching: Txid,
  pub mints: u128,
  pub number: u64,
  pub premine: u128,
  pub spaced_rune: SpacedRune,
  pub symbol: Option<char>,
  pub terms: Option<Terms>,
  pub timestamp: u64,
  pub turbo: bool,
}

impl RuneEntry {
  pub fn mintable(&self, height: u64) -> Result<u128, MintError> {
    let Some(terms) = self.terms else {
      return Err(MintError::Unmintable);
    };

    if let Some(start) = self.start() {
      if height < start {
        return Err(MintError::Start(start));
      }
    }

    if let Some(end) = self.end() {
      if height >= end {
        return Err(MintError::End(end));
      }
    }

    let cap = terms.cap.unwrap_or_default();

    if self.mints >= cap {
      return Err(MintError::Cap(cap));
    }

    Ok(terms.amount.unwrap_or_default())
  }

  pub fn supply(&self) -> u128 {
    self.premine + self.mints * self.terms.and_then(|terms| terms.amount).unwrap_or_default()
  }

  pub fn max_supply(&self) -> u128 {
    self.premine
      + self.terms.and_then(|terms| terms.cap).unwrap_or_default()
        * self.terms.and_then(|terms| terms.amount).unwrap_or_default()
  }

  pub fn pile(&self, amount: u128) -> Pile {
    Pile { amount, divisibility: self.divisibility, symbol: self.symbol }
  }

  pub fn start(&self) -> Option<u64> {
    let terms = self.terms?;

    let relative = terms.offset.0.map(|offset| self.block.saturating_add(offset));

    let absolute = terms.height.0;

    relative.zip(absolute).map(|(relative, absolute)| relative.max(absolute)).or(relative).or(absolute)
  }

  pub fn end(&self) -> Option<u64> {
    let terms = self.terms?;

    let relative = terms.offset.1.map(|offset| self.block.saturating_add(offset));

    let absolute = terms.height.1;

    relative.zip(absolute).map(|(relative, absolute)| relative.min(absolute)).or(relative).or(absolute)
  }

  /// block u64, burned u128, divisibility u8, etching 32, mints u128, number u64, premine u128, rune u128, spacers u32,
  /// symbol (0 | 1 + u32), terms (0 | 1 + cap opt128, height (opt64, opt64), amount opt128, offset (opt64, opt64)),
  /// timestamp u64, turbo u8; alles BE
  pub fn store(&self) -> Vec<u8> {
    fn opt128(v: &mut Vec<u8>, x: Option<u128>) {
      match x {
        Some(x) => {
          v.push(1);
          v.extend(x.to_be_bytes());
        }
        None => v.push(0),
      }
    }
    fn opt64(v: &mut Vec<u8>, x: Option<u64>) {
      match x {
        Some(x) => {
          v.push(1);
          v.extend(x.to_be_bytes());
        }
        None => v.push(0),
      }
    }
    let mut v = Vec::with_capacity(160);
    v.extend(self.block.to_be_bytes());
    v.extend(self.burned.to_be_bytes());
    v.push(self.divisibility);
    v.extend(self.etching);
    v.extend(self.mints.to_be_bytes());
    v.extend(self.number.to_be_bytes());
    v.extend(self.premine.to_be_bytes());
    v.extend(self.spaced_rune.rune.0.to_be_bytes());
    v.extend(self.spaced_rune.spacers.to_be_bytes());
    match self.symbol {
      Some(c) => {
        v.push(1);
        v.extend(u32::from(c).to_be_bytes());
      }
      None => v.push(0),
    }
    match self.terms {
      Some(t) => {
        v.push(1);
        opt128(&mut v, t.cap);
        opt64(&mut v, t.height.0);
        opt64(&mut v, t.height.1);
        opt128(&mut v, t.amount);
        opt64(&mut v, t.offset.0);
        opt64(&mut v, t.offset.1);
      }
      None => v.push(0),
    }
    v.extend(self.timestamp.to_be_bytes());
    v.push(self.turbo as u8);
    v
  }

  pub fn load(v: &[u8]) -> Option<Self> {
    let mut r = R(v);
    let block = u64::from_be_bytes(r.take()?);
    let burned = u128::from_be_bytes(r.take()?);
    let divisibility = r.take::<1>()?[0];
    let etching = r.take::<32>()?;
    let mints = u128::from_be_bytes(r.take()?);
    let number = u64::from_be_bytes(r.take()?);
    let premine = u128::from_be_bytes(r.take()?);
    let rune = u128::from_be_bytes(r.take()?);
    let spacers = u32::from_be_bytes(r.take()?);
    let symbol = match r.take::<1>()?[0] {
      0 => None,
      _ => Some(char::from_u32(u32::from_be_bytes(r.take()?))?),
    };
    let terms = match r.take::<1>()?[0] {
      0 => None,
      _ => {
        let cap = r.opt128()?;
        let h0 = r.opt64()?;
        let h1 = r.opt64()?;
        let amount = r.opt128()?;
        let o0 = r.opt64()?;
        let o1 = r.opt64()?;
        Some(Terms { amount, cap, height: (h0, h1), offset: (o0, o1) })
      }
    };
    let timestamp = u64::from_be_bytes(r.take()?);
    let turbo = r.take::<1>()?[0] != 0;
    if !r.0.is_empty() {
      return None;
    }
    Some(Self {
      block,
      burned,
      divisibility,
      etching,
      mints,
      number,
      premine,
      spaced_rune: SpacedRune { rune: Rune(rune), spacers },
      symbol,
      terms,
      timestamp,
      turbo,
    })
  }
}

struct R<'a>(&'a [u8]);

impl R<'_> {
  fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
    let a = self.0.get(..N)?.try_into().ok()?;
    self.0 = &self.0[N..];
    Some(a)
  }
  fn opt128(&mut self) -> Option<Option<u128>> {
    Some(match self.take::<1>()?[0] {
      0 => None,
      _ => Some(u128::from_be_bytes(self.take()?)),
    })
  }
  fn opt64(&mut self) -> Option<Option<u64>> {
    Some(match self.take::<1>()?[0] {
      0 => None,
      _ => Some(u64::from_be_bytes(self.take()?)),
    })
  }
}

impl Default for RuneEntry {
  fn default() -> Self {
    Self {
      block: 0,
      burned: 0,
      divisibility: 0,
      etching: [0; 32],
      mints: 0,
      number: 0,
      premine: 0,
      spaced_rune: SpacedRune::default(),
      symbol: None,
      terms: None,
      timestamp: 0,
      turbo: false,
    }
  }
}

/// RuneId als Schluessel: block u64 + tx u32, BE (sortiert wie ord's Tupel)
pub fn rune_id_store(id: RuneId) -> [u8; 12] {
  let mut v = [0; 12];
  v[..8].copy_from_slice(&id.block.to_be_bytes());
  v[8..].copy_from_slice(&id.tx.to_be_bytes());
  v
}

pub fn rune_id_load(v: &[u8]) -> Option<RuneId> {
  Some(RuneId { block: u64::from_be_bytes(v.get(..8)?.try_into().ok()?), tx: u32::from_be_bytes(v.get(8..12)?.try_into().ok()?) })
}

#[cfg(test)]
mod tests {
  use super::*;

  fn default<T: Default>() -> T {
    Default::default()
  }

  #[test]
  fn rune_entry() {
    let entry = RuneEntry {
      block: 12,
      burned: 1,
      divisibility: 3,
      etching: [
        0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F, 0x10, 0x11,
        0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1A, 0x1B, 0x1C, 0x1D, 0x1E, 0x1F,
      ],
      terms: Some(Terms { cap: Some(1), height: (Some(2), Some(3)), amount: Some(4), offset: (Some(5), Some(6)) }),
      mints: 11,
      number: 6,
      premine: 12,
      spaced_rune: SpacedRune { rune: Rune(7), spacers: 8 },
      symbol: Some('a'),
      timestamp: 10,
      turbo: true,
    };
    assert_eq!(RuneEntry::load(&entry.store()), Some(entry));
    let entry = RuneEntry { terms: Some(Terms::default()), symbol: Some('\u{29C9}'), ..entry };
    assert_eq!(RuneEntry::load(&entry.store()), Some(entry));
    assert_eq!(RuneEntry::load(&RuneEntry::default().store()), Some(RuneEntry::default()));
  }

  #[test]
  fn rune_id_entry() {
    assert_eq!(rune_id_load(&rune_id_store(RuneId { block: 1, tx: 2 })), Some(RuneId { block: 1, tx: 2 }));
    assert!(rune_id_store(RuneId { block: 1, tx: 9 }) < rune_id_store(RuneId { block: 2, tx: 0 }));
  }

  #[test]
  fn mintable_default() {
    assert_eq!(RuneEntry::default().mintable(0), Err(MintError::Unmintable));
  }

  #[test]
  fn mintable_cap() {
    assert_eq!(
      RuneEntry { terms: Some(Terms { cap: Some(1), amount: Some(1000), ..default() }), mints: 0, ..default() }.mintable(0),
      Ok(1000),
    );

    assert_eq!(
      RuneEntry { terms: Some(Terms { cap: Some(1), amount: Some(1000), ..default() }), mints: 1, ..default() }.mintable(0),
      Err(MintError::Cap(1)),
    );

    assert_eq!(
      RuneEntry { terms: Some(Terms { cap: None, amount: Some(1000), ..default() }), mints: 0, ..default() }.mintable(0),
      Err(MintError::Cap(0)),
    );
  }

  #[test]
  fn mintable_offset_start() {
    assert_eq!(
      RuneEntry {
        block: 1,
        terms: Some(Terms { cap: Some(1), amount: Some(1000), offset: (Some(1), None), ..default() }),
        mints: 0,
        ..default()
      }
      .mintable(1),
      Err(MintError::Start(2)),
    );

    assert_eq!(
      RuneEntry {
        block: 1,
        terms: Some(Terms { cap: Some(1), amount: Some(1000), offset: (Some(1), None), ..default() }),
        mints: 0,
        ..default()
      }
      .mintable(2),
      Ok(1000),
    );
  }

  #[test]
  fn mintable_offset_end() {
    assert_eq!(
      RuneEntry {
        block: 1,
        terms: Some(Terms { cap: Some(1), amount: Some(1000), offset: (None, Some(1)), ..default() }),
        mints: 0,
        ..default()
      }
      .mintable(1),
      Ok(1000),
    );

    assert_eq!(
      RuneEntry {
        block: 1,
        terms: Some(Terms { cap: Some(1), amount: Some(1000), offset: (None, Some(1)), ..default() }),
        mints: 0,
        ..default()
      }
      .mintable(2),
      Err(MintError::End(2)),
    );
  }

  #[test]
  fn mintable_height_start() {
    assert_eq!(
      RuneEntry {
        terms: Some(Terms { cap: Some(1), amount: Some(1000), height: (Some(1), None), ..default() }),
        mints: 0,
        ..default()
      }
      .mintable(0),
      Err(MintError::Start(1)),
    );

    assert_eq!(
      RuneEntry {
        terms: Some(Terms { cap: Some(1), amount: Some(1000), height: (Some(1), None), ..default() }),
        mints: 0,
        ..default()
      }
      .mintable(1),
      Ok(1000),
    );
  }

  #[test]
  fn mintable_height_end() {
    assert_eq!(
      RuneEntry {
        terms: Some(Terms { cap: Some(1), amount: Some(1000), height: (None, Some(1)), ..default() }),
        mints: 0,
        ..default()
      }
      .mintable(0),
      Ok(1000),
    );

    assert_eq!(
      RuneEntry {
        terms: Some(Terms { cap: Some(1), amount: Some(1000), height: (None, Some(1)), ..default() }),
        mints: 0,
        ..default()
      }
      .mintable(1),
      Err(MintError::End(1)),
    );
  }

  #[test]
  fn mintable_multiple_terms() {
    let entry = RuneEntry {
      terms: Some(Terms { cap: Some(1), amount: Some(1000), height: (Some(10), Some(20)), offset: (Some(0), Some(10)) }),
      block: 10,
      mints: 0,
      ..default()
    };

    assert_eq!(entry.mintable(10), Ok(1000));

    {
      let mut entry = entry;
      entry.terms.as_mut().unwrap().cap = None;
      assert_eq!(entry.mintable(10), Err(MintError::Cap(0)));
    }

    {
      let mut entry = entry;
      entry.terms.as_mut().unwrap().height.0 = Some(11);
      assert_eq!(entry.mintable(10), Err(MintError::Start(11)));
    }

    {
      let mut entry = entry;
      entry.terms.as_mut().unwrap().height.1 = Some(10);
      assert_eq!(entry.mintable(10), Err(MintError::End(10)));
    }

    {
      let mut entry = entry;
      entry.terms.as_mut().unwrap().offset.0 = Some(1);
      assert_eq!(entry.mintable(10), Err(MintError::Start(11)));
    }

    {
      let mut entry = entry;
      entry.terms.as_mut().unwrap().offset.1 = Some(0);
      assert_eq!(entry.mintable(10), Err(MintError::End(10)));
    }
  }

  #[test]
  fn supply() {
    assert_eq!(RuneEntry { terms: Some(Terms { amount: Some(1000), ..default() }), mints: 0, ..default() }.supply(), 0);

    assert_eq!(RuneEntry { terms: Some(Terms { amount: Some(1000), ..default() }), mints: 1, ..default() }.supply(), 1000);

    assert_eq!(
      RuneEntry { terms: Some(Terms { amount: Some(1000), ..default() }), mints: 0, premine: 1, ..default() }.supply(),
      1
    );

    assert_eq!(
      RuneEntry { terms: Some(Terms { amount: Some(1000), ..default() }), mints: 1, premine: 1, ..default() }.supply(),
      1001
    );
  }
}
