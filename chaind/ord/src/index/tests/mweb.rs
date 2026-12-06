//! ord-litecoin src/core_compat.rs (decode_block mit MWEB): derselbe Block aus tests/data, zerlegt von chaind's
//! Block::parse_with. Erwartet wie dort: 3 transparente Transaktionen, die HogEx (Tx 2) mit txid e07612bb...; ein
//! abgeschnittener Block wird abgelehnt.
use arcade_chain::params::LITECOIN_MAIN;
use arcade_chain::Block;

fn raw(hex: &str) -> Vec<u8> {
  (0..hex.len() / 2).map(|i| u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).unwrap()).collect()
}

#[test]
fn mweb_block_parses_like_ord_litecoin() {
  let b = Block::parse_with(&raw(include_str!("data/litecoin-mweb-block.hex").trim()), &LITECOIN_MAIN.format).unwrap();
  assert_eq!(b.id.to_hex(), "1c2cd34bc199c7061cb9bb975f8a15ad8b4696def85c958cd9e6e2ce36d594de");
  assert_eq!(b.txs.len(), 3);
  assert_eq!(b.txs[2].txid.to_hex(), "e07612bbecf4ea5ec7e2c94965cdec8a79abd4684089d32d3462596fc3023652");
  assert!(b.txs[2].hogex && !b.txs[0].hogex && !b.txs[1].hogex);
  assert_eq!(b.header.merkle_root, b.computed_merkle_root());
}

#[test]
fn truncated_mweb_block_is_rejected() {
  assert!(Block::parse_with(&raw(&include_str!("data/litecoin-mweb-block.hex")[..150]), &LITECOIN_MAIN.format).is_err());
}
