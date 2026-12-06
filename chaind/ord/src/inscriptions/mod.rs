//! `src/inscriptions` von ord-litecoin 0.29.1: Umschlag (envelope.rs), Felder (tag.rs), Inscription, InscriptionId.

pub mod envelope;
pub mod inscription;
pub mod inscription_id;
pub mod media;
pub mod tag;

pub use {envelope::*, inscription::Inscription, inscription_id::InscriptionId, tag::Tag};

/// `BROTLI` (src/lib.rs)
pub const BROTLI: &str = "br";
/// `MAX_SCRIPT_ELEMENT_SIZE`
pub const MAX_SCRIPT_ELEMENT_SIZE: usize = 520;

#[cfg(test)]
pub mod test_support {
  //! Gegenstuecke zu ord `src/test.rs`
  use super::inscription_id::{InscriptionId, Txid};
  use super::*;
  use crate::script::{Builder, OP_ENDIF, OP_FALSE, OP_IF};

  pub fn txid(n: u32) -> Txid {
    let hex = format!("{n:x}");
    if hex.is_empty() || hex.len() > 1 {
      panic!();
    }
    inscription_id::txid_from_hex(&hex.repeat(64)).unwrap()
  }

  pub fn inscription_id(n: u32) -> InscriptionId {
    let hex = format!("{n:x}");
    if hex.is_empty() || hex.len() > 1 {
      panic!();
    }
    format!("{}i{n}", hex.repeat(64)).parse().unwrap()
  }

  pub fn inscription(content_type: &str, body: impl AsRef<[u8]>) -> Inscription {
    Inscription { content_type: Some(content_type.into()), body: Some(body.as_ref().into()), ..Default::default() }
  }

  /// `envelope(payload)`: OP_FALSE OP_IF <pushes> OP_ENDIF als Leaf-Skript, Witness [Skript, leerer Kontrollblock]
  pub fn envelope(payload: &[&[u8]]) -> crate::script::Witness {
    let mut builder = Builder::new().push_opcode(OP_FALSE).push_opcode(OP_IF);
    for data in payload {
      builder = builder.push_slice(data);
    }
    crate::script::Witness::from_slice(&[builder.push_opcode(OP_ENDIF).into_bytes(), Vec::new()])
  }
}
