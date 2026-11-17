//! The arcade's index, in the same pass that connects the blocks (CHAIND_INDEX=1; Pepecoin testnet): from the one
//! coin set, nothing read twice and nothing stored twice.
//!
//! - addr: address (21 bytes: 0 = P2PKH / 1 = P2SH, hash160) + outpoint -> nothing. It points into the coin set; it
//!   is written from the same cache, at the same time, as the coins (node.rs flush), so it is always that set.
//! - data: for each transaction with data outputs (OP_RETURN or bare multisig: the arcade's Class C and Class B),
//!   height + position -> the coins its inputs spent (value, script), from the coin set at the moment it was
//!   connected. With the raw transaction (read from the raw block when asked) that is all an inscription, @name or
//!   message reader needs: it never looks up an older transaction.
//! - watch: the box's own transactions (sent through this node's RPC, or named with `watchtx`) -> the height of the
//!   block that has them (0 while unconfirmed). Not a transaction index: only these few.

use crate::node::Shared;
use crate::store::{OutKey, Store};
use arcade_chain::{Hash256, Tx};
use std::collections::HashMap;
use std::sync::atomic::Ordering;

pub type AKey = [u8; 21];

pub fn on() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("CHAIND_INDEX").is_ok_and(|v| v == "1"))
}

/// The index key of an output script: P2PKH and P2SH only (as the arcade's wallet index always had it).
pub fn akey(spk: &[u8]) -> Option<AKey> {
    let mut k = [0u8; 21];
    if spk.len() == 25 && spk[..3] == [0x76, 0xa9, 0x14] && spk[23..] == [0x88, 0xac] {
        k[1..].copy_from_slice(&spk[3..23]);
    } else if spk.len() == 23 && spk[..2] == [0xa9, 0x14] && spk[22] == 0x87 {
        k[0] = 1;
        k[1..].copy_from_slice(&spk[2..22]);
    } else {
        return None;
    }
    Some(k)
}

/// The key of an address string of this chain (base58check with its P2PKH or P2SH version).
pub fn akey_of(p: &arcade_chain::params::ChainParams, addr: &str) -> Option<AKey> {
    let a = base58_decode(addr)?;
    if a.len() != 25 || arcade_chain::hash::sha256d(&a[..21]).0[..4] != a[21..] {
        return None;
    }
    let mut k = [0u8; 21];
    k[0] = if a[0] == p.p2pkh_version {
        0
    } else if a[0] == p.p2sh_version {
        1
    } else {
        return None;
    };
    k[1..].copy_from_slice(&a[1..21]);
    Some(k)
}

fn base58_decode(s: &str) -> Option<Vec<u8>> {
    const A: &[u8] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
    let mut out: Vec<u8> = Vec::new();
    for c in s.bytes() {
        let mut carry = A.iter().position(|x| *x == c)? as u32;
        for b in out.iter_mut() {
            carry += (*b as u32) * 58;
            *b = carry as u8;
            carry >>= 8;
        }
        while carry > 0 {
            out.push(carry as u8);
            carry >>= 8;
        }
    }
    let zeros = s.bytes().take_while(|c| *c == b'1').count();
    out.extend(std::iter::repeat(0).take(zeros));
    out.reverse();
    Some(out)
}

pub fn script_of(k: &AKey) -> Vec<u8> {
    if k[0] == 0 {
        [&[0x76, 0xa9, 0x14][..], &k[1..], &[0x88, 0xac]].concat()
    } else {
        [&[0xa9, 0x14][..], &k[1..], &[0x87]].concat()
    }
}

/// A transaction the arcade's readers look at: it has an OP_RETURN or a bare multisig output.
pub fn data_tx(tx: &Tx) -> bool {
    tx.outputs.iter().any(|o| {
        let s = &o.script_pubkey;
        s.first() == Some(&0x6a) || (s.len() > 2 && (0x51..=0x60).contains(&s[0]) && s.last() == Some(&0xae))
    })
}

pub fn data_key(height: u32, pos: u16) -> [u8; 6] {
    let mut k = [0u8; 6];
    k[..4].copy_from_slice(&height.to_be_bytes());
    k[4..].copy_from_slice(&pos.to_be_bytes());
    k
}

fn put_varint(v: &mut Vec<u8>, mut n: u64) {
    while n >= 0x80 {
        v.push((n as u8) | 0x80);
        n >>= 7;
    }
    v.push(n as u8);
}

fn get_varint(b: &[u8], i: &mut usize) -> Option<u64> {
    let mut n = 0u64;
    for s in 0..10 {
        let x = *b.get(*i)?;
        *i += 1;
        n |= ((x & 0x7f) as u64) << (7 * s);
        if x < 0x80 {
            return Some(n);
        }
    }
    None
}

/// The coins a transaction's inputs spent, in input order: (value, script).
pub fn encode_inputs(ins: &[(u64, &[u8])]) -> Vec<u8> {
    let mut v = Vec::new();
    put_varint(&mut v, ins.len() as u64);
    for (value, s) in ins {
        put_varint(&mut v, *value);
        put_varint(&mut v, s.len() as u64);
        v.extend_from_slice(s);
    }
    v
}

pub fn decode_inputs(b: &[u8]) -> Option<Vec<(u64, Vec<u8>)>> {
    let mut i = 0;
    let n = get_varint(b, &mut i)?;
    let mut out = Vec::with_capacity(n as usize);
    for _ in 0..n {
        let value = get_varint(b, &mut i)?;
        let l = get_varint(b, &mut i)? as usize;
        out.push((value, b.get(i..i + l)?.to_vec()));
        i += l;
    }
    Some(out)
}

pub fn addr_key(a: &AKey, k: &OutKey) -> [u8; 57] {
    let mut x = [0u8; 57];
    x[..21].copy_from_slice(a);
    x[21..].copy_from_slice(k);
    x
}

/// The watched transactions, from the store (at start).
pub fn load_watch(st: &Store) -> HashMap<Hash256, u32> {
    let mut m = HashMap::new();
    if let Ok(r) = st.env.read_txn() {
        if let Ok(it) = st.watch.iter(&r) {
            for (k, v) in it.flatten() {
                if let (Ok(t), Ok(h)) = (<[u8; 32]>::try_from(k), <[u8; 4]>::try_from(v)) {
                    m.insert(Hash256(t), u32::from_le_bytes(h));
                }
            }
        }
    }
    m
}

/// Watch these transactions from now on (the box's own; already confirmed ones are found by `watch_scan`).
pub fn watch(sh: &Shared, txids: &[Hash256]) -> Result<usize, String> {
    let mut w = sh.watch.lock().unwrap();
    let new: Vec<Hash256> = txids.iter().filter(|t| !w.contains_key(*t)).copied().collect();
    if new.is_empty() {
        return Ok(0);
    }
    let st = sh.store;
    let mut tx = st.env.write_txn().map_err(|e| e.to_string())?;
    for t in &new {
        st.watch.put(&mut tx, &t.0, &0u32.to_le_bytes()).map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    for t in &new {
        w.insert(*t, 0);
    }
    Ok(new.len())
}

/// Look for watched transactions not seen in a block yet, in the blocks `from`..=written tip (the raw blocks; once,
/// for transactions from before they were watched). Returns how many were found.
pub fn scan(sh: &Shared, ids: &[Hash256], from: u32) -> Result<usize, String> {
    let mut want: std::collections::HashSet<Hash256> = {
        let w = sh.watch.lock().unwrap();
        ids.iter().filter(|t| w.get(*t) == Some(&0)).copied().collect()
    };
    let st = sh.store;
    let to = sh.flushed.load(Ordering::SeqCst);
    let mut found = Vec::new();
    let mut h = from.max(1);
    while h <= to && !want.is_empty() {
        if let Some(raw) = st.block(h) {
            let b = arcade_chain::Block::parse_with(&raw, &sh.params.format).map_err(|e| format!("block {h}: {e}"))?;
            for t in &b.txs {
                if want.remove(&t.txid) {
                    found.push((t.txid, h));
                }
            }
        }
        h += 1;
    }
    if found.is_empty() {
        return Ok(0);
    }
    let mut tx = st.env.write_txn().map_err(|e| e.to_string())?;
    for (t, h) in &found {
        st.watch.put(&mut tx, &t.0, &h.to_le_bytes()).map_err(|e| e.to_string())?;
    }
    tx.commit().map_err(|e| e.to_string())?;
    let mut w = sh.watch.lock().unwrap();
    for (t, h) in &found {
        w.insert(*t, *h);
    }
    Ok(found.len())
}

/// Where a watched transaction is: Some(height) when confirmed at or below the connected tip.
pub fn watched_height(sh: &Shared, txid: &Hash256) -> Option<u32> {
    let h = *sh.watch.lock().unwrap().get(txid)?;
    (h > 0 && h <= sh.ctip.load(Ordering::SeqCst)).then_some(h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inputs_round_trip() {
        let a = [7u8; 25];
        let ins: Vec<(u64, &[u8])> = vec![(0, &[]), (1, &a[..]), (u64::MAX, &a[..3])];
        let d = decode_inputs(&encode_inputs(&ins)).unwrap();
        assert_eq!(d.len(), 3);
        for (x, y) in d.iter().zip(&ins) {
            assert_eq!(x.0, y.0);
            assert_eq!(&x.1[..], y.1);
        }
    }

    #[test]
    fn address_keys() {
        let p = &arcade_chain::params::PEPECOIN_TEST;
        let h = [9u8; 20];
        for (ver, t) in [(p.p2pkh_version, 0u8), (p.p2sh_version, 1)] {
            let a = crate::addr::base58check(ver, &h);
            let k = akey_of(p, &a).unwrap();
            assert_eq!(k[0], t);
            assert_eq!(akey(&script_of(&k)), Some(k));
        }
        assert_eq!(akey_of(p, "1111111111"), None);
    }
}
