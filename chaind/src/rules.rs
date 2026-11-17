//! Core's block rules that need the coins a block spends: the coin rules (`ValueRules`) and the
//! script and block rules (`BlockRules`) of a chain.
//!
//! Adapted from arcade-chaindb/src/rules.rs of Martin Seeger's arcade-v1 (MIT). The checks are his,
//! unchanged; chaind calls [`check_info`] without scripts while the coins move on in order, and runs
//! each transaction's scripts on all cores with [`tx_scripts`] (the same code as the script part of
//! [`check_info`]).

use arcade_chain::params::{ChainParams, SCRIPT_CHECKSEQUENCEVERIFY, SCRIPT_P2SH, SCRIPT_TAPROOT, SCRIPT_WITNESS};
use arcade_chain::sigops;
use arcade_chain::{Block, Hash256, Tx};

/// A coin a block's input spends.
#[derive(Clone, Copy, Debug)]
pub struct Spent<'a> {
    pub value: u64,
    pub script: &'a [u8],
    /// The height of the block that made it.
    pub height: u32,
    /// Made by a coinbase (or a coinstake): it must mature before it is spent.
    pub coinbase: bool,
    /// A Litecoin MWEB peg-out (a HogEx output after the first): it matures too, sooner.
    pub pegout: bool,
}

/// Why a block breaks the rules: the transaction, and Core's reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Broken {
    pub tx: Hash256,
    pub why: String,
}

/// ARCADE_VERIFY_ALL_SCRIPTS=1: check scripts under the newest checkpoint too (a full check of
/// a chain's history, as Core with -assumevalid=0).
pub fn verify_all_scripts() -> bool {
    // chaind checks every script from block 1 on, as Core with -assumevalid=0, unless told not to
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("CHAIND_ASSUME_VALID").map_or(true, |v| v != "1"))
}

/// CHAIND_ASSUME_VALID=<block hash> (as Core's -assumevalid, e.g. the defaultAssumeValid of Core's chainparams.cpp):
/// the scripts of that block and the blocks under it are not checked, if it is on our best header chain with two
/// weeks of headers on top (node.rs `assumed_valid`); everything else is checked as always. None: all scripts checked.
pub fn assume_valid_block() -> Option<Hash256> {
    static V: std::sync::OnceLock<Option<Hash256>> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("CHAIND_ASSUME_VALID").ok().filter(|v| v.len() == 64).and_then(|v| Hash256::from_hex(&v).ok()))
}

/// The script flags to check a block at `height` with, or None when its scripts aren't checked:
/// the chain has no block rules, or the block is under the newest checkpoint ("assume valid":
/// V1 lets no fork start under it) and ARCADE_VERIFY_ALL_SCRIPTS is off.
pub fn script_flags(params: &ChainParams, height: u32, all: bool) -> Option<u32> {
    let br = params.block_rules.filter(|b| height > 0 && b.scripts)?;
    (all || params.last_checkpoint(u32::MAX).is_none_or(|cp| height > cp)).then(|| (br.script_flags)(height))
}

/// Size without witness data (Core's SERIALIZE_TRANSACTION_NO_WITNESS): the wire bytes,
/// re-encoded only for a transaction that has a witness.
fn stripped(t: &Tx) -> usize {
    if t.has_witness() { t.encode_legacy().len() } else { t.raw.len() }
}

fn varint_len(n: u64) -> usize {
    match n {
        0..=0xfc => 1,
        0xfd..=0xffff => 3,
        0x1_0000..=0xffff_ffff => 5,
        _ => 9,
    }
}

/// The median time past of the block at a height of the chain being checked (the median of its
/// and the 10 before its times), for the BIP68/BIP113 rules; None when it can't be read.
pub type Mtp<'a> = &'a dyn Fn(u32) -> Option<u32>;

/// Check `blk` at `height` against its chain's rules, given the coins each transaction spends
/// (`spent[i]` for transaction i, in input order; empty for the coinbase), the script flags
/// to run its scripts with (None: scripts not checked), and the chain's median times past.
pub fn check(params: &ChainParams, blk: &Block, height: u32, spent: &[Vec<Spent>], scripts: Option<u32>, mtp: Mtp) -> Result<(), Broken> {
    check_info(params, blk, height, spent, scripts, mtp).map(|_| ())
}

/// The bytes a transaction is checked from: as on the wire, except Litecoin's HogEx, whose MWEB
/// flag libbitcoinconsensus can't read (its inputs carry no witness, so it is the same check).
fn script_bytes(tx: &Tx) -> std::borrow::Cow<'_, [u8]> {
    if tx.hogex { tx.encode_legacy().into() } else { (&tx.raw[..]).into() }
}

/// The chain's params with only its enforced rules: what connecting a block checks (a replay
/// checks them all).
pub fn enforced_only(params: &ChainParams) -> ChainParams {
    let mut p = params.clone();
    p.value_rules = p.value_rules.filter(|v| v.enforced);
    p.block_rules = p.block_rules.filter(|b| b.enforced);
    p
}

/// What [`check_info`] saw of the coinbase: what it pays, and the most it may (the subsidy plus
/// the fees), where the chain has coin rules. A miner taking the whole reward pays exactly the
/// limit: a replay counting those shows the subsidy formula is the chain's own.
#[derive(Debug, Clone, Copy, Default)]
pub struct Info {
    pub coinbase_out: u128,
    pub limit: Option<u128>,
}

/// [`check`], and what it saw of the coinbase.
pub fn check_info(params: &ChainParams, blk: &Block, height: u32, spent: &[Vec<Spent>], scripts: Option<u32>, mtp: Mtp) -> Result<Info, Broken> {
    let vr = params.value_rules.filter(|_| height > 0);
    let br = params.block_rules.filter(|_| height > 0);
    if vr.is_none() && br.is_none() {
        return Ok(Info::default());
    }
    let broke = |tx: &Hash256, why: String| Broken { tx: *tx, why };
    let cb = &blk.txs[0];
    // Core's block flags (GetBlockScriptFlags): whether scripts are run or not, they say which
    // rules are on at this height.
    let on = br.map_or(0, |b| (b.script_flags)(height));
    let (witness_on, csv_on) = (on & SCRIPT_WITNESS != 0, on & SCRIPT_CHECKSEQUENCEVERIFY != 0);
    // BIP113: lock times against the median time past of the block before, once CSV is on.
    let prev_mtp = if csv_on {
        match mtp(height - 1) {
            Some(t) => Some(t),
            None => return Err(broke(&cb.txid, format!("the median time past at {} can't be read here", height - 1))),
        }
    } else {
        None
    };
    // Signature-operation cost: legacy and P2SH count 4, witness ones 1 (only legacy before P2SH).
    let mut cost = 0u64;
    if let Some(br) = &br {
        // Litecoin's MWEB part (after the transactions) counts toward neither size nor weight.
        let extra = if params.format.mweb { 0 } else { blk.extra.len() };
        let around = 80 + blk.auxpow.as_ref().map_or(0, |a| a.raw.len()) + varint_len(blk.txs.len() as u64)
            + blk.sig.as_ref().map_or(0, |g| varint_len(g.len() as u64) + g.len()) + extra;
        let size = around + blk.txs.iter().map(stripped).sum::<usize>();
        if blk.txs.len() > br.max_block_size || size > br.max_block_size {
            return Err(broke(&cb.txid, format!("block is {size} bytes, over {} (bad-blk-length)", br.max_block_size)));
        }
        let weight = size * 3 + around + blk.txs.iter().map(|t| t.raw.len()).sum::<usize>();
        if weight > br.max_block_weight {
            return Err(broke(&cb.txid, format!("block weight {weight}, over {} (bad-blk-weight)", br.max_block_weight)));
        }
        if witness_on {
            if let Err(e) = blk.check_witness_commitment() {
                return Err(broke(&cb.txid, format!("{e} (bad-witness-merkle-match / unexpected-witness)")));
            }
        } else if let Some(t) = blk.txs.iter().find(|t| t.has_witness()) {
            return Err(broke(&t.txid, "witness data before SegWit is on (unexpected-witness)".into()));
        }
        // The version floor is a header rule (check_header); checked here too so a replay proves it.
        let (got, want) = (arcade_chain::params::rule_version(params, blk.header.version), (br.min_version)(height));
        if got < want {
            return Err(broke(&cb.txid, format!("block version {got} is too old at this height (bad-version, at least {want})")));
        }
        if let Some(Err(why)) = br.version_rule.map(|f| f(height, blk.header.version)) {
            return Err(broke(&cb.txid, format!("{why} (bad-version)")));
        }
        if height >= br.bip34_height && !cb.inputs[0].script_sig.starts_with(&sigops::height_push(height)) {
            return Err(broke(&cb.txid, "coinbase doesn't start with the block height (bad-cb-height)".into()));
        }
        for tx in &blk.txs {
            if stripped(tx) > br.max_block_size {
                return Err(broke(&tx.txid, "transaction over the size limit (bad-txns-oversize)".into()));
            }
            if !sigops::is_final(tx, height, prev_mtp.unwrap_or(blk.header.time)) {
                return Err(broke(&tx.txid, format!("not final: lock time {} (bad-txns-nonfinal)", tx.lock_time)));
            }
            cost += 4 * sigops::legacy_sig_ops(tx) as u64;
        }
        if cost > 4 * br.max_sigops as u64 {
            return Err(broke(&cb.txid, format!("signature-operation cost {cost}, over {} (bad-blk-sigops)", 4 * br.max_sigops as u64)));
        }
    }
    let (mut fees, mut coinbase_out) = (0u128, 0u128);
    // Proof of stake (ValueRules::stake_reward): the coinstake's in and out.
    let pos = vr.is_some_and(|v| v.stake_reward.is_some()) && blk.txs.len() > 1 && blk.txs[1].is_coinstake();
    let (mut stake_in, mut stake_out) = (0u128, 0u128);
    for (i, (tx, sp)) in blk.txs.iter().zip(spent).enumerate() {
        let mut value_in = 0u128;
        if let Some(vr) = &vr {
            for s in sp {
                value_in += s.value as u128;
                if s.value > vr.max_money || value_in > vr.max_money as u128 {
                    return Err(broke(&tx.txid, "input values out of range (bad-txns-inputvalues-outofrange)".into()));
                }
                let need = (vr.maturity)(s.height);
                if s.coinbase && height.saturating_sub(s.height) < need {
                    return Err(broke(&tx.txid, format!(
                        "spends a coinbase from height {} before it matures ({need} blocks) (bad-txns-premature-spend-of-coinbase)", s.height)));
                }
                if s.pegout && height.saturating_sub(s.height) < vr.pegout_maturity {
                    return Err(broke(&tx.txid, format!(
                        "spends an MWEB peg-out from height {} before it matures ({} blocks) (bad-txns-premature-spend-of-pegout)", s.height, vr.pegout_maturity)));
                }
            }
        }
        if let (Some(br), false) = (&br, tx.is_coinbase()) {
            // BIP68: relative lock times, against the median time past of the block before.
            if let Some(prev_mtp) = prev_mtp {
                let heights: Vec<u32> = sp.iter().map(|s| s.height).collect();
                let Some((min_h, min_t)) = sigops::sequence_locks(tx, &heights, &mut |h| mtp(h).map(i64::from)) else {
                    return Err(broke(&tx.txid, "a coin's median time past can't be read here".into()));
                };
                if min_h >= height as i64 || min_t >= prev_mtp as i64 {
                    return Err(broke(&tx.txid, "relative lock time not reached (bad-txns-nonfinal, BIP68)".into()));
                }
            }
            // Signature-operation cost: P2SH redeem scripts (GetP2SHSigOpCount) and witness scripts
            // (CountWitnessSigOps), then the scripts.
            let p2sh = on & SCRIPT_P2SH != 0;
            for (inp, s) in tx.inputs.iter().zip(sp) {
                if p2sh && sigops::is_p2sh(s.script) {
                    cost += 4 * sigops::p2sh_sig_op_count(&inp.script_sig) as u64;
                }
                if witness_on {
                    cost += sigops::witness_sig_op_count(&inp.script_sig, s.script, &inp.witness, p2sh) as u64;
                }
            }
            if cost > 4 * br.max_sigops as u64 {
                return Err(broke(&tx.txid, format!("signature-operation cost {cost}, over {} (bad-blk-sigops)", 4 * br.max_sigops as u64)));
            }
            if let Some(flags) = scripts {
                let prefix = (br.sighash_prefix)(height);
                let bytes = script_bytes(tx);
                // Taproot needs every coin the transaction spends.
                let all: Vec<bitcoinconsensus::Utxo> = if flags & SCRIPT_TAPROOT != 0 {
                    sp.iter().map(|s| bitcoinconsensus::Utxo { script_pubkey: s.script.as_ptr(), script_pubkey_len: s.script.len() as u32, value: s.value as i64 }).collect()
                } else {
                    Vec::new()
                };
                let outs = (flags & SCRIPT_TAPROOT != 0).then_some(&all[..]);
                for (i, s) in sp.iter().enumerate() {
                    if let Err(e) = bitcoinconsensus::verify_with_flags_and_sighash_prefix(s.script, s.value, &bytes, outs, i, flags, prefix) {
                        return Err(broke(&tx.txid, format!("input {i}: script check failed ({e:?}) (mandatory-script-verify-flag-failed)")));
                    }
                }
            }
        }
        if let Some(vr) = &vr {
            let mut out = 0u128;
            for o in &tx.outputs {
                out += o.value as u128;
                if o.value > vr.max_money || out > vr.max_money as u128 {
                    return Err(broke(&tx.txid, "output values out of range (bad-txns-vout-toolarge)".into()));
                }
            }
            if tx.is_coinbase() {
                coinbase_out = out;
            } else if pos && i == 1 {
                (stake_in, stake_out) = (value_in, out);
            } else if !tx.is_coinstake() {
                // Litecoin's HogEx too: MWEB fees leave the extension block through it (what
                // it spends, the pool and the peg-ins, less what it pays, the new pool and the
                // peg-outs), and the coinbase may claim them.
                if value_in < out {
                    return Err(broke(&tx.txid, format!("pays out {out} but spends {value_in} (bad-txns-in-belowout)")));
                }
                fees += value_in - out;
                if fees > vr.max_money as u128 {
                    return Err(broke(&tx.txid, "fees out of range (bad-txns-fee-outofrange)".into()));
                }
            }
        }
    }
    let mut info = Info { coinbase_out, limit: None };
    if let Some(vr) = &vr {
        let subsidy = (vr.subsidy)(height, &blk.header.prev);
        if let (true, Some(reward)) = (pos, vr.stake_reward) {
            // Kotia: the staker takes the reward and the fees; the coinbase pays nothing.
            let limit = reward(height) as u128 + fees;
            let got = stake_out.saturating_sub(stake_in);
            if got > limit {
                return Err(broke(&blk.txs[1].txid, format!("coinstake takes {got}, more than the stake reward and fees ({limit}) (bad-cs-amount)")));
            }
            if coinbase_out != 0 {
                return Err(broke(&cb.txid, "a proof-of-stake block's coinbase pays something (bad-cb-amount)".into()));
            }
            info = Info { coinbase_out: got, limit: Some(limit) };
        } else {
            let limit = subsidy as u128 + fees;
            if coinbase_out > limit {
                return Err(broke(&cb.txid, format!("coinbase pays {coinbase_out}, more than the subsidy and fees ({limit}) (bad-cb-amount)")));
            }
            info.limit = Some(limit);
        }
        if let Some(Err(why)) = vr.coinbase_rule.map(|f| f(height, cb, subsidy)) {
            return Err(broke(&cb.txid, why));
        }
    }
    Ok(info)
}

/// The scripts of one transaction (not the coinbase), against the coins it spends: the script part
/// of [`check_info`], for a worker thread. All inputs in one call to the verifier (the transaction read and its
/// signature-hash data computed once); the same result as [`tx_scripts_per_input`], which checks one input per call.
pub fn tx_scripts(params: &ChainParams, tx: &Tx, sp: &[Spent], height: u32, flags: u32) -> Result<(), Broken> {
    let utxos: Vec<bitcoinconsensus::Utxo> =
        sp.iter().map(|s| bitcoinconsensus::Utxo { script_pubkey: s.script.as_ptr(), script_pubkey_len: s.script.len() as u32, value: s.value as i64 }).collect();
    let fail = |(i, e): (usize, bitcoinconsensus::Error)| Broken { tx: tx.txid, why: format!("input {i}: script check failed ({e:?}) (mandatory-script-verify-flag-failed)") };
    // PPCoin-style (Kotia): the verifier reads Bitcoin's layout; the time goes into the signature hash separately
    if let Some(time) = tx.time {
        let mut plain = tx.clone();
        plain.time = None;
        let bytes = plain.encode_legacy();
        return bitcoinconsensus::verify_tx(&utxos, &bytes, false, flags, None, Some(time)).map_err(fail);
    }
    let Some(br) = params.block_rules else { return Ok(()) };
    let prefix = (br.sighash_prefix)(height);
    let bytes = script_bytes(tx);
    bitcoinconsensus::verify_tx(&utxos, &bytes, flags & SCRIPT_TAPROOT != 0, flags, prefix, None).map_err(fail)
}

/// [`tx_scripts`] as it was: one verifier call per input (each reads the transaction again). Kept to compare.
#[allow(dead_code)]
pub fn tx_scripts_per_input(params: &ChainParams, tx: &Tx, sp: &[Spent], height: u32, flags: u32) -> Result<(), Broken> {
    // PPCoin-style (Kotia): the verifier reads Bitcoin's layout; the time goes into the signature hash separately
    if let Some(time) = tx.time {
        let mut plain = tx.clone();
        plain.time = None;
        let bytes = plain.encode_legacy();
        for (i, s) in sp.iter().enumerate() {
            if let Err(e) = bitcoinconsensus::verify_with_flags_and_tx_time(s.script, s.value, &bytes, i, flags, time) {
                return Err(Broken { tx: tx.txid, why: format!("input {i}: script check failed ({e:?}) (mandatory-script-verify-flag-failed)") });
            }
        }
        return Ok(());
    }
    let Some(br) = params.block_rules else { return Ok(()) };
    let prefix = (br.sighash_prefix)(height);
    let bytes = script_bytes(tx);
    let all: Vec<bitcoinconsensus::Utxo> = if flags & SCRIPT_TAPROOT != 0 {
        sp.iter().map(|s| bitcoinconsensus::Utxo { script_pubkey: s.script.as_ptr(), script_pubkey_len: s.script.len() as u32, value: s.value as i64 }).collect()
    } else {
        Vec::new()
    };
    let outs = (flags & SCRIPT_TAPROOT != 0).then_some(&all[..]);
    for (i, s) in sp.iter().enumerate() {
        if let Err(e) = bitcoinconsensus::verify_with_flags_and_sighash_prefix(s.script, s.value, &bytes, outs, i, flags, prefix) {
            return Err(Broken { tx: tx.txid, why: format!("input {i}: script check failed ({e:?}) (mandatory-script-verify-flag-failed)") });
        }
    }
    Ok(())
}

/// Old (one verifier call per input) against new (one call per transaction) on real blocks of a chaind directory,
/// read-only from its files: every transaction as it is, and changed so that it must fail (a spent coin's script
/// or value altered); both must give the same result, the same failing input and the same error.
/// CMP_DIR=<chaind dir> CMP_CHAIN=ltcmain|ltctest|peptest|kotia CMP_FMT=<record format 1|2> CMP_FROM=<height> CMP_N=<blocks>
#[cfg(test)]
mod cmp_tests {
    use super::*;
    use std::os::unix::fs::FileExt;

    fn read(f: &std::fs::File, pos: &std::fs::File, h: u32) -> Option<Vec<u8>> {
        let mut p = [0u8; 12];
        pos.read_exact_at(&mut p, h as u64 * 12).ok()?;
        let off = u64::from_le_bytes(p[..8].try_into().unwrap());
        let n = u32::from_le_bytes(p[8..].try_into().unwrap()) as usize;
        if n == 0 {
            return None;
        }
        let mut v = vec![0u8; n];
        f.read_exact_at(&mut v, off).ok()?;
        Some(v)
    }

    /// this thread's CPU time in seconds (the box is busy: wall time would count the other processes)
    fn cpu() -> f64 {
        extern "C" {
            fn clock_gettime(clk: i32, ts: *mut [i64; 2]) -> i32;
        }
        let mut ts = [0i64; 2];
        unsafe { clock_gettime(3 /* CLOCK_THREAD_CPUTIME_ID */, &mut ts) };
        ts[0] as f64 + ts[1] as f64 / 1e9
    }

    #[test]
    fn batch_equals_per_input_on_real_blocks() {
        let Ok(dir) = std::env::var("CMP_DIR") else { eprintln!("CMP_DIR not set: skipped"); return };
        let p: &ChainParams = match std::env::var("CMP_CHAIN").unwrap().as_str() {
            "ltcmain" => &arcade_chain::params::LITECOIN_MAIN,
            "ltctest" => &arcade_chain::params::LITECOIN_TEST,
            "peptest" => &arcade_chain::params::PEPECOIN_TEST,
            "kotia" => &arcade_chain::params::KOTIA_MAIN,
            c => panic!("chain {c}"),
        };
        crate::store::TXTIME.store(p.format.tx_time, std::sync::atomic::Ordering::Relaxed);
        crate::store::FORMAT.store(std::env::var("CMP_FMT").map_or(1, |f| f.parse().unwrap()), std::sync::atomic::Ordering::Relaxed);
        let from: u32 = std::env::var("CMP_FROM").unwrap().parse().unwrap();
        let n: u32 = std::env::var("CMP_N").unwrap().parse().unwrap();
        let o = |f: &str| std::fs::File::open(format!("{dir}/{f}")).unwrap();
        let (blocks, blkpos, undo, undopos) = (o("blocks.dat"), o("blkpos.dat"), o("undo.dat"), o("undopos.dat"));
        let (mut txs, mut inputs, mut fails, mut t_old, mut t_new) = (0u64, 0u64, 0u64, 0f64, 0f64);
        for h in from..from + n {
            let Some(raw) = read(&blocks, &blkpos, h) else { panic!("no block {h}") };
            let b = Block::parse_with(&raw, &p.format).expect("parses");
            let und = crate::store::decode_undo(&read(&undo, &undopos, h).expect("undo")).expect("undo parses");
            let flags = if p.format.tx_time { Some(crate::kotia::script_flags(b.header.time)) } else { script_flags(p, h, true) };
            let Some(flags) = flags else { continue };
            // the coins each input spends: from the undo record in input order, or made earlier in this block
            let mut made: std::collections::HashMap<crate::store::OutKey, (u64, Vec<u8>)> = Default::default();
            let mut ui = und.into_iter();
            let mut work: Vec<(usize, Vec<(u64, Vec<u8>)>)> = Vec::new();
            for (ti, tx) in b.txs.iter().enumerate() {
                let mut sp = Vec::new();
                if !tx.is_coinbase() {
                    for inp in &tx.inputs {
                        let k = crate::store::outkey(&inp.prevout.txid, inp.prevout.vout);
                        let c = match made.remove(&k) {
                            Some(c) => c,
                            None => {
                                let (uk, c) = ui.next().expect("undo entry");
                                assert_eq!(uk, k, "undo order at {h}");
                                (c.value, c.script)
                            }
                        };
                        sp.push(c);
                    }
                }
                for (v, out) in tx.outputs.iter().enumerate() {
                    made.insert(crate::store::outkey(&tx.txid, v as u32), (out.value, out.script_pubkey.clone()));
                }
                if ti > 0 && !sp.is_empty() {
                    work.push((ti, sp));
                }
            }
            for (ti, sp) in work {
                let tx = &b.txs[ti];
                let mut cases = vec![sp.clone()];
                // must fail: the last input's coin worth one more (segwit/taproot sign the value), the first's script changed
                let mut c1 = sp.clone();
                let last = c1.len() - 1;
                c1[last].0 += 1;
                cases.push(c1);
                let mut c2 = sp.clone();
                if let Some(x) = c2[0].1.last_mut() { *x ^= 1 } else { c2[0].1.push(0x51) }
                cases.push(c2);
                for (ci, case) in cases.iter().enumerate() {
                    let refs: Vec<Spent> = case.iter().map(|(v, s)| Spent { value: *v, script: s, height: 0, coinbase: false, pegout: false }).collect();
                    let t = cpu();
                    let a = tx_scripts_per_input(p, tx, &refs, h, flags);
                    t_old += if ci == 0 { cpu() - t } else { 0.0 };
                    let t = cpu();
                    let bn = tx_scripts(p, tx, &refs, h, flags);
                    t_new += if ci == 0 { cpu() - t } else { 0.0 };
                    assert_eq!(a, bn, "block {h} tx {} case {ci}", tx.txid.to_hex());
                    if ci == 0 {
                        assert!(a.is_ok(), "block {h} tx {}: a stored block fails its scripts: {a:?}", tx.txid.to_hex());
                        txs += 1;
                        inputs += refs.len() as u64;
                    } else if a.is_err() {
                        fails += 1;
                    }
                }
            }
        }
        eprintln!("CMP {}: blocks {from}..{} txs {txs} inputs {inputs} | changed cases rejected alike {fails} | CPU old {t_old:.2}s new {t_new:.2}s ({:.0} vs {:.0} inputs/s, x{:.2})",
            p.name, from + n - 1, inputs as f64 / t_old, inputs as f64 / t_new, t_old / t_new);
    }
}
