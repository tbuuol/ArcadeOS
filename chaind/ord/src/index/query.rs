//! Lese-Seite des Index (ord src/index.rs: get_inscription_entry, get_inscription_satpoint_by_id, inscription_exists,
//! get_inscription_by_id, get_inscriptions_for_output, get_inscriptions_paginated, get_parents_by_inscription_id,
//! statistic). Grundlage fuer die JSON-Methoden (Schritt 3) und fuer die portierten Tests.

use super::entry::{is_special_outpoint, key, sat_range_load, InscriptionEntry, Loc, OutPoint, SatPoint, Statistic};
use crate::Sat;
use super::updater::parse_inscriptions;
use super::rune_entry::{rune_id_load, RuneEntry};
use super::rune_updater::decode_rune_balance;
use super::OrdSink;
use crate::runes::{Pile, Rune, RuneId, SpacedRune};
use std::collections::BTreeMap;
use crate::inscriptions::{Inscription, InscriptionId, ParsedEnvelope};
use chaind_core::sink::BlockSource;
use chaind_core::kv::RoTxn;

type R<T> = Result<T, String>;

fn be_u32(v: &[u8]) -> R<u32> {
  v.try_into().map(u32::from_be_bytes).map_err(|_| "ord: Zahl unlesbar".to_string())
}

impl OrdSink {
  /// Lesend auf den Tabellen arbeiten
  pub fn read<T>(&self, f: impl FnOnce(&RoTxn, &super::store::Store) -> R<T>) -> R<T> {
    let (_, store) = self.db()?;
    // Platte + RAM-Schicht (die festgehaltene des Aufrufs, sonst die aktuelle)
    let r = self.read_txn()?;
    f(&r, store)
  }

  pub fn sequence_number(&self, inscription_id: InscriptionId) -> R<Option<u32>> {
    self.read(|r, s| s.get(r, &key::id(&inscription_id))?.map(|v| be_u32(&v)).transpose())
  }

  fn entry_by_sequence_number(r: &RoTxn, s: &super::store::Store, sequence_number: u32) -> R<InscriptionEntry> {
    let v = s.get(r, &key::entry(sequence_number))?.ok_or_else(|| format!("ord: Inscription {sequence_number} fehlt"))?;
    InscriptionEntry::load(&v).ok_or_else(|| format!("ord: Inscription {sequence_number} unlesbar"))
  }

  pub fn get_inscription_entry(&self, inscription_id: InscriptionId) -> R<Option<InscriptionEntry>> {
    self.read(|r, s| {
      let Some(sequence_number) = s.get(r, &key::id(&inscription_id))?.map(|v| be_u32(&v)).transpose()? else {
        return Ok(None);
      };
      s.get(r, &key::entry(sequence_number))?
        .map(|v| InscriptionEntry::load(&v).ok_or_else(|| "ord: Eintrag unlesbar".to_string()))
        .transpose()
    })
  }

  pub fn get_inscription_satpoint_by_id(&self, inscription_id: InscriptionId) -> R<Option<SatPoint>> {
    self.read(|r, s| {
      let Some(sequence_number) = s.get(r, &key::id(&inscription_id))?.map(|v| be_u32(&v)).transpose()? else {
        return Ok(None);
      };
      s.get(r, &key::satpoint(sequence_number))?
        .map(|v| self.satpoint_of(&v))
        .transpose()
    })
  }

  pub fn inscription_exists(&self, inscription_id: InscriptionId) -> R<bool> {
    Ok(self.sequence_number(inscription_id)?.is_some())
  }

  /// Die Id einer Inscription: die txid ihrer Reveal-Tx aus dem Rohblock (der Eintrag haelt nur den Verweis)
  pub fn id_of(&self, entry: &InscriptionEntry) -> R<InscriptionId> {
    entry.id(&|height, pos| self.txid_at(height, pos))
  }

  /// Ein gespeicherter Ort (SEQUENCE_NUMBER_TO_SATPOINT, SAT_TO_SATPOINT) als SatPoint, die txid aus dem Rohblock
  pub fn satpoint_of(&self, v: &[u8]) -> R<SatPoint> {
    Loc::load(v).ok_or("ord: SatPoint unlesbar")?.satpoint(&|height, pos| self.txid_at(height, pos))
  }

  /// Wo die Tx eines Ausgangs liegt (Hoehe, Position), soweit der Ord-Index sie kennt: ueber die Inscriptions auf einem
  /// ihrer Ausgaenge, sonst ueber seltene Sats darauf (Sat-Index). Statt der frueheren Tabelle X (Nutzer 2026-12-07:
  /// eine Inscription kennt zwei Txs, ihre Genesis und ihren jetzigen Ort); eine Tx, deren Ausgaenge der Ord-Index
  /// nicht mehr fuehrt, ist hier unbekannt (wie bei ord ohne txindex).
  pub fn locate(&self, outpoint: OutPoint) -> R<Option<(u32, u32)>> {
    if is_special_outpoint(outpoint) {
      return Ok(None);
    }
    // die Schluessel U/R: Vorsilbe, txid, Ausgang -> alle Ausgaenge dieser Tx liegen beieinander
    let same_tx = |k: Vec<u8>| k[..33].to_vec();
    let found = self.read(|r, s| {
      for (_, entry) in s.prefix(r, &same_tx(key::utxo(&outpoint)))? {
        if let Some((sequence_number, _)) = parse_inscriptions(&entry)?.first() {
          if let Some(v) = s.get(r, &key::satpoint(*sequence_number))? {
            if let Some(at) = Loc::load(&v).ok_or("ord: SatPoint unlesbar")?.tx() {
              return Ok(Some(at));
            }
          }
        }
      }
      for (k, ranges) in s.prefix(r, &same_tx(key::sat_ranges(&outpoint)))? {
        let vout = be_u32(&k[33..37])?;
        for c in ranges.chunks_exact(11) {
          let (start, _) = sat_range_load(c.try_into().unwrap());
          if let Some(v) = s.get(r, &key::sat_satpoint(start))? {
            let loc = Loc::load(&v).ok_or("ord: SatPoint unlesbar")?;
            if matches!(loc, Loc::At { vout: v, .. } if v == vout) {
              return Ok(loc.tx());
            }
          }
        }
      }
      Ok(None)
    })?;
    // der Verweis muss wirklich auf diese Tx zeigen
    Ok(match found {
      Some((height, pos)) if self.txid_at(height, pos)? == outpoint.txid => Some((height, pos)),
      _ => None,
    })
  }

  /// get_inscription_by_id: die Reveal-Tx aus dem Rohblock (Verweis im Eintrag, statt get_transaction per txindex)
  pub fn get_inscription_by_id(&self, inscription_id: InscriptionId, blocks: &dyn BlockSource) -> R<Option<Inscription>> {
    let Some(entry) = self.get_inscription_entry(inscription_id)? else {
      return Ok(None);
    };
    let (height, position) = (entry.height, entry.tx);
    let Some(block) = blocks.block(height) else {
      return Ok(None);
    };
    let Some(tx) = block.txs.get(position as usize) else {
      return Ok(None);
    };
    if tx.txid.0 != inscription_id.txid {
      return Err(format!("ord: Tx {height}/{position} ist nicht die erwartete"));
    }
    let witnesses: Vec<&[Vec<u8>]> = tx.inputs.iter().map(|i| i.witness.as_slice()).collect();
    Ok(ParsedEnvelope::from_witnesses(&witnesses).into_iter().nth(inscription_id.index as usize).map(|envelope| envelope.payload))
  }

  /// inscriptions_on_output (mit index_inscriptions): nach Sequenznummer sortiert
  pub fn get_inscriptions_on_output_with_satpoints(&self, outpoint: OutPoint) -> R<Option<Vec<(SatPoint, InscriptionId)>>> {
    self.read(|r, s| {
      let Some(utxo_entry) = s.get(r, &key::utxo(&outpoint))? else {
        return Ok(Some(Vec::new()));
      };

      let mut inscriptions = parse_inscriptions(&utxo_entry)?;

      inscriptions.sort_by_key(|(sequence_number, _)| *sequence_number);

      inscriptions
        .into_iter()
        .map(|(sequence_number, offset)| {
          let entry = Self::entry_by_sequence_number(r, s, sequence_number)?;
          let satpoint = SatPoint { outpoint, offset };
          Ok((satpoint, self.id_of(&entry)?))
        })
        .collect::<R<_>>()
        .map(Some)
    })
  }

  pub fn get_inscriptions_for_output(&self, outpoint: OutPoint) -> R<Option<Vec<InscriptionId>>> {
    let Some(inscriptions) = self.get_inscriptions_on_output_with_satpoints(outpoint)? else {
      return Ok(None);
    };

    Ok(Some(inscriptions.iter().map(|(_satpoint, inscription_id)| *inscription_id).collect()))
  }

  pub fn get_inscriptions_paginated(&self, page_size: u32, page_index: u32) -> R<(Vec<InscriptionId>, bool)> {
    self.read(|r, s| {
      let last = match s.prefix_rev(r, b"S", 1)?.into_iter().next() {
        Some((k, _)) => be_u32(&k[1..])?,
        None => 0,
      };

      let start = last.saturating_sub(page_size.saturating_mul(page_index));

      let end = start.saturating_sub(page_size);

      let mut inscriptions = Vec::new();
      for n in (end..=start).rev() {
        if let Some(v) = s.get(r, &key::entry(n))? {
          inscriptions.push(self.id_of(&InscriptionEntry::load(&v).ok_or("ord: Eintrag unlesbar")?)?);
        }
      }

      let more = u32::try_from(inscriptions.len()).unwrap_or(u32::MAX) > page_size;

      if more {
        inscriptions.pop();
      }

      Ok((inscriptions, more))
    })
  }

  pub fn get_parents_by_inscription_id(&self, inscription_id: InscriptionId) -> R<Vec<InscriptionId>> {
    self.read(|r, s| {
      let sequence_number = be_u32(&s.get(r, &key::id(&inscription_id))?.ok_or("ord: Inscription unbekannt")?)?;
      let parent_sequences = Self::entry_by_sequence_number(r, s, sequence_number)?.parents;
      parent_sequences
        .into_iter()
        .map(|parent_sequence_number| Ok(self.id_of(&Self::entry_by_sequence_number(r, s, parent_sequence_number)?)?))
        .collect()
    })
  }

  pub fn get_inscription_id_by_inscription_number(&self, inscription_number: i32) -> R<Option<InscriptionId>> {
    self.read(|r, s| {
      let Some(sequence_number) = s.get(r, &key::number(inscription_number))?.map(|v| be_u32(&v)).transpose()? else {
        return Ok(None);
      };
      s.get(r, &key::entry(sequence_number))?
        .map(|v| self.id_of(&InscriptionEntry::load(&v).ok_or("ord: Eintrag unlesbar")?))
        .transpose()
    })
  }

  pub fn get_children_by_inscription_id(&self, inscription_id: InscriptionId) -> R<Vec<InscriptionId>> {
    let Some(sequence_number) = self.sequence_number(inscription_id)? else {
      return Ok(Vec::new());
    };

    self.get_children_by_sequence_number_paginated(sequence_number, usize::MAX, 0).map(|(children, _more)| children)
  }

  /// SEQUENCE_NUMBER_TO_CHILDREN (Multimap: Kinder nach Sequenznummer sortiert)
  pub fn get_children_by_sequence_number_paginated(
    &self,
    sequence_number: u32,
    page_size: usize,
    page_index: usize,
  ) -> R<(Vec<InscriptionId>, bool)> {
    self.read(|r, s| {
      let mut children = s
        .prefix(r, &key::child(sequence_number, 0)[..5])?
        .into_iter()
        .skip(page_index.saturating_mul(page_size))
        .take(page_size.saturating_add(1))
        .map(|(k, _)| Ok(self.id_of(&Self::entry_by_sequence_number(r, s, be_u32(&k[5..9])?)?)?))
        .collect::<R<Vec<InscriptionId>>>()?;

      let more = children.len() > page_size;

      if more {
        children.pop();
      }

      Ok((children, more))
    })
  }

  pub fn statistic(&self, statistic: Statistic) -> R<u64> {
    self.read(|r, s| {
      Ok(
        s.get(r, &key::statistic(statistic))?
          .and_then(|v| v.as_slice().try_into().ok().map(u64::from_be_bytes))
          .unwrap_or_default(),
      )
    })
  }

  /// Die Inscriptions-Liste eines Ausgangs (seq, offset) wie gespeichert
  pub fn utxo_inscriptions(&self, outpoint: OutPoint) -> R<Vec<(u32, u64)>> {
    self.read(|r, s| parse_inscriptions(&s.get(r, &key::utxo(&outpoint))?.unwrap_or_default()))
  }

  pub fn sequence_number_satpoint(&self, sequence_number: u32) -> R<Option<SatPoint>> {
    self.read(|r, s| {
      s.get(r, &key::satpoint(sequence_number))?
        .map(|v| self.satpoint_of(&v))
        .transpose()
    })
  }

  // ---------------------------------------------------------------- Sat-Index (Schritt 7, ord index.rs)

  /// Index::list: die Sat-Ranges eines Ausgangs; None ohne Sat-Index oder wenn der Ausgang nicht in ord's UTXO-Tabelle
  /// stuende. Ausgaenge ohne Sats speichert dieser Index nicht (Nutzer S1): `unspent` sagt, ob der Ausgang
  /// unverbraucht im Index steht (dann [] wie bei ord); die besonderen Ausgaenge (null, unbound) hat ord, sobald etwas
  /// dorthin ging (Sats oder Inscriptions).
  pub fn list(&self, outpoint: OutPoint, unspent: bool) -> R<Option<Vec<(u64, u64)>>> {
    if !self.has_sat_index() {
      return Ok(None);
    }
    self.read(|r, s| {
      if let Some(ranges) = s.get(r, &key::sat_ranges(&outpoint))? {
        // unbekannte Sats (aus MWEB, siehe entry::UNKNOWN_SAT) werden nicht gemeldet
        return Ok(Some(ranges.chunks_exact(11).map(|c| sat_range_load(c.try_into().unwrap())).filter(|(s, _)| !super::entry::is_unknown_sat(*s)).collect()));
      }
      let present = if is_special_outpoint(outpoint) { s.get(r, &key::utxo(&outpoint))?.is_some() } else { unspent };
      Ok(present.then(Vec::new))
    })
  }

  /// Index::rare_sat_satpoint
  pub fn rare_sat_satpoint(&self, sat: Sat) -> R<Option<SatPoint>> {
    self.read(|r, s| {
      s.get(r, &key::sat_satpoint(sat.n()))?
        .map(|v| self.satpoint_of(&v))
        .transpose()
    })
  }

  /// Index::rare_sat_satpoints (alle, nach Sat)
  pub fn rare_sat_satpoints(&self) -> R<Vec<(Sat, SatPoint)>> {
    self.read(|r, s| {
      s.prefix(r, b"a")?
        .into_iter()
        .map(|(k, v)| {
          let sat = u64::from_be_bytes(k.get(1..9).and_then(|x| x.try_into().ok()).ok_or("ord: Sat-Schluessel unlesbar")?);
          Ok((Sat(sat), self.satpoint_of(&v)?))
        })
        .collect()
    })
  }

  /// Index::rare_sat_satpoints seitenweise (ord_rare, Nutzer 2026-12-06 "Mit Seiten bauen"): ab dem Sat nach `after`,
  /// hoechstens `limit`; true = es folgen weitere
  pub fn rare_sat_satpoints_after(&self, after: Option<Sat>, limit: usize) -> R<(Vec<(Sat, SatPoint)>, bool)> {
    self.read(|r, s| {
      let lower = match after {
        Some(sat) => match sat.n().checked_add(1) {
          Some(n) => key::sat_satpoint(n),
          None => return Ok((Vec::new(), false)),
        },
        None => b"a".to_vec(),
      };
      let mut rows = Vec::new();
      let mut more = false;
      let mut failed = None;
      s.visit(r, &lower, std::ops::Bound::Excluded(b"b"), false, &mut |k, v| {
        if rows.len() == limit {
          more = true;
          return Ok(false);
        }
        let sat = k.get(1..9).and_then(|x| x.try_into().ok()).map(u64::from_be_bytes);
        match (sat, self.satpoint_of(v).ok()) {
          (Some(sat), Some(satpoint)) => rows.push((Sat(sat), satpoint)),
          _ => {
            failed = Some("ord: seltener Sat unlesbar".to_string());
            return Ok(false);
          }
        }
        Ok(true)
      })?;
      if let Some(e) = failed {
        return Err(e);
      }
      Ok((rows, more))
    })
  }

  /// SAT_TO_SEQUENCE_NUMBER.get(sat): die Sequenzen auf einem Sat, aufsteigend
  fn sat_sequence_numbers(r: &RoTxn, s: &super::store::Store, sat: Sat) -> R<Vec<u32>> {
    s.prefix(r, &key::sat_sequence(sat.n(), 0)[..9])?.into_iter().map(|(k, _)| be_u32(&k[9..13])).collect()
  }

  /// Index::get_inscription_ids_by_sat
  pub fn get_inscription_ids_by_sat(&self, sat: Sat) -> R<Vec<InscriptionId>> {
    self.read(|r, s| {
      Self::sat_sequence_numbers(r, s, sat)?
        .into_iter()
        .map(|n| Ok(self.id_of(&Self::entry_by_sequence_number(r, s, n)?)?))
        .collect()
    })
  }

  /// Index::get_inscription_ids_by_sat_paginated
  pub fn get_inscription_ids_by_sat_paginated(&self, sat: Sat, page_size: u64, page_index: u64) -> R<(Vec<InscriptionId>, bool)> {
    self.read(|r, s| {
      let mut ids = Self::sat_sequence_numbers(r, s, sat)?
        .into_iter()
        .skip(usize::try_from(page_index.saturating_mul(page_size)).unwrap_or(usize::MAX))
        .take(usize::try_from(page_size.saturating_add(1)).unwrap_or(usize::MAX))
        .map(|n| Ok(self.id_of(&Self::entry_by_sequence_number(r, s, n)?)?))
        .collect::<R<Vec<InscriptionId>>>()?;

      let more = ids.len() as u64 > page_size;

      if more {
        ids.pop();
      }

      Ok((ids, more))
    })
  }

  /// Index::get_inscription_id_by_sat_indexed (negativer Index: von hinten)
  pub fn get_inscription_id_by_sat_indexed(&self, sat: Sat, inscription_index: isize) -> R<Option<InscriptionId>> {
    self.read(|r, s| {
      let numbers = Self::sat_sequence_numbers(r, s, sat)?;
      let n = if inscription_index < 0 {
        numbers.iter().nth_back((inscription_index + 1).unsigned_abs())
      } else {
        numbers.get(inscription_index.unsigned_abs())
      };
      n.map(|n| Ok(self.id_of(&Self::entry_by_sequence_number(r, s, *n)?)?)).transpose()
    })
  }

  /// inscription_info mit query::Inscription::Sat: die erste Sequenz auf dem Sat
  pub fn first_sequence_number_on_sat(&self, sat: Sat) -> R<Option<u32>> {
    self.read(|r, s| Ok(Self::sat_sequence_numbers(r, s, sat)?.into_iter().next()))
  }

  // ---------------------------------------------------------------- Runen (ord index.rs)

  /// Index::runes: alle Runen nach RuneId
  pub fn runes(&self) -> R<Vec<(RuneId, RuneEntry)>> {
    self.read(|r, s| {
      s.prefix(r, b"r")?
        .into_iter()
        .map(|(k, v)| {
          Ok((
            rune_id_load(&k[1..]).ok_or("ord: RuneId unlesbar")?,
            RuneEntry::load(&v).ok_or("ord: RuneEntry unlesbar")?,
          ))
        })
        .collect()
    })
  }

  /// Index::runes_paginated: neueste zuerst
  pub fn runes_paginated(&self, page_size: usize, page_index: usize) -> R<(Vec<(RuneId, RuneEntry)>, bool)> {
    let entries = self
      .runes()?
      .into_iter()
      .rev()
      .skip(page_index.saturating_mul(page_size))
      .take(page_size.saturating_add(1))
      .collect::<Vec<_>>();

    let more = entries.len() > page_size;

    // wie ord: die Liste behaelt den ueberzaehligen Eintrag (der Server schneidet nicht ab)

    Ok((entries, more))
  }

  pub fn rune_entry(&self, id: RuneId) -> R<Option<RuneEntry>> {
    self.read(|r, s| s.get(r, &key::rune_entry(id))?.map(|v| RuneEntry::load(&v).ok_or_else(|| "ord: RuneEntry unlesbar".to_string())).transpose())
  }

  /// Index::get_rune_by_number: die n-te Rune nach RuneId
  pub fn get_rune_by_number(&self, number: usize) -> R<Option<Rune>> {
    Ok(self.runes()?.into_iter().nth(number).map(|(_, entry)| entry.spaced_rune.rune))
  }

  /// Index::get_rune_by_id
  pub fn get_rune_by_id(&self, id: RuneId) -> R<Option<Rune>> {
    Ok(self.rune_entry(id)?.map(|entry| entry.spaced_rune.rune))
  }

  /// Index::rune: (Id, Eintrag, Eltern-Inscription = <etching>i0, wenn es sie gibt)
  pub fn rune(&self, rune: Rune) -> R<Option<(RuneId, RuneEntry, Option<InscriptionId>)>> {
    self.read(|r, s| {
      let Some(id) = s.get(r, &key::rune_to_id(rune))? else {
        return Ok(None);
      };
      let id = rune_id_load(&id).ok_or("ord: RuneId unlesbar")?;
      let entry = RuneEntry::load(&s.get(r, &key::rune_entry(id))?.ok_or("ord: RuneEntry fehlt")?).ok_or("ord: RuneEntry unlesbar")?;
      let parent = InscriptionId { txid: entry.etching, index: 0 };
      let parent = s.get(r, &key::id(&parent))?.is_some().then_some(parent);
      Ok(Some((id, entry, parent)))
    })
  }

  /// Index::get_rune_balances: alle Ausgaenge mit Runen (sortiert nach Ausgang)
  pub fn get_rune_balances(&self) -> R<Vec<(OutPoint, Vec<(RuneId, u128)>)>> {
    self.read(|r, s| {
      s.prefix(r, b"b")?
        .into_iter()
        .map(|(k, v)| {
          let outpoint = OutPoint::load(&k[1..]).ok_or("ord: Ausgang unlesbar")?;
          let mut balances = Vec::new();
          let mut i = 0;
          while i < v.len() {
            let ((id, balance), length) = decode_rune_balance(&v[i..])?;
            i += length;
            balances.push((id, balance));
          }
          Ok((outpoint, balances))
        })
        .collect()
    })
  }

  /// Index::get_rune_balances_for_output: None ohne Runen-Index, sonst SpacedRune -> Pile (sortiert)
  pub fn get_rune_balances_for_output(&self, outpoint: OutPoint) -> R<Option<BTreeMap<SpacedRune, Pile>>> {
    if !self.has_rune_index() {
      return Ok(None);
    }
    self.read(|r, s| {
      let Some(buffer) = s.get(r, &key::rune_balances(&outpoint))? else {
        return Ok(Some(BTreeMap::new()));
      };
      let mut balances = BTreeMap::new();
      let mut i = 0;
      while i < buffer.len() {
        let ((id, amount), length) = decode_rune_balance(&buffer[i..])?;
        i += length;
        let entry = RuneEntry::load(&s.get(r, &key::rune_entry(id))?.ok_or("ord: RuneEntry fehlt")?).ok_or("ord: RuneEntry unlesbar")?;
        balances.insert(entry.spaced_rune, Pile { amount, divisibility: entry.divisibility, symbol: entry.symbol });
      }
      Ok(Some(balances))
    })
  }

  /// Index::get_runes_in_block
  pub fn get_runes_in_block(&self, block_height: u64) -> R<Vec<SpacedRune>> {
    self.read(|r, s| {
      let mut pre = vec![b'r'];
      pre.extend(block_height.to_be_bytes());
      s.prefix(r, &pre)?
        .into_iter()
        .map(|(_, v)| Ok(RuneEntry::load(&v).ok_or("ord: RuneEntry unlesbar")?.spaced_rune))
        .collect()
    })
  }

  /// SEQUENCE_NUMBER_TO_RUNE_ID: die Rune, die eine Inscription geaetzt hat
  pub fn rune_of_sequence(&self, sequence_number: u32) -> R<Option<SpacedRune>> {
    self.read(|r, s| {
      let Some(id) = s.get(r, &key::sequence_rune(sequence_number))? else {
        return Ok(None);
      };
      let id = rune_id_load(&id).ok_or("ord: RuneId unlesbar")?;
      Ok(s.get(r, &key::rune_entry(id))?.and_then(|v| RuneEntry::load(&v)).map(|e| e.spaced_rune))
    })
  }
}
