use super::*;

#[derive(Copy, Clone, Eq, PartialEq, Debug, PartialOrd)]
pub struct Epoch(pub u32);

impl Epoch {
  /// Litecoin (ord-litecoin); der Code nimmt `starting_sats()` des laufenden Netzes, diese Tabelle prueft die Tests
  pub const STARTING_SATS: [Sat; 34] = [
    Sat(0),
    Sat(4200000000000000),
    Sat(6300000000000000),
    Sat(7350000000000000),
    Sat(7875000000000000),
    Sat(8137500000000000),
    Sat(8268750000000000),
    Sat(8334375000000000),
    Sat(8367187500000000),
    Sat(8383593750000000),
    Sat(8391796875000000),
    Sat(8395898437080000),
    Sat(8397949218120000),
    Sat(8398974608640000),
    Sat(8399487303480000),
    Sat(8399743650480000),
    Sat(8399871823560000),
    Sat(8399935909680000),
    Sat(8399967952320000),
    Sat(8399983973640000),
    Sat(8399991983880000),
    Sat(8399995989000000),
    Sat(8399997991560000),
    Sat(8399998992840000),
    Sat(8399999493480000),
    Sat(8399999743800000),
    Sat(8399999868960000),
    Sat(8399999931120000),
    Sat(8399999962200000),
    Sat(8399999977320000),
    Sat(8399999984880000),
    Sat(8399999988240000),
    Sat(8399999989920000),
    Sat(Sat::SUPPLY),
  ];
  pub const FIRST_POST_SUBSIDY: Epoch = Self(33);

  pub fn subsidy(self) -> u64 {
    if self < Self::FIRST_POST_SUBSIDY {
      (50 * COIN_VALUE) >> self.0
    } else {
      0
    }
  }

  pub fn starting_sat(self) -> Sat {
    *starting_sats()
      .get(usize::try_from(self.0).unwrap())
      .unwrap_or_else(|| starting_sats().last().unwrap())
  }

  pub fn starting_height(self) -> Height {
    Height(self.0 * halving())
  }
}

impl PartialEq<u32> for Epoch {
  fn eq(&self, other: &u32) -> bool {
    self.0 == *other
  }
}

impl From<Sat> for Epoch {
  /// ord: die Kette `if sat < STARTING_SATS[1] .. [33]`, hier als Schleife ueber die Tabelle des Netzes
  fn from(sat: Sat) -> Self {
    let t = starting_sats();
    (1..34).find(|&i| sat < t[i]).map(|i| Epoch(i as u32 - 1)).unwrap_or(Epoch(33))
  }
}

impl From<Height> for Epoch {
  fn from(height: Height) -> Self {
    Self(height.0 / halving())
  }
}

#[cfg(test)]
mod tests {
  use super::super::*;

  #[test]
  fn starting_sat() {
    assert_eq!(Epoch(0).starting_sat(), 0);
    assert_eq!(
      Epoch(1).starting_sat(),
      Epoch(0).subsidy() * u64::from(SUBSIDY_HALVING_INTERVAL)
    );
    assert_eq!(
      Epoch(2).starting_sat(),
      (Epoch(0).subsidy() + Epoch(1).subsidy()) * u64::from(SUBSIDY_HALVING_INTERVAL)
    );
    assert_eq!(Epoch(33).starting_sat(), Sat(Sat::SUPPLY));
    assert_eq!(Epoch(34).starting_sat(), Sat(Sat::SUPPLY));
  }

  #[test]
  fn starting_sats() {
    let mut sat = 0;

    let mut epoch_sats = Vec::new();

    for epoch in 0..34 {
      epoch_sats.push(sat);
      sat += u64::from(SUBSIDY_HALVING_INTERVAL) * Epoch(epoch).subsidy();
    }

    assert_eq!(Epoch::STARTING_SATS.as_slice(), epoch_sats);
    assert_eq!(Epoch::STARTING_SATS.len(), 34);
  }

  #[test]
  fn subsidy() {
    assert_eq!(Epoch(0).subsidy(), 5000000000);
    assert_eq!(Epoch(1).subsidy(), 2500000000);
    assert_eq!(Epoch(32).subsidy(), 1);
    assert_eq!(Epoch(33).subsidy(), 0);
  }

  #[test]
  fn starting_height() {
    assert_eq!(Epoch(0).starting_height(), 0);
    assert_eq!(Epoch(1).starting_height(), SUBSIDY_HALVING_INTERVAL);
    assert_eq!(Epoch(2).starting_height(), SUBSIDY_HALVING_INTERVAL * 2);
  }

  #[test]
  fn from_height() {
    assert_eq!(Epoch::from(Height(0)), 0);
    assert_eq!(Epoch::from(Height(SUBSIDY_HALVING_INTERVAL)), 1);
    assert_eq!(Epoch::from(Height(SUBSIDY_HALVING_INTERVAL) + 1), 1);
  }

  #[test]
  fn from_sat() {
    for (epoch, starting_sat) in Epoch::STARTING_SATS.into_iter().enumerate() {
      if epoch > 0 {
        assert_eq!(
          Epoch::from(Sat(starting_sat.n() - 1)),
          Epoch(u32::try_from(epoch).unwrap() - 1)
        );
      }
      assert_eq!(
        Epoch::from(starting_sat),
        Epoch(u32::try_from(epoch).unwrap())
      );
      assert_eq!(
        Epoch::from(starting_sat + 1),
        Epoch(u32::try_from(epoch).unwrap())
      );
    }
    assert_eq!(Epoch::from(Sat(0)), 0);
    assert_eq!(Epoch::from(Sat(1)), 0);
    assert_eq!(Epoch::from(Epoch(1).starting_sat()), 1);
    assert_eq!(Epoch::from(Epoch(1).starting_sat() + 1), 1);
    assert_eq!(Epoch::from(Sat(u64::MAX)), 33);
  }

  #[test]
  fn eq() {
    assert_eq!(Epoch(0), 0);
    assert_eq!(Epoch(100), 100);
  }

  #[test]
  fn first_post_subsidy() {
    assert_eq!(Epoch::FIRST_POST_SUBSIDY.subsidy(), 0);
    assert!(Epoch(Epoch::FIRST_POST_SUBSIDY.0 - 1).subsidy() > 0);
  }
}
