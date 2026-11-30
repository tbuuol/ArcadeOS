//! Addresses <-> output scripts, for every chain the same way: Base58Check (P2PKH, P2SH) and Bech32/Bech32m (SegWit
//! v0, Taproot and later versions). What differs between chains is data (`ChainParams`: version bytes, bech32 prefix),
//! so this is the core's; which owner an address stands for in an index is the module's.

use arcade_chain::hash::sha256d;
use arcade_chain::params::ChainParams;

const B58: &[u8; 58] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

pub fn base58_encode(data: &[u8]) -> String {
    let zeros = data.iter().take_while(|b| **b == 0).count();
    let mut digits: Vec<u8> = Vec::new(); // base 58, least significant first
    for &b in data {
        let mut carry = b as u32;
        for d in digits.iter_mut() {
            carry += (*d as u32) << 8;
            *d = (carry % 58) as u8;
            carry /= 58;
        }
        while carry > 0 {
            digits.push((carry % 58) as u8);
            carry /= 58;
        }
    }
    let mut s = "1".repeat(zeros);
    s.extend(digits.iter().rev().map(|d| B58[*d as usize] as char));
    s
}

pub fn base58_decode(s: &str) -> Option<Vec<u8>> {
    let zeros = s.bytes().take_while(|c| *c == b'1').count();
    let mut bytes: Vec<u8> = Vec::new(); // base 256, least significant first
    for c in s.bytes() {
        let mut carry = B58.iter().position(|x| *x == c)? as u32;
        for b in bytes.iter_mut() {
            carry += (*b as u32) * 58;
            *b = (carry & 0xff) as u8;
            carry >>= 8;
        }
        while carry > 0 {
            bytes.push((carry & 0xff) as u8);
            carry >>= 8;
        }
    }
    let mut out = vec![0u8; zeros];
    out.extend(bytes.iter().rev());
    Some(out)
}

pub fn base58check_encode(version: u8, payload: &[u8]) -> String {
    let mut v = vec![version];
    v.extend_from_slice(payload);
    let c = sha256d(&v);
    v.extend_from_slice(&c.0[..4]);
    base58_encode(&v)
}

/// (version, payload) if the checksum is right.
pub fn base58check_decode(s: &str) -> Option<(u8, Vec<u8>)> {
    let v = base58_decode(s)?;
    if v.len() < 5 {
        return None;
    }
    let (body, check) = v.split_at(v.len() - 4);
    if sha256d(body).0[..4] != *check {
        return None;
    }
    Some((body[0], body[1..].to_vec()))
}

// ---- Bech32 / Bech32m (BIP173, BIP350) ----

const CHARSET: &[u8; 32] = b"qpzry9x8gf2tvdw0s3jn54khce6mua7l";
const BECH32: u32 = 1;
const BECH32M: u32 = 0x2bc8_30a3;

fn polymod(values: &[u8]) -> u32 {
    const GEN: [u32; 5] = [0x3b6a_57b2, 0x2650_8e6d, 0x1ea1_19fa, 0x3d42_33dd, 0x2a14_62b3];
    let mut chk: u32 = 1;
    for v in values {
        let top = chk >> 25;
        chk = (chk & 0x1ff_ffff) << 5 ^ *v as u32;
        for (i, g) in GEN.iter().enumerate() {
            if (top >> i) & 1 == 1 {
                chk ^= g;
            }
        }
    }
    chk
}

fn hrp_expand(hrp: &str) -> Vec<u8> {
    let mut v: Vec<u8> = hrp.bytes().map(|b| b >> 5).collect();
    v.push(0);
    v.extend(hrp.bytes().map(|b| b & 31));
    v
}

fn convert_bits(data: &[u8], from: u32, to: u32, pad: bool) -> Option<Vec<u8>> {
    let (mut acc, mut bits) = (0u32, 0u32);
    let maxv = (1u32 << to) - 1;
    let mut out = Vec::new();
    for &d in data {
        if (d as u32) >> from != 0 {
            return None;
        }
        acc = (acc << from) | d as u32;
        bits += from;
        while bits >= to {
            bits -= to;
            out.push(((acc >> bits) & maxv) as u8);
        }
    }
    if pad {
        if bits > 0 {
            out.push(((acc << (to - bits)) & maxv) as u8);
        }
    } else if bits >= from || ((acc << (to - bits)) & maxv) != 0 {
        return None;
    }
    Some(out)
}

/// A SegWit address: (hrp, witness version, program); checks the checksum kind against the version (BIP350).
pub fn segwit_decode(s: &str) -> Option<(String, u8, Vec<u8>)> {
    if s.len() > 90 || (s.to_lowercase() != s && s.to_uppercase() != s) {
        return None;
    }
    let s = s.to_lowercase();
    let pos = s.rfind('1')?;
    let (hrp, data) = (&s[..pos], &s[pos + 1..]);
    if hrp.is_empty() || data.len() < 7 {
        return None;
    }
    let values: Vec<u8> = data.bytes().map(|c| CHARSET.iter().position(|x| *x == c).map(|p| p as u8)).collect::<Option<_>>()?;
    let mut chk = hrp_expand(hrp);
    chk.extend(&values);
    let kind = polymod(&chk);
    let (ver, rest) = values[..values.len() - 6].split_first()?;
    if *ver > 16 || (*ver == 0 && kind != BECH32) || (*ver > 0 && kind != BECH32M) {
        return None;
    }
    let prog = convert_bits(rest, 5, 8, false)?;
    if prog.len() < 2 || prog.len() > 40 || (*ver == 0 && prog.len() != 20 && prog.len() != 32) {
        return None;
    }
    Some((hrp.to_string(), *ver, prog))
}

pub fn segwit_encode(hrp: &str, ver: u8, prog: &[u8]) -> Option<String> {
    let mut data = vec![ver];
    data.extend(convert_bits(prog, 8, 5, true)?);
    let mut chk = hrp_expand(hrp);
    chk.extend(&data);
    chk.extend([0u8; 6]);
    let m = polymod(&chk) ^ if ver == 0 { BECH32 } else { BECH32M };
    let mut s = format!("{hrp}1");
    for d in data.iter().chain((0..6).map(|i| ((m >> (5 * (5 - i))) & 31) as u8).collect::<Vec<_>>().iter()) {
        s.push(CHARSET[*d as usize] as char);
    }
    Some(s)
}

// ---- for a chain ----

/// The output script an address of this chain pays to; None if it is not an address of this chain.
pub fn script_of(p: &ChainParams, a: &str) -> Option<Vec<u8>> {
    if let Some(hrp) = p.bech32_hrp {
        if let Some((h, ver, prog)) = segwit_decode(a) {
            if h != hrp {
                return None;
            }
            let mut s = vec![if ver == 0 { 0 } else { 0x50 + ver }, prog.len() as u8];
            s.extend(prog);
            return Some(s);
        }
    }
    let (v, pl) = base58check_decode(a)?;
    if pl.len() != 20 {
        return None;
    }
    if v == p.p2pkh_version {
        let mut s = vec![0x76, 0xa9, 20];
        s.extend(&pl);
        s.extend([0x88, 0xac]);
        Some(s)
    } else if v == p.p2sh_version {
        let mut s = vec![0xa9, 20];
        s.extend(&pl);
        s.push(0x87);
        Some(s)
    } else {
        None
    }
}

/// The address of an output script, if it has one: (kind as Core names it, address).
pub fn address_of(p: &ChainParams, s: &[u8]) -> Option<(&'static str, String)> {
    match s {
        [0x76, 0xa9, 20, .., 0x88, 0xac] if s.len() == 25 => Some(("pubkeyhash", base58check_encode(p.p2pkh_version, &s[3..23]))),
        [0xa9, 20, .., 0x87] if s.len() == 23 => Some(("scripthash", base58check_encode(p.p2sh_version, &s[2..22]))),
        [0x00, 20, ..] if s.len() == 22 => Some(("witness_v0_keyhash", segwit_encode(p.bech32_hrp?, 0, &s[2..])?)),
        [0x00, 32, ..] if s.len() == 34 => Some(("witness_v0_scripthash", segwit_encode(p.bech32_hrp?, 0, &s[2..])?)),
        [v @ 0x51..=0x60, n, ..] if s.len() == 2 + *n as usize && (2..=40).contains(n) => {
            let kind = if *v == 0x51 && *n == 32 { "witness_v1_taproot" } else { "witness_unknown" };
            Some((kind, segwit_encode(p.bech32_hrp?, v - 0x50, &s[2..])?))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    #[test]
    fn base58check_known_address() {
        // the address of Bitcoin's genesis coinbase key
        let (v, pl) = base58check_decode("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa").unwrap();
        assert_eq!(v, 0);
        assert_eq!(pl, hex("62e907b15cbf27d5425399ebf6f0fb50ebb88f18"));
        assert_eq!(base58check_encode(0, &pl), "1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNa");
        // one character changed: checksum fails
        assert!(base58check_decode("1A1zP1eP5QGefi2DMPTfTL5SLmv7DivfNb").is_none());
    }

    #[test]
    fn bech32_and_bech32m_vectors() {
        // BIP173
        let (h, v, p) = segwit_decode("BC1QW508D6QEJXTDG4Y5R3ZARVARY0C5XW7KV8F3T4").unwrap();
        assert_eq!((h.as_str(), v), ("bc", 0));
        assert_eq!(p, hex("751e76e8199196d454941c45d1b3a323f1433bd6"));
        assert_eq!(segwit_encode("bc", 0, &p).unwrap(), "bc1qw508d6qejxtdg4y5r3zarvary0c5xw7kv8f3t4");
        // BIP350 (Taproot, Bech32m)
        let (_, v, p) = segwit_decode("bc1p0xlxvlhemja6c4dqv22uapctqupfhlxm9h8z3k2e72q4k9hcz7vqzk5jj0").unwrap();
        assert_eq!(v, 1);
        assert_eq!(p, hex("79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798"));
        // v0 with a Bech32m checksum (or v1 with Bech32) is refused
        assert!(segwit_decode("bc1p0xlxvlhemja6c4dqv22uapctqupfhlxm9h8z3k2e72q4k9hcz7vqzk5jj1").is_none());
        assert!(segwit_decode("BC1QW508D6QEJXTDG4Y5R3ZARVARY0C5XW7KV8F3T5").is_none());
    }

    #[test]
    fn script_and_address_round_trip_for_a_chain() {
        let p = &arcade_chain::params::LITECOIN_TEST;
        let mut p2pkh = vec![0x76, 0xa9, 20];
        p2pkh.extend([7u8; 20]);
        p2pkh.extend([0x88, 0xac]);
        let mut wpkh = vec![0x00, 20];
        wpkh.extend([9u8; 20]);
        let mut tr = vec![0x51, 32];
        tr.extend([3u8; 32]);
        for s in [p2pkh, wpkh, tr] {
            let (_, a) = address_of(p, &s).unwrap();
            assert_eq!(script_of(p, &a).unwrap(), s, "{a}");
        }
        // an address of another chain is not this chain's
        let (_, a) = address_of(&arcade_chain::params::LITECOIN_MAIN, &[0x00, 20, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1]).unwrap();
        assert!(script_of(p, &a).is_none());
    }
}
