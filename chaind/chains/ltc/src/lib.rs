//! chaind chain modules: Litecoin (`ltcmain`, `ltctest` = Litecoin testnet4) and, on the same index, Bitcoin (`btctest`
//! = Bitcoin testnet4, since 2026-12-01; `btcmain` since 2026-12-07).
//!
//! What is Litecoin's own and not the core's: its parameters (here: the data in `arcade-chain`'s `LITECOIN_*`), its
//! index run (the UTXO set, grouped by address, in a database of its own: `index.rs`) and the RPC methods that read
//! that index (`getaddresscoins`). The module never touches the network: it reads the raw blocks the core has put on
//! disk, and it indexes only from stage Live on.

mod index;
pub use index::{run, Index};
mod owner;

use arcade_chain::params::{ChainParams, BITCOIN_MAIN, BITCOIN_TEST4, LITECOIN_MAIN, LITECOIN_TEST};
use chaind_core::config::ChainConf;
use chaind_core::module::{ChainRpc, ModuleRun, RpcError};
use chaind_core::{ChainModule, ChainView};
use serde_json::{json, Value};
use chaind_omni::state::OmniSink;
use chaind_ord::index::OrdSink;
use chaind_protocols::sink::ProtocolsSink;
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

/// Blocks the index may be behind the headers and still answer (as the relay, core/src/relay.rs MAX_LAG)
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
        // Ordinals on ltcmain: everything ord does (inscriptions, runes, sat index; the address index is chaind's addr
        // table) plus ord20-indexer's protocols with profile standard (LTC-20, .ltc, .litemap)
        let mut ord = None;
        let mut proto = None;
        if chain == "ltcmain" {
            let s = Arc::new(ord_mainnet()?);
            // die Verweise des Ord-Index (Hoehe, Position) werden beim Abfragen aus den Rohbloecken zu txids
            s.set_blocks(Box::new(OwnBlocks(view.clone())));
            sinks.push(s.clone());
            // LTC-20, .ltc, .litemap from the Ordinals movement log (chaind-protocols, MIT, spec 2026-12-07): right after
            // the Ordinals sink (it reads the log ord wrote for the same block), same lag, own table and done height; an
            // empty table catches up by itself. The older engine inside ord stays wired next to it for now.
            let p = Arc::new(ProtocolsSink::new(chaind_protocols::LTC_MAINNET, s.clone()));
            sinks.push(p.clone());
            proto = Some(p);
            ord = Some(s);
        }
        let mut sink = None;
        if let Some(net) = omni {
            let s = Arc::new(chaind_omni::state::OmniSink::new(net));
            sinks.push(s.clone());
            sink = Some(s);
        }
        start_index_with(view, sinks, sink, ord, proto)
    }
}

/// The Ordinals sink of ltcmain (ord-litecoin mainnet heights, ord --index-runes --index-sats, metaprotocols standard),
/// LAG blocks behind the index and without undo (user 2026-12-06)
fn ord_mainnet() -> Result<OrdSink, String> {
    OrdSink::with_runes(chaind_ord::index::LTC_MAINNET, chaind_ord::runes::Network::Bitcoin)
        .with_sats()
        .with_lag(chaind_ord::index::LAG)
        .with_meta(chaind_ord::meta::config::Network::Mainnet, chaind_ord::meta::config::ProtocolProfile::Standard)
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
        // Omni runs in the index pass, for now only on regtest (testnet4 and Litecoin follow in later steps of the plan)
        let mut sinks: Vec<Arc<dyn chaind_core::sink::BlockSink>> = Vec::new();
        if chain == "btcregtest" {
            sinks.push(Arc::new(chaind_omni::state::OmniSink::new(&chaind_omni::params::OMNI_BTCREGTEST)));
        }
        start_index_with(view, sinks, None, None, None)
    }
}

/// As `start_index`, with extra indexes in the same pass (Omni, Ordinals). `omni`, `ord`: those sinks among them, for
/// their RPC.
fn start_index_with(
    view: ChainView,
    sinks: Vec<Arc<dyn chaind_core::sink::BlockSink>>,
    omni: Option<Arc<OmniSink>>,
    ord: Option<Arc<OrdSink>>,
    proto: Option<Arc<ProtocolsSink>>,
) -> Result<ModuleRun, String> {
    let idx = Arc::new(index::Index::open_with(&view.dir, sinks)?);
    let name = format!("{}-idx", view.chain);
    let rpc = Arc::new(LtcRpc { view: view.clone(), idx: idx.clone(), omni, ord, proto, started: SystemTime::now() });
    let idx_for_coins = idx.clone();
    let h = std::thread::Builder::new().name(name).spawn(move || index::run(view, idx)).map_err(|e| e.to_string())?;
    Ok(ModuleRun { handles: vec![h], rpc: Some(rpc), coins: Some(Arc::new(index::Coins(idx_for_coins))) })
}

/// The module's RPC: what its index can answer.
struct LtcRpc {
    view: ChainView,
    idx: Arc<index::Index>,
    /// on a chain with Omni: the sink in the index pass, for the omni_* methods (chaind_omni::rpc)
    omni: Option<Arc<OmniSink>>,
    /// on ltcmain: the Ordinals sink in the index pass, for the ord_* methods (chaind_ord::rpc)
    ord: Option<Arc<OrdSink>>,
    /// on ltcmain: the protocols sink (LTC-20, .ltc, .litemap; chaind_protocols::rpc), see PROTO_PREFIX
    proto: Option<Arc<ProtocolsSink>>,
    /// when the module started (ord_status: started)
    started: SystemTime,
}

/// The share port's list: getaddresscoins, on a chain with Omni every omni_* method (all read only; the createpayload
/// ones only build bytes, omni_dryrun throws its write away), on a chain with Ordinals every ord_* method (read only)
fn shared_list(omni: bool, ord: bool, proto: bool) -> &'static [&'static str] {
    fn build(omni: bool, ord: bool, proto: bool) -> Vec<&'static str> {
        let mut l = vec!["getaddresscoins"];
        if omni {
            l.extend(chaind_omni::rpc::METHODS.iter().copied());
        }
        if ord {
            l.extend(chaind_ord::rpc::METHODS.iter().copied());
            // ord-metaprotocols (LTC-20, .ltc, .litemap; plan step 10.5): their names are built once, kept for the process
            l.extend(chaind_ord::meta::rpc::methods().into_iter().map(|m| &*Box::leak(m.into_boxed_str())));
        }
        if proto {
            // chaind-protocols under PROTO_PREFIX (the plain names belong to the older engine while it is wired)
            l.extend(chaind_protocols::rpc::methods().into_iter().map(|m| &*Box::leak(format!("{PROTO_PREFIX}{m}").into_boxed_str())));
        }
        l
    }
    static L: [OnceLock<Vec<&'static str>>; 8] = [const { OnceLock::new() }; 8];
    L[usize::from(omni) + 2 * usize::from(ord) + 4 * usize::from(proto)].get_or_init(|| build(omni, ord, proto))
}

/// The methods of chaind-protocols (spec 6: ltc20_*, ltcnames_*, litemaps_*, ordmeta_*) are served with this prefix in
/// front ("proto_ltc20_ticker"), the rest of the name exactly as the spec says. Without the prefix a name goes to the
/// older engine first (still wired); one it does not know falls through to chaind-protocols.
pub const PROTO_PREFIX: &str = "proto_";

impl ChainRpc for LtcRpc {
    fn call(&self, method: &str, p: &[Value]) -> Option<Result<Value, RpcError>> {
        match method {
            "getaddresscoins" => Some(self.address_coins(p)),
            m if m.starts_with("ord_") => {
                let ord = self.ord.as_ref()?;
                chaind_ord::rpc::call(ord, &OrdView(self), method, p)
            }
            m if m.starts_with(PROTO_PREFIX) => {
                let proto = self.proto.as_ref()?;
                chaind_protocols::rpc::call(proto, &ProtoView(self), &m[PROTO_PREFIX.len()..], p)
            }
            _ => {
                if let Some(ord) = self.ord.as_ref() {
                    if let Some(r) = chaind_ord::meta::rpc::call(ord, &OrdView(self), method, p) {
                        return Some(r);
                    }
                }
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
        shared_list(self.omni.is_some(), self.ord.is_some(), self.proto.is_some())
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

/// What the omni_* methods read from the chain: the index's height, the core's headers and raw blocks, the mempool and
/// the coins (index, then mempool)
struct OmniView<'a>(&'a LtcRpc);

impl chaind_omni::rpc::OmniChain for OmniView<'_> {
    fn ready(&self) -> Result<(), RpcError> {
        // as getaddresscoins: only Live and caught up (plan step 10.4: no partial states during a rebuild)
        self.0.ready()
    }
    fn tip(&self) -> u32 {
        self.0.idx.indexed()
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
        self.0.ready()
    }
    /// the block the Ord index holds (it runs LAG blocks behind the index, without undo)
    fn tip(&self) -> u32 {
        use chaind_core::sink::BlockSink;
        let Some(ord) = self.0.ord.as_ref() else { return 0 };
        let Ok((env, _)) = ord.db() else { return 0 };
        env.read_txn().ok().and_then(|r| ord.done(&r).ok()).unwrap_or(0)
    }
    fn chain(&self) -> &'static str {
        match self.0.view.chain.as_str() {
            "ltcmain" => "mainnet",
            "ltctest" => "testnet4",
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
    /// relay's check, core/src/relay.rs). Before that it is empty or a partial state (a rebuild runs for days): an error,
    /// never an answer that would read as "no money" or "no inscription" (plan step 10.4).
    fn ready(&self) -> Result<(), RpcError> {
        if !self.view.is_live() {
            return Err((-28, "the chain is still in its first sync (stage init): no index yet".into()));
        }
        let (at, htip) = (self.idx.indexed(), self.view.htip());
        if at + MAX_LAG < htip {
            return Err((-28, format!("the index is at block {at}, the headers at {htip}: still catching up")));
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
        let rpc = LtcRpc { view: view.clone(), idx: idx.clone(), omni: None, ord: None, proto: None, started: SystemTime::now() };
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
        let rpc = LtcRpc { view, idx: idx.clone(), omni: None, ord: None, proto: None, started: SystemTime::now() };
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
        let rpc = LtcRpc { view, idx, omni: Some(sink), ord: None, proto: None, started: SystemTime::now() };
        let shared = rpc.shared();
        assert!(shared.contains(&"getaddresscoins") && shared.contains(&"omni_getinfo") && shared.contains(&"omni_dryrun") && shared.contains(&"omni_createpayload_anydata"));
        assert_eq!(shared.len(), 1 + chaind_omni::rpc::METHODS.len());
        // stage Init: an error, as getaddresscoins
        assert_eq!(rpc.call("omni_getinfo", &[]).unwrap().unwrap_err().0, -28);
        progress.live.store(true, Ordering::SeqCst);
        let info = rpc.call("omni_getinfo", &[]).unwrap().unwrap();
        assert_eq!((info["block"].clone(), info["omnicoreversion_int"].clone()), (json!(0), json!(90_001_000)));
        assert_eq!(rpc.call("omni_createpayload_simplesend", &[json!(1), json!("1")]).unwrap().unwrap(), json!("00000000000000010000000005f5e100"));
        assert_eq!(rpc.call("omni_listpendingtransactions", &[]).unwrap().unwrap(), json!([]));
        assert!(rpc.call("omni_nosuchmethod", &[]).is_none() && rpc.call("getblockcount", &[]).is_none());
        // without Omni (Bitcoin): only getaddresscoins
        let rpc = LtcRpc { omni: None, ..rpc };
        assert_eq!(rpc.shared(), &["getaddresscoins"]);
        assert!(rpc.call("omni_getinfo", &[]).is_none());
        let _ = std::fs::remove_dir_all(&d);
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
        let ord = Arc::new(ord_mainnet().unwrap());
        assert!(ord.has_rune_index() && ord.has_sat_index() && ord.meta().is_some());
        let omni = Arc::new(OmniSink::new(&chaind_omni::params::OMNILITE_LTC));
        let proto = Arc::new(ProtocolsSink::new(chaind_protocols::LTC_MAINNET, ord.clone()));
        let sinks: Vec<Arc<dyn chaind_core::sink::BlockSink>> = vec![ord.clone(), proto.clone(), omni.clone()];
        let idx = Arc::new(index::Index::open_with(&d, sinks).unwrap());
        let rpc = LtcRpc { view, idx, omni: Some(omni), ord: Some(ord), proto: Some(proto), started: SystemTime::now() };
        let shared = rpc.shared();
        assert_eq!(
            shared.len(),
            1 + chaind_omni::rpc::METHODS.len() + chaind_ord::rpc::METHODS.len() + chaind_ord::meta::rpc::methods().len() + chaind_protocols::rpc::methods().len()
        );
        assert!(shared.contains(&"proto_ltc20_block_height") && shared.contains(&"proto_ordmeta_state_hashes") && shared.contains(&"proto_litemaps_claim"));
        assert!(shared.contains(&"ltc20_block_height") && shared.contains(&"ordmeta_status") && shared.contains(&"litemaps_state_hash"));
        assert!(shared.contains(&"getaddresscoins") && shared.contains(&"omni_getinfo") && shared.contains(&"ord_status") && shared.contains(&"ord_outputs_address"));
        // stage Init: both answer with an error, as getaddresscoins
        assert_eq!(rpc.call("ord_status", &[]).unwrap().unwrap_err().0, -28);
        assert_eq!(rpc.call("omni_getinfo", &[]).unwrap().unwrap_err().0, -28);
        progress.live.store(true, Ordering::SeqCst);
        let s = rpc.call("ord_status", &[]).unwrap().unwrap();
        assert_eq!((s["chain"].clone(), s["sat_index"].clone(), s["rune_index"].clone(), s["address_index"].clone()), (json!("mainnet"), json!(true), json!(true), json!(true)));
        assert!(rpc.call("omni_getinfo", &[]).unwrap().is_ok());
        assert!(rpc.call("ord_nosuchmethod", &[]).is_none() && rpc.call("getblockcount", &[]).is_none());
        // the meta methods answer (read only)
        assert!(rpc.call("ltc20_block_height", &[]).is_some());
        // chaind-protocols under its prefix: nothing indexed yet
        assert_eq!(rpc.call("proto_ltc20_block_height", &[]).unwrap().unwrap_err().1, "no indexed blocks");
        assert!(rpc.call("proto_nosuch", &[]).is_none());
        // plan step 10.4: more than 6 blocks behind the headers (a rebuild): -28, no partial state; at 6 behind it answers
        progress.htip.store(7, Ordering::SeqCst);
        assert_eq!(rpc.call("ord_status", &[]).unwrap().unwrap_err().0, -28);
        assert_eq!(rpc.call("omni_getinfo", &[]).unwrap().unwrap_err().0, -28);
        assert_eq!(rpc.call("ltc20_block_height", &[]).unwrap().unwrap_err().0, -28);
        assert_eq!(rpc.call("proto_ltc20_block_height", &[]).unwrap().unwrap_err().0, -28);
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
        let ord: Arc<dyn chaind_core::sink::BlockSink> = Arc::new(ord_mainnet().unwrap());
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
        let ord2: Arc<dyn chaind_core::sink::BlockSink> = Arc::new(ord_mainnet().unwrap());
        let omni2: Arc<dyn chaind_core::sink::BlockSink> = Arc::new(OmniSink::new(&chaind_omni::params::OMNILITE_LTC));
        assert!(index::Index::open_with(&d, vec![ord2, omni2]).is_ok());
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
