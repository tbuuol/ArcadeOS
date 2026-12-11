//! Die Eintraege des Index (ord src/index/entry.rs: InscriptionEntry, SatPoint, OutPoint) und die Schluessel der Tabelle
//! `ord` (Datenmodell: /state/log/ordinals-plan-2026-12-06.md, "Schritt 2: Datenmodell"). ord speichert sie als
//! redb-Tupel; hier ein eigenes festes Byte-Format mit denselben Feldern.

use crate::inscriptions::inscription_id::Txid;
use crate::inscriptions::InscriptionId;
use crate::Sat;

/// Ein Ausgang (bitcoin::OutPoint): txid in interner Reihenfolge
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OutPoint {
  pub txid: Txid,
  pub vout: u32,
}

impl OutPoint {
  /// OutPoint::null(): txid 0, vout u32::MAX (Coinbase-Eingang; ord legt verlorene Inscriptions hierhin)
  pub fn null() -> Self {
    Self { txid: [0; 32], vout: u32::MAX }
  }

  pub fn is_null(&self) -> bool {
    *self == Self::null()
  }

  pub fn store(&self) -> [u8; 36] {
    let mut v = [0; 36];
    v[..32].copy_from_slice(&self.txid);
    v[32..].copy_from_slice(&self.vout.to_be_bytes());
    v
  }

  pub fn load(v: &[u8]) -> Option<Self> {
    Some(Self { txid: v.get(..32)?.try_into().ok()?, vout: u32::from_be_bytes(v.get(32..36)?.try_into().ok()?) })
  }
}

/// ord lib.rs unbound_outpoint(): txid 0, vout 0
pub fn unbound_outpoint() -> OutPoint {
  OutPoint { txid: [0; 32], vout: 0 }
}

/// Index::is_special_outpoint
pub fn is_special_outpoint(outpoint: OutPoint) -> bool {
  outpoint == OutPoint::null() || outpoint == unbound_outpoint()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SatPoint {
  pub outpoint: OutPoint,
  pub offset: u64,
}

impl SatPoint {
  pub fn store(&self) -> [u8; 44] {
    let mut v = [0; 44];
    v[..36].copy_from_slice(&self.outpoint.store());
    v[36..].copy_from_slice(&self.offset.to_be_bytes());
    v
  }

  pub fn load(v: &[u8]) -> Option<Self> {
    Some(Self { outpoint: OutPoint::load(v)?, offset: u64::from_be_bytes(v.get(36..44)?.try_into().ok()?) })
  }
}

/// Eine Bewegung einer Inscription im Bewegungs-Protokoll (Nutzer 2026-12-07 "alle Bewegungen"): daraus leiten
/// LTC-20, Names und Maps alles ab (Genesis-Empfaenger, erste Bewegung, Verlauf), ohne die Eingangs-Muenzen.
/// `pos`: die Tx, in der es geschah (Position im Block; eine Landung in der Coinbase: 0); `vout`/`offset`: wo sie
/// landete. Besondere Ausgaenge: `VOUT_NULL` (an den Miner verloren), `VOUT_UNBOUND`; bei `MoveKind::Fee` ist sie
/// noch nirgends gelandet (die Landung folgt mit der Coinbase desselben Blocks).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Move {
  pub seq: u32,
  pub pos: u32,
  pub kind: MoveKind,
  pub vout: u32,
  pub offset: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MoveKind {
  /// Die Inscription entsteht und landet hier
  Created = 0,
  /// Eine bestehende Inscription wandert hierher
  Moved = 1,
  /// Die Tx gibt sie als Gebuehr aus
  Fee = 2,
}

pub const VOUT_NULL: u32 = u32::MAX;
pub const VOUT_UNBOUND: u32 = u32::MAX - 1;

impl Move {
  pub fn store(&self) -> [u8; 21] {
    let mut v = [0; 21];
    v[..4].copy_from_slice(&self.seq.to_be_bytes());
    v[4..8].copy_from_slice(&self.pos.to_be_bytes());
    v[8] = self.kind as u8;
    v[9..13].copy_from_slice(&self.vout.to_be_bytes());
    v[13..].copy_from_slice(&self.offset.to_be_bytes());
    v
  }

  pub fn load(v: &[u8]) -> Option<Move> {
    if v.len() != 21 {
      return None;
    }
    let kind = match v[8] {
      0 => MoveKind::Created,
      1 => MoveKind::Moved,
      2 => MoveKind::Fee,
      _ => return None,
    };
    Some(Move {
      seq: u32::from_be_bytes(v[..4].try_into().ok()?),
      pos: u32::from_be_bytes(v[4..8].try_into().ok()?),
      kind,
      vout: u32::from_be_bytes(v[9..13].try_into().ok()?),
      offset: u64::from_be_bytes(v[13..].try_into().ok()?),
    })
  }
}

/// Wo ein Sat liegt, als Verweis (Nutzer 2026-12-07, "pointers only"): Hoehe u32, Tx-Position u32, Ausgang u32,
/// Versatz u64 (20 Byte, BE) statt txid + Ausgang + Versatz (44 Byte); die txid steht im Rohblock. Der null- und der
/// unbound-Ausgang (keine Tx): Hoehe u32::MAX, Position 0 (null) bzw. 1 (unbound).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Loc {
  At { height: u32, pos: u32, vout: u32, offset: u64 },
  Special(SatPoint),
}

impl Loc {
  /// `at`: Hoehe und Position der Tx, deren Ausgang der SatPoint nennt (fuer null/unbound egal)
  pub fn of(at: (u32, u32), satpoint: SatPoint) -> Loc {
    if is_special_outpoint(satpoint.outpoint) {
      Loc::Special(satpoint)
    } else {
      Loc::At { height: at.0, pos: at.1, vout: satpoint.outpoint.vout, offset: satpoint.offset }
    }
  }

  pub fn store(&self) -> [u8; 20] {
    let (height, pos, vout, offset) = match *self {
      Loc::At { height, pos, vout, offset } => (height, pos, vout, offset),
      Loc::Special(s) => (u32::MAX, u32::from(s.outpoint != OutPoint::null()), 0, s.offset),
    };
    let mut v = [0; 20];
    v[..4].copy_from_slice(&height.to_be_bytes());
    v[4..8].copy_from_slice(&pos.to_be_bytes());
    v[8..12].copy_from_slice(&vout.to_be_bytes());
    v[12..].copy_from_slice(&offset.to_be_bytes());
    v
  }

  pub fn load(v: &[u8]) -> Option<Loc> {
    if v.len() != 20 {
      return None;
    }
    let mut r = Reader(v);
    let height = u32::from_be_bytes(r.take()?);
    let pos = u32::from_be_bytes(r.take()?);
    let vout = u32::from_be_bytes(r.take()?);
    let offset = u64::from_be_bytes(r.take()?);
    Some(if height == u32::MAX {
      let outpoint = match pos {
        0 => OutPoint::null(),
        1 => unbound_outpoint(),
        _ => return None,
      };
      Loc::Special(SatPoint { outpoint, offset })
    } else {
      Loc::At { height, pos, vout, offset }
    })
  }

  /// Die Tx (Hoehe, Position), wenn es eine gibt
  pub fn tx(&self) -> Option<(u32, u32)> {
    match *self {
      Loc::At { height, pos, .. } => Some((height, pos)),
      Loc::Special(_) => None,
    }
  }

  /// Der SatPoint, mit der txid aus dem Rohblock
  pub fn satpoint(&self, txid_at: &dyn Fn(u32, u32) -> Result<Txid, String>) -> Result<SatPoint, String> {
    match *self {
      Loc::At { height, pos, vout, offset } => Ok(SatPoint { outpoint: OutPoint { txid: txid_at(height, pos)?, vout }, offset }),
      Loc::Special(s) => Ok(s),
    }
  }
}

#[derive(Debug, Eq, PartialEq, Clone)]
pub struct InscriptionEntry {
  pub charms: u16,
  pub fee: u64,
  /// Hoehe des Reveal-Blocks; mit `tx` der Verweis auf die Genesis-Tx (ord: id.txid, hier aus dem Rohblock)
  pub height: u32,
  pub hidden: bool,
  /// Position der Reveal-Tx im Block (statt ihrer txid, Nutzer 2026-12-07 "pointers only")
  pub tx: u32,
  /// id.index (das wievielte Envelope der Tx)
  pub index: u32,
  pub inscription_number: i32,
  pub parents: Vec<u32>,
  pub sat: Option<Sat>,
  pub sequence_number: u32,
  pub timestamp: u32,
}

impl InscriptionEntry {
  /// Die Inscription-Id, mit der txid der Reveal-Tx aus dem Rohblock
  pub fn id(&self, txid_at: &dyn Fn(u32, u32) -> Result<Txid, String>) -> Result<InscriptionId, String> {
    Ok(InscriptionId { txid: txid_at(self.height, self.tx)?, index: self.index })
  }

  /// charms u16, fee u64, height u32, hidden u8, tx u32, index u32, number i32, sat (0 | 1 + u64), sequence u32,
  /// timestamp u32, parents (je u32) bis zum Ende; alles BE
  pub fn store(&self) -> Vec<u8> {
    let mut v = Vec::with_capacity(44 + 4 * self.parents.len());
    v.extend(self.charms.to_be_bytes());
    v.extend(self.fee.to_be_bytes());
    v.extend(self.height.to_be_bytes());
    v.push(self.hidden as u8);
    v.extend(self.tx.to_be_bytes());
    v.extend(self.index.to_be_bytes());
    v.extend(self.inscription_number.to_be_bytes());
    match self.sat {
      Some(sat) => {
        v.push(1);
        v.extend(sat.n().to_be_bytes());
      }
      None => v.push(0),
    }
    v.extend(self.sequence_number.to_be_bytes());
    v.extend(self.timestamp.to_be_bytes());
    for p in &self.parents {
      v.extend(p.to_be_bytes());
    }
    v
  }

  pub fn load(v: &[u8]) -> Option<Self> {
    let mut r = Reader(v);
    let charms = u16::from_be_bytes(r.take()?);
    let fee = u64::from_be_bytes(r.take()?);
    let height = u32::from_be_bytes(r.take()?);
    let hidden = r.take::<1>()?[0] != 0;
    let tx = u32::from_be_bytes(r.take()?);
    let index = u32::from_be_bytes(r.take()?);
    let inscription_number = i32::from_be_bytes(r.take()?);
    let sat = match r.take::<1>()?[0] {
      0 => None,
      _ => Some(Sat(u64::from_be_bytes(r.take()?))),
    };
    let sequence_number = u32::from_be_bytes(r.take()?);
    let timestamp = u32::from_be_bytes(r.take()?);
    if r.0.len() % 4 != 0 {
      return None;
    }
    let parents = r.0.chunks(4).map(|c| u32::from_be_bytes(c.try_into().unwrap())).collect();
    Some(Self { charms, fee, height, hidden, tx, index, inscription_number, parents, sat, sequence_number, timestamp })
  }
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
  fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
    let a = self.0.get(..N)?.try_into().ok()?;
    self.0 = &self.0[N..];
    Some(a)
  }
}

/// ord SatRange (start, end): 11 Bytes LE. ord/ord-litecoin packen 51 Bit Anfang + Laenge darueber; auf Litecoin liegen
/// Sat-Nummern ab Hoehe 450.360 ueber 2^51 (Supply 8,4e15), dann liefe der Anfang in die Laenge ueber (ord-litecoin ist
/// dort falsch). Hier: 53 Bit Anfang (2^53 > Supply) + 35 Bit Laenge (eine Range ist hoechstens eine Subsidy, 5e9 < 2^35;
/// Ranges werden nur geteilt, nie zusammengelegt). Abweichung vom Original, Plan Schritt 10.1.
pub type SatRange = (u64, u64);

const BASE_BITS: u32 = 53;
const DELTA_BITS: u32 = 88 - BASE_BITS;

pub fn sat_range_load(b: [u8; 11]) -> SatRange {
  let mut x = [0u8; 16];
  x[..11].copy_from_slice(&b);
  let n = u128::from_le_bytes(x);
  let base = (n & ((1u128 << BASE_BITS) - 1)) as u64;
  let delta = (n >> BASE_BITS) as u64;
  (base, base + delta)
}

pub fn sat_range_store(range: SatRange) -> [u8; 11] {
  let base = range.0;
  let delta = range.1 - range.0;
  // nach Bau unmoeglich (Anfang < Supply, Laenge <= Subsidy); lieber anhalten als still falsch speichern
  assert!(base >> BASE_BITS == 0 && delta >> DELTA_BITS == 0, "sat range {range:?} passt nicht in 11 Byte");
  let n = u128::from(base) | (u128::from(delta) << BASE_BITS);
  n.to_le_bytes()[0..11].try_into().unwrap()
}

/// MWEB ist nicht im Ord-Index (Nutzer 2026-12-06): Sats, die aus MWEB kommen (Peg-out-Ausgaenge, MWEB-Gebuehren in
/// der Coinbase), sind unbekannt. Sie laufen als Ranges ab dieser Nummer (ueber der ganzen Litecoin-Menge von
/// 8.4e15, unter 2^53) mit, damit die Reihenfolge der uebrigen Sats stimmt, und werden nie als Sats gemeldet.
pub const UNKNOWN_SAT: u64 = 8_500_000_000_000_000;

pub fn is_unknown_sat(n: u64) -> bool {
  n >= UNKNOWN_SAT
}

/// `len` unbekannte Sats als Ranges (je hoechstens 2^35 - 1 lang)
pub fn unknown_sat_ranges(mut len: u64) -> Vec<u8> {
  let mut out = Vec::new();
  while len > 0 {
    let n = len.min((1 << DELTA_BITS) - 1);
    out.extend(sat_range_store((UNKNOWN_SAT, UNKNOWN_SAT + n)));
    len -= n;
  }
  out
}

/// Die Statistik-Nummern von ord (index.rs `Statistic`), soweit der Index sie fuehrt
#[derive(Debug, Clone, Copy)]
pub enum Statistic {
  BlessedInscriptions = 1,
  CursedInscriptions = 3,
  IndexSats = 7,
  LostSats = 10,
  ReservedRunes = 12,
  Runes = 13,
  SatRanges = 14,
  UnboundInscriptions = 16,
}

/// Schluessel der Tabelle `ord`
pub mod key {
  use super::*;

  fn k(p: u8, parts: &[&[u8]]) -> Vec<u8> {
    let mut v = vec![p];
    for x in parts {
      v.extend_from_slice(x);
    }
    v
  }

  /// SEQUENCE_NUMBER_TO_INSCRIPTION_ENTRY
  pub fn entry(seq: u32) -> Vec<u8> {
    k(b'S', &[&seq.to_be_bytes()])
  }
  /// INSCRIPTION_ID_TO_SEQUENCE_NUMBER
  pub fn id(id: &InscriptionId) -> Vec<u8> {
    k(b'I', &[&id.txid, &id.index.to_be_bytes()])
  }
  /// INSCRIPTION_NUMBER_TO_SEQUENCE_NUMBER (Vorzeichenbit gekippt: sortiert wie i32)
  pub fn number(n: i32) -> Vec<u8> {
    k(b'N', &[&((n as u32) ^ 0x8000_0000).to_be_bytes()])
  }
  /// SEQUENCE_NUMBER_TO_SATPOINT (Wert: `Loc`, Verweis Hoehe/Position/Ausgang/Versatz)
  pub fn satpoint(seq: u32) -> Vec<u8> {
    k(b'P', &[&seq.to_be_bytes()])
  }
  /// Inscriptions-Teil von OUTPOINT_TO_UTXO_ENTRY
  pub fn utxo(o: &OutPoint) -> Vec<u8> {
    k(b'U', &[&o.store()])
  }
  /// SEQUENCE_NUMBER_TO_CHILDREN (Multimap)
  pub fn child(parent: u32, child: u32) -> Vec<u8> {
    k(b'C', &[&parent.to_be_bytes(), &child.to_be_bytes()])
  }
  /// COLLECTION_SEQUENCE_NUMBER_TO_LATEST_CHILD_SEQUENCE_NUMBER
  pub fn latest_child(collection: u32) -> Vec<u8> {
    k(b'L', &[&collection.to_be_bytes()])
  }
  /// LATEST_CHILD_SEQUENCE_NUMBER_TO_COLLECTION_SEQUENCE_NUMBER (Multimap)
  pub fn collection(child: u32, collection: u32) -> Vec<u8> {
    k(b'l', &[&child.to_be_bytes(), &collection.to_be_bytes()])
  }
  /// GALLERY_SEQUENCE_NUMBERS
  pub fn gallery(seq: u32) -> Vec<u8> {
    k(b'G', &[&seq.to_be_bytes()])
  }
  /// HOME_INSCRIPTIONS (Wert: Inscription-Id)
  pub fn home(seq: u32) -> Vec<u8> {
    k(b'M', &[&seq.to_be_bytes()])
  }
  /// Bewegungs-Protokoll (Nutzer 2026-12-07 "alle Bewegungen"): Block, laufende Nummer im Block (ord-Reihenfolge,
  /// Coinbase zuletzt); Wert `Move::store`
  pub fn moved(height: u32, n: u32) -> Vec<u8> {
    k(b'V', &[&height.to_be_bytes(), &n.to_be_bytes()])
  }
  /// HEIGHT_TO_LAST_SEQUENCE_NUMBER
  pub fn height_last(height: u32) -> Vec<u8> {
    k(b'B', &[&height.to_be_bytes()])
  }
  /// RUNE_ID_TO_RUNE_ENTRY (Wert: RuneEntry::store)
  pub fn rune_entry(id: crate::runes::RuneId) -> Vec<u8> {
    k(b'r', &[&super::super::rune_entry::rune_id_store(id)])
  }
  /// RUNE_TO_RUNE_ID (Wert: RuneId 12 Byte)
  pub fn rune_to_id(rune: crate::runes::Rune) -> Vec<u8> {
    k(b'n', &[&rune.0.to_be_bytes()])
  }
  /// SEQUENCE_NUMBER_TO_RUNE_ID
  pub fn sequence_rune(seq: u32) -> Vec<u8> {
    k(b'q', &[&seq.to_be_bytes()])
  }
  /// TRANSACTION_ID_TO_RUNE (Wert: Rune u128 BE)
  pub fn tx_rune(txid: &Txid) -> Vec<u8> {
    k(b't', &[txid])
  }
  /// OUTPOINT_TO_RUNE_BALANCES (Wert: ord's Varint-Liste id.block, id.tx, Betrag)
  pub fn rune_balances(o: &OutPoint) -> Vec<u8> {
    k(b'b', &[&o.store()])
  }
  /// OUTPOINT_TO_UTXO_ENTRY, Sat-Teil (Schritt 7, --index-sats): die Sat-Ranges eines unverbrauchten Ausgangs, je 11
  /// Byte (sat_range_store); Ausgaenge ohne Sats (Wert 0) stehen nicht drin (Nutzer S1: Antwort trotzdem gleich)
  pub fn sat_ranges(o: &OutPoint) -> Vec<u8> {
    k(b'R', &[&o.store()])
  }
  /// SAT_TO_SATPOINT (nur nicht-gewoehnliche Sats; Wert: `Loc`)
  pub fn sat_satpoint(sat: u64) -> Vec<u8> {
    k(b'a', &[&sat.to_be_bytes()])
  }
  /// SAT_TO_SEQUENCE_NUMBER (Multimap: Sat + Sequenz, Wert leer)
  pub fn sat_sequence(sat: u64, seq: u32) -> Vec<u8> {
    k(b'z', &[&sat.to_be_bytes(), &seq.to_be_bytes()])
  }
  /// Der letzte eingetragene Block (BlockSink::done)
  /// Schritt 4 des Index-Neubaus (eigener Ord-Index, eigene Betraege): `w` + Outpoint -> Betrag u64 BE + Peg-out 0/1;
  /// ohne Sat-Index fuer jeden ausgebbaren Ausgang, mit Sat-Index nur wo keine Sat-Ranges stehen (Betrag 0, Peg-outs
  /// der HogEx). Beim Ausgeben geloescht.
  pub fn value(o: &OutPoint) -> Vec<u8> {
    [&[b'w'][..], &o.store()].concat()
  }

  pub fn done() -> Vec<u8> {
    k(b'H', &[])
  }

  /// STATISTIC_TO_COUNT
  pub fn statistic(s: Statistic) -> Vec<u8> {
    k(b'!', &[&(s as u64).to_be_bytes()])
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn inscription_entry() {
    for (sat, parents) in [(None, vec![]), (Some(Sat(9)), vec![1, 2, 3])] {
      let entry = InscriptionEntry {
        charms: 0x1234,
        fee: 5,
        height: 6,
        hidden: true,
        tx: 11,
        index: 7,
        inscription_number: -3,
        parents,
        sat,
        sequence_number: 8,
        timestamp: 9,
      };
      assert_eq!(InscriptionEntry::load(&entry.store()), Some(entry.clone()));
      let id = entry.id(&|h, p| if (h, p) == (6, 11) { Ok([1; 32]) } else { Err("falsch".into()) }).unwrap();
      assert_eq!(id, InscriptionId { txid: [1; 32], index: 7 });
    }
  }

  #[test]
  fn satpoint() {
    let s = SatPoint { outpoint: OutPoint { txid: [3; 32], vout: 4 }, offset: 5 };
    assert_eq!(SatPoint::load(&s.store()), Some(s));
    assert!(OutPoint::null().is_null());
    assert!(is_special_outpoint(unbound_outpoint()));
  }

  #[test]
  fn loc() {
    let s = SatPoint { outpoint: OutPoint { txid: [3; 32], vout: 4 }, offset: 5 };
    let l = Loc::of((7, 2), s);
    assert_eq!(Loc::load(&l.store()), Some(l));
    assert_eq!(l.satpoint(&|h, p| if (h, p) == (7, 2) { Ok([3; 32]) } else { Err("falsch".into()) }).unwrap(), s);
    for outpoint in [OutPoint::null(), unbound_outpoint()] {
      let s = SatPoint { outpoint, offset: 9 };
      let l = Loc::of((7, 2), s);
      assert_eq!(l.tx(), None);
      assert_eq!(Loc::load(&l.store()).unwrap().satpoint(&|_, _| Err("keine Tx".into())).unwrap(), s);
    }
  }

  #[test]
  fn number_keys_sort_like_i32() {
    let mut v = [-5i32, 3, -1, 0, i32::MIN, i32::MAX].map(key::number).to_vec();
    v.sort();
    assert_eq!(v, [i32::MIN, -5, -1, 0, 3, i32::MAX].map(key::number).to_vec());
  }

  /// Plan Schritt 10.1: Sat-Nummern ueber 2^51 (LTC ab Hoehe 450.360) und bis ans Supply-Ende bleiben heil; ord-litecoins
  /// 51-Bit-Packung machte aus der Range von Block 499.997 eine um 1 Sat laengere mit falschem Anfang
  #[test]
  fn sat_ranges_round_trip_over_the_whole_litecoin_supply() {
    let supply = crate::sat::sat::Sat::SUPPLY;
    let start_499997 = crate::Height(499_997).starting_sat().n();
    assert!(start_499997 >= 1 << 51);
    for range in [
      (0, 1),
      (0, 5_000_000_000),
      ((1 << 51) - 1, (1 << 51) + 4_999_999_999),
      (start_499997, start_499997 + 5_000_000_000),
      ((1 << 52) + 3, (1 << 52) + 2_500_000_003),
      (crate::Height(2_044_320).starting_sat().n(), crate::Height(2_044_320).starting_sat().n() + 1_250_000_000),
      (supply - 1, supply),
      (supply - 5_000_000_000, supply),
    ] {
      assert_eq!(sat_range_load(sat_range_store(range)), range, "{range:?}");
    }
  }

  #[test]
  #[should_panic(expected = "passt nicht in 11 Byte")]
  fn a_range_longer_than_35_bits_is_refused() {
    sat_range_store((0, 1 << 35));
  }
}
