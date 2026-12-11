//! Port von ord 0.29.1 src/index/updater/inscription_updater.rs (ganz) und dem Inscriptions-Teil von
//! src/index/updater.rs (index_utxo_entries, commit), Zeile fuer Zeile. Unterschiede nur in der Ablage:
//! - die Betraege der Eingaenge kommen aus dem chaind-Index (`spent`), nicht aus ord's UTXO-Tabelle oder per RPC;
//! - gespeichert werden die Inscriptions-Listen der Ausgaenge (`U`) und, mit Sat-Index (Schritt 7), getrennt deren
//!   Sat-Ranges (`R`); ein fehlender Eintrag = leere Liste (Ausgaenge ohne Sats stehen nicht drin, Nutzer S1);
//! - statt ord's utxo_cache wird sofort in die Tabelle geschrieben (gleiche Schreib-Transaktion, gleiches Ergebnis);
//!   nur die zwei besonderen Ausgaenge (null, unbound) sammelt der Block wie ord und haengt sie am Ende an;
//! - SEQUENCE_NUMBER_TO_SATPOINT schreibt ord beim Commit fuer jeden Ausgang im Cache: hier beim Schreiben des
//!   Ausgangs (ein spaeter im Stapel ausgegebener Ausgang wird ueberschrieben, wie er in ord nie geschrieben wird);
//! - dazu das Bewegungs-Protokoll `V` (Nutzer 2026-12-07 "alle Bewegungen"): jede Entstehung und Bewegung einer
//!   Inscription als Verweis, die Quelle fuer LTC-20, Names und Maps.
//! Ein `.unwrap()` von ord (Index haelt an) ist hier ein Fehler (der chaind-Index haelt an).

use super::entry::{is_unknown_sat, unknown_sat_ranges, 
  is_special_outpoint, key, sat_range_load, sat_range_store, unbound_outpoint, InscriptionEntry, Loc, Move, MoveKind, OutPoint, SatPoint, Statistic,
  VOUT_NULL, VOUT_UNBOUND,
};
use super::store::{Batch, Store};
use crate::inscriptions::inscription_id::Txid;
use crate::inscriptions::{InscriptionId, ParsedEnvelope};
use crate::{varint, Charm, Height, Sat};
use arcade_chain::{Block, Tx};
use super::rune_updater::RuneUpdater;
use crate::runes::{Network, Rune, Transaction};
use chaind_core::mempool::Coin;
use crate::sat::{coin, with_coin, Coin as SatCoin};
use std::collections::{BTreeMap, HashMap, HashSet};

type R<T> = Result<T, String>;

#[derive(Debug, PartialEq, Copy, Clone)]
enum Curse {
  DuplicateField,
  IncompleteField,
  NotAtOffsetZero,
  NotInFirstInput,
  Pointer,
  Pushnum,
  Reinscription,
  Stutter,
  UnrecognizedEvenField,
}

/// inscribed_offsets: die erste Inscription an einem Versatz; eine weitergereichte ueber ihre Sequenznummer, eine
/// neue dieser Tx ueber ihre Id (steht noch nicht in ID_TO_SEQUENCE_NUMBER)
#[derive(Debug, Clone, Copy)]
enum Inscribed {
  Seq(u32),
  Id(InscriptionId),
}

#[derive(Debug, Clone)]
pub struct Flotsam {
  /// die Id einer neuen Inscription; eine weitergereichte kennt ihre Sequenznummer (Origin::Old), ihre txid steht
  /// nicht im Index (Nutzer 2026-12-07 "pointers only")
  inscription_id: Option<InscriptionId>,
  offset: u64,
  origin: Origin,
}

#[derive(Debug, Clone)]
enum Origin {
  New {
    cursed: bool,
    fee: u64,
    gallery: bool,
    hidden: bool,
    parents: Vec<InscriptionId>,
    /// Position der Reveal-Tx im Block (Verweis statt txid)
    tx: u32,
    reinscription: bool,
    unbound: bool,
    vindicated: bool,
  },
  Old {
    sequence_number: u32,
    #[allow(dead_code)]
    old_satpoint: SatPoint,
  },
}

/// ParsedUtxoEntry eines Eingangs: Betrag (aus `spent`) und die Inscriptions-Liste
pub struct InputEntry {
  /// die Sat-Ranges des Eingangs (nur mit Sat-Index)
  pub sat_ranges: Vec<u8>,
  pub value: u64,
  pub inscriptions: Vec<u8>,
}

impl InputEntry {
  pub fn total_value(&self) -> u64 {
    self.value
  }

  pub fn parse_inscriptions(&self) -> R<Vec<(u32, u64)>> {
    parse_inscriptions(&self.inscriptions)
  }
}

/// ParsedUtxoEntry::parse_inscriptions: (seq u32 LE, offset varint) bis zum Ende
pub fn parse_inscriptions(inscriptions: &[u8]) -> R<Vec<(u32, u64)>> {
  let mut byte_offset = 0;
  let mut parsed_inscriptions = Vec::new();

  while byte_offset < inscriptions.len() {
    let sequence_number = u32::from_le_bytes(
      inscriptions
        .get(byte_offset..byte_offset + 4)
        .ok_or("ord: UTXO-Eintrag abgeschnitten")?
        .try_into()
        .unwrap(),
    );
    byte_offset += 4;

    let (satpoint_offset, varint_len) =
      varint::decode(&inscriptions[byte_offset..]).map_err(|e| format!("ord: UTXO-Eintrag: {e}"))?;
    let satpoint_offset = u64::try_from(satpoint_offset).map_err(|_| "ord: UTXO-Eintrag: Offset zu gross")?;
    byte_offset += varint_len;

    parsed_inscriptions.push((sequence_number, satpoint_offset));
  }

  Ok(parsed_inscriptions)
}

/// UtxoEntryBuf::push_inscription
pub fn push_inscription(entry: &mut Vec<u8>, sequence_number: u32, satpoint_offset: u64) {
  entry.extend(sequence_number.to_le_bytes());
  varint::encode_to_vec(satpoint_offset.into(), entry);
}

fn is_op_return(script: &[u8]) -> bool {
  script.first() == Some(&crate::script::OP_RETURN)
}

fn get_u64(b: &Batch, k: &[u8]) -> R<Option<u64>> {
  b.get(k)?
    .map(|v| v.as_slice().try_into().map(u64::from_be_bytes).map_err(|_| "ord: Zahl unlesbar".to_string()))
    .transpose()
}

fn get_u32(b: &Batch, k: &[u8]) -> R<Option<u32>> {
  b.get(k)?
    .map(|v| v.as_slice().try_into().map(u32::from_be_bytes).map_err(|_| "ord: Zahl unlesbar".to_string()))
    .transpose()
}

fn load_entry(b: &Batch, sequence_number: u32) -> R<InscriptionEntry> {
  let v = b.get(&key::entry(sequence_number))?.ok_or_else(|| format!("ord: Inscription {sequence_number} fehlt"))?;
  InscriptionEntry::load(&v).ok_or_else(|| format!("ord: Inscription {sequence_number} unlesbar"))
}

pub struct InscriptionUpdater<'a, 'b, 't> {
  pub b: &'a mut Batch<'b, 't>,
  pub blessed_inscription_count: u64,
  pub cursed_inscription_count: u64,
  pub flotsam: Vec<Flotsam>,
  pub height: u32,
  pub home_inscription_count: u64,
  pub jubilee_height: u32,
  pub lost_sats: u64,
  pub next_sequence_number: u32,
  pub reward: u64,
  pub timestamp: u32,
  pub unbound_inscriptions: u64,
  /// utxo_cache, soweit er die besonderen Ausgaenge (null, unbound) betrifft
  pub special: BTreeMap<OutPoint, Vec<u8>>,
  /// Die Tx, die gerade laeuft (Position im Block), und die Bewegungen dieses Blocks bisher (Bewegungs-Protokoll)
  pub tx_pos: u32,
  pub moves: u32,
}

impl InscriptionUpdater<'_, '_, '_> {
  #[allow(clippy::too_many_arguments)]
  pub fn index_inscriptions(
    &mut self,
    tx: &Tx,
    txid: Txid,
    tx_position: u32,
    input_utxo_entries: &[InputEntry],
    output_utxo_entries: &mut [Vec<u8>],
    input_sat_ranges: Option<&Vec<&[u8]>>,
  ) -> R<()> {
    self.tx_pos = tx_position;
    let mut floating_inscriptions = Vec::new();
    let mut id_counter = 0;
    let mut inscribed_offsets = BTreeMap::new();
    let jubilant = self.height >= self.jubilee_height;
    let mut total_input_value = 0;
    let total_output_value = tx.outputs.iter().map(|txout| txout.value).sum::<u64>();

    let witnesses: Vec<&[Vec<u8>]> = tx.inputs.iter().map(|i| i.witness.as_slice()).collect();
    let envelopes = ParsedEnvelope::from_witnesses(&witnesses);
    let mut envelopes = envelopes.into_iter().peekable();

    for (input_index, txin) in tx.inputs.iter().enumerate() {
      // skip subsidy since no inscriptions possible
      if txin.prevout.is_null() {
        total_input_value += Height(self.height).subsidy();
        continue;
      }

      let input_entry = input_utxo_entries.get(input_index).ok_or("ord: Eingang ohne Muenze")?;

      let mut transferred_inscriptions = input_entry.parse_inscriptions()?;

      transferred_inscriptions.sort_by_key(|(sequence_number, _)| *sequence_number);

      for (sequence_number, old_satpoint_offset) in transferred_inscriptions {
        let old_satpoint = SatPoint {
          outpoint: OutPoint { txid: txin.prevout.txid.0, vout: txin.prevout.vout },
          offset: old_satpoint_offset,
        };

        let offset = total_input_value + old_satpoint_offset;
        floating_inscriptions.push(Flotsam {
          offset,
          inscription_id: None,
          origin: Origin::Old { sequence_number, old_satpoint },
        });

        inscribed_offsets.entry(offset).or_insert((Inscribed::Seq(sequence_number), 0)).1 += 1;
      }

      let offset = total_input_value;

      let input_value = input_entry.total_value();
      total_input_value += input_value;

      // go through all inscriptions in this input
      while let Some(inscription) = envelopes.peek() {
        if inscription.input != u32::try_from(input_index).unwrap() {
          break;
        }

        let inscription_id = InscriptionId { txid, index: id_counter };

        let curse = if inscription.payload.unrecognized_even_field {
          Some(Curse::UnrecognizedEvenField)
        } else if inscription.payload.duplicate_field {
          Some(Curse::DuplicateField)
        } else if inscription.payload.incomplete_field {
          Some(Curse::IncompleteField)
        } else if inscription.input != 0 {
          Some(Curse::NotInFirstInput)
        } else if inscription.offset != 0 {
          Some(Curse::NotAtOffsetZero)
        } else if inscription.payload.pointer.is_some() {
          Some(Curse::Pointer)
        } else if inscription.pushnum {
          Some(Curse::Pushnum)
        } else if inscription.stutter {
          Some(Curse::Stutter)
        } else if let Some((first, count)) = inscribed_offsets.get(&offset) {
          if *count > 1 {
            Some(Curse::Reinscription)
          } else {
            let initial_inscription_sequence_number = match first {
              Inscribed::Seq(n) => *n,
              Inscribed::Id(id) => get_u32(self.b, &key::id(id))?.ok_or("ord: erste Inscription am Offset fehlt")?,
            };

            let entry = load_entry(self.b, initial_inscription_sequence_number)?;

            let initial_inscription_was_cursed_or_vindicated =
              entry.inscription_number < 0 || Charm::Vindicated.is_set(entry.charms);

            if initial_inscription_was_cursed_or_vindicated {
              None
            } else {
              Some(Curse::Reinscription)
            }
          }
        } else {
          None
        };

        let offset = inscription.payload.pointer().filter(|&pointer| pointer < total_output_value).unwrap_or(offset);

        floating_inscriptions.push(Flotsam {
          inscription_id: Some(inscription_id),
          offset,
          origin: Origin::New {
            cursed: curse.is_some() && !jubilant,
            fee: 0,
            gallery: !inscription.payload.properties().gallery.is_empty(),
            hidden: inscription.payload.hidden(),
            parents: inscription.payload.parents(),
            tx: tx_position,
            reinscription: inscribed_offsets.contains_key(&offset),
            unbound: input_value == 0
              || curse == Some(Curse::UnrecognizedEvenField)
              || inscription.payload.unrecognized_even_field,
            vindicated: curse.is_some() && jubilant,
          },
        });

        inscribed_offsets.entry(offset).or_insert((Inscribed::Id(inscription_id), 0)).1 += 1;

        envelopes.next();
        id_counter += 1;
      }
    }

    // ord: potential_parents = die Ids aller schwebenden Inscriptions. Eine weitergereichte kennt hier nur ihre
    // Sequenznummer: eine behauptete Elter-Id zaehlt, wenn sie eine neue dieser Tx ist oder ueber ID_TO_SEQUENCE_NUMBER
    // auf eine weitergereichte zeigt (Id <-> Sequenznummer ist eindeutig, also dieselbe Menge wie bei ord)
    let new_ids = floating_inscriptions.iter().filter_map(|flotsam| flotsam.inscription_id).collect::<HashSet<InscriptionId>>();
    let old_sequence_numbers = floating_inscriptions
      .iter()
      .filter_map(|flotsam| match flotsam.origin {
        Origin::Old { sequence_number, .. } => Some(sequence_number),
        Origin::New { .. } => None,
      })
      .collect::<HashSet<u32>>();
    let mut potential_parents = HashSet::new();
    for flotsam in &floating_inscriptions {
      if let Origin::New { parents, .. } = &flotsam.origin {
        for parent in parents {
          if new_ids.contains(parent)
            || get_u32(self.b, &key::id(parent))?.is_some_and(|n| old_sequence_numbers.contains(&n))
          {
            potential_parents.insert(*parent);
          }
        }
      }
    }

    for flotsam in &mut floating_inscriptions {
      if let Flotsam { origin: Origin::New { parents: purported_parents, .. }, .. } = flotsam {
        let mut seen = HashSet::new();
        purported_parents.retain(|parent| seen.insert(*parent) && potential_parents.contains(parent));
      }
    }

    // still have to normalize over inscription size
    for flotsam in &mut floating_inscriptions {
      if let Flotsam { origin: Origin::New { fee, .. }, .. } = flotsam {
        *fee = (total_input_value - total_output_value) / u64::from(id_counter);
      }
    }

    let is_coinbase = tx.inputs.first().map(|tx_in| tx_in.prevout.is_null()).unwrap_or_default();

    if is_coinbase {
      floating_inscriptions.append(&mut self.flotsam);
    }

    floating_inscriptions.sort_by_key(|flotsam| flotsam.offset);
    let mut inscriptions = floating_inscriptions.into_iter().peekable();

    let mut new_locations = Vec::new();
    let mut output_value = 0;
    for (vout, txout) in tx.outputs.iter().enumerate() {
      let end = output_value + txout.value;

      while let Some(flotsam) = inscriptions.peek() {
        if flotsam.offset >= end {
          break;
        }

        let new_satpoint = SatPoint {
          outpoint: OutPoint { txid, vout: vout.try_into().unwrap() },
          offset: flotsam.offset - output_value,
        };

        new_locations.push((new_satpoint, inscriptions.next().unwrap(), is_op_return(&txout.script_pubkey)));
      }

      output_value = end;
    }

    for (new_satpoint, flotsam, op_return) in new_locations.into_iter() {
      let output_utxo_entry = &mut output_utxo_entries[usize::try_from(new_satpoint.outpoint.vout).unwrap()];

      self.update_inscription_location(input_sat_ranges, flotsam, new_satpoint, op_return, Some(output_utxo_entry))?;
    }

    if is_coinbase {
      for flotsam in inscriptions {
        let new_satpoint = SatPoint { outpoint: OutPoint::null(), offset: self.lost_sats + flotsam.offset - output_value };
        self.update_inscription_location(input_sat_ranges, flotsam, new_satpoint, false, None)?;
      }
      self.lost_sats += self.reward - output_value;
      Ok(())
    } else {
      // als Gebuehr ausgegeben: eine bestehende Inscription bekommt hier ihren Eintrag (eine neue erst, wenn sie in der
      // Coinbase entsteht); wo sie landet, folgt mit der Coinbase
      let inscriptions: Vec<Flotsam> = inscriptions.collect();
      for flotsam in &inscriptions {
        if let Origin::Old { sequence_number, .. } = flotsam.origin {
          self.log_move(Move { seq: sequence_number, pos: self.tx_pos, kind: MoveKind::Fee, vout: VOUT_NULL, offset: 0 })?;
        }
      }
      self.flotsam.extend(
        inscriptions.into_iter().map(|flotsam| Flotsam { offset: self.reward + flotsam.offset - output_value, ..flotsam }),
      );
      self.reward += total_input_value - output_value;
      Ok(())
    }
  }

  fn calculate_sat(input_sat_ranges: Option<&Vec<&[u8]>>, input_offset: u64) -> R<Option<Sat>> {
    let Some(input_sat_ranges) = input_sat_ranges else {
      return Ok(None);
    };

    let mut offset = 0;
    for chunk in input_sat_ranges.iter().flat_map(|slice| slice.chunks_exact(11)) {
      let (start, end) = sat_range_load(chunk.try_into().unwrap());
      let size = end - start;
      if offset + size > input_offset {
        let n = start + input_offset - offset;
        // ein unbekannter Sat (aus MWEB) hat keine Nummer
        return Ok((!is_unknown_sat(n)).then_some(Sat(n)));
      }
      offset += size;
    }

    Err("ord: calculate_sat: Offset hinter den Sat-Ranges (unreachable in ord)".into())
  }

  /// Eine Bewegung ins Bewegungs-Protokoll (Schluessel: Block + laufende Nummer, also in ord-Reihenfolge)
  fn log_move(&mut self, m: Move) -> R<()> {
    self.b.put(&key::moved(self.height, self.moves), &m.store())?;
    self.moves += 1;
    Ok(())
  }

  fn update_inscription_location(
    &mut self,
    input_sat_ranges: Option<&Vec<&[u8]>>,
    flotsam: Flotsam,
    new_satpoint: SatPoint,
    op_return: bool,
    mut normal_output_utxo_entry: Option<&mut Vec<u8>>,
  ) -> R<()> {
    let created = matches!(flotsam.origin, Origin::New { .. });
    let (unbound, sequence_number) = match flotsam.origin {
      Origin::Old { sequence_number, old_satpoint: _ } => {
        if op_return {
          let entry = load_entry(self.b, sequence_number)?;

          let mut charms = entry.charms;
          Charm::Burned.set(&mut charms);

          self.b.put(&key::entry(sequence_number), &InscriptionEntry { charms, ..entry }.store())?;
        }

        (false, sequence_number)
      }
      Origin::New { cursed, fee, gallery, hidden, parents, reinscription, unbound, vindicated, tx } => {
        let inscription_id = flotsam.inscription_id.ok_or("ord: neue Inscription ohne Id")?;
        let inscription_number = if cursed {
          let number: i32 = self.cursed_inscription_count.try_into().map_err(|_| "ord: zu viele cursed")?;
          self.cursed_inscription_count += 1;
          -(number + 1)
        } else {
          let number: i32 = self.blessed_inscription_count.try_into().map_err(|_| "ord: zu viele blessed")?;
          self.blessed_inscription_count += 1;
          number
        };

        let sequence_number = self.next_sequence_number;
        self.next_sequence_number += 1;

        self.b.put(&key::number(inscription_number), &sequence_number.to_be_bytes())?;

        let sat = if unbound { None } else { Self::calculate_sat(input_sat_ranges, flotsam.offset)? };

        let mut charms = 0;

        if cursed {
          Charm::Cursed.set(&mut charms);
        }

        if reinscription {
          Charm::Reinscription.set(&mut charms);
        }

        if let Some(sat) = sat {
          charms |= sat.charms();
        }

        if op_return {
          Charm::Burned.set(&mut charms);
        }

        if new_satpoint.outpoint == OutPoint::null() {
          Charm::Lost.set(&mut charms);
        }

        if unbound {
          Charm::Unbound.set(&mut charms);
        }

        if vindicated {
          Charm::Vindicated.set(&mut charms);
        }

        // SAT_TO_SEQUENCE_NUMBER (sat ist nur mit Sat-Index gesetzt)
        if let Some(Sat(n)) = sat {
          self.b.put(&key::sat_sequence(n, sequence_number), &[])?;
        }

        let mut parent_sequence_numbers = Vec::new();

        for parent in parents {
          let Some(parent_sequence_number) = get_u32(self.b, &key::id(&parent))? else {
            continue;
          };

          self.b.put(&key::child(parent_sequence_number, sequence_number), &[])?;

          let parent_hidden = load_entry(self.b, parent_sequence_number)?.hidden;

          if !parent_hidden {
            if let Some(old_latest) = get_u32(self.b, &key::latest_child(parent_sequence_number))? {
              self.b.delete(&key::collection(old_latest, parent_sequence_number))?;
            }

            self.b.put(&key::latest_child(parent_sequence_number), &sequence_number.to_be_bytes())?;

            self.b.put(&key::collection(sequence_number, parent_sequence_number), &[])?;
          }

          parent_sequence_numbers.push(parent_sequence_number);
        }

        if gallery && !hidden {
          self.b.put(&key::gallery(sequence_number), &[])?;
        }

        self.b.put(
          &key::entry(sequence_number),
          &InscriptionEntry {
            charms,
            fee,
            height: self.height,
            hidden,
            tx,
            index: inscription_id.index,
            inscription_number,
            parents: parent_sequence_numbers,
            sat,
            sequence_number,
            timestamp: self.timestamp,
          }
          .store(),
        )?;

        self.b.put(&key::id(&inscription_id), &sequence_number.to_be_bytes())?;

        if !hidden {
          self.b.put(&key::home(sequence_number), &inscription_id.value())?;

          if self.home_inscription_count == 100 {
            // home_inscriptions.pop_first()
            if let Some((k, _)) = self.b.prefix(b"M")?.into_iter().next() {
              self.b.delete(&k)?;
            }
          } else {
            self.home_inscription_count += 1;
          }
        }

        (unbound, sequence_number)
      }
    };

    let satpoint = if unbound {
      let new_unbound_satpoint = SatPoint { outpoint: unbound_outpoint(), offset: self.unbound_inscriptions };
      self.unbound_inscriptions += 1;
      normal_output_utxo_entry = None;
      new_unbound_satpoint
    } else {
      new_satpoint
    };

    let vout = if satpoint.outpoint == OutPoint::null() {
      VOUT_NULL
    } else if satpoint.outpoint == unbound_outpoint() {
      VOUT_UNBOUND
    } else {
      satpoint.outpoint.vout
    };
    let kind = if created { MoveKind::Created } else { MoveKind::Moved };
    self.log_move(Move { seq: sequence_number, pos: self.tx_pos, kind, vout, offset: satpoint.offset })?;

    // The special outpoints, i.e., the null outpoint and the unbound outpoint,
    // don't follow the normal rules. Unlike real outputs they get written to
    // more than once. So we create a new UTXO entry here and commit() will
    // merge it with any existing entry.
    let output_utxo_entry = match normal_output_utxo_entry {
      Some(entry) => entry,
      None => {
        if !is_special_outpoint(satpoint.outpoint) {
          return Err("ord: Inscription ohne Ausgang auf gewoehnlichem Outpoint".into());
        }
        self.special.entry(satpoint.outpoint).or_default()
      }
    };

    push_inscription(output_utxo_entry, sequence_number, satpoint.offset);

    Ok(())
  }
}

/// Die Hoehen der Kette (ord Chain::first_inscription_height / jubilee_height) und ihr Netz (Sats, Genesis-Block:
/// sat::Coin; seit 2026-12-11, Ord auch auf tBTC)
#[derive(Debug, Clone, Copy)]
pub struct Heights {
  pub first_inscription: u32,
  pub jubilee: u32,
  pub coin: SatCoin,
}

/// LTC mainnet (ord-litecoin chain.rs)
pub const LTC_MAINNET: Heights = Heights { first_inscription: 2_424_429, jubilee: 2_608_704, coin: SatCoin::Litecoin };
/// LTC testnet (ord-litecoin chain.rs, Chain::Testnet; user 2026-12-11: Ord on tLTC as test bed)
pub const LTC_TESTNET: Heights = Heights { first_inscription: 2_669_127, jubilee: 3_096_576, coin: SatCoin::Litecoin };
/// Bitcoin testnet4 (ord chain.rs Chain::Testnet4: first_inscription_height 0, jubilee_height 0; user 2026-12-11)
pub const BTC_TESTNET4: Heights = Heights { first_inscription: 0, jubilee: 0, coin: SatCoin::Bitcoin };
/// Regtest (ord's Tests: integration_test -> erste Inscription 0, Jubilee 110)
pub const REGTEST: Heights = Heights { first_inscription: 0, jubilee: 110, coin: SatCoin::Litecoin };

/// Ausgang mit seiner Inscriptions-Liste schreiben (ord: utxo_cache.insert + commit: OUTPOINT_TO_UTXO_ENTRY und
/// SEQUENCE_NUMBER_TO_SATPOINT); leere Listen werden nicht gespeichert
/// `at`: Hoehe und Position der Tx, die den Ausgang schafft (SEQUENCE_NUMBER_TO_SATPOINT als Verweis, `Loc`)
fn write_output(b: &mut Batch, at: (u32, u32), outpoint: OutPoint, inscriptions: &[u8]) -> R<()> {
  if inscriptions.is_empty() {
    return Ok(());
  }
  b.put(&key::utxo(&outpoint), inscriptions)?;
  for (sequence_number, offset) in parse_inscriptions(inscriptions)? {
    b.put(&key::satpoint(sequence_number), &Loc::of(at, SatPoint { outpoint, offset }).store())?;
  }
  Ok(())
}

/// Ein Block: index_utxo_entries (Sat-Fluss ab Genesis, wenn der Sat-Index an ist; Inscriptions ab first_inscription)
/// und, wenn eingeschaltet, der Runen-Teil (ab first_rune_height), in EINEM Batch (ein Rueckweg je Block).
/// `spent[i]` = die Muenzen der Eingaenge von Tx i.
#[allow(clippy::too_many_arguments)]
pub fn index_block(
  store: &Store,
  w: &mut chaind_core::kv::RwTxn,
  heights: Heights,
  sats: bool,
  runes: Option<Network>,
  block: &Block,
  height: u32,
  spent: &[Vec<Coin>],
) -> R<()> {
  index_block_with(store, w, heights, sats, runes, block, height, &Inputs::Coins(spent))
}

/// Skript und Hoehe des Ausgangs (txid, vout), den ein Eingang ausgibt (eigener Ord-Index: ueber den txindex, wie ord
/// per getrawtransaction); None = unbekannt
pub type Lookup<'a> = &'a dyn Fn(&Txid, u32) -> R<Option<(Vec<u8>, u32)>>;

/// Woher die Eingaenge eines Blocks kommen
pub enum Inputs<'a> {
  /// die Muenzen aus dem chaind-Index (`spent[i]` = Eingaenge von Tx i): der Ord-Sink im Index-Durchgang
  Coins(&'a [Vec<Coin>]),
  /// Schritt 4 des Index-Neubaus: der eigene Ord-Index merkt sich die Betraege selbst (Sat-Ranges bzw. `w`, wie ord
  /// OUTPOINT_TO_UTXO_ENTRY); Skript und Hoehe nur fuer das Runen-Commitment ueber `Lookup`
  Own(Lookup<'a>),
}

impl Inputs<'_> {
  fn own(&self) -> bool {
    matches!(self, Inputs::Own(_))
  }
}

/// Wie index_block, aber mit eigenen Betraegen (der eigene Ord-Index, Schritt 4)
#[allow(clippy::too_many_arguments)]
pub fn index_block_own(
  store: &Store,
  w: &mut chaind_core::kv::RwTxn,
  heights: Heights,
  sats: bool,
  runes: Option<Network>,
  block: &Block,
  height: u32,
  lookup: Lookup,
) -> R<()> {
  index_block_with(store, w, heights, sats, runes, block, height, &Inputs::Own(lookup))
}

/// Ein Block mit den Sats des Netzes der Kette (Heights::coin): alles darunter rechnet in diesem Thread mit ihnen
#[allow(clippy::too_many_arguments)]
fn index_block_with(
  store: &Store,
  w: &mut chaind_core::kv::RwTxn,
  heights: Heights,
  sats: bool,
  runes: Option<Network>,
  block: &Block,
  height: u32,
  inputs: &Inputs,
) -> R<()> {
  with_coin(heights.coin, || index_block_body(store, w, heights, sats, runes, block, height, inputs))
}

#[allow(clippy::too_many_arguments)]
fn index_block_body(
  store: &Store,
  w: &mut chaind_core::kv::RwTxn,
  heights: Heights,
  sats: bool,
  runes: Option<Network>,
  block: &Block,
  height: u32,
  inputs: &Inputs,
) -> R<()> {
  let mut b = store.batch(w, height);

  // ord: index_utxo_entries laeuft, wenn Inscriptions, Adressen oder Sats indiziert werden; mit Sats ab Genesis.
  // Mit eigenen Betraegen ohne Sat-Index muss es immer laufen: es fuehrt `w`
  if sats || height >= heights.first_inscription || inputs.own() {
    index_utxo_entries(store, &mut b, heights, sats, block, height, inputs)?;
  }

  if let Some(network) = runes {
    if height >= Rune::first_rune_height(network) {
      index_runes(&mut b, network, block, height, inputs)?;
    }
  }

  Ok(())
}

/// Ein Ausgang, den man ausgeben kann (OP_RETURN nicht)
fn spendable(script: &[u8]) -> bool {
  script.first() != Some(&0x6a)
}

/// Eigene Betraege: `w` fuer einen Ausgang schreiben
fn put_value(b: &mut Batch, outpoint: &OutPoint, value: u64, pegout: bool) -> R<()> {
  let mut v = value.to_be_bytes().to_vec();
  v.push(u8::from(pegout));
  b.put(&key::value(outpoint), &v)
}

/// Der echte Litecoin-Genesis-Block (mainnet; testnet und regtest haben dieselbe Coinbase) und der von Bitcoin testnet4
/// (rust-bitcoin genesis_block(Testnet4), Hash 00000000da84f2ba..f043), wie ord ihn aus
/// chain.genesis_block() nimmt
const GENESIS_BLOCK: &str = include_str!("genesis.hex");
const GENESIS_BLOCK_TESTNET4: &str = include_str!("genesis-testnet4.hex");

/// Der Genesis-Block des Netzes dieses Threads (ord: Chain::genesis_block): Litecoin (Kopf von mainnet) oder, mit Sats
/// von Bitcoin, testnet4 (die einzige Bitcoin-Kette mit Ord)
pub fn genesis_block() -> Block {
  let hex = match coin() {
    SatCoin::Litecoin => GENESIS_BLOCK,
    SatCoin::Bitcoin => GENESIS_BLOCK_TESTNET4,
  };
  let raw = hex_decode(hex.trim()).expect("genesis.hex");
  let header = arcade_chain::Header::parse(raw[..80].try_into().unwrap());
  // ein Tx-Zaehler-Byte (1), dann die Coinbase
  let coinbase = Tx::parse(&raw[81..]).expect("Genesis-Coinbase");
  Block { id: arcade_chain::Hash256::ZERO, header, auxpow: None, txs: vec![coinbase], sig: None, extra: Vec::new() }
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
  (0..s.len())
    .step_by(2)
    .map(|i| s.get(i..i + 2).and_then(|x| u8::from_str_radix(x, 16).ok()))
    .collect()
}

/// ord liest Block 0 mit; chaind traegt ab Block 1 ein. Mit Sat-Index traegt der Sink Block 0 beim Anlegen selbst ein
/// (Coinbase [0, 50 LTC) an den Genesis-Coinbase-Ausgang; die Inscriptions-Seite ab Hoehe 0 auf Regtest).
pub fn index_genesis(store: &Store, w: &mut chaind_core::kv::RwTxn, heights: Heights) -> R<()> {
  with_coin(heights.coin, || index_block(store, w, heights, true, None, &genesis_block(), 0, &[Vec::new()]))?;
  Ok(())
}


/// updater.rs: der Runen-Teil eines Blocks (RuneUpdater ueber alle Transaktionen, dann update)
fn index_runes(b: &mut Batch, network: Network, block: &Block, height: u32, inputs: &Inputs) -> R<()> {
  let (spent, lookup): (&[Vec<Coin>], Option<Lookup>) = match inputs {
    Inputs::Coins(s) => (s, None),
    Inputs::Own(l) => (&[], Some(*l)),
  };
  let runes = get_u64(b, &key::statistic(Statistic::Runes))?.unwrap_or(0);

  let mut rune_updater = RuneUpdater {
    b,
    block_time: block.header.time,
    burned: HashMap::new(),
    height,
    minimum: Rune::minimum_at_height(network, Height(height)),
    runes,
    lookup,
  };

  for (i, tx) in block.txs.iter().enumerate() {
    // MWEB ist nicht im Ord-Index: die HogEx-Tx (immer die letzte, die Positionen der anderen bleiben)
    if tx.hogex {
      continue;
    }
    let coins = spent.get(i).map(Vec::as_slice).unwrap_or_default();
    rune_updater.index_runes(u32::try_from(i).unwrap(), &Transaction::from_tx(tx), tx.txid.0, coins)?;
  }

  rune_updater.update()
}

/// Die Sat-Ranges eines Ausgangs schreiben (Sat-Index; Ausgaenge ohne Sats nicht, Nutzer S1)
/// `coinbase`: ihre txid kann es (vor BIP34) schon geben, dann wird ueberschrieben; jede andere ist neu
fn write_sat_ranges(b: &mut Batch, outpoint: OutPoint, sat_ranges: &[u8], coinbase: bool) -> R<()> {
  if sat_ranges.is_empty() {
    return Ok(());
  }
  if coinbase {
    b.put(&key::sat_ranges(&outpoint), sat_ranges)
  } else {
    b.put_new(&key::sat_ranges(&outpoint), sat_ranges)
  }
}

/// index_utxo_entries (Inscriptions- und Sat-Teil, ohne Adress-Index) + commit fuer einen Block
#[allow(clippy::too_many_arguments)]
fn index_utxo_entries(
  store: &Store,
  b: &mut Batch,
  heights: Heights,
  sats: bool,
  block: &Block,
  height: u32,
  inputs: &Inputs,
) -> R<()> {
  let index_inscriptions = height >= heights.first_inscription;
  let own = inputs.own();

  let mut lost_sats = get_u64(b, &key::statistic(Statistic::LostSats))?.unwrap_or(0);
  let cursed_inscription_count = get_u64(b, &key::statistic(Statistic::CursedInscriptions))?.unwrap_or(0);
  let blessed_inscription_count = get_u64(b, &key::statistic(Statistic::BlessedInscriptions))?.unwrap_or(0);
  let unbound_inscriptions = get_u64(b, &key::statistic(Statistic::UnboundInscriptions))?.unwrap_or(0);

  let next_sequence_number = match store.prefix_rev(b.w, b"S", 1)?.into_iter().next() {
    Some((k, _)) => u32::from_be_bytes(k[1..5].try_into().map_err(|_| "ord: S-Schluessel unlesbar")?) + 1,
    None => 0,
  };

  let home_inscription_count = store.count(b.w, b"M")?;

  let mut inscription_updater = InscriptionUpdater {
    b: &mut *b,
    blessed_inscription_count,
    cursed_inscription_count,
    flotsam: Vec::new(),
    height,
    home_inscription_count,
    jubilee_height: heights.jubilee,
    lost_sats,
    next_sequence_number,
    reward: Height(height).subsidy(),
    timestamp: block.header.time,
    unbound_inscriptions,
    special: BTreeMap::new(),
    tx_pos: 0,
    moves: 0,
  };

  // Updater::sat_ranges_since_flush (Statistik SatRanges)
  let mut sat_ranges_since_flush = 0u64;
  let mut coinbase_inputs = Vec::new();
  let mut lost_sat_ranges = Vec::new();

  if sats {
    let h = Height(height);
    if h.subsidy() > 0 {
      let start = h.starting_sat();
      coinbase_inputs.extend(sat_range_store((start.n(), (start + h.subsidy()).n())));
      sat_ranges_since_flush += 1;
    }
  }

  for (tx_offset, tx) in block.txs.iter().enumerate().skip(1).chain(block.txs.iter().enumerate().take(1)) {
    let txid = tx.txid.0;
    // MWEB ist nicht im Ord-Index (Nutzer 2026-12-06): die HogEx-Tx wird uebergangen (ihre Eingaenge, die Peg-ins und
    // der alte HogAddr, bleiben stehen; ihre Ausgaenge gibt es hier nicht)
    if tx.hogex {
      // eigene Betraege: die Peg-outs (Ausgaenge nach dem ersten) werden spaeter von normalen Tx ausgegeben
      if own {
        for (vout, o) in tx.outputs.iter().enumerate().skip(1) {
          if spendable(&o.script_pubkey) {
            put_value(inscription_updater.b, &OutPoint { txid, vout: u32::try_from(vout).unwrap() }, o.value, true)?;
          }
        }
      }
      continue;
    }

    let input_utxo_entries = if tx_offset == 0 {
      Vec::new()
    } else if own {
      let mut entries = Vec::with_capacity(tx.inputs.len());
      for input in &tx.inputs {
        let outpoint = OutPoint { txid: input.prevout.txid.0, vout: input.prevout.vout };
        let inscriptions = if index_inscriptions {
          let k = key::utxo(&outpoint);
          let inscriptions = inscription_updater.b.get(&k)?.unwrap_or_default();
          if !inscriptions.is_empty() {
            inscription_updater.b.delete(&k)?;
          }
          inscriptions
        } else {
          Vec::new()
        };
        let missing = || {
          format!(
            "ord: Betrag fuer {}:{} fehlt (Tx {tx_offset}, Hoehe {height})",
            crate::inscriptions::inscription_id::txid_hex(&outpoint.txid),
            outpoint.vout
          )
        };
        let ranges = if sats { inscription_updater.b.take(&key::sat_ranges(&outpoint))? } else { None };
        let (value, sat_ranges) = match ranges {
          Some(r) => (r.chunks_exact(11).map(|c| { let (s, e) = sat_range_load(c.try_into().unwrap()); e - s }).sum(), r),
          None => {
            let v = inscription_updater.b.take(&key::value(&outpoint))?.ok_or_else(missing)?;
            let value = u64::from_be_bytes(v.get(..8).and_then(|x| x.try_into().ok()).ok_or_else(missing)?);
            let pegout = v.get(8) == Some(&1);
            let r = if !sats || value == 0 {
              Vec::new()
            } else if pegout {
              unknown_sat_ranges(value)
            } else {
              return Err(missing());
            };
            (value, r)
          }
        };
        entries.push(InputEntry { value, inscriptions, sat_ranges });
      }
      entries
    } else {
      let Inputs::Coins(spent) = inputs else { unreachable!() };
      let values = spent.get(tx_offset).ok_or_else(|| format!("ord: keine Eingaenge fuer Tx {tx_offset}"))?;
      if values.len() != tx.inputs.len() {
        return Err(format!("ord: Tx {tx_offset}: {} Eingaenge, {} Muenzen", tx.inputs.len(), values.len()));
      }
      let mut entries = Vec::with_capacity(tx.inputs.len());
      for (input, coin) in tx.inputs.iter().zip(values) {
        let value = coin.value;
        let outpoint = OutPoint { txid: input.prevout.txid.0, vout: input.prevout.vout };
        // vor der ersten Inscription-Hoehe gibt es keine Inscriptions-Listen (spart die Abfrage)
        let inscriptions = if index_inscriptions {
          let k = key::utxo(&outpoint);
          let inscriptions = inscription_updater.b.get(&k)?.unwrap_or_default();
          if !inscriptions.is_empty() {
            inscription_updater.b.delete(&k)?;
          }
          inscriptions
        } else {
          Vec::new()
        };
        let sat_ranges = if sats {
          let k = key::sat_ranges(&outpoint);
          match inscription_updater.b.take(&k)? {
            Some(ranges) => ranges,
            None if value == 0 => Vec::new(),
            // ein Peg-out-Ausgang der (uebergangenen) HogEx: Sats aus MWEB, unbekannt
            None if coin.pegout => unknown_sat_ranges(value),
            None => {
              return Err(format!(
                "ord: Sat-Ranges fuer {}:{} fehlen (Tx {tx_offset}, Hoehe {height})",
                crate::inscriptions::inscription_id::txid_hex(&outpoint.txid),
                outpoint.vout
              ))
            }
          }
        } else {
          Vec::new()
        };
        entries.push(InputEntry { value, inscriptions, sat_ranges });
      }
      entries
    };

    let mut output_utxo_entries = tx.outputs.iter().map(|_| Vec::new()).collect::<Vec<Vec<u8>>>();
    let mut output_sat_ranges = tx.outputs.iter().map(|_| Vec::new()).collect::<Vec<Vec<u8>>>();

    // die MWEB-Gebuehren, die die Coinbase mit einfordert, kamen ueber die uebergangene HogEx: unbekannte Sats
    if sats && tx_offset == 0 && block.txs.iter().any(|t| t.hogex) {
      let have: u64 = coinbase_inputs.chunks_exact(11).map(|c| { let (s, e) = sat_range_load(c.try_into().unwrap()); e - s }).sum();
      let need: u64 = tx.outputs.iter().map(|o| o.value).sum();
      if need > have {
        coinbase_inputs.extend(unknown_sat_ranges(need - have));
      }
    }

    // dasselbe fuer die Inscriptions: die Belohnung reicht bis zu dem, was die Coinbase einfordert (der MWEB-Teil am Ende)
    if tx_offset == 0 && block.txs.iter().any(|t| t.hogex) {
      let need: u64 = tx.outputs.iter().map(|o| o.value).sum();
      inscription_updater.reward = inscription_updater.reward.max(need);
    }

    let input_sat_ranges: Option<Vec<&[u8]>>;
    if sats {
      let leftover_sat_ranges;

      if tx_offset == 0 {
        input_sat_ranges = Some(vec![coinbase_inputs.as_slice()]);
        leftover_sat_ranges = &mut lost_sat_ranges;
      } else {
        input_sat_ranges = Some(input_utxo_entries.iter().map(|entry| entry.sat_ranges.as_slice()).collect());
        leftover_sat_ranges = &mut coinbase_inputs;
      }

      let mut leftover = Vec::new();
      index_transaction_sats(
        inscription_updater.b,
        tx,
        txid,
        (height, u32::try_from(tx_offset).unwrap()),
        &mut output_sat_ranges,
        input_sat_ranges.as_ref().unwrap(),
        &mut leftover,
        &mut sat_ranges_since_flush,
      )?;
      // die Coinbase-Eingaenge selbst sind ausgeliehen: der Rest wird danach angehaengt
      leftover_sat_ranges.extend(leftover);
    } else {
      input_sat_ranges = None;
    }

    if index_inscriptions {
      inscription_updater.index_inscriptions(
        tx,
        txid,
        u32::try_from(tx_offset).unwrap(),
        &input_utxo_entries,
        &mut output_utxo_entries,
        input_sat_ranges.as_ref(),
      )?;
    }

    for (vout, (output_utxo_entry, sat_ranges)) in output_utxo_entries.into_iter().zip(output_sat_ranges).enumerate() {
      let vout = u32::try_from(vout).unwrap();
      write_output(inscription_updater.b, (height, u32::try_from(tx_offset).unwrap()), OutPoint { txid, vout }, &output_utxo_entry)?;
      // eigene Betraege: `w`, wo die Sat-Ranges den Betrag nicht tragen (ohne Sat-Index immer, sonst Betrag 0)
      let o = &tx.outputs[vout as usize];
      if own && spendable(&o.script_pubkey) && (!sats || sat_ranges.is_empty()) {
        put_value(inscription_updater.b, &OutPoint { txid, vout }, o.value, false)?;
      }
      write_sat_ranges(inscription_updater.b, OutPoint { txid, vout }, &sat_ranges, tx_offset == 0)?;
    }
  }

  let special = std::mem::take(&mut inscription_updater.special);
  let inscription_lost_sats = inscription_updater.lost_sats;
  let cursed = inscription_updater.cursed_inscription_count;
  let blessed = inscription_updater.blessed_inscription_count;
  let unbound = inscription_updater.unbound_inscriptions;
  let next = inscription_updater.next_sequence_number;

  if index_inscriptions {
    b.put(&key::height_last(height), &next.to_be_bytes())?;
  }

  // unbekannte Sats (MWEB) gehen nicht verloren, sie sind nie bekannt gewesen
  let lost_sat_ranges: Vec<u8> = lost_sat_ranges.chunks_exact(11).filter(|c| !is_unknown_sat(sat_range_load((*c).try_into().unwrap()).0)).flatten().copied().collect();
  if !lost_sat_ranges.is_empty() {
    // der Lost-Ausgang (OutPoint null) wird mehrfach beschrieben: die neuen Ranges an die bestehenden anhaengen
    // (commit: UtxoEntryBuf::merged)
    for chunk in lost_sat_ranges.chunks_exact(11) {
      let (start, end) = sat_range_load(chunk.try_into().unwrap());
      if !Sat(start).common() {
        b.put(&key::sat_satpoint(start), &Loc::Special(SatPoint { outpoint: OutPoint::null(), offset: lost_sats }).store())?;
      }

      lost_sats += end - start;
    }

    let k = key::sat_ranges(&OutPoint::null());
    let mut merged = b.get(&k)?.unwrap_or_default();
    merged.extend(&lost_sat_ranges);
    b.put(&k, &merged)?;
  }

  // commit(): die besonderen Ausgaenge mit dem bestehenden Eintrag zusammenlegen (UtxoEntryBuf::merged)
  for (outpoint, entry) in special {
    let mut merged = b.get(&key::utxo(&outpoint))?.unwrap_or_default();
    merged.extend(entry);
    // nur null und unbound (keine Tx: der Verweis ist Loc::Special)
    write_output(b, (u32::MAX, 0), outpoint, &merged)?;
  }

  // eigene Betraege ohne Sat-Index unter der ersten Inscription-Hoehe: der Durchgang lief nur fuer `w`; ord liefe hier
  // gar nicht und schriebe keine Statistik
  if own && !sats && !index_inscriptions {
    return Ok(());
  }

  let lost = if sats { lost_sats } else { inscription_lost_sats };
  b.put(&key::statistic(Statistic::LostSats), &lost.to_be_bytes())?;
  b.put(&key::statistic(Statistic::CursedInscriptions), &cursed.to_be_bytes())?;
  b.put(&key::statistic(Statistic::BlessedInscriptions), &blessed.to_be_bytes())?;
  b.put(&key::statistic(Statistic::UnboundInscriptions), &unbound.to_be_bytes())?;

  if sat_ranges_since_flush > 0 {
    // commit(): Index::increment_statistic(SatRanges)
    let k = key::statistic(Statistic::SatRanges);
    let n = get_u64(b, &k)?.unwrap_or(0) + sat_ranges_since_flush;
    b.put(&k, &n.to_be_bytes())?;
  }

  Ok(())
}

/// Updater::index_transaction_sats: die Ranges der Eingaenge der Reihe nach auf die Ausgaenge verteilen, der Rest
/// (Gebuehr) nach `leftover_sat_ranges`
fn index_transaction_sats(
  b: &mut Batch,
  tx: &Tx,
  txid: Txid,
  // Hoehe und Position der Tx (Verweis fuer SAT_TO_SATPOINT)
  at: (u32, u32),
  output_sat_ranges: &mut [Vec<u8>],
  input_sat_ranges: &[&[u8]],
  leftover_sat_ranges: &mut Vec<u8>,
  sat_ranges_since_flush: &mut u64,
) -> R<()> {
  let mut pending_input_sat_range = None;
  let mut input_sat_ranges_iter = input_sat_ranges.iter().flat_map(|slice| slice.chunks_exact(11));

  for (vout, output) in tx.outputs.iter().enumerate() {
    let outpoint = OutPoint { vout: vout.try_into().unwrap(), txid };

    let mut remaining = output.value;
    while remaining > 0 {
      let range = match pending_input_sat_range.take() {
        Some(range) => range,
        None => sat_range_load(
          input_sat_ranges_iter
            .next()
            .ok_or("ord: insufficient inputs for transaction outputs")?
            .try_into()
            .unwrap(),
        ),
      };

      if !is_unknown_sat(range.0) && !Sat(range.0).common() {
        b.put(&key::sat_satpoint(range.0), &Loc::of(at, SatPoint { outpoint, offset: output.value - remaining }).store())?;
      }

      let count = range.1 - range.0;

      let assigned = if count > remaining {
        *sat_ranges_since_flush += 1;
        let middle = range.0 + remaining;
        pending_input_sat_range = Some((middle, range.1));
        (range.0, middle)
      } else {
        range
      };

      output_sat_ranges[vout].extend_from_slice(&sat_range_store(assigned));

      remaining -= assigned.1 - assigned.0;
    }
  }

  if let Some(range) = pending_input_sat_range {
    leftover_sat_ranges.extend(&sat_range_store(range));
  }
  leftover_sat_ranges.extend(input_sat_ranges_iter.flatten());

  Ok(())
}

/// Der Genesis-Block von Bitcoin testnet4 (tBTC mit Sat-Index, 2026-12-11)
#[cfg(test)]
mod genesis_testnet4 {
  use super::*;

  #[test]
  fn is_the_one_of_the_chain() {
    let b = with_coin(SatCoin::Bitcoin, genesis_block);
    let raw = hex_decode(GENESIS_BLOCK_TESTNET4.trim()).unwrap();
    let id = arcade_chain::pow::pow_hash(arcade_chain::pow::PowAlgo::Sha256d, raw[..80].try_into().unwrap());
    assert_eq!(id.to_hex(), "00000000da84f2bafbbc53dee25a72ae507ff4914b867c565be350b0da8bf043");
    assert_eq!(b.header.time, 1_714_777_860);
    assert_eq!(b.txs.len(), 1);
    assert_eq!(b.txs[0].outputs[0].value, 50 * crate::sat::COIN_VALUE);
    // without with_coin still Litecoin's
    assert_ne!(genesis_block().header.time, 1_714_777_860);
  }
}
