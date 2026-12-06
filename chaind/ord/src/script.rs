//! Skript- und Witness-Zerlegung genau wie rust-bitcoin 0.32.102 (das Crate, das ord-litecoin 0.29.1 festnagelt;
//! Quelle /state/research/src/bitcoin-0.32.102): `Script::instructions()` (nicht-minimale Pushes erlaubt) und das
//! veraltete `Witness::tapscript()`, das ord fuer die Umschlaege nimmt (`unversioned_leaf_script_from_witness`).

/// `Instruction` (blockdata/script/instruction.rs)
#[derive(Debug, PartialEq, Eq, Copy, Clone)]
pub enum Instruction<'a> {
  PushBytes(&'a [u8]),
  Op(u8),
}

/// `script::Error`, soweit `instructions()` es erzeugen kann
#[derive(Debug, PartialEq, Eq, Copy, Clone)]
pub enum Error {
  EarlyEndOfScript,
  NumericOverflow,
}

pub const OP_0: u8 = 0x00;
pub const OP_FALSE: u8 = 0x00;
pub const OP_PUSHDATA1: u8 = 0x4c;
pub const OP_PUSHDATA2: u8 = 0x4d;
pub const OP_PUSHDATA4: u8 = 0x4e;
pub const OP_PUSHNUM_NEG1: u8 = 0x4f;
pub const OP_PUSHNUM_1: u8 = 0x51;
pub const OP_PUSHNUM_16: u8 = 0x60;
pub const OP_IF: u8 = 0x63;
pub const OP_ENDIF: u8 = 0x68;
pub const OP_RETURN: u8 = 0x6a;
pub const OP_CHECKSIG: u8 = 0xac;

/// `Instructions` mit `enforce_minimal: false`
#[derive(Debug, Clone)]
pub struct Instructions<'a> {
  data: &'a [u8],
}

pub fn instructions(script: &[u8]) -> Instructions<'_> {
  Instructions { data: script }
}

impl<'a> Instructions<'a> {
  /// `kill`: der Rest ist verbraucht (rust-bitcoin `self.data.nth(len.max(1) - 1)`)
  fn kill(&mut self) {
    self.data = &self.data[self.data.len()..];
  }

  fn take_slice_or_kill(&mut self, len: u32) -> Result<&'a [u8], Error> {
    let len = len as usize;
    if self.data.len() >= len {
      let (slice, rest) = self.data.split_at(len);
      self.data = rest;
      Ok(slice)
    } else {
      self.kill();
      Err(Error::EarlyEndOfScript)
    }
  }

  /// `next_push_data_len`: `read_uint_iter` liest `len` Bytes little-endian; zu kurz -> EarlyEndOfScript (kill)
  fn next_push_data_len(&mut self, len: usize) -> Option<Result<Instruction<'a>, Error>> {
    if self.data.len() < len {
      self.kill();
      return Some(Err(Error::EarlyEndOfScript));
    }
    let mut n: u64 = 0;
    for (i, b) in self.data[..len].iter().enumerate() {
      n |= u64::from(*b) << (8 * i);
    }
    self.data = &self.data[len..];
    // `n.try_into::<u32>()`: bei hoechstens 4 Bytes immer passend
    let result = u32::try_from(n).map_err(|_| Error::NumericOverflow).and_then(|n| self.take_slice_or_kill(n)).map(Instruction::PushBytes);
    Some(result)
  }
}

impl<'a> Iterator for Instructions<'a> {
  type Item = Result<Instruction<'a>, Error>;

  fn next(&mut self) -> Option<Result<Instruction<'a>, Error>> {
    let (&byte, rest) = self.data.split_first()?;
    self.data = rest;
    match byte {
      // Class::PushBytes(n) fuer 0x00..=0x4b (Legacy-Kontext)
      0x00..=0x4b => {
        let n = u32::from(byte);
        if self.data.is_empty() && n == 0 {
          return Some(Ok(Instruction::PushBytes(&[])));
        }
        Some(self.take_slice_or_kill(n).map(Instruction::PushBytes))
      }
      OP_PUSHDATA1 => self.next_push_data_len(1),
      OP_PUSHDATA2 => self.next_push_data_len(2),
      OP_PUSHDATA4 => self.next_push_data_len(4),
      _ => Some(Ok(Instruction::Op(byte))),
    }
  }
}

/// `Witness::tapscript()` (P2TrSpend::from_witness): 0 Elemente -> None; 1 -> None (Key-Spend); 2 und das letzte
/// beginnt mit 0x50 -> None (Key-Spend mit Annex); ab 3 und das letzte beginnt mit 0x50 -> das drittletzte; sonst das
/// vorletzte. Ob der Ausgang wirklich P2TR ist, wird NICHT geprueft (wie in ord).
pub fn tapscript(witness: &[Vec<u8>]) -> Option<&[u8]> {
  const TAPROOT_ANNEX_PREFIX: u8 = 0x50;
  let annex = |w: &[Vec<u8>]| w.last().is_some_and(|l| l.first() == Some(&TAPROOT_ANNEX_PREFIX));
  match witness.len() {
    0 | 1 => None,
    2 if annex(witness) => None,
    n if n >= 3 && annex(witness) => Some(&witness[n - 3]),
    n => Some(&witness[n - 2]),
  }
}

/// rust-bitcoin `script::Builder` (push_opcode / push_slice mit kleinster Push-Form), fuer Tests und Payloads
#[derive(Default, Clone, Debug)]
pub struct Builder(pub Vec<u8>);

impl Builder {
  pub fn new() -> Self {
    Self(Vec::new())
  }

  pub fn push_opcode(mut self, op: u8) -> Self {
    self.0.push(op);
    self
  }

  /// `push_slice_no_opt`
  pub fn push_slice(mut self, data: impl AsRef<[u8]>) -> Self {
    let data = data.as_ref();
    let n = data.len() as u64;
    if n < u64::from(OP_PUSHDATA1) {
      self.0.push(n as u8);
    } else if n < 0x100 {
      self.0.push(OP_PUSHDATA1);
      self.0.push(n as u8);
    } else if n < 0x10000 {
      self.0.push(OP_PUSHDATA2);
      self.0.push((n % 0x100) as u8);
      self.0.push((n / 0x100) as u8);
    } else {
      self.0.push(OP_PUSHDATA4);
      self.0.extend_from_slice(&(n as u32).to_le_bytes());
    }
    self.0.extend_from_slice(data);
    self
  }

  pub fn into_script(self) -> ScriptBuf {
    ScriptBuf(self.0)
  }

  pub fn into_bytes(self) -> Vec<u8> {
    self.0
  }
}

/// `ScriptBuf` (nur was Tests und Payloads brauchen)
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct ScriptBuf(pub Vec<u8>);

impl ScriptBuf {
  pub fn new() -> Self {
    Self(Vec::new())
  }
  pub fn from_bytes(bytes: Vec<u8>) -> Self {
    Self(bytes)
  }
  pub fn into_bytes(self) -> Vec<u8> {
    self.0
  }
  pub fn len(&self) -> usize {
    self.0.len()
  }
  pub fn is_empty(&self) -> bool {
    self.0.is_empty()
  }
  pub fn as_bytes(&self) -> &[u8] {
    &self.0
  }
  pub fn instructions(&self) -> Instructions<'_> {
    instructions(&self.0)
  }
}

impl AsRef<[u8]> for ScriptBuf {
  fn as_ref(&self) -> &[u8] {
    &self.0
  }
}

/// rust-bitcoin `Witness` als Liste von Elementen
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub struct Witness(pub Vec<Vec<u8>>);

impl Witness {
  pub fn new() -> Self {
    Self(Vec::new())
  }
  pub fn from_slice<T: AsRef<[u8]>>(slice: &[T]) -> Self {
    Self(slice.iter().map(|x| x.as_ref().to_vec()).collect())
  }
  pub fn push(&mut self, element: impl AsRef<[u8]>) {
    self.0.push(element.as_ref().to_vec());
  }
  pub fn as_slice(&self) -> &[Vec<u8>] {
    &self.0
  }
}

/// die Opcodes, die ord und seine Tests nennen (rust-bitcoin `opcodes::all`)
pub mod opcodes {
  pub const OP_FALSE: u8 = 0x00;
  pub const OP_0: u8 = 0x00;
  pub const OP_PUSHNUM_NEG1: u8 = 0x4f;
  pub const OP_PUSHNUM_1: u8 = 0x51;
  pub const OP_PUSHNUM_2: u8 = 0x52;
  pub const OP_PUSHNUM_3: u8 = 0x53;
  pub const OP_PUSHNUM_4: u8 = 0x54;
  pub const OP_PUSHNUM_5: u8 = 0x55;
  pub const OP_PUSHNUM_6: u8 = 0x56;
  pub const OP_PUSHNUM_7: u8 = 0x57;
  pub const OP_PUSHNUM_8: u8 = 0x58;
  pub const OP_PUSHNUM_9: u8 = 0x59;
  pub const OP_PUSHNUM_10: u8 = 0x5a;
  pub const OP_PUSHNUM_11: u8 = 0x5b;
  pub const OP_PUSHNUM_12: u8 = 0x5c;
  pub const OP_PUSHNUM_13: u8 = 0x5d;
  pub const OP_PUSHNUM_14: u8 = 0x5e;
  pub const OP_PUSHNUM_15: u8 = 0x5f;
  pub const OP_PUSHNUM_16: u8 = 0x60;
  pub const OP_IF: u8 = 0x63;
  pub const OP_ENDIF: u8 = 0x68;
  pub const OP_RETURN: u8 = 0x6a;
  pub const OP_AND: u8 = 0x84;
  pub const OP_CHECKSIG: u8 = 0xac;
}
#[cfg(test)]
mod tests {
  use super::*;

  fn all(s: &[u8]) -> Vec<Result<Instruction<'_>, Error>> {
    instructions(s).collect()
  }

  #[test]
  fn pushes_and_ops() {
    assert_eq!(all(&[0x00]), vec![Ok(Instruction::PushBytes(&[]))]);
    assert_eq!(all(&[0x02, 1, 2, OP_IF]), vec![Ok(Instruction::PushBytes(&[1, 2])), Ok(Instruction::Op(OP_IF))]);
    // nicht-minimal ist erlaubt
    assert_eq!(all(&[OP_PUSHDATA1, 1, 7]), vec![Ok(Instruction::PushBytes(&[7]))]);
    assert_eq!(all(&[OP_PUSHDATA2, 1, 0, 7]), vec![Ok(Instruction::PushBytes(&[7]))]);
    assert_eq!(all(&[OP_PUSHDATA4, 1, 0, 0, 0, 7]), vec![Ok(Instruction::PushBytes(&[7]))]);
    assert_eq!(all(&[OP_PUSHNUM_1]), vec![Ok(Instruction::Op(OP_PUSHNUM_1))]);
  }

  #[test]
  fn early_end_kills_the_rest() {
    assert_eq!(all(&[0x03, 1, 2]), vec![Err(Error::EarlyEndOfScript)]);
    assert_eq!(all(&[OP_PUSHDATA2, 1]), vec![Err(Error::EarlyEndOfScript)]);
    assert_eq!(all(&[OP_IF, OP_PUSHDATA1]), vec![Ok(Instruction::Op(OP_IF)), Err(Error::EarlyEndOfScript)]);
  }

  #[test]
  fn tapscript_like_rust_bitcoin() {
    let s = vec![1u8, 2];
    assert_eq!(tapscript(&[]), None);
    assert_eq!(tapscript(&[s.clone()]), None);
    assert_eq!(tapscript(&[s.clone(), vec![0x50]]), None);
    assert_eq!(tapscript(&[s.clone(), vec![]]), Some(&s[..]));
    assert_eq!(tapscript(&[s.clone(), vec![0xc0]]), Some(&s[..]));
    assert_eq!(tapscript(&[s.clone(), vec![0xc0], vec![0x50, 9]]), Some(&s[..]));
    assert_eq!(tapscript(&[vec![9], s.clone(), vec![0xc0]]), Some(&s[..]));
  }

  #[test]
  fn builder_push_forms() {
    assert_eq!(Builder::new().push_slice(&[]).into_bytes(), vec![0]);
    assert_eq!(Builder::new().push_slice(&[5; 75]).into_bytes()[0], 75);
    assert_eq!(&Builder::new().push_slice(&[5; 76]).into_bytes()[..2], &[OP_PUSHDATA1, 76]);
    assert_eq!(&Builder::new().push_slice(&[5; 520]).into_bytes()[..3], &[OP_PUSHDATA2, 8, 2]);
  }
}

impl From<Vec<u8>> for ScriptBuf {
  fn from(v: Vec<u8>) -> Self {
    Self(v)
  }
}

impl ScriptBuf {
  /// ScriptBuf::new_p2a (Pay-to-Anchor: OP_1 <0x4e73>)
  pub fn new_p2a() -> Self {
    Self(vec![OP_PUSHNUM_1, 0x02, 0x4e, 0x73])
  }
}
