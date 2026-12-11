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

/// ord-litecoin `patches/bitcoin.patch`: Litecoin halbiert alle 840.000 Bloecke (Bitcoin 210.000). Die Werte von
/// LITECOIN; der Code liest das Intervall des laufenden Netzes mit `halving()` (seit 2026-12-11 auch Bitcoin), diese
/// Konstante bleibt fuer die Litecoin-Tests und die Litecoin-eigenen Hoehen (Runen auf LTC testnet).
pub const SUBSIDY_HALVING_INTERVAL: u32 = 840_000;
/// unveraendert (wie Bitcoin)
pub const DIFFCHANGE_INTERVAL: u32 = 2016;
pub const COIN_VALUE: u64 = 100_000_000;
/// ord-litecoin `crates/ordinals/src/lib.rs` (Bitcoin: 6); Litecoin-Wert wie oben, der Code liest `cycle_epochs()`
pub const CYCLE_EPOCHS: u32 = 3;

/// Das Netz, dessen Sats gezaehlt werden (Nutzer 2026-12-11: Ord mit Sat-Index auch auf tBTC): Litecoin wie
/// ord-litecoin, Bitcoin wie ord. Alles, was an der Ausgabe von Coins haengt (Halbierung, Zyklus, Gesamtmenge,
/// Grad-Schreibweise, PoW-Hash fuer `luck`), liest es ueber `coin()`.
///
/// Es gilt je Thread: der Ord-Thread einer Kette und jeder RPC-Aufruf setzen es mit `with_coin` aus ihrem OrdSink
/// (Heights::coin); ohne das ist es Litecoin, wie vor 2026-12-11 (alle Litecoin-Ketten und ihre Tests).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Coin {
  Litecoin,
  Bitcoin,
}

thread_local! {
  static COIN: std::cell::Cell<Coin> = const { std::cell::Cell::new(Coin::Litecoin) };
}

/// Das Netz dieses Threads (ohne `with_coin`: Litecoin)
pub fn coin() -> Coin {
  COIN.with(|c| c.get())
}

/// `f` mit den Sats von `c`; danach gilt wieder das vorige Netz
pub fn with_coin<R>(c: Coin, f: impl FnOnce() -> R) -> R {
  struct Back(Coin);
  impl Drop for Back {
    fn drop(&mut self) {
      COIN.with(|x| x.set(self.0));
    }
  }
  let _back = Back(COIN.with(|x| x.replace(c)));
  f()
}

/// Bloecke zwischen zwei Halbierungen (rust-bitcoin SUBSIDY_HALVING_INTERVAL; ord-litecoin: 840.000)
pub fn halving() -> u32 {
  match coin() {
    Coin::Litecoin => SUBSIDY_HALVING_INTERVAL,
    Coin::Bitcoin => 210_000,
  }
}

/// Epochen je Zyklus (ord CYCLE_EPOCHS = 6; ord-litecoin 3)
pub fn cycle_epochs() -> u32 {
  match coin() {
    Coin::Litecoin => CYCLE_EPOCHS,
    Coin::Bitcoin => 6,
  }
}

/// Der erste Sat jeder Epoche (ord Epoch::STARTING_SATS), aus Halbierung und Belohnung gerechnet; der letzte Eintrag
/// ist die Gesamtmenge
pub fn starting_sats() -> &'static [Sat; 34] {
  fn table(halving: u32) -> [Sat; 34] {
    let mut t = [Sat(0); 34];
    let mut sat = 0;
    for (e, x) in t.iter_mut().enumerate() {
      *x = Sat(sat);
      sat += u64::from(halving) * Epoch(e as u32).subsidy();
    }
    t
  }
  static LTC: std::sync::OnceLock<[Sat; 34]> = std::sync::OnceLock::new();
  static BTC: std::sync::OnceLock<[Sat; 34]> = std::sync::OnceLock::new();
  match coin() {
    Coin::Litecoin => LTC.get_or_init(|| table(SUBSIDY_HALVING_INTERVAL)),
    Coin::Bitcoin => BTC.get_or_init(|| table(210_000)),
  }
}

/// Alle Sats, die es je geben wird (ord Sat::SUPPLY)
pub fn supply() -> u64 {
  starting_sats()[33].0
}

/// Der letzte Sat (ord Sat::LAST)
pub fn last() -> Sat {
  Sat(supply() - 1)
}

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

/// Bitcoin's Sats (Heights::coin, seit 2026-12-11 fuer tBTC): die Werte aus ord's eigenen Tests (crates/ordinals)
#[cfg(test)]
mod bitcoin_values {
  use super::*;

  #[test]
  fn supply_names_cycle_and_degree_like_ord() {
    with_coin(Coin::Bitcoin, || {
      assert_eq!(halving(), 210_000);
      assert_eq!(cycle_epochs(), 6);
      assert_eq!(supply(), 2_099_999_997_690_000);
      assert_eq!(Epoch(1).starting_sat(), Sat(210_000 * 50 * COIN_VALUE));
      assert_eq!(Height(210_000).subsidy(), 25 * COIN_VALUE);
      assert_eq!(Sat(0).name(), "nvtdijuwxlp");
      assert_eq!(last().name(), "a");
      // der erste Sat des Zyklus 1 (Epoche 6): legendaer, Grad 1°0′0″0‴, und zurueck ohne Litecoin's Umordnung
      let c1 = Sat(2_067_187_500_000_000);
      assert_eq!(Epoch(6).starting_sat(), c1);
      assert_eq!(c1.degree().to_string(), "1°0′0″0‴");
      assert_eq!(c1.rarity(), Rarity::Legendary);
      assert_eq!("1°0′0″0‴".parse::<Sat>().unwrap(), c1);
      assert_eq!(Sat(50 * COIN_VALUE).rarity(), Rarity::Uncommon);
      assert_eq!(Sat(50 * COIN_VALUE).degree().to_string(), "0°1′1″0‴");
    });
  }

  #[test]
  fn litecoin_stays_the_default_and_comes_back() {
    assert_eq!(coin(), Coin::Litecoin);
    with_coin(Coin::Bitcoin, || assert_eq!(supply(), 2_099_999_997_690_000));
    assert_eq!(coin(), Coin::Litecoin);
    assert_eq!(supply(), Sat::SUPPLY);
    assert_eq!(starting_sats(), &Epoch::STARTING_SATS);
    assert_eq!(Sat(0).name(), "bgmbqkqiqsxl");
  }
}
