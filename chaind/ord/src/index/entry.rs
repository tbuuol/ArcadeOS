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

#[derive(Debug, Eq, PartialEq, Clone)]
pub struct InscriptionEntry {
  pub charms: u16,
  pub fee: u64,
  pub height: u32,
  pub hidden: bool,
  pub id: InscriptionId,
  pub inscription_number: i32,
  pub parents: Vec<u32>,
  pub sat: Option<Sat>,
  pub sequence_number: u32,
  pub timestamp: u32,
}

impl InscriptionEntry {
  /// charms u16, fee u64, height u32, hidden u8, txid 32, index u32, number i32, sat (0 | 1 + u64), sequence u32,
  /// timestamp u32, parents (je u32) bis zum Ende; alles BE
  pub fn store(&self) -> Vec<u8> {
    let mut v = Vec::with_capacity(72 + 4 * self.parents.len());
    v.extend(self.charms.to_be_bytes());
    v.extend(self.fee.to_be_bytes());
    v.extend(self.height.to_be_bytes());
    v.push(self.hidden as u8);
    v.extend(self.id.txid);
    v.extend(self.id.index.to_be_bytes());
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
    let txid = r.take::<32>()?;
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
    Some(Self {
      charms,
      fee,
      height,
      hidden,
      id: InscriptionId { txid, index },
      inscription_number,
      parents,
      sat,
      sequence_number,
      timestamp,
    })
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
  /// SEQUENCE_NUMBER_TO_SATPOINT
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
  /// HEIGHT_TO_LAST_SEQUENCE_NUMBER
  pub fn height_last(height: u32) -> Vec<u8> {
    k(b'B', &[&height.to_be_bytes()])
  }
  /// statt TRANSACTION_ID_TO_TRANSACTION / txindex: wo eine Tx liegt, die neue Inscriptions enthaelt oder einen Ausgang
  /// mit Inscriptions schafft (Hoehe u32 + Position u32, BE); bleibt nach dem Ausgeben (Nutzer 2026-12-06)
  pub fn tx(txid: &Txid) -> Vec<u8> {
    k(b'X', &[txid])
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
  /// SAT_TO_SATPOINT (nur nicht-gewoehnliche Sats; Wert: SatPoint)
  pub fn sat_satpoint(sat: u64) -> Vec<u8> {
    k(b'a', &[&sat.to_be_bytes()])
  }
  /// SAT_TO_SEQUENCE_NUMBER (Multimap: Sat + Sequenz, Wert leer)
  pub fn sat_sequence(sat: u64, seq: u32) -> Vec<u8> {
    k(b'z', &[&sat.to_be_bytes(), &seq.to_be_bytes()])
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
    let id = InscriptionId { txid: [1; 32], index: 7 };
    for (sat, parents) in [(None, vec![]), (Some(Sat(9)), vec![1, 2, 3])] {
      let entry = InscriptionEntry {
        charms: 0x1234,
        fee: 5,
        height: 6,
        hidden: true,
        id,
        inscription_number: -3,
        parents,
        sat,
        sequence_number: 8,
        timestamp: 9,
      };
      assert_eq!(InscriptionEntry::load(&entry.store()), Some(entry));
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
