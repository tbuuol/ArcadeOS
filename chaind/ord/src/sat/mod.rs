//! `crates/ordinals` von ord-litecoin 0.29.1 (Dateien gleichen Namens), ohne rust-bitcoin/serde/derive_more:
//! die Konstanten aus dem gepatchten bitcoin-Crate stehen hier, Display/FromStr sind von Hand geschrieben.

pub mod charm;
pub mod decimal_sat;
pub mod degree;
pub mod epoch;
pub mod height;
pub mod rarity;
pub mod sat;

pub use {charm::Charm, decimal_sat::DecimalSat, degree::Degree, epoch::Epoch, height::Height, rarity::Rarity, sat::Sat};

use std::{
  cmp,
  fmt::{self, Display, Formatter},
  num::{ParseFloatError, ParseIntError},
  ops::{Add, AddAssign, Sub},
  str::FromStr,
};

/// ord-litecoin `patches/bitcoin.patch`: Litecoin halbiert alle 840.000 Bloecke (Bitcoin 210.000)
pub const SUBSIDY_HALVING_INTERVAL: u32 = 840_000;
/// unveraendert (wie Bitcoin)
pub const DIFFCHANGE_INTERVAL: u32 = 2016;
pub const COIN_VALUE: u64 = 100_000_000;
/// ord-litecoin `crates/ordinals/src/lib.rs` (Bitcoin: 6)
pub const CYCLE_EPOCHS: u32 = 3;

// derive_more::Display/FromStr der Originale: der innere Wert
impl Display for Sat {
  fn fmt(&self, f: &mut Formatter) -> fmt::Result {
    write!(f, "{}", self.0)
  }
}
impl Display for Epoch {
  fn fmt(&self, f: &mut Formatter) -> fmt::Result {
    write!(f, "{}", self.0)
  }
}
impl Display for Height {
  fn fmt(&self, f: &mut Formatter) -> fmt::Result {
    write!(f, "{}", self.0)
  }
}
impl FromStr for Height {
  type Err = ParseIntError;
  fn from_str(s: &str) -> Result<Self, Self::Err> {
    Ok(Height(s.parse()?))
  }
}
impl std::error::Error for sat::Error {}
impl std::error::Error for sat::ErrorKind {}

#[cfg(test)]
mod live_values {
  use super::*;

  /// Gegenprobe mit ordliteverse.com (ord-litecoin, 2026-12-06): /sat/0 heisst `bgmbqkqiqsxl`
  #[test]
  fn sat_zero_name_like_ordliteverse() {
    assert_eq!(Sat(0).name(), "bgmbqkqiqsxl");
    assert_eq!(Sat(0).rarity(), Rarity::Mythic);
  }
}
