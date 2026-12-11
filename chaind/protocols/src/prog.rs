//! BRC2.0 on Bitcoin (user 2026-12-11 "EVM einbetten"): the programmable module's EVM, as OPI drives its embedded
//! brc20-prog engine (opi-brc20 indexer/event_processor.rs). The protocols only see this trait; chaind's
//! implementation (crate chaind-prog) wraps brc20-prog 0.17.2, the tests use a small stand-in.
//!
//! Amounts are 18-scaled (OPI keeps every BRC-20 amount scaled to 18 decimals), scripts and txids lowercase hex
//! (txids and block hashes in display order). Every block from the start height is finalised, also without EVM
//! transactions; `tx_idx` counts the EVM transactions of the block so far.

use crate::store::R;

/// The block the EVM transactions belong to
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockInfo {
  pub height: u32,
  /// header time (never 0: OPI stops on a block time of 0)
  pub time: u64,
  /// block hash, display hex
  pub hash: String,
}

pub trait Prog: Send + Sync {
  /// A BRC-20 transfer onto the module script (6a09 "BRC20PROG"): the tokens into the EVM, for `to_pkscript`
  fn deposit(&self, to_pkscript: &str, ticker: &str, amount: u128, b: &BlockInfo, tx_idx: u64, id: &str) -> R<()>;
  /// A withdraw inscription moved: the tokens out of the EVM account of `from_pkscript`; true when the EVM took it
  fn withdraw(&self, from_pkscript: &str, ticker: &str, amount: u128, b: &BlockInfo, tx_idx: u64, id: &str) -> R<bool>;
  /// A contract deploy inscription sent to the module script
  #[allow(clippy::too_many_arguments)]
  fn deploy(&self, from_pkscript: &str, data: Option<&str>, base64: Option<&str>, b: &BlockInfo, tx_idx: u64, id: &str, byte_len: u64, btc_txid: &str) -> R<()>;
  /// A contract call inscription sent to the module script
  #[allow(clippy::too_many_arguments)]
  fn call(
    &self,
    from_pkscript: &str,
    contract: Option<&str>,
    contract_inscription: Option<&str>,
    data: Option<&str>,
    base64: Option<&str>,
    b: &BlockInfo,
    tx_idx: u64,
    id: &str,
    byte_len: u64,
    btc_txid: &str,
  ) -> R<()>;
  /// A raw EVM transaction inscription sent to the module script; the number of EVM transactions it ran
  #[allow(clippy::too_many_arguments)]
  fn transact(&self, data: Option<&str>, base64: Option<&str>, b: &BlockInfo, tx_idx: u64, id: &str, byte_len: u64, btc_txid: &str) -> R<u64>;
  /// The end of a block with `tx_count` EVM transactions
  fn finalise(&self, b: &BlockInfo, tx_count: u64) -> R<()>;
  /// The EVM balance (18-scaled) of a script's account in a ticker's token
  fn balance(&self, pkscript: &str, ticker: &str) -> R<u128>;
  /// The EVM's latest finalised block number
  fn latest(&self) -> R<u64>;
  /// Drop everything not committed: back to the last `commit` (the RAM layer's blocks, however many)
  fn discard(&self) -> R<()>;
  /// Back to EVM block `to` (at most 10 below the latest)
  fn reorg(&self, to: u64) -> R<()>;
  /// What OPI reads of EVM block `evm_block` after a Bitcoin block (brc20_indexer.rs: debug_getBlockTraceHash and
  /// the BRC2.0 balance events of eth_getLogs, prog_balances.rs): the block's trace hash and its token events in
  /// log order
  fn block_extras(&self, evm_block: u64) -> R<(String, Vec<ProgEvent>)>;
  /// Write the EVM's state to its database
  fn commit(&self) -> R<()>;
}

/// The module script: OP_RETURN "BRC20PROG"
pub const MODULE_SCRIPT: &str = "6a09425243323050524f47";

/// The EVM block number of Bitcoin block `h` on testnet4: the engine's genesis is EVM block 0, Bitcoin block 0 is
/// finalised after it (OPI with every BRC2.0 height 0 runs `brc20_initialise` and then finalises from block 0)
pub fn evm_height(h: u32) -> u64 {
  u64::from(h) + 1
}

/// The EVM block OPI reads trace hash and balance events of after Bitcoin block `h`: block number `h` itself
/// (brc20_indexer.rs passes the Bitcoin height). With the genesis in front (`evm_height`) that is the EVM block of
/// Bitcoin block h-1: on testnet4 OPI's trace hashes and BRC2.0 balances trail one block; copied as it is.
pub fn opi_read_block(h: u32) -> u64 {
  u64::from(h)
}

/// The mint/burn side of a token Transfer (prog_balances.rs ZERO_ADDRESS)
pub const ZERO_ADDRESS: &str = "0x0000000000000000000000000000000000000000";

/// A log the BRC2.0 balances act on (OPI prog_balances.rs BalanceEvent); addresses "0x" + 40 lowercase hex
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProgEvent {
  /// BRC20Created from the controller: a token contract and its name()
  Created { ticker: String, contract: String },
  /// Transfer from any other contract; Err: a log that does not decode (an error only for a registered contract)
  Transfer { contract: String, transfer: Result<(String, String, u128), String> },
}
