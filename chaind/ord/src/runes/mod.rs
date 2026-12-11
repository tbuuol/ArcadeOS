//! Runes (Schritt 5a): die Runen-Typen und der Runestone-Decoder aus ord-litecoin 0.29.1 `crates/ordinals`
//! (rune, rune_id, spaced_rune, edict, etching, terms, flaw, cenotaph, artifact, pile, runestone mit tag/flag/message),
//! Zeile fuer Zeile mit ihren Tests. serde entfaellt (Rune, RuneId, SpacedRune sind dort SerializeDisplay =
//! JSON-Text ihrer Anzeige; das machen die JSON-Methoden von Hand).
//!
//! rust-bitcoin-Ersatz: die Transaktion hier hat nur, was der Decoder liest (die Ausgaenge und ihre Skripte) plus die
//! Felder, mit denen ord's Tests sie bauen (input, lock_time, version); `Transaction::from_tx` macht sie aus einer
//! chaind-Transaktion. `Network` steht fuer ord-litecoin's Netze (Bitcoin = Litecoin mainnet, first_rune_height
//! 2,675,600), SUBSIDY_HALVING_INTERVAL = 840,000 (der gepatchte rust-bitcoin von ord-litecoin).

use crate::script::{self, Instruction, ScriptBuf};
use crate::varint;
use crate::Height;
use std::collections::{HashMap, VecDeque};
use std::fmt::{self, Display, Formatter};
use std::num::ParseIntError;
use std::str::FromStr;

pub use crate::sat::SUBSIDY_HALVING_INTERVAL;

pub use {
  artifact::Artifact, cenotaph::Cenotaph, edict::Edict, etching::Etching, flaw::Flaw, pile::Pile, rune::Rune,
  rune_id::RuneId, runestone::Runestone, spaced_rune::SpacedRune, terms::Terms,
};

mod artifact;
mod cenotaph;
mod edict;
mod etching;
mod flaw;
mod pile;
pub mod rune;
mod rune_id;
mod runestone;
pub mod spaced_rune;
mod terms;

fn default<T: Default>() -> T {
  Default::default()
}

/// bitcoin::Network, soweit ord's Runen-Regeln es unterscheiden
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Network {
  /// ord-litecoin: Litecoin mainnet
  Bitcoin,
  Testnet,
  Testnet4,
  Signet,
  Regtest,
}

impl Network {
  /// Bloecke zwischen zwei Halbierungen dieses Netzes, fuer die Freischaltung der Runen-Namen: Testnet4 ist bei uns
  /// Bitcoin testnet4 (ord: rust-bitcoin 210.000, Nutzer 2026-12-11), die anderen sind ord-litecoin's (840.000)
  pub fn halving(self) -> u32 {
    match self {
      Network::Testnet4 => 210_000,
      _ => SUBSIDY_HALVING_INTERVAL,
    }
  }
}

/// Opcodes wie rust-bitcoin `opcodes::all` (als Byte)
pub mod opcodes {
  pub type Opcode = u8;

  /// `Opcode::to_u8`
  pub trait ToU8 {
    fn to_u8(self) -> u8;
  }

  impl ToU8 for u8 {
    fn to_u8(self) -> u8 {
      self
    }
  }

  pub mod all {
    pub const OP_PUSHBYTES_0: u8 = 0x00;
    pub const OP_PUSHBYTES_4: u8 = 0x04;
    pub const OP_PUSHBYTES_9: u8 = 0x09;
    pub const OP_PUSHDATA4: u8 = 0x4e;
    pub const OP_PUSHNUM_1: u8 = 0x51;
    pub const OP_PUSHNUM_13: u8 = 0x5d;
    pub const OP_RETURN: u8 = 0x6a;
    pub const OP_VERIFY: u8 = 0x69;
  }
}

pub use opcodes::ToU8;

/// bitcoin::Amount (Satoshi)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Amount(u64);

impl Amount {
  pub const fn from_sat(sat: u64) -> Self {
    Self(sat)
  }
  pub fn to_sat(self) -> u64 {
    self.0
  }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TxOut {
  pub script_pubkey: ScriptBuf,
  pub value: Amount,
}

/// bitcoin::OutPoint (txid intern)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OutPoint {
  pub txid: [u8; 32],
  pub vout: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Sequence(pub u32);

impl Sequence {
  pub const MAX: Self = Self(u32::MAX);
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TxIn {
  pub previous_output: OutPoint,
  pub script_sig: ScriptBuf,
  pub sequence: Sequence,
  pub witness: script::Witness,
}

/// absolute::LockTime
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LockTime(pub u32);

impl LockTime {
  pub const ZERO: Self = Self(0);
}

/// transaction::Version
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Version(pub i32);

/// bitcoin::Transaction (was der Decoder und ord's Tests brauchen)
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Transaction {
  pub input: Vec<TxIn>,
  pub output: Vec<TxOut>,
  pub lock_time: LockTime,
  pub version: Version,
}

impl Transaction {
  /// Aus einer chaind-Transaktion
  pub fn from_tx(tx: &arcade_chain::Tx) -> Self {
    Self {
      input: tx
        .inputs
        .iter()
        .map(|i| TxIn {
          previous_output: OutPoint { txid: i.prevout.txid.0, vout: i.prevout.vout },
          script_sig: ScriptBuf(i.script_sig.clone()),
          sequence: Sequence(i.sequence),
          witness: script::Witness(i.witness.clone()),
        })
        .collect(),
      output: tx
        .outputs
        .iter()
        .map(|o| TxOut { script_pubkey: ScriptBuf(o.script_pubkey.clone()), value: Amount(o.value) })
        .collect(),
      lock_time: LockTime(tx.lock_time),
      version: Version(tx.version),
    }
  }
}

impl OutPoint {
  pub fn null() -> Self {
    Self { txid: [0; 32], vout: u32::MAX }
  }
}

impl Sequence {
  pub const ENABLE_RBF_NO_LOCKTIME: Self = Self(0xFFFF_FFFD);
}
