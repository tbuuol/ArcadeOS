//! The staker against real Kotia stake blocks (plan stage D, 2026-11-30). Runs only when asked:
//!
//!   KOT_NEW=<blocks dir made by `chaind adopt`> KOT_IDX=<index made by the chaind-old comparison test>
//!   cargo test -p chaind-kot --release --test stake_rebuild -- --ignored --nocapture
//!
//! For every staked block among the last 300 (the index keeps what they spent): the kernel of its coin must hit with
//! the modifier and bits our index gives for the block before, and the block our staker builds for that coin and
//! slot, unsigned, must be the real one apart from the signatures (coinbase byte for byte, header fields, coinstake
//! with its scriptSig taken out). No key is used: only coins paying to a P2PK script (whose key the script shows)
//! can be built unsigned; the others are counted. Stakes of 1,000 KOT and more are split in two outputs, as Kotia Core's
//! wallet does (since 2026-11-30 ours too); a real block whose staker did not split such a stake (older software,
//! chaind-old) is counted apart: valid, but not the form ours builds.

use arcade_chain::Block;
use chaind_core::store::ChainStore;
use chaind_kot::stake::{blank_script_sig, build};
use std::path::PathBuf;

#[test]
#[ignore]
fn our_staker_builds_the_real_stake_blocks() {
    let (Ok(new), Ok(idx_dir)) = (std::env::var("KOT_NEW"), std::env::var("KOT_IDX")) else { panic!("set KOT_NEW and KOT_IDX") };
    let p = &arcade_chain::params::KOTIA_MAIN;
    let store = ChainStore::open(&PathBuf::from(new)).unwrap();
    let idx = chaind_kot::Index::open(&PathBuf::from(idx_dir)).unwrap();
    let tip = idx.indexed();
    let (mut staked, mut kernel_ok, mut same, mut p2pkh, mut differ, mut unsplit) = (0, 0, 0, 0, 0, 0);
    for h in tip - 299..=tip {
        let raw = store.block(h).unwrap();
        let b = Block::parse_with(&raw, &p.format).unwrap();
        if !b.is_proof_of_stake() {
            continue;
        }
        staked += 1;
        let inp = b.txs[1].inputs[0].prevout;
        let op = chaind_kot::outpoint(&inp.txid.0, inp.vout);
        let (value, script, _height, time) = idx.spent_coin(h, &op).expect("the kernel coin in the undo record");
        let state = idx.pos_state(h - 1, |x| store.header(x).map(|y| y.1)).expect("state before the block");
        assert_eq!(state.expected_bits(true), b.header.bits, "bits of block {h}");
        if arcade_chain::kotia_pos::check_kernel(&state.modifier, b.header.bits, time, &inp.txid, inp.vout, value, b.header.time) {
            kernel_ok += 1;
        }
        match build(p, b.header.version, b.header.prev, h, b.header.time, b.header.bits, &inp.txid, inp.vout, value, &script, None) {
            Ok(bl) => {
                if bl.coinbase == b.txs[0].raw && Some(&bl.coinstake_blank) == blank_script_sig(&b.txs[1]).as_ref() && b.txs.len() == 2
                    && (bl.header.version, bl.header.prev, bl.header.time, bl.header.bits) == (b.header.version, b.header.prev, b.header.time, b.header.bits)
                {
                    same += 1;
                } else if b.txs[1].outputs.len() == 2 && value + arcade_chain::kotia_pos::STAKE_SUBSIDY >= chaind_kot::stake::STAKE_SPLIT_THRESHOLD {
                    // 1,000 KOT or more back in ONE output: its staker does not split (older software, chaind-old); valid,
                    // but not what ours builds since 2026-11-30
                    unsplit += 1;
                } else {
                    differ += 1;
                    let cs = &b.txs[1];
                    eprintln!("block {h}: ours differs ({} txs; real coinstake {} inputs, {} outputs: {:?}; coin {} sat)", b.txs.len(), cs.inputs.len(), cs.outputs.len(), cs.outputs.iter().map(|o| o.value).collect::<Vec<_>>(), value);
                }
            }
            Err(_) => p2pkh += 1,
        }
    }
    eprintln!("blocks {}..={tip}: {staked} staked, kernel hits {kernel_ok}, rebuilt the same {same}, differ {differ}, not split by their staker (over 1,000 KOT in one output) {unsplit}, P2PKH coins (need a key) {p2pkh}", tip - 299);
    assert!(staked > 0);
    assert_eq!(kernel_ok, staked, "every kernel must hit");
    assert_eq!(differ, 0);
}
