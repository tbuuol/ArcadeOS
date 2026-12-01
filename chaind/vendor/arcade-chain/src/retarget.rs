//! The exact difficulty of the next block on Bitcoin and Litecoin (Core's GetNextWorkRequired), with the testnet
//! minimum-difficulty rule and BIP94 (testnet4). Nutzer 2026-12-01 ("Ja, einbauen"): before this, a header's bits were
//! only bounded by MAX_EASIER, and on testnets a minimum-difficulty header always passed - cheap branches that Core
//! rejects as bad-diffbits (tBTC hung on one for ~54 minutes).
//!
//! Sources: Bitcoin Core 28 src/pow.cpp (GetNextWorkRequired, CalculateNextWorkRequired, enforce_BIP94) and
//! validation.cpp (ContextualCheckBlockHeader: time-timewarp-attack); Litecoin Core 0.21 src/pow.cpp (blockstogoback,
//! the one-bit shift against overflow).
//!
//! Only for the chains below; every other chain keeps what it had (Pepecoin: crate::pepecoin::next_bits). Each rule
//! is compared with every header the box's own nodes hold (core/examples/checkbits.rs) before it is switched on.

use crate::params::ChainParams;
use crate::pow::{bits_from_target, target_from_bits};

/// One chain's retarget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rule {
    /// Blocks per difficulty period (2016).
    pub interval: u32,
    /// Seconds between blocks the chain aims at.
    pub spacing: i64,
    /// Seconds a period should take.
    pub timespan: i64,
    /// Testnet: a block more than two spacings after its parent may be at powLimit; otherwise it carries the bits of
    /// the last block in its period that was not a minimum-difficulty block.
    pub min_difficulty: bool,
    /// BIP94 (testnet4): the retarget starts from the period's FIRST block's bits, and a period's first block may not
    /// be more than 600 s older than its parent.
    pub bip94: bool,
    /// Litecoin: the period measured from one block further back (except the very first), and the multiplication done
    /// on a target shifted right one bit when it would not fit.
    pub litecoin: bool,
}

const BITCOIN: Rule = Rule { interval: 2016, spacing: 600, timespan: 14 * 24 * 3600, min_difficulty: false, bip94: false, litecoin: false };
const LITECOIN: Rule = Rule { interval: 2016, spacing: 150, timespan: 3 * 24 * 3600 + 12 * 3600, min_difficulty: false, bip94: false, litecoin: true };

/// BIP94: how much older than its parent a period's first block may be.
pub const MAX_TIMEWARP: i64 = 600;

/// The rule of a chain, where it is checked (by key).
pub fn rule(p: &ChainParams) -> Option<Rule> {
    match p.key {
        "btc" => Some(BITCOIN),
        "btctest" => Some(Rule { min_difficulty: true, bip94: true, ..BITCOIN }),
        "ltc" => Some(LITECOIN),
        "ltctest" => Some(Rule { min_difficulty: true, ..LITECOIN }),
        _ => None,
    }
}

/// The bits the block after `parent_height` must carry. `at(h)` gives (bits, time) of the block at height h on the
/// branch the new block builds on (h <= parent_height). None when a block the rule needs is missing.
pub fn next_bits(r: &Rule, pow_limit_bits: u32, parent_height: u32, new_time: u32, at: &dyn Fn(u32) -> Option<(u32, u32)>) -> Option<u32> {
    let (last_bits, last_time) = at(parent_height)?;
    let height = parent_height + 1;
    if height % r.interval != 0 {
        if r.min_difficulty {
            // more than two spacings after the parent: powLimit
            if new_time as i64 > last_time as i64 + 2 * r.spacing {
                return Some(pow_limit_bits);
            }
            // otherwise the last block of this period that was not a minimum-difficulty block
            let mut h = parent_height;
            let mut bits = last_bits;
            while h > 0 && h % r.interval != 0 && bits == pow_limit_bits {
                h -= 1;
                bits = at(h)?.0;
            }
            return Some(bits);
        }
        return Some(last_bits);
    }
    // a new period
    let back = if r.litecoin && height != r.interval { r.interval } else { r.interval - 1 };
    let (_, first_time) = at(parent_height.checked_sub(back)?)?;
    let start_bits = if r.bip94 { at(parent_height - (r.interval - 1))?.0 } else { last_bits };
    let actual = (last_time as i64 - first_time as i64).clamp(r.timespan / 4, r.timespan * 4);
    let limit = target_from_bits(pow_limit_bits)?;
    let mut t = target_from_bits(start_bits)?;
    let shift = r.litecoin && t.bits() > limit.bits() - 1;
    if shift {
        t = t.shr1();
    }
    let mut new = t.mul_u64(actual as u64)?.div_u64(r.timespan as u64);
    if shift {
        new = new.shl(1);
    }
    Some(bits_from_target(if new > limit { limit } else { new }))
}

/// BIP94's timewarp rule for the block at `height` (Core: time-timewarp-attack).
pub fn timewarp_ok(r: &Rule, height: u32, time: u32, parent_time: u32) -> bool {
    !r.bip94 || height % r.interval != 0 || time as i64 >= parent_time as i64 - MAX_TIMEWARP
}

/// Both rules for one header: Err with Core's reason.
pub fn check(p: &ChainParams, height: u32, bits: u32, time: u32, at: &dyn Fn(u32) -> Option<(u32, u32)>) -> Result<(), String> {
    let Some(r) = rule(p) else { return Ok(()) };
    if height == 0 {
        return Ok(());
    }
    let want = next_bits(&r, p.pow_limit_bits, height - 1, time, at).ok_or("the blocks below are missing for the difficulty")?;
    if bits != want {
        return Err(format!("bad-diffbits: bits {bits:08x}, the chain asks {want:08x}"));
    }
    let (_, parent_time) = at(height - 1).ok_or("parent missing")?;
    if !timewarp_ok(&r, height, time, parent_time) {
        return Err("time-timewarp-attack: a period's first block more than 600 s before its parent".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::{BITCOIN_TEST4, LITECOIN_TEST};

    /// A chain of (bits, time) from block 0, for the lookups
    fn chain(v: &[(u32, u32)]) -> impl Fn(u32) -> Option<(u32, u32)> + '_ {
        move |h| v.get(h as usize).copied()
    }

    const LIMIT: u32 = 0x1d00ffff;
    const HARD: u32 = 0x1903a30c;

    #[test]
    fn testnet_minimum_difficulty_only_after_twenty_minutes() {
        let r = rule(&BITCOIN_TEST4).unwrap();
        let v = vec![(HARD, 1000), (HARD, 1600), (HARD, 2200)];
        // 20 min after the parent: not yet
        assert_eq!(next_bits(&r, LIMIT, 2, 2200 + 1200, &chain(&v)), Some(HARD));
        // more than 20 min: powLimit
        assert_eq!(next_bits(&r, LIMIT, 2, 2200 + 1201, &chain(&v)), Some(LIMIT));
        // after minimum-difficulty blocks: the last real bits again
        let v = vec![(HARD, 1000), (HARD, 1600), (LIMIT, 3000), (LIMIT, 4300)];
        assert_eq!(next_bits(&r, LIMIT, 3, 4400, &chain(&v)), Some(HARD));
        assert!(check(&BITCOIN_TEST4, 4, LIMIT, 4400, &chain(&v)).unwrap_err().starts_with("bad-diffbits"));
        assert!(check(&BITCOIN_TEST4, 4, HARD, 4400, &chain(&v)).is_ok());
    }

    #[test]
    fn bip94_retargets_from_the_first_block_and_stops_the_timewarp() {
        let r = rule(&BITCOIN_TEST4).unwrap();
        // a period of 2016 blocks, exactly on time, its first block hard, its last a minimum-difficulty block
        let mut v: Vec<(u32, u32)> = (0..2016u32).map(|i| (HARD, 1_000_000 + i * 600)).collect();
        v[2015].0 = LIMIT;
        // exactly two weeks from the period's first to its last block: the period's first bits stay
        let bits = next_bits(&r, LIMIT, 2015, v[2015].1 + 600, &chain(&v)).unwrap();
        let first_to_last = (v[2015].1 - v[0].1) as u64;
        let want = bits_from_target(target_from_bits(HARD).unwrap().mul_u64(first_to_last).unwrap().div_u64(r.timespan as u64));
        assert_eq!(bits, want);
        // without BIP94 the minimum-difficulty last block would have been the start (testnet3's block storms)
        let old = Rule { bip94: false, ..r };
        assert_ne!(next_bits(&old, LIMIT, 2015, v[2015].1 + 600, &chain(&v)).unwrap(), want);
        assert!(timewarp_ok(&r, 2016, v[2015].1 - 600, v[2015].1));
        assert!(!timewarp_ok(&r, 2016, v[2015].1 - 601, v[2015].1));
        assert!(timewarp_ok(&r, 2017, v[2015].1 - 6000, v[2015].1));
    }

    #[test]
    fn litecoin_measures_one_block_further_back() {
        let r = rule(&LITECOIN_TEST).unwrap();
        let lim = LITECOIN_TEST.pow_limit_bits;
        let hard = 0x1c0ae493;
        let v: Vec<(u32, u32)> = (0..4033u32).map(|i| (hard, 1_000_000 + i * 150)).collect();
        // second period: from block 2015 (2016 back from 4031), not 2016
        let got = next_bits(&r, lim, 4031, v[4031].1 + 10, &chain(&v)).unwrap();
        let span = (v[4031].1 - v[4031 - 2016].1) as u64;
        let t = target_from_bits(hard).unwrap();
        let want = if t.bits() > target_from_bits(lim).unwrap().bits() - 1 {
            bits_from_target(t.shr1().mul_u64(span).unwrap().div_u64(r.timespan as u64).shl(1))
        } else {
            bits_from_target(t.mul_u64(span).unwrap().div_u64(r.timespan as u64))
        };
        assert_eq!(got, want);
        // the very first period: 2015 back
        let first = next_bits(&r, lim, 2015, v[2015].1 + 10, &chain(&v)).unwrap();
        let span1 = (v[2015].1 - v[0].1) as u64;
        assert_eq!(first, bits_from_target(t.mul_u64(span1).unwrap().div_u64(r.timespan as u64)));
    }

    #[test]
    fn other_chains_have_no_rule_here() {
        assert!(rule(&crate::params::PEPECOIN_MAIN).is_none());
        assert!(rule(&crate::params::KOTIA_MAIN).is_none());
    }
}
