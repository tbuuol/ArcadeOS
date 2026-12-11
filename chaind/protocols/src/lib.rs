//! LTC-20, .ltc names and .litemap on Litecoin mainnet inside chaind's index, as a BlockSink next to the Ordinals
//! sink. Clean-room implementation of the functional specification /state/log/meta-spec-2026-12-07.md: the state is
//! derived from the Ordinals movement log (`V`, one entry per creation, move and fee spend of an inscription), the
//! inscription entries and the raw blocks (envelopes for content, output scripts for owners); no input values.
//!
//! Layout: `engine` maps the movement log of a block to the reference's events (spec 1.2, 1.3, 2), `ltc20`, `names`,
//! `maps` are the three protocols (spec 3, 4, 5), `state` the hashes (spec 7), `rpc` the JSON-RPC methods (spec 6),
//! `sink` the BlockSink with its own catch-up.

pub mod addr;
pub mod amount;
pub mod engine;
pub mod hash;
pub mod json;
pub mod ltc20;
pub mod maps;
pub mod names;
pub mod rpc;
pub mod sink;
pub mod state;
pub mod store;
pub mod unicode;
mod unicode_tables;

pub use sink::ProtocolsSink;

/// The heights of the protocols on a chain
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
  /// replay floor: the first block replayed (state is empty below it)
  pub start: u32,
  /// jubilee height (only used for the D1 case: cursed before, vindicated from here on)
  pub jubilee: u32,
  /// network label in the hashed state context ("main") and in reports ("Mainnet")
  pub network: &'static str,
  pub network_report: &'static str,
}

/// Litecoin mainnet (spec: replay floor 2 424 429, jubilee 2 608 704)
pub const LTC_MAINNET: Config = Config { start: 2_424_429, jubilee: 2_608_704, network: "main", network_report: "Mainnet" };
/// Litecoin testnet (user 2026-12-11, test bed): ord-litecoin's first inscription and jubilee heights of Chain::Testnet
pub const LTC_TESTNET: Config = Config { start: 2_669_127, jubilee: 3_096_576, network: "test", network_report: "Testnet" };
