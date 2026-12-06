//! chain.rs (ord-metaprotocols 0.1.1), der Teil ohne Block-Dekodierung (chaind liefert die Bloecke schon gelesen; die
//! HogEx-Tx steht dort als normale Tx, die MWEB-Erweiterung ist abgetrennt). rust-bitcoin `Script::is_p2pkh/is_p2sh/
//! is_witness_program/is_op_return`, bech32 0.9.1 und bs58 sind durch gleichwertige Funktionen ersetzt (chaind_core::addr).

use crate::meta::{
    config::{Chain, ChainParams},
    error::{bail, ensure, Context, Result},
    types::{BlockRef, Owner},
};
use chaind_core::addr::{base58_decode, base58check_encode, segwit_decode, segwit_encode};

/// rust-bitcoin Script::is_p2pkh
pub fn is_p2pkh(b: &[u8]) -> bool {
    b.len() == 25 && b[0] == 0x76 && b[1] == 0xa9 && b[2] == 0x14 && b[23] == 0x88 && b[24] == 0xac
}

/// rust-bitcoin Script::is_p2sh
pub fn is_p2sh(b: &[u8]) -> bool {
    b.len() == 23 && b[0] == 0xa9 && b[1] == 0x14 && b[22] == 0x87
}

/// rust-bitcoin Script::is_witness_program: Versions-Opcode (OP_0 oder OP_1..OP_16), dann ein direkter Push von 2..40
/// Byte, der den Rest fuellt
pub fn is_witness_program(b: &[u8]) -> bool {
    let len = b.len();
    if !(4..=42).contains(&len) {
        return false;
    }
    let version_ok = b[0] == 0 || (0x51..=0x60).contains(&b[0]);
    let push = b[1];
    version_ok && (0x02..=0x28).contains(&push) && push as usize + 2 == len
}

/// rust-bitcoin Script::is_op_return
pub fn is_op_return(b: &[u8]) -> bool {
    b.first() == Some(&0x6a)
}

pub fn owner(script: &[u8], params: impl Into<ChainParams>) -> Owner {
    Owner {
        script: hex::encode(script),
        address: address(script, params),
    }
}

pub fn unspendable(script: &[u8]) -> bool {
    is_op_return(script) || script.len() > 10_000
}

pub fn transparent_boundary(script: &[u8]) -> bool {
    let bytes = script;
    bytes.len() == 34 && matches!(bytes[0], 0x58 | 0x59) && bytes[1] == 32
}

pub fn address(script: &[u8], params: impl Into<ChainParams>) -> Option<String> {
    let params = params.into();
    let bytes = script;
    let (pubkey_prefix, script_prefix) = params.address_prefixes();
    let (prefix, hash) = if is_p2pkh(script) {
        (pubkey_prefix, &bytes[3..23])
    } else if is_p2sh(script) {
        (script_prefix, &bytes[2..22])
    } else if is_witness_program(script)
        && !(params.chain == Chain::Litecoin && transparent_boundary(script))
    {
        let version = if bytes[0] == 0 { 0 } else { bytes[0] - 0x50 };
        let hrp = params.hrp()?;
        return segwit_encode(hrp, version, &bytes[2..]);
    } else {
        return None;
    };
    Some(base58check_encode(prefix, hash))
}

pub fn script_for_owner(value: &str, params: impl Into<ChainParams>) -> Result<String> {
    let params = params.into();
    if let Ok(bytes) = hex::decode(value) {
        ensure!(!bytes.is_empty(), "empty owner script");
        return Ok(hex::encode(bytes));
    }
    if let Some(bytes) = base58check(value) {
        ensure!(bytes.len() == 21, "invalid address length");
        let (pubkey_prefix, script_prefix) = params.address_prefixes();
        let legacy_prefix = if params.network == crate::meta::config::Network::Mainnet {
            5
        } else {
            196
        };
        let script = if bytes[0] == pubkey_prefix {
            [
                vec![0x76, 0xa9, 0x14],
                bytes[1..].to_vec(),
                vec![0x88, 0xac],
            ]
            .concat()
        } else if bytes[0] == script_prefix
            || (params.chain == Chain::Litecoin && bytes[0] == legacy_prefix)
        {
            [vec![0xa9, 0x14], bytes[1..].to_vec(), vec![0x87]].concat()
        } else {
            bail!("address belongs to another network");
        };
        return Ok(hex::encode(script));
    }
    let (hrp, version, program) = segwit_decode(value).context("invalid address or script hex")?;
    let expected_hrp = params
        .hrp()
        .context("selected chain has no witness addresses")?;
    ensure!(hrp == expected_hrp, "address belongs to another network");
    let mut script = vec![
        if version == 0 { 0 } else { 0x50 + version },
        program.len() as u8,
    ];
    script.extend(program);
    Ok(hex::encode(script))
}

/// bs58 decode().with_check(None): Version + Nutzlast (ohne die 4 Pruefbytes)
fn base58check(value: &str) -> Option<Vec<u8>> {
    let v = base58_decode(value)?;
    if v.len() < 4 {
        return None;
    }
    let (body, check) = v.split_at(v.len() - 4);
    (arcade_chain::hash::sha256d(body).0[..4] == *check).then(|| body.to_vec())
}

pub fn block_ref(height: u32, block: &arcade_chain::Block) -> BlockRef {
    BlockRef {
        height,
        hash: block.id.to_hex(),
        previous_hash: block.header.prev.to_hex(),
        timestamp: block.header.time,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::meta::config::Network;
    #[test]
    fn litecoin_address_roundtrip() {
        for script in [
            "76a914111111111111111111111111111111111111111188ac",
            "a914111111111111111111111111111111111111111187",
            "00141111111111111111111111111111111111111111",
            "51201111111111111111111111111111111111111111111111111111111111111111",
        ] {
            let script_buf = hex::decode(script).unwrap();
            for network in [Network::Mainnet, Network::Testnet, Network::Regtest] {
                let addr = address(&script_buf, network).unwrap();
                assert_eq!(script_for_owner(&addr, network).unwrap(), script);
            }
        }
    }
}
