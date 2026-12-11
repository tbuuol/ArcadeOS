//! chaind chain module: Kotia. One chain, `kotia` (mainnet; Kotia's test network has no public nodes).
//!
//! What is Kotia's own and not the core's: its parameters (`arcade-chain`'s `KOTIA_MAIN`), its index run (the UTXO set
//! grouped by address, the stake modifier of every block, and Kotia's rules: proof of work and proof of stake mixed
//! from the start, only stake after block 1,000,000; `index.rs`, `kotia.rs`, taken over from chaind-old) and the RPC
//! methods that read that index (`getaddresscoins`), and the transaction index of the core (`getrawtransaction`, user
//! 2026-12-11). The module never touches the network: it reads the raw blocks the
//! core has put on disk, and it indexes only from stage Live on.
//!
//! The wallet (`wallet.rs`, stage C) answers Kotia Core's wallet calls when the chain's conf names a key file
//! (`wallet=<file>`). The staker (`stake.rs`, stage D) runs when the conf says `stake=dry|check|live` (default off),
//! and getstakinginfo reports on it.

mod index;
mod kotia;
mod owner;
pub mod stake;
mod wallet;

pub use index::{outpoint, Index, OutPoint};

use arcade_chain::params::{ChainParams, KOTIA_MAIN};
use chaind_core::config::ChainConf;
use chaind_core::module::{ChainRpc, ModuleRun, RpcError};
use chaind_core::{ChainModule, ChainView};
use serde_json::{json, Value};
use std::sync::Arc;

pub struct Kot;

impl ChainModule for Kot {
    fn name(&self) -> &'static str {
        "kot"
    }

    fn params(&self, chain: &str) -> Option<&'static ChainParams> {
        match chain {
            "kotia" => Some(&KOTIA_MAIN),
            _ => None,
        }
    }

    fn start(&self, _chain: &str, view: ChainView, conf: &ChainConf) -> Result<ModuleRun, String> {
        let idx = Arc::new(index::Index::open(&view.dir)?);
        let name = format!("{}-idx", view.chain);
        // the wallet: only with a key file; nothing of it is logged but counts
        let wallet = match conf.get("wallet") {
            Some(f) => {
                let (w, n, labelled) = wallet::Wallet::load(view.params, f)?;
                chaind_core::log::log(&view.chain, &format!("wallet: {n} keys ({labelled} with a label)"));
                Some(Arc::new(w))
            }
            None => None,
        };
        // the staker (stage D): off unless the conf says stake=dry|check|live
        let mode = stake::Mode::from_conf(conf.get("stake"))?;
        let stake_state = Arc::new(std::sync::Mutex::new(stake::StakeState::default()));
        let mut handles = Vec::new();
        if let Some(mode) = mode {
            let s = stake::Staker {
                view: view.clone(),
                idx: idx.clone(),
                wallet: wallet.clone(),
                mode,
                watch_file: conf.get("stake_watch").map(String::from),
                off_file: conf.get("stake_off").map(String::from).unwrap_or_else(|| view.dir.join("stake-off").display().to_string()),
                state: stake_state.clone(),
            };
            handles.push(std::thread::Builder::new().name(format!("{}-stake", view.chain)).spawn(move || s.run()).map_err(|e| e.to_string())?);
        }
        // the transaction index (as Core's txindex=1, user 2026-12-11): its own database and thread behind the coin
        // index, as on Litecoin; staking and wallet never wait for it
        let tx = Arc::new(chaind_core::txindex::TxIndex::open(&view.dir)?);
        let (tx_view, tx_idx, tx_t) = (view.clone(), idx.clone(), tx.clone());
        handles.push(std::thread::Builder::new().name(format!("{}-tx", view.chain)).spawn(move || chaind_core::txindex::run(tx_view, tx_t, index::UNDO_KEEP, move || tx_idx.indexed())).map_err(|e| e.to_string())?);
        let rpc = Arc::new(KotRpc { view: view.clone(), idx: idx.clone(), wallet, stake: stake_state, tx });
        let idx_for_coins = idx.clone();
        handles.push(std::thread::Builder::new().name(name).spawn(move || index::run(view, idx)).map_err(|e| e.to_string())?);
        Ok(ModuleRun { handles, rpc: Some(rpc), coins: Some(Arc::new(index::Coins(idx_for_coins))) })
    }
}

/// The module's RPC: what its index can answer.
struct KotRpc {
    view: ChainView,
    idx: Arc<index::Index>,
    wallet: Option<Arc<wallet::Wallet>>,
    stake: Arc<std::sync::Mutex<stake::StakeState>>,
    tx: Arc<chaind_core::txindex::TxIndex>,
}

impl ChainRpc for KotRpc {
    fn call(&self, method: &str, p: &[Value]) -> Option<Result<Value, RpcError>> {
        match method {
            "getaddresscoins" => Some(self.address_coins(p)),
            "getstakinginfo" => Some(Ok(stake::stakinginfo(&self.view, &self.idx, Some(&self.stake)))),
            "getrawtransaction" => Some(chaind_core::txindex::getrawtransaction(&self.view, Some(&self.tx), p)),
            _ => self.wallet.as_ref().and_then(|w| wallet::call(&self.view, &self.idx, w, method, p)),
        }
    }

    /// For the box's other services on the share port (no cookie, reads only): the coins of an address and a
    /// transaction (as on Litecoin; user 2026-12-11).
    /// The arcade page shows the balance on this chain with it (2026-12-01).
    fn shared(&self) -> &'static [&'static str] {
        &["getaddresscoins", "getrawtransaction"]
    }
}

impl KotRpc {
    /// The coins of an address (or a list of them), from the index, in the same form as the Litecoin module's (and
    /// chaind's first generation). Until the chain is Live the index is empty: then it is an error.
    fn address_coins(&self, p: &[Value]) -> Result<Value, RpcError> {
        let addrs: Vec<String> = match p.first() {
            Some(Value::String(a)) => vec![a.clone()],
            Some(Value::Array(v)) => v.iter().filter_map(|x| x.as_str().map(String::from)).collect(),
            _ => return Err((-8, "address or list of addresses".into())),
        };
        if !self.view.is_live() {
            return Err((-28, "the chain is still in its first sync (stage init): no index yet".into()));
        }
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

/// Index the blocks stored in `store` from 0 to `to` into a FRESH index at `dir`, with every rule checked from block
/// `check_from` on (scripts and Kotia's own rules; the coin rules for all). For checking the module against real data
/// (a copy of chaind-old's blocks); never run on a live chain's directory. Returns the modifier after each block in
/// `report(height, modifier, staked)` and stops at the first broken rule.
pub fn replay(store: &chaind_core::store::ChainStore, dir: &std::path::Path, to: u32, check_from: u32, mut report: impl FnMut(u32, &arcade_chain::Hash256, bool)) -> Result<Index, String> {
    let p = &KOTIA_MAIN;
    let rules = chaind_core::consensus::enforced_only(p);
    let idx = Index::open(dir)?;
    if idx.indexed() != 0 {
        return Err(format!("{}: not a fresh index", dir.display()));
    }
    let header = |h: u32| store.header(h).map(|x| x.1);
    let mtp = |h: u32| -> Option<u32> {
        let mut t: Vec<u32> = (0..11u32).take_while(|i| *i <= h).map(|i| header(h - i).map(|x| x.time)).collect::<Option<_>>()?;
        t.sort_unstable();
        t.get(t.len() / 2).copied()
    };
    let mut st = kotia::PosState::genesis();
    let mut h = 0;
    while h < to {
        let mut w = idx.env.write_txn().map_err(|e| e.to_string())?;
        let end = (h + 5000).min(to);
        while h < end {
            let next = h + 1;
            let raw = store.block(next).ok_or_else(|| format!("block {next} is not stored"))?;
            // the block is the one its header names (id, merkle root, shape), as the core checks a downloaded one
            let id = store.id_at(next).ok_or_else(|| format!("no header for block {next}"))?;
            chaind_core::sync::check_raw(p, id, &raw).map_err(|e| format!("block {next}: {e}"))?;
            let b = arcade_chain::Block::parse_with(&raw, &p.format).map_err(|e| format!("block {next} does not parse: {e}"))?;
            index::index_block(&idx, &mut w, p, &rules, &b, next, &mut st, next >= check_from, &mtp).map_err(|e| format!("block {next}: {e}"))?;
            report(next, &st.modifier, b.is_proof_of_stake());
            h = next;
        }
        idx.set_indexed(&mut w, h)?;
        w.commit().map_err(|e| e.to_string())?;
    }
    Ok(idx)
}
