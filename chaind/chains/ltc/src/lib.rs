//! chaind chain modules: Litecoin (`ltcmain`, `ltctest` = Litecoin testnet4) and, on the same index, Bitcoin (`btctest`
//! = Bitcoin testnet4, since 2026-12-01; `btcmain` since 2026-12-07).
//!
//! What is Litecoin's own and not the core's: its parameters (here: the data in `arcade-chain`'s `LITECOIN_*`), its
//! index run (the UTXO set, grouped by address, in a database of its own: `index.rs`) and the RPC methods that read
//! that index (`getaddresscoins`). The module never touches the network: it reads the raw blocks the core has put on
//! disk, and it indexes only from stage Live on.

mod index;
pub use index::{run, Index, BUFFER_MAX};
mod owner;
mod swapwatch;
/// the transaction index lives in the core since 2026-12-11 (Kotia has one too); here under its old name
pub use chaind_core::txindex;
pub mod ordrun;
pub use swapwatch::SwapWatch;

use arcade_chain::params::{ChainParams, BITCOIN_MAIN, BITCOIN_TEST4, LITECOIN_MAIN, LITECOIN_TEST};
use chaind_core::config::ChainConf;
use chaind_core::module::{ChainRpc, ModuleRun, RpcError};
use chaind_core::{ChainModule, ChainView};
use serde_json::{json, Value};
use chaind_omni::list::OmniList;
use chaind_omni::state::OmniSink;
use chaind_ord::index::OrdSink;
use chaind_protocols::sink::ProtocolsSink;
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

/// Blocks the index may be behind the headers and still answer (as the relay, core/src/net.rs MAX_LAG)
const MAX_LAG: u32 = 6;

pub struct Ltc;

impl ChainModule for Ltc {
    fn name(&self) -> &'static str {
        "ltc"
    }

    fn params(&self, chain: &str) -> Option<&'static ChainParams> {
        match chain {
            "ltcmain" => Some(&LITECOIN_MAIN),
            "ltctest" => Some(&LITECOIN_TEST),
            // local test bed of the OmniLite rule set (Omni plan 2026-12-02, step 7): not in ALL_CHAINS, never offered
            "ltcregtest" => Some(&arcade_chain::params::LITECOIN_REGTEST),
            _ => None,
        }
    }

    fn start(&self, chain: &str, view: ChainView, _conf: &ChainConf) -> Result<ModuleRun, String> {
        // Omni (OmniLite 0.18.1 rules) runs in the index pass: on tLTC (plan step 8, live comparison with omnilited;
        // user 2026-12-02: one full index rebuild), on the local regtest and, with Ordinals in the same pass, on ltcmain
        // (ordinals plan step 9, 2026-12-06: one rebuild for both).
        let mut sinks: Vec<Arc<dyn chaind_core::sink::BlockSink>> = Vec::new();
        let omni = match chain {
            "ltcmain" => Some(&chaind_omni::params::OMNILITE_LTC),
            "ltctest" => Some(&chaind_omni::params::OMNILITE_LTCTEST),
            "ltcregtest" => Some(&chaind_omni::params::OMNILITE_LTCREGTEST),
            _ => None,
        };
        // Ordinals on ltcmain and (test bed, user 2026-12-11) ltctest: everything ord does (inscriptions, runes, sat
        // index; the address index is chaind's addr table) plus ord20-indexer's protocols with profile standard (LTC-20,
        // .ltc, .litemap). Since step 4 of the index rebuild an index of its own (ordrun: ord.rocks, its own thread),
        // no longer a sink in the coin index's pass.
        let mut ord = None;
        let mut proto = None;
        let ord_net = match chain {
            "ltcmain" => Some((chaind_ord::index::LTC_MAINNET, chaind_ord::runes::Network::Bitcoin, chaind_protocols::LTC_MAINNET)),
            "ltctest" => Some((chaind_ord::index::LTC_TESTNET, chaind_ord::runes::Network::Testnet, chaind_protocols::LTC_TESTNET)),
            _ => None,
        };
        if let Some((heights, network, cfg)) = ord_net {
            let s = Arc::new(ord_sink(heights, network));
            // die Verweise des Ord-Index (Hoehe, Position) werden beim Abfragen aus den Rohbloecken zu txids
            s.set_blocks(Box::new(OwnBlocks(view.clone())));
            // LTC-20, .ltc, .litemap from the Ordinals movement log (chaind-protocols, MIT, spec 2026-12-07): right after
            // each Ord block in the same thread and database
            proto = Some(Arc::new(ProtocolsSink::new(cfg, s.clone())));
            ord = Some(s);
        }
        let sink = omni.map(|net| omni_for(net, &mut sinks));
        let swap = swapwatch_for(chain, &view, &mut sinks)?;
        start_index_with(view, sinks, sink, ord, proto, swap)
    }
}

/// The Ordinals index of ltcmain/ltctest (ord-litecoin heights) and btctest (ord's), ord --index-runes --index-sats, LAG
/// blocks behind the coin index and without undo (user 2026-12-06)
fn ord_sink(heights: chaind_ord::index::Heights, network: chaind_ord::runes::Network) -> OrdSink {
    OrdSink::with_runes(heights, network).with_sats().with_lag(chaind_ord::index::LAG)
}

/// chaind chain module: Bitcoin, `btcmain` (since 2026-12-07) and `btctest` (testnet4, user 2026-12-01: "tBTC").
/// Bitcoin is what Litecoin was forked from: the same transactions, scripts and addresses, without MWEB. So the same
/// index (UTXO set grouped by address) and the same RPC serve it; only the parameters are its own.
pub struct Btc;

impl ChainModule for Btc {
    fn name(&self) -> &'static str {
        "btc"
    }

    fn params(&self, chain: &str) -> Option<&'static ChainParams> {
        match chain {
            // mainnet (user 2026-12-07: "Leg die Bitcoin-Chain auf /media/bitcoin an"): the plain index, no Omni or Ordinals
            "btcmain" => Some(&BITCOIN_MAIN),
            "btctest" => Some(&BITCOIN_TEST4),
            // local test bed of Omni (plan 2026-12-01, stage 3 step 2): not in ALL_CHAINS, never offered
            "btcregtest" => Some(&arcade_chain::params::BITCOIN_REGTEST),
            _ => None,
        }
    }

    fn start(&self, chain: &str, view: ChainView, _conf: &ChainConf) -> Result<ModuleRun, String> {
        // Omni: on the local regtest and on testnet4 (our own open Omni from block 164,000, user 2026-12-02; switched on
        // 2026-12-11 with the parameters as they are, OMNI_BTCTEST4)
        let mut sinks: Vec<Arc<dyn chaind_core::sink::BlockSink>> = Vec::new();
        let omni = match chain {
            "btcregtest" => Some(&chaind_omni::params::OMNI_BTCREGTEST),
            "btctest" => Some(&chaind_omni::params::OMNI_BTCTEST4),
            _ => None,
        };
        let sink = omni.map(|net| omni_for(net, &mut sinks));
        // Ordinals on testnet4 (user 2026-12-11), as ord does it for Bitcoin: inscriptions from block 0 (jubilee 0),
        // runes (Network::Testnet4: from block 0, Bitcoin's halving for the name unlocks) and the sat index with
        // Bitcoin's sats (Heights::coin). Behind it (user 2026-12-11) BRC-20 with BRC2.0, .sats names and .bitmap as
        // OPI indexes them (chaind-protocols with BTC_TESTNET4, the EVM in chaind-prog).
        let mut proto = None;
        let ord = (chain == "btctest").then(|| {
            let s = Arc::new(ord_sink(chaind_ord::index::BTC_TESTNET4, chaind_ord::runes::Network::Testnet4));
            s.set_blocks(Box::new(OwnBlocks(view.clone())));
            proto = Some(Arc::new(ProtocolsSink::new(chaind_protocols::BTC_TESTNET4, s.clone())));
            s
        });
        let swap = swapwatch_for(chain, &view, &mut sinks)?;
        start_index_with(view, sinks, sink, ord, proto, swap)
    }
}

/// Omni (step 3 of the index rebuild): the coin index writes the Omni list (a sink in its pass), Omni itself runs
/// behind it with its own database and thread (chaind_omni::run)
fn omni_for(net: &'static chaind_omni::params::OmniNet, sinks: &mut Vec<Arc<dyn chaind_core::sink::BlockSink>>) -> (Arc<OmniSink>, Arc<OmniList>) {
    let list = Arc::new(OmniList::new(net));
    sinks.push(list.clone());
    (Arc::new(OmniSink::new(net)), list)
}

/// Atomic swaps (plan step S3): the swapwatch sink, on the testnets only (ltctest, btctest). It needs no history, so
/// it attaches to an index that already holds blocks (no rebuild) and records spends of watched owners from then on.
fn swapwatch_for(chain: &str, view: &ChainView, sinks: &mut Vec<Arc<dyn chaind_core::sink::BlockSink>>) -> Result<Option<Arc<SwapWatch>>, String> {
    if !matches!(chain, "ltctest" | "btctest") {
        return Ok(None);
    }
    let s = Arc::new(SwapWatch::new(&view.dir)?);
    sinks.push(s.clone());
    Ok(Some(s))
}

/// As `start_index`, with extra indexes in the same pass (Omni, Ordinals). `omni`, `ord`: those sinks among them, for
/// their RPC.
fn start_index_with(
    view: ChainView,
    sinks: Vec<Arc<dyn chaind_core::sink::BlockSink>>,
    omni: Option<(Arc<OmniSink>, Arc<OmniList>)>,
    ord: Option<Arc<OrdSink>>,
    proto: Option<Arc<ProtocolsSink>>,
    swap: Option<Arc<SwapWatch>>,
) -> Result<ModuleRun, String> {
    // every database is opened before any thread starts: when one fails to open (2026-12-12: brc20prog at boot), no
    // thread of this attempt keeps running and holding the others, and the next attempt finds them free
    let idx = Arc::new(index::Index::open_with(&view.dir, sinks)?);
    let mut handles = Vec::new();
    // Omni on its own: its database first (the RPC reads it), its thread behind the coin index (started below)
    if let Some((o, _)) = &omni {
        chaind_omni::run::open(&view, o)?;
    }
    let name = format!("{}-idx", view.chain);
    // the transaction index (as Core's txindex=1): its own database and thread, behind the coin index
    let tx = Arc::new(txindex::TxIndex::open(&view.dir)?);
    // BRC2.0 (Bitcoin): the EVM in its own database next to the chain's, its Bitcoin data from blocks and txindex
    if let Some(p) = proto.as_ref().filter(|p| p.config().chain == chaind_protocols::Chain::Bitcoin) {
        let source = Arc::new(chaind_prog::ChainSource { view: view.clone(), tx: tx.clone(), network: bitcoin::Network::Testnet4 });
        p.set_prog(Arc::new(chaind_prog::Evm::open(&view.dir.join("brc20prog"), p.config().network, source)?));
    }
    // Ord on its own (step 4): its database first (the RPC reads it), then its thread behind coin index and txindex
    if let Some(o) = &ord {
        ordrun::open(&view, o, proto.as_deref())?;
    }
    // all open: now the threads
    if let Some((o, list)) = &omni {
        let (v, o, list, i) = (view.clone(), o.clone(), list.clone(), idx.clone() as Arc<dyn chaind_core::sink::IndexReader>);
        handles.push(std::thread::Builder::new().name(format!("{}-omni", view.chain)).spawn(move || chaind_omni::run::run(v, o, list, i)).map_err(|e| e.to_string())?);
    }
    let omni = omni.map(|(o, _)| o);
    if let Some(o) = &ord {
        let (v, o, p, i, t) = (view.clone(), o.clone(), proto.clone(), idx.clone(), tx.clone());
        handles.push(std::thread::Builder::new().name(format!("{}-ord", view.chain)).spawn(move || ordrun::run(v, o, p, i, t)).map_err(|e| e.to_string())?);
    }
    let rpc = Arc::new(LtcRpc { view: view.clone(), idx: idx.clone(), omni, ord, proto, swap, tx: Some(tx.clone()), started: SystemTime::now() });
    let idx_for_coins = idx.clone();
    let (tx_view, tx_idx) = (view.clone(), idx.clone());
    let t = std::thread::Builder::new().name(format!("{}-tx", view.chain)).spawn(move || txindex::run(tx_view, tx, index::UNDO_KEEP, move || tx_idx.indexed())).map_err(|e| e.to_string())?;
    let h = std::thread::Builder::new().name(name).spawn(move || index::run(view, idx)).map_err(|e| e.to_string())?;
    handles.extend([h, t]);
    Ok(ModuleRun { handles, rpc: Some(rpc), coins: Some(Arc::new(index::Coins(idx_for_coins))) })
}

/// The module's RPC: what its index can answer.
struct LtcRpc {
    view: ChainView,
    idx: Arc<index::Index>,
    /// on a chain with Omni: the sink in the index pass, for the omni_* methods (chaind_omni::rpc)
    omni: Option<Arc<OmniSink>>,
    /// on ltcmain: the Ordinals sink in the index pass, for the ord_* methods (chaind_ord::rpc)
    ord: Option<Arc<OrdSink>>,
    /// on ltcmain: the protocols sink (LTC-20, .ltc, .litemap; chaind_protocols::rpc)
    proto: Option<Arc<ProtocolsSink>>,
    /// on ltctest/btctest: the swapwatch sink (atomic swaps, plan step S3), see SWAP_METHODS
    swap: Option<Arc<SwapWatch>>,
    /// the transaction index: getrawtransaction without a height (None in tests that build no txindex)
    tx: Option<Arc<txindex::TxIndex>>,
    /// when the module started (ord_status: started)
    started: SystemTime,
}

/// The share port's list: getaddresscoins and getrawtransaction (every chain has its txindex), on a chain with Omni every omni_* method (all read only; the createpayload
/// ones only build bytes, omni_dryrun throws its write away), on a chain with Ordinals every ord_* method (read only)
fn shared_list(omni: bool, ord: bool, proto: Option<chaind_protocols::Chain>, swap: bool) -> &'static [&'static str] {
    fn build(omni: bool, ord: bool, proto: Option<chaind_protocols::Chain>, swap: bool) -> Vec<&'static str> {
        let mut l = vec!["getaddresscoins", "getrawtransaction"];
        if swap {
            // atomic swaps (the admin talks to the share port): the watch set, spenders
            l.extend(SWAP_METHODS.iter().copied());
        }
        if omni {
            l.extend(chaind_omni::rpc::METHODS.iter().copied());
        }
        if ord {
            l.extend(chaind_ord::rpc::METHODS.iter().copied());
        }
        if let Some(chain) = proto {
            // LTC-20, .ltc, .litemap or BRC-20, .sats names, .bitmap (chaind-protocols): built once, kept for the process
            l.extend(chaind_protocols::rpc::methods(chain).into_iter().map(|m| &*Box::leak(m.into_boxed_str())));
        }
        l
    }
    static L: [OnceLock<Vec<&'static str>>; 24] = [const { OnceLock::new() }; 24];
    let p = match proto {
        None => 0,
        Some(chaind_protocols::Chain::Litecoin) => 1,
        Some(chaind_protocols::Chain::Bitcoin) => 2,
    };
    L[usize::from(omni) + 2 * usize::from(ord) + 4 * p + 12 * usize::from(swap)].get_or_init(|| build(omni, ord, proto, swap))
}

/// The methods of the swapwatch sink (ltctest, btctest), also on the share port
pub const SWAP_METHODS: &[&str] = &["watchaddress", "unwatchaddress", "getspender"];


impl ChainRpc for LtcRpc {
    fn call(&self, method: &str, p: &[Value]) -> Option<Result<Value, RpcError>> {
        match method {
            "getaddresscoins" => Some(self.address_coins(p)),
            "getrawtransaction" => Some(chaind_core::txindex::getrawtransaction(&self.view, self.tx.as_deref(), p)),
            "watchaddress" | "unwatchaddress" | "getspender" => {
                let swap = self.swap.as_ref()?;
                Some(match method {
                    "watchaddress" => self.watch_address(swap, p, true),
                    "unwatchaddress" => self.watch_address(swap, p, false),
                    _ => self.spender(swap, p),
                })
            }
            m if m.starts_with("ord_") => {
                let ord = self.ord.as_ref()?;
                chaind_ord::rpc::call(ord, &OrdView(self), method, p)
            }
            _ => {
                if let Some(proto) = self.proto.as_ref() {
                    if let Some(r) = chaind_protocols::rpc::call(proto, &ProtoView(self), method, p) {
                        return Some(r);
                    }
                }
                let omni = self.omni.as_ref()?;
                chaind_omni::rpc::call(omni, &OmniView(self), method, p)
            }
        }
    }

    /// For the box's other services on the share port (no cookie, reads only): the coins of an address, on a chain with
    /// Omni the omni_* methods (the arcade page's token tab, 2026-12-06), on ltcmain the ord_* methods (ordinals plan
    /// step 9). The arcade page shows the balance on this chain with getaddresscoins (2026-12-01).
    fn shared(&self) -> &'static [&'static str] {
        shared_list(self.omni.is_some(), self.ord.is_some(), self.proto.as_ref().map(|p| p.config().chain), self.swap.is_some())
    }
}

/// What the chaind-protocols methods read from the chain: readiness as getaddresscoins, the core's block ids, headers
/// and raw blocks, the best header
struct ProtoView<'a>(&'a LtcRpc);

impl chaind_protocols::rpc::ProtoChain for ProtoView<'_> {
    fn ready(&self) -> Result<(), RpcError> {
        self.0.ready()
    }
    fn block_hash(&self, height: u32) -> Option<String> {
        Some(self.0.view.id_at(height)?.to_hex())
    }
    fn block_time(&self, height: u32) -> Option<u32> {
        Some(self.0.view.header(height)?.time)
    }
    fn block(&self, height: u32) -> Option<arcade_chain::Block> {
        let v = &self.0.view;
        arcade_chain::Block::parse_with(&v.block(height)?, &v.params.format).ok()
    }
    fn source_tip(&self) -> u32 {
        self.0.view.htip()
    }
}

/// How far Omni may be behind the coin index and still answer (it follows a new block within moments)
const OMNI_SLACK: u32 = 1;

/// What the omni_* methods read from the chain: the index's height, the core's headers and raw blocks, the mempool and
/// the coins (index, then mempool)
struct OmniView<'a>(&'a LtcRpc);

impl chaind_omni::rpc::OmniChain for OmniView<'_> {
    fn ready(&self) -> Result<(), RpcError> {
        // as getaddresscoins: only Live and caught up (plan step 10.4: no partial states during a rebuild); and Omni, in
        // its own thread, at most a block behind the coin index and not reading its list again
        self.0.ready()?;
        let Some(o) = self.0.omni.as_ref() else { return Ok(()) };
        let (done, behind) = (o.done().0, self.0.idx.indexed());
        if done + OMNI_SLACK < behind || o.reparse_pending().unwrap_or(true) {
            return Err((-28, format!("Omni is catching up (block {done} of {behind})")));
        }
        Ok(())
    }
    fn tip(&self) -> u32 {
        self.0.omni.as_ref().map_or(0, |o| o.done().0)
    }
    fn block_id(&self, height: u32) -> Option<(String, u32)> {
        let v = &self.0.view;
        Some((v.id_at(height)?.to_hex(), v.header(height)?.time))
    }
    fn block(&self, height: u32) -> Option<arcade_chain::Block> {
        let v = &self.0.view;
        arcade_chain::Block::parse_with(&v.block(height)?, &v.params.format).ok()
    }
    fn mempool(&self) -> Vec<arcade_chain::Tx> {
        let mp = self.0.view.mempool.lock().unwrap();
        mp.order.iter().filter_map(|id| mp.txs.get(id).map(|t| t.tx.clone())).collect()
    }
    fn coin(&self, txid: &arcade_chain::Hash256, vout: u32) -> Option<chaind_core::mempool::Coin> {
        self.0.idx.coin(txid, vout).or_else(|| self.0.view.mempool.lock().unwrap().coin(&chaind_core::mempool::outkey(txid, vout)))
    }
    fn params(&self) -> &'static ChainParams {
        self.0.view.params
    }
}

/// What the ord_* methods read from the chain: the index's height, the core's block ids and raw blocks, the coins
/// (index, then mempool) and the addr table (ord's address index, step 8 A1)
struct OrdView<'a>(&'a LtcRpc);

impl chaind_ord::rpc::OrdChain for OrdView<'_> {
    fn ready(&self) -> Result<(), RpcError> {
        // as getaddresscoins: only Live and caught up (plan step 10.4: no partial states during a rebuild)
        self.0.ready()?;
        // and Ord itself (its own thread since step 4): at most one block more behind than its LAG
        let (tip, at) = (self.tip(), self.0.idx.indexed());
        if tip + chaind_ord::index::LAG + 1 < at {
            return Err((-28, format!("Ord is catching up: at block {tip}, the coin index at {at}")));
        }
        Ok(())
    }
    /// the block Ord answers for: the top of its RAM layer (up to the tip, user 2026-12-11), else what is on disk (LAG
    /// blocks behind the index, without undo)
    fn tip(&self) -> u32 {
        use chaind_core::sink::BlockSink;
        let Some(ord) = self.0.ord.as_ref() else { return 0 };
        ord.read_txn().ok().and_then(|r| ord.done(&r).ok()).unwrap_or(0)
    }
    fn chain(&self) -> &'static str {
        match self.0.view.chain.as_str() {
            "ltcmain" => "mainnet",
            // ord-litecoin Chain::Testnet (rune rules Network::Testnet)
            "ltctest" => "testnet",
            // ord Chain::Testnet4 (rune rules Network::Testnet4, user 2026-12-11)
            "btctest" => "testnet4",
            _ => "regtest",
        }
    }
    fn block_hash(&self, height: u32) -> Option<arcade_chain::Hash256> {
        if height > self.tip() {
            return None;
        }
        self.0.view.id_at(height)
    }
    fn height_of(&self, hash: &arcade_chain::Hash256) -> Option<u32> {
        // on the active chain and indexed (as getblockheader's height_on_chain)
        let h = self.0.view.store.height_of(hash)?;
        (h <= self.tip() && self.0.view.id_at(h).as_ref() == Some(hash)).then_some(h)
    }
    fn block(&self, height: u32) -> Option<arcade_chain::Block> {
        let v = &self.0.view;
        arcade_chain::Block::parse_with(&v.block(height)?, &v.params.format).ok()
    }
    fn unspent(&self, txid: &chaind_ord::inscriptions::inscription_id::Txid, vout: u32) -> Option<(u64, Vec<u8>, u32)> {
        let id = arcade_chain::Hash256(*txid);
        let k = chaind_core::mempool::outkey(&id, vout);
        let mp = self.0.view.mempool.lock().unwrap();
        if mp.spends(&k).is_some() {
            return None;
        }
        if let Some(c) = self.0.idx.coin(&id, vout) {
            return Some((c.value, c.script, self.tip().saturating_sub(c.height) + 1));
        }
        mp.coin(&k).map(|c| (c.value, c.script, 0))
    }
    fn in_index(&self, txid: &chaind_ord::inscriptions::inscription_id::Txid, vout: u32) -> bool {
        self.0.idx.coin(&arcade_chain::Hash256(*txid), vout).is_some()
    }
    fn params(&self) -> &'static ChainParams {
        self.0.view.params
    }
    fn address_index(&self) -> bool {
        true
    }
    fn address_outputs(&self, script: &[u8]) -> Vec<(chaind_ord::inscriptions::inscription_id::Txid, u32, u64)> {
        self.0
            .idx
            .utxos_of_script(script)
            .into_iter()
            .map(|(op, value, _, _)| (op[..32].try_into().unwrap(), u32::from_be_bytes(op[32..].try_into().unwrap()), value))
            .collect()
    }
    fn started(&self) -> SystemTime {
        self.0.started
    }
}

impl LtcRpc {
    /// Whether the index may answer: the chain is Live and the index at most MAX_LAG blocks behind the headers (as the
    /// relay's check, core/src/net.rs). Before that it is empty or a partial state (a rebuild runs for days): an error,
    /// never an answer that would read as "no money" or "no inscription" (plan step 10.4).
    fn ready(&self) -> Result<(), RpcError> {
        if !self.view.is_live() {
            return Err((-28, "the chain is still in its first sync (stage init): no index yet".into()));
        }
        let (at, htip) = (self.idx.indexed(), self.view.htip());
        if at + MAX_LAG < htip {
            return Err((-28, format!("the index is at block {at}, the headers at {htip}: still catching up")));
        }
        if !self.idx.addr_ready() {
            return Err((-28, "the index is making its address list (the end of a rebuild)".into()));
        }
        Ok(())
    }

    /// The coins of an address (or a list of them), from the index: as chaind's first generation answered it
    /// (`{"height", "coins": [{address, txid, vout, sats, height, confirmations, coinbase, scriptPubKey}]}`), so the
    /// arcade's services read it unchanged. `height` is the block the index is at. Until the chain is Live the index is
    /// empty: then it is an error, not an empty answer that would look like "no money".
    fn address_coins(&self, p: &[Value]) -> Result<Value, RpcError> {
        let addrs: Vec<String> = match p.first() {
            Some(Value::String(a)) => vec![a.clone()],
            Some(Value::Array(v)) => v.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
            _ => return Err((-8, "address or list of addresses".into())),
        };
        self.ready()?;
        // with the mempool (unless the second parameter is false): a coin an unconfirmed transaction spends is left out,
        // one it pays is in with 0 confirmations, as chaind 0.1 answered
        let with_mempool = p.get(1).and_then(|v| v.as_bool()).unwrap_or(true);
        let at = self.idx.indexed();
        let mp = self.view.mempool.lock().unwrap();
        let mut out = Vec::new();
        for a in &addrs {
            let script = chaind_core::addr::script_of(self.view.params, a).ok_or_else(|| (-5, format!("Invalid address {a}")))?;
            let owner = owner::owner_of(&script).ok_or_else(|| (-5, format!("Invalid address {a}")))?;
            let script_hex: String = script.iter().map(|x| format!("{x:02x}")).collect();
            for (op, sats, height, coinbase) in self.idx.utxos_of(&owner) {
                if with_mempool && mp.spends(&op).is_some() {
                    continue;
                }
                let txid = arcade_chain::Hash256(op[..32].try_into().unwrap());
                let vout = u32::from_be_bytes(op[32..].try_into().unwrap());
                out.push(json!({"address": a, "txid": txid.to_hex(), "vout": vout, "sats": sats, "height": height,
                    "confirmations": at.saturating_sub(height) + 1, "coinbase": coinbase, "scriptPubKey": script_hex}));
            }
            if with_mempool {
                for id in &mp.order {
                    let t = &mp.txs[id];
                    for (v, o) in t.tx.outputs.iter().enumerate() {
                        let k = chaind_core::mempool::outkey(id, v as u32);
                        if owner::owner_of(&o.script_pubkey) == Some(owner) && mp.spends(&k).is_none() {
                            out.push(json!({"address": a, "txid": id.to_hex(), "vout": v, "sats": o.value, "height": null,
                                "confirmations": 0, "coinbase": false, "scriptPubKey": script_hex}));
                        }
                    }
                }
            }
        }
        Ok(json!({"height": at, "coins": out}))
    }

    /// watchaddress / unwatchaddress <address>: its owner joins or leaves the watch set (persisted); true
    fn watch_address(&self, swap: &SwapWatch, p: &[Value], on: bool) -> Result<Value, RpcError> {
        let a = p.first().and_then(Value::as_str).ok_or((-8, "address".to_string()))?;
        let script = chaind_core::addr::script_of(self.view.params, a).ok_or_else(|| (-5, format!("Invalid address {a}")))?;
        let owner = owner::owner_of(&script).ok_or_else(|| (-5, format!("Invalid address {a}")))?;
        if on { swap.watch(owner) } else { swap.unwatch(&owner) }.map_err(|e| (-1, e))?;
        Ok(json!(true))
    }

    /// getspender <txid> <vout>: who spends that output, the mempool first, then the spent table (watched owners
    /// only, recorded from when they were watched): {"txid", "height": h | null}, null if unknown
    fn spender(&self, swap: &SwapWatch, p: &[Value]) -> Result<Value, RpcError> {
        let txid = p.first().and_then(Value::as_str).and_then(|s| arcade_chain::Hash256::from_hex(s).ok()).ok_or((-8, "txid (hex) and vout".to_string()))?;
        let vout = p.get(1).and_then(Value::as_u64).and_then(|v| u32::try_from(v).ok()).ok_or((-8, "txid (hex) and vout".to_string()))?;
        let k = chaind_core::mempool::outkey(&txid, vout);
        if let Some(by) = self.view.mempool.lock().unwrap().spends(&k) {
            return Ok(json!({"txid": by.to_hex(), "height": null}));
        }
        self.ready()?;
        Ok(match swap.spender(&k) {
            Some((by, h)) => json!({"txid": by.to_hex(), "height": h}),
            None => Value::Null,
        })
    }

}

#[cfg(test)]
mod tests {
    use super::*;
    use arcade_chain::Tx;
    use chaind_core::module::Progress;
    use chaind_core::ram::Pool;
    use chaind_core::store::ChainStore;
    use std::sync::atomic::Ordering;

    fn coinbase(outputs: &[(u64, Vec<u8>)]) -> Tx {
        let mut v = 1i32.to_le_bytes().to_vec();
        v.push(1);
        v.extend([0u8; 32]);
        v.extend(0xffff_ffffu32.to_le_bytes());
        v.push(0);
        v.extend(0xffff_ffffu32.to_le_bytes());
        v.push(outputs.len() as u8);
        for (val, s) in outputs {
            v.extend(val.to_le_bytes());
            v.push(s.len() as u8);
            v.extend(s);
        }
        v.extend(0u32.to_le_bytes());
        Tx::parse(&v).unwrap()
    }

    #[test]
    fn getaddresscoins_answers_as_the_first_generation_did_and_only_when_live() {
        let d = std::env::temp_dir().join(format!("chaind-ltc-rpc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let p = &LITECOIN_TEST;
        let progress = Arc::new(Progress::default());
        let pool = Arc::new(Pool::new(1 << 20));
        let mempool = Arc::new(std::sync::Mutex::new(chaind_core::mempool::Mempool::new("ltctest", pool.clone(), 1000)));
        let view = ChainView { chain: "ltctest".into(), params: p, dir: d.clone(), store: Arc::new(ChainStore::open(&d).unwrap()), progress: progress.clone(), mem: pool, mempool, blocks_out: Default::default() };
        let idx = Arc::new(index::Index::open(&d).unwrap());
        let rpc = LtcRpc { view: view.clone(), idx: idx.clone(), omni: None, ord: None, proto: None, swap: None, tx: None, started: SystemTime::now() };
        let mut script = vec![0x76, 0xa9, 20];
        script.extend([4u8; 20]);
        script.extend([0x88, 0xac]);
        let (_, addr) = chaind_core::addr::address_of(p, &script).unwrap();
        let cb = coinbase(&[(1234, script.clone())]);
        let mut u = index::Undo::default();
        let mut w = idx.env.write_txn().unwrap();
        idx.apply_tx(&mut w, &cb, 5, &mut u).unwrap();
        w.commit().unwrap();

        // stage Init: an error, never an empty list that would read as "no money"
        let e = rpc.call("getaddresscoins", &[json!(addr)]).unwrap().unwrap_err();
        assert_eq!(e.0, -28);
        progress.live.store(true, Ordering::SeqCst);
        let v = rpc.call("getaddresscoins", &[json!(addr)]).unwrap().unwrap();
        let c = &v["coins"][0];
        assert_eq!(c["address"], json!(addr));
        assert_eq!(c["txid"], json!(cb.txid.to_hex()));
        assert_eq!((c["vout"].clone(), c["sats"].clone(), c["height"].clone(), c["coinbase"].clone()), (json!(0), json!(1234), json!(5), json!(true)));
        assert_eq!(c["scriptPubKey"], json!(script.iter().map(|x| format!("{x:02x}")).collect::<String>()));
        // a list of addresses, a wrong address, another module's method
        assert_eq!(rpc.call("getaddresscoins", &[json!([addr.clone(), addr])]).unwrap().unwrap()["coins"].as_array().unwrap().len(), 2);
        assert_eq!(rpc.call("getaddresscoins", &[json!("nonsense")]).unwrap().unwrap_err().0, -5);
        assert!(rpc.call("getblockcount", &[]).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_transaction_goes_through_the_mempool_into_getaddresscoins() {
        let d = std::env::temp_dir().join(format!("chaind-ltc-mp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let p = &LITECOIN_TEST;
        let progress = Arc::new(Progress::default());
        progress.live.store(true, Ordering::SeqCst);
        let pool = Arc::new(Pool::new(1 << 20));
        let mempool = Arc::new(std::sync::Mutex::new(chaind_core::mempool::Mempool::new("ltctest", pool.clone(), 1000)));
        let view = ChainView { chain: "ltctest".into(), params: p, dir: d.clone(), store: Arc::new(ChainStore::open(&d).unwrap()), progress, mem: pool, mempool: mempool.clone(), blocks_out: Default::default() };
        let idx = Arc::new(index::Index::open(&d).unwrap());
        let rpc = LtcRpc { view, idx: idx.clone(), omni: None, ord: None, proto: None, swap: None, tx: None, started: SystemTime::now() };
        // P2SH of the redeem script OP_TRUE: spendable without a key, and the script check still runs for real
        let mut p2sh = vec![0xa9, 20];
        p2sh.extend(arcade_chain::hash::hash160(&[0x51]));
        p2sh.push(0x87);
        let mut p2pkh = vec![0x76, 0xa9, 20];
        p2pkh.extend([6u8; 20]);
        p2pkh.extend([0x88, 0xac]);
        let (_, from) = chaind_core::addr::address_of(p, &p2sh).unwrap();
        let (_, to) = chaind_core::addr::address_of(p, &p2pkh).unwrap();
        let cb = coinbase(&[(5_000_000, p2sh.clone())]);
        let mut u = index::Undo::default();
        let mut w = idx.env.write_txn().unwrap();
        idx.apply_tx(&mut w, &cb, 1, &mut u).unwrap();
        idx.set_indexed(&mut w, 200).unwrap(); // the coinbase is mature
        w.commit().unwrap();
        // spend it: scriptSig pushes the redeem script
        let mut raw = 2i32.to_le_bytes().to_vec();
        raw.push(1);
        raw.extend(cb.txid.0);
        raw.extend(0u32.to_le_bytes());
        raw.extend([2, 0x01, 0x51]);
        raw.extend(0xffff_fffeu32.to_le_bytes());
        raw.push(1);
        raw.extend(4_000_000u64.to_le_bytes());
        raw.push(p2pkh.len() as u8);
        raw.extend(&p2pkh);
        raw.extend(0u32.to_le_bytes());
        let txid = mempool.lock().unwrap().accept(p, &raw, &index::Coins(idx.clone())).unwrap();
        // the spent coin is gone from `from`, the new one is at `to` with 0 confirmations
        let v = rpc.call("getaddresscoins", &[json!(from)]).unwrap().unwrap();
        assert!(v["coins"].as_array().unwrap().is_empty());
        let v = rpc.call("getaddresscoins", &[json!(to)]).unwrap().unwrap();
        assert_eq!(v["coins"][0]["txid"], json!(txid.to_hex()));
        assert_eq!(v["coins"][0]["confirmations"], json!(0));
        assert_eq!(v["coins"][0]["sats"], json!(4_000_000));
        // without the mempool: as confirmed
        let v = rpc.call("getaddresscoins", &[json!(from), json!(false)]).unwrap().unwrap();
        assert_eq!(v["coins"].as_array().unwrap().len(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_omni_methods_are_wired_on_a_chain_with_omni_and_only_answer_when_live() {
        let d = std::env::temp_dir().join(format!("chaind-ltc-omni-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let p = &LITECOIN_TEST;
        let progress = Arc::new(Progress::default());
        let pool = Arc::new(Pool::new(1 << 20));
        let mempool = Arc::new(std::sync::Mutex::new(chaind_core::mempool::Mempool::new("ltctest", pool.clone(), 1000)));
        let view = ChainView { chain: "ltctest".into(), params: p, dir: d.clone(), store: Arc::new(ChainStore::open(&d).unwrap()), progress: progress.clone(), mem: pool, mempool, blocks_out: Default::default() };
        let sink = Arc::new(OmniSink::new(&chaind_omni::params::OMNILITE_LTCTEST));
        let idx = Arc::new(index::Index::open_with(&d, vec![sink.clone() as Arc<dyn chaind_core::sink::BlockSink>]).unwrap());
        let rpc = LtcRpc { view, idx, omni: Some(sink), ord: None, proto: None, swap: None, tx: None, started: SystemTime::now() };
        let shared = rpc.shared();
        assert!(shared.contains(&"getaddresscoins") && shared.contains(&"omni_getinfo") && shared.contains(&"omni_dryrun") && shared.contains(&"omni_createpayload_anydata"));
        assert_eq!(shared.len(), 2 + chaind_omni::rpc::METHODS.len());
        // stage Init: an error, as getaddresscoins
        assert_eq!(rpc.call("omni_getinfo", &[]).unwrap().unwrap_err().0, -28);
        progress.live.store(true, Ordering::SeqCst);
        let info = rpc.call("omni_getinfo", &[]).unwrap().unwrap();
        assert_eq!((info["block"].clone(), info["omnicoreversion_int"].clone()), (json!(0), json!(90_001_000)));
        assert_eq!(rpc.call("omni_createpayload_simplesend", &[json!(1), json!("1")]).unwrap().unwrap(), json!("00000000000000010000000005f5e100"));
        assert_eq!(rpc.call("omni_listpendingtransactions", &[]).unwrap().unwrap(), json!([]));
        assert!(rpc.call("omni_nosuchmethod", &[]).is_none() && rpc.call("getblockcount", &[]).is_none());
        // without Omni (Bitcoin): only getaddresscoins and getrawtransaction
        let rpc = LtcRpc { omni: None, ..rpc };
        assert_eq!(rpc.shared(), &["getaddresscoins", "getrawtransaction"]);
        assert!(rpc.call("omni_getinfo", &[]).is_none());
        let _ = std::fs::remove_dir_all(&d);
    }

    struct Made(Vec<arcade_chain::Block>);
    impl chaind_core::sink::BlockSource for Made {
        fn block(&self, h: u32) -> Option<arcade_chain::Block> {
            self.0.get(h.checked_sub(1)? as usize).cloned()
        }
    }

    /// Every table of an index, entry by entry (`undo` and `ids` apart: a buffered batch keeps fewer of them)
    type Dump = std::collections::BTreeMap<String, Vec<(Vec<u8>, Vec<u8>)>>;
    fn dump(idx: &index::Index) -> Dump {
        let r = idx.env.read_txn().unwrap();
        ["meta", "out", "addr", "ids", "undo", "ord", "protocols", "omni", "omni_undo"]
            .iter()
            .filter_map(|n| {
                let db = idx.env.open_table(n)?;
                Some((n.to_string(), db.iter(&r).unwrap().map(|x| x.unwrap()).collect()))
            })
            .collect()
    }

    fn assert_same(plain: &Dump, buffered: &Dump, kept: usize) {
        for (name, a) in plain {
            let b = &buffered[name];
            if name == "ids" || name == "undo" {
                assert!(b.len() >= kept, "{name}: {} kept", b.len());
                let n = a.len().min(b.len());
                assert!(a[a.len() - n..] == b[b.len() - n..], "{name}");
            } else {
                assert!(a == b, "{name}: {} and {} entries", a.len(), b.len());
            }
        }
    }

    /// The write buffer of a catching-up index (chaind_core::cache) changes nothing in the tables: random blocks, once
    /// written directly and once in buffered batches, with a batch lost half way, a repeated coinbase id, and the
    /// change to normal batches with a reorg after it.
    #[test]
    fn a_buffered_index_is_the_same_as_a_direct_one() {
        let mut x = 0x9e3779b97f4a7c15u64;
        let mut rnd = move |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % n
        };
        let script = |n: u64| {
            if n % 7 == 0 {
                let mut s = vec![0x51, 33, 2];
                s.extend([n as u8; 32]);
                s.extend([0x51, 0xae]);
                return s;
            }
            let mut s = vec![0x76, 0xa9, 20];
            s.extend([n as u8; 20]);
            s.extend([0x88, 0xac]);
            s
        };
        let mut coins: Vec<(arcade_chain::Hash256, u32, u64)> = Vec::new();
        let mut blocks = Vec::new();
        for h in 1..=420u32 {
            // now and then the coinbase of an earlier block again, byte for byte (possible before BIP34)
            let salt = if h % 50 == 0 { h - 3 } else { h };
            let cb = spend(&[(arcade_chain::Hash256::ZERO, 0xffff_ffff, salt.to_le_bytes().to_vec())], &[(5_000_000_000, script(salt as u64 % 40))]);
            coins.retain(|c| c.0 != cb.txid);
            let mut txs = vec![cb];
            for _ in 0..rnd(12) {
                let n = (1 + rnd(4)).min(coins.len() as u64);
                if n == 0 {
                    break;
                }
                let mut inputs = Vec::new();
                let mut sum = 0;
                for _ in 0..n {
                    // young coins more often than old ones
                    let span = if rnd(4) == 0 { coins.len() } else { coins.len().min(15) } as u64;
                    let c = coins.remove(coins.len() - 1 - rnd(span) as usize);
                    sum += c.2;
                    inputs.push((c.0, c.1, vec![]));
                }
                let mut outputs = Vec::new();
                for _ in 0..rnd(4) {
                    let v = rnd(sum + 1);
                    outputs.push((v, script(rnd(40))));
                    sum -= v;
                }
                outputs.push((sum, script(rnd(40))));
                let t = spend(&inputs, &outputs);
                coins.extend(t.outputs.iter().enumerate().map(|(n, o)| (t.txid, n as u32, o.value)));
                txs.push(t);
            }
            coins.push((txs[0].txid, 0, 5_000_000_000));
            let mut id = [7u8; 32];
            id[..4].copy_from_slice(&h.to_le_bytes());
            blocks.push(arcade_chain::Block { id: arcade_chain::Hash256(id), header: arcade_chain::Header::parse(&[0u8; 80]), auxpow: None, txs, sig: None, extra: Vec::new() });
        }
        let blocks = Made(blocks);
        let open = |n: &str| {
            let d = std::env::temp_dir().join(format!("chaind-ltc-buffer-{n}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            let ord = Arc::new(ord_sink(chaind_ord::index::LTC_MAINNET, chaind_ord::runes::Network::Bitcoin));
            let proto = Arc::new(ProtocolsSink::new(chaind_protocols::LTC_MAINNET, ord.clone()));
            let omni = Arc::new(OmniSink::new(&chaind_omni::params::OMNILITE_LTC));
            (index::Index::open_with(&d, vec![ord, proto, omni]).unwrap(), d)
        };
        let run = |idx: &index::Index, from: u32, to: u32, buffered: bool| {
            let mut w = idx.env.write_txn().unwrap();
            if buffered {
                idx.buffer_begin();
            }
            if buffered {
                // as the index run does it: the coins of the next blocks asked ahead, on other threads
                chaind_core::ahead::run(from, to, 3, 1 << 20, |h| Some((idx.look_up(&blocks.0[h as usize - 1]).unwrap(), 1000)), |n| {
                    for h in from..=to {
                        let coins = n.next().unwrap();
                        idx.apply_block_with(&mut w, &blocks.0[h as usize - 1], h, &blocks, Some(coins)).unwrap();
                    }
                });
                assert!(idx.buffered() > 0);
            } else {
                for h in from..=to {
                    idx.apply_block_from(&mut w, &blocks.0[h as usize - 1], h, &blocks).unwrap();
                }
            }
            idx.buffer_flush(&mut w).unwrap();
            assert_eq!(idx.buffered(), 0);
            idx.set_indexed(&mut w, to).unwrap();
            w.commit().unwrap();
            let r = idx.env.read_txn().unwrap();
            assert_eq!(idx.utxo_count(), idx.env.open_table("out").unwrap().len(&r).unwrap(), "the count kept is the number of coins");
        };
        let ((plain, d1), (buf, d2)) = (open("plain"), open("buf"));
        let mut at = 0;
        for to in [1, 4, 90, 91, 260, 400] {
            run(&plain, at + 1, to, false);
            if to == 260 {
                // a batch that fails: the transaction and the buffer go together
                let mut w = buf.env.write_txn().unwrap();
                buf.buffer_begin();
                for h in at + 1..=to - 20 {
                    buf.apply_block_from(&mut w, &blocks.0[h as usize - 1], h, &blocks).unwrap();
                }
                drop(w);
                buf.buffer_drop();
                assert_eq!(buf.indexed(), at);
            }
            run(&buf, at + 1, to, true);
            assert_same(&dump(&plain), &dump(&buf), (to as usize).min(20));
            at = to;
        }
        // near the tip: normal batches, and the last five blocks back and in again
        for i in [&plain, &buf] {
            run(i, 401, 420, false);
            let mut w = i.env.write_txn().unwrap();
            for h in (416..=420).rev() {
                i.unapply_block(&mut w, h).unwrap();
            }
            i.set_indexed(&mut w, 415).unwrap();
            w.commit().unwrap();
        }
        assert_same(&dump(&plain), &dump(&buf), 20);
        run(&plain, 416, 420, false);
        run(&buf, 416, 420, false);
        let end = dump(&buf);
        assert_same(&dump(&plain), &end, 20);
        assert!(end["out"].len() > 100 && end["ord"].iter().filter(|e| e.0[0] == b'R').count() > 100);
        let _ = std::fs::remove_dir_all(&d1);
        let _ = std::fs::remove_dir_all(&d2);
    }

    fn mainnet_view(d: &std::path::Path, progress: Arc<Progress>) -> ChainView {
        let pool = Arc::new(Pool::new(1 << 20));
        let mempool = Arc::new(std::sync::Mutex::new(chaind_core::mempool::Mempool::new("ltcmain", pool.clone(), 1000)));
        ChainView { chain: "ltcmain".into(), params: &LITECOIN_MAIN, dir: d.to_path_buf(), store: Arc::new(ChainStore::open(d).unwrap()), progress, mem: pool, mempool, blocks_out: Default::default() }
    }

    /// ltcmain (ordinals plan step 9): Ordinals and Omni in one index pass, ord_* and omni_* on the share port
    #[test]
    fn ltcmain_runs_ordinals_and_omni_in_one_pass_and_shares_both() {
        let d = std::env::temp_dir().join(format!("chaind-ltc-main-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let progress = Arc::new(Progress::default());
        let view = mainnet_view(&d, progress.clone());
        let ord = Arc::new(ord_sink(chaind_ord::index::LTC_MAINNET, chaind_ord::runes::Network::Bitcoin));
        assert!(ord.has_rune_index() && ord.has_sat_index());
        let omni = Arc::new(OmniSink::new(&chaind_omni::params::OMNILITE_LTC));
        let proto = Arc::new(ProtocolsSink::new(chaind_protocols::LTC_MAINNET, ord.clone()));
        let sinks: Vec<Arc<dyn chaind_core::sink::BlockSink>> = vec![ord.clone(), proto.clone(), omni.clone()];
        let idx = Arc::new(index::Index::open_with(&d, sinks).unwrap());
        let rpc = LtcRpc { view, idx, omni: Some(omni), ord: Some(ord), proto: Some(proto), swap: None, tx: None, started: SystemTime::now() };
        let shared = rpc.shared();
        assert_eq!(
            shared.len(),
            2 + chaind_omni::rpc::METHODS.len() + chaind_ord::rpc::METHODS.len() + chaind_protocols::rpc::methods(chaind_protocols::Chain::Litecoin).len()
        );
        assert!(shared.contains(&"ltc20_block_height") && shared.contains(&"ordmeta_status") && shared.contains(&"litemaps_state_hash") && shared.contains(&"litemaps_claim"));
        assert!(shared.contains(&"getaddresscoins") && shared.contains(&"omni_getinfo") && shared.contains(&"ord_status") && shared.contains(&"ord_outputs_address"));
        // stage Init: both answer with an error, as getaddresscoins
        assert_eq!(rpc.call("ord_status", &[]).unwrap().unwrap_err().0, -28);
        assert_eq!(rpc.call("omni_getinfo", &[]).unwrap().unwrap_err().0, -28);
        progress.live.store(true, Ordering::SeqCst);
        let s = rpc.call("ord_status", &[]).unwrap().unwrap();
        assert_eq!((s["chain"].clone(), s["sat_index"].clone(), s["rune_index"].clone(), s["address_index"].clone()), (json!("mainnet"), json!(true), json!(true), json!(true)));
        assert!(rpc.call("omni_getinfo", &[]).unwrap().is_ok());
        assert!(rpc.call("ord_nosuchmethod", &[]).is_none() && rpc.call("getblockcount", &[]).is_none());
        // LTC-20: nothing indexed yet
        assert_eq!(rpc.call("ltc20_block_height", &[]).unwrap().unwrap_err().1, "no indexed blocks");
        assert!(rpc.call("nosuch_method", &[]).is_none());
        // plan step 10.4: more than 6 blocks behind the headers (a rebuild): -28, no partial state; at 6 behind it answers
        progress.htip.store(7, Ordering::SeqCst);
        assert_eq!(rpc.call("ord_status", &[]).unwrap().unwrap_err().0, -28);
        assert_eq!(rpc.call("omni_getinfo", &[]).unwrap().unwrap_err().0, -28);
        assert_eq!(rpc.call("ltc20_block_height", &[]).unwrap().unwrap_err().0, -28);
        assert_eq!(rpc.call("getaddresscoins", &[json!("LTceXoduS2cetpWJSe47M25i5oKjEccN1h")]).unwrap().unwrap_err().0, -28);
        progress.htip.store(6, Ordering::SeqCst);
        assert!(rpc.call("ord_status", &[]).unwrap().is_ok());
        // without Ordinals (tLTC): no ord_* methods
        let rpc = LtcRpc { ord: None, proto: None, ..rpc };
        assert!(rpc.call("ord_status", &[]).is_none());
        assert!(!rpc.shared().contains(&"ord_status"));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// An index that already holds blocks gets no new sink: it would begin at the tip (step 4 is a rebuild)
    #[test]
    fn a_sink_is_refused_on_an_index_that_holds_blocks_without_its_table() {
        let d = std::env::temp_dir().join(format!("chaind-ltc-guard-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        {
            let idx = index::Index::open(&d).unwrap();
            let mut w = idx.env.write_txn().unwrap();
            idx.set_indexed(&mut w, 2_900_000).unwrap();
            w.commit().unwrap();
        }
        let ord: Arc<dyn chaind_core::sink::BlockSink> = Arc::new(ord_sink(chaind_ord::index::LTC_MAINNET, chaind_ord::runes::Network::Bitcoin));
        let omni: Arc<dyn chaind_core::sink::BlockSink> = Arc::new(OmniSink::new(&chaind_omni::params::OMNILITE_LTC));
        for s in [ord.clone(), omni.clone()] {
            let err = index::Index::open_with(&d, vec![s.clone()]).err().unwrap();
            assert!(err.starts_with(&format!("{}: the index already holds blocks up to 2900000", s.name())) && err.contains("rebuild"), "{err}");
        }
        // a fresh index takes them, and after that (tables there) it opens again with blocks in it
        let _ = std::fs::remove_dir_all(&d);
        let d = std::env::temp_dir().join(format!("chaind-ltc-guard2-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        {
            let idx = index::Index::open_with(&d, vec![ord.clone(), omni.clone()]).unwrap();
            let mut w = idx.env.write_txn().unwrap();
            idx.set_indexed(&mut w, 5).unwrap();
            w.commit().unwrap();
        }
        // the sinks hold the database open, and it opens only once at a time
        drop((ord, omni));
        let ord2: Arc<dyn chaind_core::sink::BlockSink> = Arc::new(ord_sink(chaind_ord::index::LTC_MAINNET, chaind_ord::runes::Network::Bitcoin));
        let omni2: Arc<dyn chaind_core::sink::BlockSink> = Arc::new(OmniSink::new(&chaind_omni::params::OMNILITE_LTC));
        assert!(index::Index::open_with(&d, vec![ord2, omni2]).is_ok());
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A plain transaction: inputs (txid, vout, scriptSig), outputs (value, script)
    fn spend(inputs: &[(arcade_chain::Hash256, u32, Vec<u8>)], outputs: &[(u64, Vec<u8>)]) -> Tx {
        let mut raw = 2i32.to_le_bytes().to_vec();
        raw.push(inputs.len() as u8);
        for (id, v, sig) in inputs {
            raw.extend(id.0);
            raw.extend(v.to_le_bytes());
            raw.push(sig.len() as u8);
            raw.extend(sig);
            raw.extend(0xffff_fffeu32.to_le_bytes());
        }
        raw.push(outputs.len() as u8);
        for (val, s) in outputs {
            raw.extend(val.to_le_bytes());
            raw.push(s.len() as u8);
            raw.extend(s);
        }
        raw.extend(0u32.to_le_bytes());
        Tx::parse(&raw).unwrap()
    }

    /// A block as the core stores it (header, transactions), and parsed
    fn raw_block(txs: &[&Tx], salt: u8) -> (Vec<u8>, arcade_chain::Block) {
        let mut raw = vec![0u8; 80];
        raw[4] = salt;
        raw.push(txs.len() as u8);
        for t in txs {
            raw.extend(&t.raw);
        }
        let b = arcade_chain::Block::parse_with(&raw, &LITECOIN_TEST.format).unwrap();
        (raw, b)
    }

    /// Atomic swaps (plan step S3): a watched P2WSH coin's spender is recorded, an unwatched one is not, a reorg takes
    /// it back; getspender sees the mempool first; getrawtransaction reads the mempool or the block at a height
    #[test]
    fn swapwatch_records_spenders_of_watched_owners_only_and_serves_raw_transactions() {
        let d = std::env::temp_dir().join(format!("chaind-ltc-swap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let p = &LITECOIN_TEST;
        let progress = Arc::new(Progress::default());
        let pool = Arc::new(Pool::new(1 << 20));
        let mempool = Arc::new(std::sync::Mutex::new(chaind_core::mempool::Mempool::new("ltctest", pool.clone(), 1000)));
        let store = Arc::new(ChainStore::open(&d).unwrap());
        let view = ChainView { chain: "ltctest".into(), params: p, dir: d.clone(), store: store.clone(), progress: progress.clone(), mem: pool, mempool: mempool.clone(), blocks_out: Default::default() };
        let swap = Arc::new(SwapWatch::new(&d).unwrap());
        let idx = Arc::new(index::Index::open_with(&d, vec![swap.clone() as Arc<dyn chaind_core::sink::BlockSink>]).unwrap());
        let rpc = LtcRpc { view, idx: idx.clone(), omni: None, ord: None, proto: None, swap: Some(swap.clone()), tx: None, started: SystemTime::now() };
        assert!(SWAP_METHODS.iter().all(|m| rpc.shared().contains(m)));

        // a P2WSH (32-byte program) address is watched; a P2PKH one is not
        let mut wsh = vec![0x00, 32];
        wsh.extend([9u8; 32]);
        let (kind, waddr) = chaind_core::addr::address_of(p, &wsh).unwrap();
        assert_eq!(kind, "witness_v0_scripthash");
        assert!(waddr.starts_with("tltc1q"));
        let mut p2pkh = vec![0x76, 0xa9, 20];
        p2pkh.extend([6u8; 20]);
        p2pkh.extend([0x88, 0xac]);
        let mut p2sh = vec![0xa9, 20];
        p2sh.extend(arcade_chain::hash::hash160(&[0x51]));
        p2sh.push(0x87);
        assert_eq!(rpc.call("watchaddress", &[json!(waddr)]).unwrap().unwrap(), json!(true));
        assert_eq!(rpc.call("watchaddress", &[json!("nonsense")]).unwrap().unwrap_err().0, -5);
        let wowner = owner::owner_of(&wsh).unwrap();
        assert!(SwapWatch::new(&d).unwrap().is_watched(&wowner), "persisted in swapwatch.json");

        // block 1 pays the watched, the unwatched and an OP_TRUE P2SH coin; block 2 spends the first two
        let cb = coinbase(&[(1000, wsh.clone()), (2000, p2pkh.clone()), (5_000_000, p2sh.clone())]);
        let cb2 = coinbase(&[(1, p2pkh.clone())]);
        let t_w = spend(&[(cb.txid, 0, vec![])], &[(900, p2pkh.clone())]);
        let t_u = spend(&[(cb.txid, 1, vec![])], &[(1900, p2pkh.clone())]);
        let (raw1, b1) = raw_block(&[&cb], 1);
        let (raw2, b2) = raw_block(&[&cb2, &t_w, &t_u], 2);
        store.put_block(1, &raw1).unwrap();
        store.put_block(2, &raw2).unwrap();
        progress.stored.store(2, Ordering::SeqCst);
        let mut w = idx.env.write_txn().unwrap();
        idx.apply_block(&mut w, &b1, 1).unwrap();
        idx.apply_block(&mut w, &b2, 2).unwrap();
        idx.set_indexed(&mut w, 200).unwrap(); // the coinbase is mature for the mempool spend below
        w.commit().unwrap();

        // not Live: the table does not answer
        assert_eq!(rpc.call("getspender", &[json!(cb.txid.to_hex()), json!(0)]).unwrap().unwrap_err().0, -28);
        progress.live.store(true, Ordering::SeqCst);
        assert_eq!(rpc.call("getspender", &[json!(cb.txid.to_hex()), json!(0)]).unwrap().unwrap(), json!({"txid": t_w.txid.to_hex(), "height": 2}));
        // the unwatched spend is not stored: one outpoint + the height list of block 2
        assert_eq!(rpc.call("getspender", &[json!(cb.txid.to_hex()), json!(1)]).unwrap().unwrap(), Value::Null);
        assert_eq!(swap.len(), 2);

        // the mempool first: a spend of the OP_TRUE coin (unwatched: the mempool answers for any outpoint)
        let raw_m = spend(&[(cb.txid, 2, vec![0x01, 0x51])], &[(4_000_000, p2pkh.clone())]).raw;
        let mid = mempool.lock().unwrap().accept(p, &raw_m, &index::Coins(idx.clone())).unwrap();
        assert_eq!(rpc.call("getspender", &[json!(cb.txid.to_hex()), json!(2)]).unwrap().unwrap(), json!({"txid": mid.to_hex(), "height": null}));

        // getrawtransaction: from the mempool, from a block by height, without the height only with a txindex
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        assert_eq!(rpc.call("getrawtransaction", &[json!(mid.to_hex())]).unwrap().unwrap(), json!({"hex": hex(&raw_m), "height": null}));
        assert_eq!(rpc.call("getrawtransaction", &[json!(t_w.txid.to_hex()), json!(2)]).unwrap().unwrap(), json!({"hex": hex(&t_w.raw), "height": 2}));
        assert_eq!(rpc.call("getrawtransaction", &[json!(t_w.txid.to_hex())]).unwrap().unwrap_err().0, -5);
        assert_eq!(rpc.call("getrawtransaction", &[json!(t_w.txid.to_hex()), json!(1)]).unwrap().unwrap_err().0, -5);
        assert_eq!(rpc.call("getrawtransaction", &[json!(t_w.txid.to_hex()), json!(7)]).unwrap().unwrap_err().0, -5);
        // with the txindex: found without the height, as Core's txindex=1; one it does not hold yet is not
        let tx = Arc::new(txindex::TxIndex::open(&d).unwrap());
        tx.add(1, &[b1.clone()]).unwrap();
        let rpc = LtcRpc { tx: Some(tx.clone()), ..rpc };
        assert_eq!(rpc.call("getrawtransaction", &[json!(cb.txid.to_hex())]).unwrap().unwrap(), json!({"hex": hex(&cb.raw), "height": 1}));
        assert_eq!(rpc.call("getrawtransaction", &[json!(t_w.txid.to_hex())]).unwrap().unwrap_err().0, -5);
        tx.add(2, &[b2.clone()]).unwrap();
        assert_eq!(rpc.call("getrawtransaction", &[json!(t_w.txid.to_hex())]).unwrap().unwrap(), json!({"hex": hex(&t_w.raw), "height": 2}));
        let rpc = LtcRpc { tx: None, ..rpc };
        drop(tx);

        // a reorg takes block 2 back: its record goes with it
        let mut w = idx.env.write_txn().unwrap();
        idx.unapply_block(&mut w, 2).unwrap();
        w.commit().unwrap();
        assert_eq!(rpc.call("getspender", &[json!(cb.txid.to_hex()), json!(0)]).unwrap().unwrap(), Value::Null);
        assert_eq!(swap.len(), 0);

        // unwatch: persisted; spends from then on are not recorded
        assert_eq!(rpc.call("unwatchaddress", &[json!(waddr)]).unwrap().unwrap(), json!(true));
        assert!(!SwapWatch::new(&d).unwrap().is_watched(&wowner));
        let mut w = idx.env.write_txn().unwrap();
        idx.apply_block(&mut w, &b2, 2).unwrap();
        w.commit().unwrap();
        assert_eq!(swap.len(), 0);

        // without the sink (ltcmain, btcmain): no such methods, not shared; getrawtransaction stays (every chain)
        let rpc = LtcRpc { swap: None, ..rpc };
        assert!(rpc.call("getspender", &[json!(cb.txid.to_hex()), json!(0)]).is_none());
        assert!(!rpc.shared().contains(&"watchaddress") && rpc.shared().contains(&"getrawtransaction"));
        assert_eq!(rpc.call("getrawtransaction", &[json!(t_w.txid.to_hex()), json!(2)]).unwrap().unwrap(), json!({"hex": hex(&t_w.raw), "height": 2}));
        drop(rpc);
        drop(idx);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The swapwatch sink needs no history: it attaches to an index that already holds blocks, without a rebuild
    #[test]
    fn swapwatch_attaches_to_an_index_that_holds_blocks() {
        let d = std::env::temp_dir().join(format!("chaind-ltc-swap-attach-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        {
            let idx = index::Index::open(&d).unwrap();
            let mut w = idx.env.write_txn().unwrap();
            idx.set_indexed(&mut w, 2_900_000).unwrap();
            w.commit().unwrap();
        }
        let s: Arc<dyn chaind_core::sink::BlockSink> = Arc::new(SwapWatch::new(&d).unwrap());
        assert!(index::Index::open_with(&d, vec![s]).is_ok());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_bitcoin_module_knows_mainnet_and_testnet4_and_litecoin_stays_its_own() {
        let genesis = |m: &dyn ChainModule, c: &str| m.params(c).map(|p| p.genesis);
        assert_eq!(genesis(&Btc, "btcmain"), Some("000000000019d6689c085ae165831e934ff763ae46a2a6c172b3f1b60a8ce26f"));
        assert_eq!(genesis(&Btc, "btctest"), Some(BITCOIN_TEST4.genesis));
        assert_eq!(Btc.params("btcmain").unwrap().p2p_port, 8333);
        assert!(Btc.params("ltcmain").is_none());
        assert!(Ltc.params("btcmain").is_none());
    }
}

/// Die Rohbloecke der aktiven Kette fuer den Ord-Index (seine Verweise auf Txs, Nutzer 2026-12-07 "pointers only")
struct OwnBlocks(ChainView);

impl chaind_core::sink::BlockSource for OwnBlocks {
    fn block(&self, height: u32) -> Option<arcade_chain::Block> {
        arcade_chain::Block::parse_with(&self.0.block(height)?, &self.0.params.format).ok()
    }
}
