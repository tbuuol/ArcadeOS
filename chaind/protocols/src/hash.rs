//! SHA-256 helpers (spec 7): event hashes, ledger hashes and the framed state stream.

use crate::addr::hex;
use crate::json::canonical;
use serde_json::Value;
use sha2::{Digest, Sha256};

pub fn sha256(b: &[u8]) -> [u8; 32] {
  Sha256::digest(b).into()
}

/// SHA-256 of rows joined with "|" (no separator at the end), as lowercase hex
pub fn rows_hash(rows: &[String]) -> String {
  let mut h = Sha256::new();
  for (i, r) in rows.iter().enumerate() {
    if i > 0 {
      h.update(b"|");
    }
    h.update(r.as_bytes());
  }
  hex(&h.finalize())
}

/// BRC-20 on Bitcoin (OPI brc20_database.rs): every row followed by "|", then all trailing "|" trimmed
pub fn rows_hash_trimmed(rows: &[String]) -> String {
  let mut s = String::new();
  for r in rows {
    s.push_str(r);
    s.push('|');
  }
  hex(&sha256(s.trim_end_matches('|').as_bytes()))
}

/// Cumulative event hash: SHA-256 of the text previous cumulative hex + this block's hex
pub fn cumulative(prev: &str, block: &str) -> String {
  hex(&sha256(format!("{prev}{block}").as_bytes()))
}

/// The framed stream of a logical state hash (spec 7.3)
pub struct StateStream {
  h: Sha256,
  records: u64,
}

impl StateStream {
  /// Starts with the magic and the "context" frame
  pub fn new(context: &Value) -> Result<StateStream, String> {
    let mut s = StateStream { h: Sha256::new(), records: 0 };
    s.h.update(b"ord-metaprotocol/state/v1\0");
    s.frame("context", context)?;
    s.records = 0;
    Ok(s)
  }

  fn frame(&mut self, key: &str, v: &Value) -> Result<(), String> {
    let mut enc = Vec::new();
    canonical(v, &mut enc)?;
    let mut f = vec![1u8];
    f.extend((key.len() as u64).to_le_bytes());
    f.extend(key.as_bytes());
    f.extend((enc.len() as u64).to_le_bytes());
    f.extend(enc);
    self.h.update(&f);
    self.records += 1;
    Ok(())
  }

  pub fn record(&mut self, key: &str, v: &Value) -> Result<(), String> {
    self.frame(key, v)
  }

  pub fn records(&self) -> u64 {
    self.records
  }

  pub fn finish(mut self) -> String {
    self.h.update([255u8]);
    self.h.update(self.records.to_le_bytes());
    hex(&self.h.finalize())
  }
}

/// SHA-256 of the canonical encoding of a value (no framing)
pub fn canonical_hash(v: &Value) -> Result<String, String> {
  let mut enc = Vec::new();
  canonical(v, &mut enc)?;
  Ok(hex(&sha256(&enc)))
}

/// Compare as sequences of UTF-16 code units (spec 7.2)
pub fn utf16_cmp(a: &str, b: &str) -> std::cmp::Ordering {
  a.encode_utf16().cmp(b.encode_utf16())
}

#[cfg(test)]
mod tests {
  use super::*;
  use serde_json::json;

  const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

  fn rows(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
  }

  #[test]
  fn h1_h2_h3_event_vectors() {
    assert_eq!(rows_hash(&[]), EMPTY);
    assert_eq!(cumulative(EMPTY, EMPTY), "3b7546ed79e3e5a7907381b093c5a182cbf364c5dd0443dfa956c8cca271cc33");
    let t = rows_hash(&rows(&[
      "deploy-inscribe;00i0;0014abcd;test;TEST;100.00;2;100.00;false",
      "mint-inscribe;01i0;0014abcd;test;tEsT;0.01;",
      "transfer-inscribe;02i0;0014abcd;test;TEST;0.01",
      "transfer-transfer;02i0;0014abcd;;test;TEST;0.01",
    ]));
    assert_eq!(t, "073eaba3bc535b06d3ed5094c49a15482eaf527f15f9e19d5cc6e0229a506c77");
    assert_eq!(cumulative(&t, &t), "23cb16a8d27e957ff7bf9ea3698c41efa67049ad1dc3b36bc53c79801b8aabdb");
    assert_eq!(
      rows_hash(&rows(&["register;00i0;alice.btc;btc", "ns_register;01i0;demo"])),
      "0e8e37d28002da09897d7136135d9f653f3267e29ec3ece56efc229f22ed453a"
    );
    assert_eq!(
      rows_hash(&rows(&["inscribe;00i0;0", "inscribe;01i0;10"])),
      "34fb28184ea407e4f90222f98f069574915487380ce883b7341d8701f519506d"
    );
    assert_eq!(
      rows_hash(&rows(&["register;00i0;名.btc;btc", "register;01i0;a|b.btc;btc"])),
      "8b529612c2684e7ee73a1ed657ace2a5449fabf359913e1ecad69e798145c653"
    );
  }

  #[test]
  fn h3_ledger_vector() {
    assert_eq!(
      rows_hash(&rows(&["0014abcd;test;10000000000000000;0", "0014ffff;test;1000000000000000000;1000000000000000000"])),
      "78013e09aa5ad1ed5cd3873d503f034d27bdbd96542c6c5e9d9bef49a38369df"
    );
  }

  #[test]
  fn h3_state_golden_vector() {
    let mut s = StateStream::new(&json!({"chain":"litecoin","network":"regtest","start_height":0,"id":"fixture",
      "schema":"fixture-v1","parameters":{"tag":"x"}}))
    .unwrap();
    s.record("a", &json!({"amount":"340282366920938463463374607431768211455","id":"00i0"})).unwrap();
    s.record("b", &json!([null, true, false, 0, -1, "é"])).unwrap();
    assert_eq!(s.finish(), "d9d40deed782f4b0b76059e2c1e1d28d7dfc29c798f44f1499f82b8ba8e7f590");
  }

  #[test]
  fn h4_utf16_order() {
    assert_eq!(utf16_cmp("\u{10000}", "\u{e000}"), std::cmp::Ordering::Less);
    assert_eq!("\u{10000}".cmp("\u{e000}"), std::cmp::Ordering::Greater);
  }
}
