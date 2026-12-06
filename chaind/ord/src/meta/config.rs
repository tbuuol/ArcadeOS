//! config.rs (ord-metaprotocols 0.1.1): Ketten-Parameter, soweit die Litecoin-Regeln sie brauchen. Die Kette ist vorerst
//! nur Litecoin (Nutzer 2026-12-06: andere Ketten spaeter); `Chain` behaelt die drei Werte, damit die Regeln, die nach
//! der Kette fragen, unveraendert bleiben. Ohne CLI (clap), Ports, Zeiten.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Chain {
  #[default]
  Bitcoin,
  Litecoin,
  Dogecoin,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ProtocolProfile {
  #[default]
  Legacy,
  Standard,
}

impl Chain {
  pub fn token_profile(self) -> (&'static str, &'static str) {
    match self {
      Self::Bitcoin => ("brc20", "brc-20"),
      Self::Litecoin => ("ltc20", "ltc-20"),
      Self::Dogecoin => ("drc20", "drc-20"),
    }
  }
  pub fn name_profile(self) -> Option<(&'static str, &'static str)> {
    match self {
      Self::Bitcoin => Some(("bns", ".btc")),
      Self::Litecoin => Some(("ltc_names", ".ltc")),
      Self::Dogecoin => None,
    }
  }
  pub fn map_profile(self) -> (&'static str, &'static str) {
    match self {
      Self::Bitcoin => ("bitmaps", ".bitmap"),
      Self::Litecoin => ("litemaps", ".litemap"),
      Self::Dogecoin => ("dogemaps", ".dogemap"),
    }
  }
  pub fn plugins(self) -> &'static [&'static str] {
    match self {
      Self::Bitcoin => &["brc20", "bns", "bitmaps"],
      Self::Litecoin => &["ltc20", "ltc_names", "litemaps"],
      Self::Dogecoin => &["drc20", "dogemaps"],
    }
  }
  pub fn params(self, network: Network) -> ChainParams {
    ChainParams { chain: self, network }
  }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChainParams {
  pub chain: Chain,
  pub network: Network,
}

// Compatibility for callers of the original Litecoin library API.
impl From<Network> for ChainParams {
  fn from(network: Network) -> Self {
    Chain::Litecoin.params(network)
  }
}

impl ChainParams {
  /// Nur Litecoin (die anderen Ketten kommen spaeter)
  pub fn genesis(self) -> String {
    self.network.genesis().into()
  }
  pub fn first_inscription(self) -> u32 {
    match (self.chain, self.network) {
      (_, Network::Regtest) => 0,
      (Chain::Litecoin, _) => self.network.first_inscription(),
      (Chain::Bitcoin, Network::Mainnet) => 767_430,
      (Chain::Bitcoin, _) => 2_413_343,
      // Doginals reference indexer's replay floors, not a claim that the
      // first block at each floor contains an inscription.
      (Chain::Dogecoin, Network::Mainnet) => 4_600_000,
      (Chain::Dogecoin, _) => 4_250_000,
    }
  }
  pub fn jubilee(self) -> u32 {
    match (self.chain, self.network) {
      (Chain::Litecoin, _) => self.network.jubilee(),
      (Chain::Bitcoin, Network::Mainnet) => 824_544,
      (Chain::Bitcoin, Network::Testnet) => 2_544_192,
      (Chain::Bitcoin, Network::Regtest) => 110,
      (Chain::Dogecoin, _) => u32::MAX, // Doginals have no Jubilee/curses.
    }
  }
  /// Nur Litecoin (Bitcoin/Dogecoin spaeter)
  pub fn subsidy(self, height: u32) -> u64 {
    self.network.subsidy(height)
  }
  pub fn address_prefixes(self) -> (u8, u8) {
    match (self.chain, self.network) {
      (Chain::Bitcoin, Network::Mainnet) => (0, 5),
      (Chain::Bitcoin, _) => (111, 196),
      (Chain::Litecoin, Network::Mainnet) => (48, 50),
      (Chain::Litecoin, _) => (111, 58),
      (Chain::Dogecoin, Network::Mainnet) => (30, 22),
      (Chain::Dogecoin, Network::Testnet) => (113, 196),
      (Chain::Dogecoin, Network::Regtest) => (111, 196),
    }
  }
  pub fn hrp(self) -> Option<&'static str> {
    match (self.chain, self.network) {
      (Chain::Bitcoin, Network::Mainnet) => Some("bc"),
      (Chain::Bitcoin, Network::Testnet) => Some("tb"),
      (Chain::Bitcoin, Network::Regtest) => Some("bcrt"),
      (Chain::Litecoin, Network::Mainnet) => Some("ltc"),
      (Chain::Litecoin, Network::Testnet) => Some("tltc"),
      (Chain::Litecoin, Network::Regtest) => Some("rltc"),
      (Chain::Dogecoin, _) => None,
    }
  }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Network {
  Mainnet,
  Testnet,
  Regtest,
}

impl Network {
  pub fn core_name(self) -> &'static str {
    match self {
      Self::Mainnet => "main",
      Self::Testnet => "test",
      Self::Regtest => "regtest",
    }
  }
  pub fn genesis(self) -> &'static str {
    match self {
      Self::Mainnet => "12a765e31ffd4059bada1e25190f6e98c99d9714d334efa41a195a7e7e04bfe2",
      Self::Testnet => "4966625a4b2851d9fdee139e56211a0d88575f59ed816ff5e6a63deb4e3e29a0",
      Self::Regtest => "530827f38f93b43ed12af0b3ad25a288dc02ed74d6d7857862df51fc56c416f9",
    }
  }
  pub fn jubilee(self) -> u32 {
      match self {
      Self::Mainnet => 2_608_704,
      Self::Testnet => 3_096_576,
      Self::Regtest => 110,
      }
  }
  pub fn first_inscription(self) -> u32 {
      match self {
      Self::Mainnet => 2_424_429,
      Self::Testnet => 2_669_127,
      Self::Regtest => 0,
      }
  }
  pub fn subsidy(self, height: u32) -> u64 {
      let interval = if self == Self::Regtest { 150 } else { 840_000 };
      let halvings = height / interval;
      if halvings >= 64 {
      0
      } else {
      5_000_000_000 >> halvings
      }
  }
}

/// store.rs RULESET (Manifest.ruleset fuer Litecoin)
pub const RULESET: &str = "litecoin-ord-cf15b1ca/sparse-v2";
