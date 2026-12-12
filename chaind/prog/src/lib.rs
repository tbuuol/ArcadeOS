//! BRC2.0 in chaind (user 2026-12-11 "EVM einbetten"): the brc20-prog engine that OPI embeds (0.17.2, Apache-2.0),
//! opened without its RPC server, driven exactly as OPI's event_processor.rs drives it. Its Bitcoin precompiles
//! (getTxDetails, getLastSatLocation, ...) read chaind's own raw blocks and txindex instead of a bitcoind.
//!
//! The engine's methods are `async` only for jsonrpsee; none of them waits (OPI's tests and ours poll them once).

use arcade_chain::Hash256;
use brc20_prog::types::{AddressED, B256ED, Base64Bytes, RawBytes, U256ED};
use brc20_prog::{BitcoinRpc, BitcoinRpcError, Brc20Prog, Brc20ProgApiServer, Brc20ProgConfig};
use chaind_core::txindex::TxIndex;
use chaind_core::ChainView;
use alloy_primitives::{Address, B256};
use alloy_sol_types::{sol, SolCall, SolEvent};
use brc20_prog::types::{EthCall, GetLogsFilter};
use chaind_protocols::prog::{BlockInfo, Prog, ProgEvent};
use std::future::Future;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};

type R<T> = Result<T, String>;

/// Run an engine call that never waits
fn now<F: Future>(f: F) -> F::Output {
  fn raw() -> RawWaker {
    RawWaker::new(std::ptr::null(), &VT)
  }
  static VT: RawWakerVTable = RawWakerVTable::new(|_| raw(), |_| {}, |_| {}, |_| {});
  // SAFETY: the waker's functions do nothing and never touch the null data pointer
  let w = unsafe { Waker::from_raw(raw()) };
  let mut f = std::pin::pin!(f);
  match f.as_mut().poll(&mut Context::from_waker(&w)) {
    Poll::Ready(v) => v,
    // the engine is synchronous behind its async methods; if that ever changes, stop loudly
    Poll::Pending => panic!("brc20-prog: an engine call waited"),
  }
}

fn hash(s: &str) -> R<B256ED> {
  B256ED::try_from(s).map_err(|e| format!("prog: hash {s}: {e}"))
}

fn err<E: std::fmt::Debug>(what: &str) -> impl Fn(E) -> String + '_ {
  move |e| format!("prog: {what}: {e:?}")
}

fn hex_u128(s: &str) -> R<u128> {
  u128::from_str_radix(s.trim_start_matches("0x"), 16).map_err(|e| format!("prog: number {s}: {e}"))
}

/// The engine; one per process (its configuration is process-wide), Bitcoin testnet4 only
pub struct Evm {
  p: Brc20Prog,
  slot: Arc<SourceSlot>,
  // the engine is driven by one thread (Ord's); queries (balances) come from RPC threads
  lock: Mutex<()>,
}

impl Evm {
  /// Open (or create) the engine's database in `dir`, initialised like OPI on testnet4 (genesis hash zero, time 0)
  pub fn open(dir: &Path, network: &str, source: Arc<dyn BitcoinRpc>) -> R<Evm> {
    std::fs::create_dir_all(dir).map_err(|e| format!("prog: {}: {e}", dir.display()))?;
    let config = Brc20ProgConfig {
      db_path: dir.to_str().ok_or("prog: path not UTF-8")?.to_string(),
      // never started: no server
      brc20_prog_rpc_server_url: "127.0.0.1:0".into(),
      bitcoin_rpc_url: String::new(),
      bitcoin_rpc_network: network.to_string(),
      fail_on_bitcoin_rpc_error: true,
      // OPI: EVM_RECORD_TRACES default true
      evm_record_traces: true,
      ..Default::default()
    };
    let slot = Arc::new(SourceSlot(std::sync::RwLock::new(Some(source))));
    let opened = Brc20Prog::open_with_bitcoin_rpc(config, slot.clone()).map_err(|e| format!("prog: open {}: {e}", dir.display())).and_then(|p| {
      now(p.brc20_initialise(B256ED::from([0u8; 32]), 0, 0)).map_err(err("initialise"))?;
      Ok(p)
    });
    match opened {
      Ok(p) => Ok(Evm { p, slot, lock: Mutex::new(()) }),
      Err(e) => {
        slot.clear();
        Err(e)
      }
    }
  }

  fn guard(&self) -> std::sync::MutexGuard<'_, ()> {
    self.lock.lock().unwrap_or_else(|p| p.into_inner())
  }

  /// A token contract's name() from the engine's latest state (OPI prog_balances.rs token_name; caller holds the lock)
  fn token_name(&self, contract: &str) -> R<String> {
    let to = AddressED::try_from(contract).map_err(|e| format!("prog: contract {contract}: {e:?}"))?;
    let call = EthCall::new(Some(Address::ZERO.into()), Some(to), RawBytes::new(format!("0x{}", hex_of(&nameCall {}.abi_encode()))));
    let out = now(self.p.eth_call(call, None)).map_err(err("name()"))?;
    let bytes = unhex(out.trim_start_matches("0x")).ok_or_else(|| format!("prog: name() of {contract}: not hex"))?;
    nameCall::abi_decode_returns(&bytes).map_err(|e| format!("prog: name() of {contract}: {e}"))
  }
}

sol! {
  event BRC20Created(bytes indexed ticker, address indexed contract_address);
  event Transfer(address indexed from, address indexed to, uint256 value);
  function name() external view returns (string memory);
}

/// The BRC20 controller, at the same address on every network (OPI prog_balances.rs)
pub const CONTROLLER_ADDRESS: &str = "0xc54dd4581af2dbf18e4d90840226756e9d2b3cdb";

enum Classified {
  Created(String),
  Transfer(Result<(String, String, u128), String>),
}

fn hex_of(b: &[u8]) -> String {
  b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
  if s.len() % 2 != 0 {
    return None;
  }
  (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

fn lower_address(a: &Address) -> String {
  format!("0x{}", hex_of(a.as_slice()))
}

fn address_from_topic(t: &B256) -> String {
  format!("0x{}", hex_of(&t[12..32]))
}

/// OPI amount_from_data: the first 32-byte word, at most 128 bits
fn amount_from_data(data: &[u8]) -> Result<u128, String> {
  let word = data.get(..32).ok_or_else(|| format!("Transfer data is {} bytes, expected 32", data.len()))?;
  let (high, low) = word.split_at(16);
  if high.iter().any(|b| *b != 0) {
    return Err(format!("Transfer value 0x{} exceeds 128 bits", hex_of(word)));
  }
  Ok(u128::from_be_bytes(low.try_into().expect("16 bytes")))
}

/// OPI classify: BRC20Created from the controller, Transfer from any other contract, nothing else
fn classify(address: &str, topics: &[B256], data: &[u8]) -> R<Option<Classified>> {
  let Some(t0) = topics.first() else { return Ok(None) };
  if address == CONTROLLER_ADDRESS {
    if *t0 != BRC20Created::SIGNATURE_HASH {
      return Ok(None);
    }
    let [_, _ticker_hash, contract, ..] = topics else { return Err(format!("prog: BRC20Created log with {} topics, expected 3", topics.len())) };
    return Ok(Some(Classified::Created(address_from_topic(contract))));
  }
  if *t0 != Transfer::SIGNATURE_HASH {
    return Ok(None);
  }
  let transfer = match topics {
    [_, from, to, ..] => amount_from_data(data).map(|a| (address_from_topic(from), address_from_topic(to), a)),
    t => Err(format!("Transfer log with {} topics, expected 3", t.len())),
  };
  Ok(Some(Classified::Transfer(transfer)))
}

impl Prog for Evm {
  fn deposit(&self, to: &str, ticker: &str, amount: u128, b: &BlockInfo, tx_idx: u64, id: &str) -> R<()> {
    let _g = self.guard();
    now(self.p.brc20_deposit(to.into(), ticker.into(), U256ED::from(amount), b.time, hash(&b.hash)?, tx_idx, id.into())).map_err(err("deposit"))?;
    Ok(())
  }

  fn withdraw(&self, from: &str, ticker: &str, amount: u128, b: &BlockInfo, tx_idx: u64, id: &str) -> R<bool> {
    let _g = self.guard();
    let r = now(self.p.brc20_withdraw(from.into(), ticker.into(), U256ED::from(amount), b.time, hash(&b.hash)?, tx_idx, id.into())).map_err(err("withdraw"))?;
    Ok(!r.status.is_zero())
  }

  fn deploy(&self, from: &str, data: Option<&str>, base64: Option<&str>, b: &BlockInfo, tx_idx: u64, id: &str, byte_len: u64, btc_txid: &str) -> R<()> {
    let _g = self.guard();
    let (d, b64) = (data.map(|d| RawBytes::new(d.to_string())), base64.map(|x| Base64Bytes::new(x.to_string())));
    now(self.p.brc20_deploy(from.into(), d, b64, b.time, hash(&b.hash)?, tx_idx, id.into(), byte_len, hash(btc_txid)?)).map_err(err("deploy"))?;
    Ok(())
  }

  fn call(
    &self,
    from: &str,
    contract: Option<&str>,
    contract_inscription: Option<&str>,
    data: Option<&str>,
    base64: Option<&str>,
    b: &BlockInfo,
    tx_idx: u64,
    id: &str,
    byte_len: u64,
    btc_txid: &str,
  ) -> R<()> {
    let _g = self.guard();
    // OPI: an address that does not parse is no address
    let contract: Option<AddressED> = contract.and_then(|c| AddressED::try_from(c).ok());
    let (d, b64) = (data.map(|d| RawBytes::new(d.to_string())), base64.map(|x| Base64Bytes::new(x.to_string())));
    let ci = contract_inscription.map(str::to_string);
    now(self.p.brc20_call(from.into(), contract, ci, d, b64, b.time, hash(&b.hash)?, tx_idx, id.into(), byte_len, hash(btc_txid)?)).map_err(err("call"))?;
    Ok(())
  }

  fn transact(&self, data: Option<&str>, base64: Option<&str>, b: &BlockInfo, tx_idx: u64, id: &str, byte_len: u64, btc_txid: &str) -> R<u64> {
    let _g = self.guard();
    let (d, b64) = (data.map(|d| RawBytes::new(d.to_string())), base64.map(|x| Base64Bytes::new(x.to_string())));
    let r = now(self.p.brc20_transact(d, b64, b.time, hash(&b.hash)?, tx_idx, id.into(), byte_len, hash(btc_txid)?)).map_err(err("transact"))?;
    Ok(r.len() as u64)
  }

  fn finalise(&self, b: &BlockInfo, tx_count: u64) -> R<()> {
    let _g = self.guard();
    now(self.p.brc20_finalise_block(b.time, hash(&b.hash)?, tx_count)).map_err(err("finalise"))
  }

  fn balance(&self, pkscript: &str, ticker: &str) -> R<u128> {
    let _g = self.guard();
    let s = now(self.p.brc20_balance(pkscript.into(), ticker.into())).map_err(err("balance"))?;
    hex_u128(&s)
  }

  fn latest(&self) -> R<u64> {
    let _g = self.guard();
    let s = now(self.p.eth_block_number()).map_err(err("block number"))?;
    Ok(hex_u128(&s)? as u64)
  }

  fn discard(&self) -> R<()> {
    let _g = self.guard();
    now(self.p.brc20_clear_caches()).map_err(err("clear caches"))
  }

  fn reorg(&self, to: u64) -> R<()> {
    let _g = self.guard();
    now(self.p.brc20_reorg(to)).map_err(err("reorg"))
  }

  fn block_extras(&self, evm_block: u64) -> R<(String, Vec<ProgEvent>)> {
    let _g = self.guard();
    // brc20_prog_client.rs: no trace hash is an error
    let trace = now(self.p.debug_get_block_trace_hash(evm_block.to_string()))
      .map_err(err("trace hash"))?
      .ok_or_else(|| format!("prog: no trace hash for EVM block {evm_block}"))?;
    let filter = GetLogsFilter { from_block: Some(format!("0x{evm_block:x}")), to_block: Some(format!("0x{evm_block:x}")), address: None, topics: None };
    let mut logs = now(self.p.eth_get_logs(filter)).map_err(err("logs"))?;
    logs.sort_by_key(|l| { let (b, t, i): (u64, u64, u64) = (l.block_number.into(), l.transaction_index.into(), l.log_index.into()); (b, t, i) });
    let mut out = Vec::new();
    for l in &logs {
      let address = lower_address(&l.address.address);
      let topics: Vec<B256> = l.topics.iter().map(|t| t.bytes).collect();
      if let Some(ev) = classify(&address, &topics, &l.data.bytes)? {
        out.push(match ev {
          Classified::Created(contract) => ProgEvent::Created { ticker: self.token_name(&contract)?, contract },
          Classified::Transfer(transfer) => ProgEvent::Transfer { contract: address, transfer },
        });
      }
    }
    Ok((trace, out))
  }

  fn commit(&self) -> R<()> {
    let _g = self.guard();
    now(self.p.brc20_commit_to_database()).map_err(err("commit"))
  }
}

/// The Bitcoin precompiles' data from chaind: confirmed transactions through the txindex, heights from the block
/// store. Unknown = None (the precompile call fails, the same for everyone); chaind has no mempool answers here.
pub struct ChainSource {
  pub view: ChainView,
  pub tx: Arc<TxIndex>,
  pub network: bitcoin::Network,
}

impl ChainSource {
  fn find(&self, txid: &bitcoin::Txid) -> Result<Option<(u32, bitcoin::Transaction)>, BitcoinRpcError> {
    use bitcoin::hashes::Hash;
    let ours = Hash256(txid.to_byte_array());
    let found = self.tx.find(&ours, &|h| self.view.block(h).and_then(|raw| arcade_chain::Block::parse_with(&raw, &self.view.params.format).ok()))?;
    let Some((h, _, t)) = found else { return Ok(None) };
    let tx: bitcoin::Transaction = bitcoin::consensus::deserialize(&t.raw).map_err(|e| format!("prog: tx {txid}: {e}"))?;
    Ok(Some((h, tx)))
  }
}

/// brc20-prog keeps its Bitcoin source process-wide (a static, set when it opens). It gets this slot instead of the
/// source itself, and the slot is emptied when the engine goes or its opening fails: else the static would keep the
/// chain's txindex (and its RocksDB lock) after the chain stopped, and every new start of the chain would fail on that
/// lock (seen 2026-12-12 after a failed start at boot).
struct SourceSlot(std::sync::RwLock<Option<Arc<dyn BitcoinRpc>>>);

impl SourceSlot {
  fn get(&self) -> Result<Arc<dyn BitcoinRpc>, BitcoinRpcError> {
    self.0.read().unwrap_or_else(|p| p.into_inner()).clone().ok_or_else(|| "prog: the chain's source is closed".to_string().into())
  }

  fn clear(&self) {
    *self.0.write().unwrap_or_else(|p| p.into_inner()) = None;
  }
}

impl BitcoinRpc for SourceSlot {
  fn get_transaction(&self, txid: &bitcoin::Txid) -> Result<Option<bitcoin::Transaction>, BitcoinRpcError> {
    self.get()?.get_transaction(txid)
  }

  fn get_transaction_with_block_hash(&self, txid: &bitcoin::Txid) -> Result<Option<(bitcoin::Transaction, Option<bitcoin::BlockHash>)>, BitcoinRpcError> {
    self.get()?.get_transaction_with_block_hash(txid)
  }

  fn get_block_height(&self, block_hash: &bitcoin::BlockHash) -> Result<usize, BitcoinRpcError> {
    self.get()?.get_block_height(block_hash)
  }

  fn network(&self) -> Result<bitcoin::Network, BitcoinRpcError> {
    self.get()?.network()
  }
}

impl Drop for Evm {
  fn drop(&mut self) {
    self.slot.clear();
  }
}

impl BitcoinRpc for ChainSource {
  fn get_transaction(&self, txid: &bitcoin::Txid) -> Result<Option<bitcoin::Transaction>, BitcoinRpcError> {
    Ok(self.find(txid)?.map(|(_, t)| t))
  }

  fn get_transaction_with_block_hash(&self, txid: &bitcoin::Txid) -> Result<Option<(bitcoin::Transaction, Option<bitcoin::BlockHash>)>, BitcoinRpcError> {
    use bitcoin::hashes::Hash;
    let Some((h, t)) = self.find(txid)? else { return Ok(None) };
    let id = self.view.id_at(h).ok_or_else(|| format!("prog: no block id at {h}"))?;
    Ok(Some((t, Some(bitcoin::BlockHash::from_byte_array(id.0)))))
  }

  fn get_block_height(&self, block_hash: &bitcoin::BlockHash) -> Result<usize, BitcoinRpcError> {
    use bitcoin::hashes::Hash;
    let h = self.view.store.height_of(&Hash256(block_hash.to_byte_array())).ok_or_else(|| format!("prog: unknown block {block_hash}"))?;
    Ok(h as usize)
  }

  fn network(&self) -> Result<bitcoin::Network, BitcoinRpcError> {
    Ok(self.network)
  }
}

/// brc20-prog's configuration and Bitcoin source are process-wide: tests that open an engine run one at a time
#[cfg(test)]
pub(crate) static ENGINE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
  use super::*;

  pub(crate) struct Nothing;
  impl BitcoinRpc for Nothing {
    fn get_transaction(&self, _: &bitcoin::Txid) -> Result<Option<bitcoin::Transaction>, BitcoinRpcError> {
      Ok(None)
    }
    fn get_transaction_with_block_hash(&self, _: &bitcoin::Txid) -> Result<Option<(bitcoin::Transaction, Option<bitcoin::BlockHash>)>, BitcoinRpcError> {
      Ok(None)
    }
    fn get_block_height(&self, _: &bitcoin::BlockHash) -> Result<usize, BitcoinRpcError> {
      Err("none".into())
    }
    fn network(&self) -> Result<bitcoin::Network, BitcoinRpcError> {
      Ok(bitcoin::Network::Testnet4)
    }
  }

  fn blk(height: u32, n: u8) -> BlockInfo {
    BlockInfo { height, time: 1_700_000_000 + u64::from(height), hash: format!("{n:02x}").repeat(32) }
  }

  /// brc20-prog keeps its source process-wide: after the engine is gone, or when opening it failed, the source (in
  /// chaind: the chain's txindex with its RocksDB lock) must be free again, or the chain could not start a second time
  #[test]
  fn source_is_let_go_after_close_and_after_a_failed_open() {
    let _one = crate::ENGINE_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = std::env::temp_dir().join(format!("chaind-prog-slot-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let src: Arc<Nothing> = Arc::new(Nothing);
    {
      let e = Evm::open(&dir, "testnet4", src.clone()).unwrap();
      assert!(Arc::strong_count(&src) >= 2, "the engine holds it while open");
      drop(e);
    }
    assert_eq!(Arc::strong_count(&src), 1, "closed: nobody holds the source");
    // the database was made for testnet4: opening it for signet fails inside brc20-prog, after it took the source
    assert!(Evm::open(&dir, "signet", src.clone()).is_err());
    assert_eq!(Arc::strong_count(&src), 1, "failed open: nobody holds the source");
    let _ = std::fs::remove_dir_all(&dir);
  }

  /// The engine as the protocols drive it: blocks on disk, blocks of the RAM layer taken back, a crash without commit
  #[test]
  fn deposit_withdraw_layer_and_crash() {
    let _one = crate::ENGINE_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = std::env::temp_dir().join(format!("chaind-prog-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let pk = format!("0014{}", "11".repeat(20));
    {
      let e = Evm::open(&dir, "testnet4", Arc::new(Nothing)).unwrap();
      assert_eq!(e.latest().unwrap(), 0);
      // Bitcoin block 0 = EVM block 1 (protocols' evm_height)
      e.finalise(&blk(0, 1), 0).unwrap();
      e.deposit(&pk, "ordi", 500, &blk(1, 2), 0, &format!("{}i0", "aa".repeat(32))).unwrap();
      assert!(e.withdraw(&pk, "ordi", 200, &blk(1, 2), 1, &format!("{}i0", "bb".repeat(32))).unwrap());
      assert!(!e.withdraw(&pk, "ordi", 900, &blk(1, 2), 2, &format!("{}i0", "cc".repeat(32))).unwrap(), "more than there is");
      e.finalise(&blk(1, 2), 3).unwrap();
      e.commit().unwrap();
      assert_eq!((e.latest().unwrap(), e.balance(&pk, "ordi").unwrap()), (2, 300));
      // what OPI reads of EVM block 2 (Bitcoin block 1): a trace hash, the token's creation, mint 500, burn 200
      let (trace, evs) = e.block_extras(2).unwrap();
      assert_eq!(trace.len(), 64, "{trace}");
      assert!(matches!(&evs[0], ProgEvent::Created { ticker, .. } if ticker == "ordi"), "{evs:?}");
      let amounts: Vec<u128> = evs.iter().filter_map(|e| match e {
        ProgEvent::Transfer { transfer: Ok((_, _, a)), .. } => Some(*a),
        _ => None,
      }).collect();
      assert_eq!(amounts, vec![500, 200], "{evs:?}");
      // the layer: block 2 in RAM only, then taken back
      e.deposit(&pk, "ordi", 7, &blk(2, 3), 0, &format!("{}i0", "dd".repeat(32))).unwrap();
      e.finalise(&blk(2, 3), 1).unwrap();
      assert_eq!(e.balance(&pk, "ordi").unwrap(), 307);
      e.reorg(2).unwrap();
      assert_eq!((e.latest().unwrap(), e.balance(&pk, "ordi").unwrap()), (2, 300));
      e.finalise(&blk(2, 4), 0).unwrap();
      // a RAM layer of Ord's LAG (21 blocks, more than the reorg history of 10): dropped back to the last commit
      for n in 3..24u32 {
        e.deposit(&pk, "ordi", 1, &blk(n, 0x40 + n as u8), 0, &format!("{:064x}i0", n)).unwrap();
        e.finalise(&blk(n, 0x40 + n as u8), 1).unwrap();
      }
      assert_eq!((e.latest().unwrap(), e.balance(&pk, "ordi").unwrap()), (24, 321));
      assert!(e.reorg(2).is_err(), "deeper than the reorg history");
      e.discard().unwrap();
      assert_eq!((e.latest().unwrap(), e.balance(&pk, "ordi").unwrap()), (2, 300));
      // and on from there
      e.finalise(&blk(2, 5), 0).unwrap();
      e.commit().unwrap();
      assert_eq!(e.latest().unwrap(), 3);
      e.finalise(&blk(3, 6), 0).unwrap();
      // no commit: a crash
    }
    let e = Evm::open(&dir, "testnet4", Arc::new(Nothing)).unwrap();
    assert_eq!((e.latest().unwrap(), e.balance(&pk, "ordi").unwrap()), (3, 300), "back at the last commit");
    let _ = std::fs::remove_dir_all(&dir);
  }
}

#[cfg(test)]
mod layer_tests {
  use super::tests::Nothing;
  use super::*;

  /// As ordrun drives it: settled blocks committed, then a RAM layer of 21 blocks (with what OPI reads after each
  /// block) dropped and built again, twice
  #[test]
  fn layer_twice() {
    let _one = crate::ENGINE_TEST_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let dir = std::env::temp_dir().join(format!("chaind-prog-layer-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let pk = format!("0014{}", "22".repeat(20));
    let e = Evm::open(&dir, "testnet4", Arc::new(Nothing)).unwrap();
    let mut n = 0u32;
    let mut block = |e: &Evm, h: u32| {
      n += 1;
      let b = BlockInfo { height: h, time: 1_700_000_000 + u64::from(h), hash: format!("{:064x}", u64::from(n) << 20 | u64::from(h)) };
      e.deposit(&pk, "ordi", 1, &b, 0, &format!("{:064x}i0", n)).unwrap();
      e.finalise(&b, 1).unwrap();
      e.block_extras(u64::from(h)).unwrap();
    };
    for h in 0..30 {
      block(&e, h);
      if h % 10 == 9 {
        e.commit().unwrap();
      }
    }
    e.commit().unwrap();
    let settled = e.latest().unwrap();
    for round in 0..3 {
      e.discard().unwrap();
      assert_eq!(e.latest().unwrap(), settled, "round {round}");
      for h in 30..51 {
        block(&e, h);
      }
      assert_eq!(e.latest().unwrap(), settled + 21);
    }
    let _ = std::fs::remove_dir_all(&dir);
  }
}

#[cfg(test)]
mod probe {
  use super::tests::Nothing;
  use super::*;

  /// Where a copied EVM database stands (CHAIND_EVM_COPY); not a test of its own
  #[test]
  #[ignore]
  fn evm_copy_height() {
    let dir = std::env::var("CHAIND_EVM_COPY").unwrap();
    let e = Evm::open(Path::new(&dir), "testnet4", Arc::new(Nothing)).unwrap();
    eprintln!("EVM latest {}", e.latest().unwrap());
    e.discard().unwrap();
    eprintln!("EVM latest after discard {}", e.latest().unwrap());
  }
}
