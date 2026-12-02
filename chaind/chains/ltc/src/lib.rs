//! chaind chain modules: Litecoin (`ltcmain`, `ltctest` = Litecoin testnet4) and, on the same index, Bitcoin (`btctest`
//! = Bitcoin testnet4, since 2026-12-01).
//!
//! What is Litecoin's own and not the core's: its parameters (here: the data in `arcade-chain`'s `LITECOIN_*`), its
//! index run (the UTXO set, grouped by address, in a database of its own: `index.rs`) and the RPC methods that read
//! that index (`getaddresscoins`). The module never touches the network: it reads the raw blocks the core has put on
//! disk, and it indexes only from stage Live on.

mod index;
pub use index::{run, Index};
mod owner;

use arcade_chain::params::{ChainParams, BITCOIN_TEST4, LITECOIN_MAIN, LITECOIN_TEST};
use chaind_core::config::ChainConf;
use chaind_core::module::{ChainRpc, ModuleRun, RpcError};
use chaind_core::{ChainModule, ChainView};
use serde_json::{json, Value};
use std::sync::Arc;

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
        // user 2026-12-02: one full index rebuild) and on the local regtest. Not on ltcmain.
        let mut sinks: Vec<Arc<dyn chaind_core::sink::BlockSink>> = Vec::new();
        let omni = match chain {
            "ltctest" => Some(&chaind_omni::params::OMNILITE_LTCTEST),
            "ltcregtest" => Some(&chaind_omni::params::OMNILITE_LTCREGTEST),
            _ => None,
        };
        if let Some(net) = omni {
            sinks.push(Arc::new(chaind_omni::state::OmniSink::new(net)));
        }
        start_index_with(view, sinks)
    }
}

/// chaind chain module: Bitcoin, for now `btctest` (testnet4, user 2026-12-01: "tBTC"). Bitcoin is what Litecoin was
/// forked from: the same transactions, scripts and addresses, without MWEB. So the same index (UTXO set grouped by
/// address) and the same RPC serve it; only the parameters are its own.
pub struct Btc;

impl ChainModule for Btc {
    fn name(&self) -> &'static str {
        "btc"
    }

    fn params(&self, chain: &str) -> Option<&'static ChainParams> {
        match chain {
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
        start_index_with(view, sinks)
    }
}

/// As `start_index`, with extra indexes in the same pass (Omni)
fn start_index_with(view: ChainView, sinks: Vec<Arc<dyn chaind_core::sink::BlockSink>>) -> Result<ModuleRun, String> {
    let idx = Arc::new(index::Index::open_with(&view.dir, sinks)?);
    let name = format!("{}-idx", view.chain);
    let rpc = Arc::new(LtcRpc { view: view.clone(), idx: idx.clone() });
    let idx_for_coins = idx.clone();
    let h = std::thread::Builder::new().name(name).spawn(move || index::run(view, idx)).map_err(|e| e.to_string())?;
    Ok(ModuleRun { handles: vec![h], rpc: Some(rpc), coins: Some(Arc::new(index::Coins(idx_for_coins))) })
}

/// The module's RPC: what its index can answer.
struct LtcRpc {
    view: ChainView,
    idx: Arc<index::Index>,
}

impl ChainRpc for LtcRpc {
    fn call(&self, method: &str, p: &[Value]) -> Option<Result<Value, RpcError>> {
        match method {
            "getaddresscoins" => Some(self.address_coins(p)),
            _ => None,
        }
    }

    /// For the box's other services on the share port (no cookie, reads only): the coins of an address, nothing else.
    /// The arcade page shows the balance on this chain with it (2026-12-01).
    fn shared(&self) -> &'static [&'static str] {
        &["getaddresscoins"]
    }
}

impl LtcRpc {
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
        if !self.view.is_live() {
            return Err((-28, "the chain is still in its first sync (stage init): no index yet".into()));
        }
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
        let rpc = LtcRpc { view: view.clone(), idx: idx.clone() };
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
        let rpc = LtcRpc { view, idx: idx.clone() };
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
}
