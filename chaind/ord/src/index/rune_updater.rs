//! `src/index/updater/rune_updater.rs` (ord-litecoin 0.29.1), Zeile fuer Zeile; Event-Sender entfaellt. Statt der
//! redb-Tabellen die Schluessel der Tabelle `ord` (key::rune_*), statt der RPC-Abfrage der Commit-Tx (Skript des
//! Ausgangs, Hoehe ihres Blocks) die ausgegebene Muenze aus chaind (`spent`: Skript und Hoehe).

use super::entry::{key, OutPoint, Statistic};
use super::lot::Lot;
use super::rune_entry::{rune_id_store, RuneEntry};
use super::store::Batch;
use crate::inscriptions::inscription_id::Txid;
use crate::inscriptions::InscriptionId;
use crate::runes::{Artifact, Edict, Etching, Rune, RuneId, Runestone, SpacedRune, Transaction};
use crate::script::{self, Instruction};
use crate::varint;
use chaind_core::mempool::Coin;
use std::collections::HashMap;

type R<T> = Result<T, String>;

/// Index::encode_rune_balance
pub fn encode_rune_balance(id: RuneId, balance: u128, buffer: &mut Vec<u8>) {
  varint::encode_to_vec(id.block.into(), buffer);
  varint::encode_to_vec(id.tx.into(), buffer);
  varint::encode_to_vec(balance, buffer);
}

/// Index::decode_rune_balance
pub fn decode_rune_balance(buffer: &[u8]) -> R<((RuneId, u128), usize)> {
  let e = |x: varint::Error| format!("ord: Runen-Saldo unlesbar: {x}");
  let mut len = 0;
  let (block, block_len) = varint::decode(&buffer[len..]).map_err(e)?;
  len += block_len;
  let (tx, tx_len) = varint::decode(&buffer[len..]).map_err(e)?;
  len += tx_len;
  let id = RuneId {
    block: block.try_into().map_err(|_| "ord: RuneId-Block zu gross")?,
    tx: tx.try_into().map_err(|_| "ord: RuneId-Tx zu gross")?,
  };
  let (balance, balance_len) = varint::decode(&buffer[len..]).map_err(e)?;
  len += balance_len;
  Ok(((id, balance), len))
}

fn get_u64(b: &Batch, k: &[u8]) -> R<Option<u64>> {
  b.get(k)?
    .map(|v| v.as_slice().try_into().map(u64::from_be_bytes).map_err(|_| "ord: Zahl unlesbar".to_string()))
    .transpose()
}

fn load_entry(v: &[u8]) -> R<RuneEntry> {
  RuneEntry::load(v).ok_or_else(|| "ord: RuneEntry unlesbar".to_string())
}

/// Script::is_op_return
pub fn is_op_return(script: &[u8]) -> bool {
  script.first() == Some(&script::OP_RETURN)
}

/// Script::is_p2tr
pub fn is_p2tr(script: &[u8]) -> bool {
  script.len() == 34 && script[0] == script::OP_PUSHNUM_1 && script[1] == 0x20
}

pub struct RuneUpdater<'a, 'b, 't> {
  pub b: &'a mut Batch<'b, 't>,
  pub block_time: u32,
  pub burned: HashMap<RuneId, Lot>,
  pub height: u32,
  pub minimum: Rune,
  pub runes: u64,
  /// eigener Ord-Index (Schritt 4): Skript und Hoehe einer ausgegebenen Muenze fuer das Commitment, wenn `spent` leer ist
  pub lookup: Option<super::updater::Lookup<'a>>,
}

impl RuneUpdater<'_, '_, '_> {
  /// `spent` = die Muenzen der Eingaenge dieser Tx (leer fuer die Coinbase)
  pub fn index_runes(&mut self, tx_index: u32, tx: &Transaction, txid: Txid, spent: &[Coin]) -> R<()> {
    let artifact = Runestone::decipher(tx);

    let mut unallocated = self.unallocated(tx)?;

    let mut allocated: Vec<HashMap<RuneId, Lot>> = vec![HashMap::new(); tx.output.len()];

    if let Some(artifact) = &artifact {
      if let Some(id) = artifact.mint() {
        if let Some(amount) = self.mint(id)? {
          *unallocated.entry(id).or_default() += amount;
        }
      }

      let etched = self.etched(tx_index, tx, artifact, spent)?;

      if let Artifact::Runestone(runestone) = artifact {
        if let Some((id, ..)) = etched {
          *unallocated.entry(id).or_default() += runestone.etching.unwrap().premine.unwrap_or_default();
        }

        for Edict { id, amount, output } in runestone.edicts.iter().copied() {
          let amount = Lot(amount);

          // edicts with output values greater than the number of outputs
          // should never be produced by the edict parser
          let output = usize::try_from(output).unwrap();
          assert!(output <= tx.output.len());

          let id = if id == RuneId::default() {
            let Some((id, ..)) = etched else {
              continue;
            };

            id
          } else {
            id
          };

          let Some(balance) = unallocated.get_mut(&id) else {
            continue;
          };

          let mut allocate = |balance: &mut Lot, amount: Lot, output: usize| {
            if amount > 0 {
              *balance -= amount;
              *allocated[output].entry(id).or_default() += amount;
            }
          };

          if output == tx.output.len() {
            // find non-OP_RETURN outputs
            let destinations = tx
              .output
              .iter()
              .enumerate()
              .filter_map(|(output, tx_out)| (!is_op_return(tx_out.script_pubkey.as_bytes())).then_some(output))
              .collect::<Vec<usize>>();

            if !destinations.is_empty() {
              if amount == 0 {
                // if amount is zero, divide balance between eligible outputs
                let amount = *balance / destinations.len() as u128;
                let remainder = usize::try_from(*balance % destinations.len() as u128).unwrap();

                for (i, output) in destinations.iter().enumerate() {
                  allocate(balance, if i < remainder { amount + 1 } else { amount }, *output);
                }
              } else {
                // if amount is non-zero, distribute amount to eligible outputs
                for output in destinations {
                  allocate(balance, amount.min(*balance), output);
                }
              }
            }
          } else {
            // Get the allocatable amount
            let amount = if amount == 0 { *balance } else { amount.min(*balance) };

            allocate(balance, amount, output);
          }
        }
      }

      if let Some((id, rune)) = etched {
        self.create_rune_entry(txid, artifact, id, rune)?;
      }
    }

    let mut burned: HashMap<RuneId, Lot> = HashMap::new();

    if let Some(Artifact::Cenotaph(_)) = artifact {
      for (id, balance) in unallocated {
        *burned.entry(id).or_default() += balance;
      }
    } else {
      let pointer = artifact
        .map(|artifact| match artifact {
          Artifact::Runestone(runestone) => runestone.pointer,
          Artifact::Cenotaph(_) => unreachable!(),
        })
        .unwrap_or_default();

      // assign all un-allocated runes to the default output, or the first non
      // OP_RETURN output if there is no default
      if let Some(vout) = pointer
        .map(|pointer| pointer as usize)
        .inspect(|&pointer| assert!(pointer < allocated.len()))
        .or_else(|| {
          tx.output
            .iter()
            .enumerate()
            .find(|(_vout, tx_out)| !is_op_return(tx_out.script_pubkey.as_bytes()))
            .map(|(vout, _tx_out)| vout)
        })
      {
        for (id, balance) in unallocated {
          if balance > 0 {
            *allocated[vout].entry(id).or_default() += balance;
          }
        }
      } else {
        for (id, balance) in unallocated {
          if balance > 0 {
            *burned.entry(id).or_default() += balance;
          }
        }
      }
    }

    // update outpoint balances
    let mut buffer: Vec<u8> = Vec::new();
    for (vout, balances) in allocated.into_iter().enumerate() {
      if balances.is_empty() {
        continue;
      }

      // increment burned balances
      if is_op_return(tx.output[vout].script_pubkey.as_bytes()) {
        for (id, balance) in &balances {
          *burned.entry(*id).or_default() += *balance;
        }
        continue;
      }

      buffer.clear();

      let mut balances = balances.into_iter().collect::<Vec<(RuneId, Lot)>>();

      // Sort balances by id so tests can assert balances in a fixed order
      balances.sort();

      let outpoint = OutPoint { txid, vout: vout.try_into().unwrap() };

      for (id, balance) in balances {
        encode_rune_balance(id, balance.n(), &mut buffer);
      }

      self.b.put(&key::rune_balances(&outpoint), buffer.as_slice())?;
    }

    // increment entries with burned runes
    for (id, amount) in burned {
      *self.burned.entry(id).or_default() += amount;
    }

    Ok(())
  }

  pub fn update(self) -> R<()> {
    for (rune_id, burned) in self.burned {
      let k = key::rune_entry(rune_id);
      let mut entry = load_entry(&self.b.get(&k)?.ok_or("ord: verbrannte Rune ohne Eintrag")?)?;
      entry.burned = entry.burned.checked_add(burned.n()).unwrap();
      self.b.put(&k, &entry.store())?;
    }

    Ok(())
  }

  fn create_rune_entry(&mut self, txid: Txid, artifact: &Artifact, id: RuneId, rune: Rune) -> R<()> {
    self.b.put(&key::rune_to_id(rune), &rune_id_store(id))?;
    self.b.put(&key::tx_rune(&txid), &rune.0.to_be_bytes())?;

    let number = self.runes;
    self.runes += 1;

    self.b.put(&key::statistic(Statistic::Runes), &self.runes.to_be_bytes())?;

    let entry = match artifact {
      Artifact::Cenotaph(_) => RuneEntry {
        block: id.block,
        burned: 0,
        divisibility: 0,
        etching: txid,
        terms: None,
        mints: 0,
        number,
        premine: 0,
        spaced_rune: SpacedRune { rune, spacers: 0 },
        symbol: None,
        timestamp: self.block_time.into(),
        turbo: false,
      },
      Artifact::Runestone(Runestone { etching, .. }) => {
        let Etching { divisibility, terms, premine, spacers, symbol, turbo, .. } = etching.unwrap();

        RuneEntry {
          block: id.block,
          burned: 0,
          divisibility: divisibility.unwrap_or_default(),
          etching: txid,
          terms,
          mints: 0,
          number,
          premine: premine.unwrap_or_default(),
          spaced_rune: SpacedRune { rune, spacers: spacers.unwrap_or_default() },
          symbol,
          timestamp: self.block_time.into(),
          turbo,
        }
      }
    };

    self.b.put(&key::rune_entry(id), &entry.store())?;

    let inscription_id = InscriptionId { txid, index: 0 };

    if let Some(sequence_number) = self.b.get(&key::id(&inscription_id))? {
      self.b.put(
        &key::sequence_rune(u32::from_be_bytes(sequence_number.as_slice().try_into().map_err(|_| "ord: Sequenz unlesbar")?)),
        &rune_id_store(id),
      )?;
    }

    Ok(())
  }

  fn etched(&mut self, tx_index: u32, tx: &Transaction, artifact: &Artifact, spent: &[Coin]) -> R<Option<(RuneId, Rune)>> {
    let rune = match artifact {
      Artifact::Runestone(runestone) => match runestone.etching {
        Some(etching) => etching.rune,
        None => return Ok(None),
      },
      Artifact::Cenotaph(cenotaph) => match cenotaph.etching {
        Some(rune) => Some(rune),
        None => return Ok(None),
      },
    };

    let rune = if let Some(rune) = rune {
      if rune < self.minimum
        || rune.is_reserved()
        || self.b.get(&key::rune_to_id(rune))?.is_some()
        || !self.tx_commits_to_rune(tx, rune, spent)?
      {
        return Ok(None);
      }
      rune
    } else {
      let reserved_runes = get_u64(self.b, &key::statistic(Statistic::ReservedRunes))?.unwrap_or_default();

      self.b.put(&key::statistic(Statistic::ReservedRunes), &(reserved_runes + 1).to_be_bytes())?;

      Rune::reserved(self.height.into(), tx_index)
    };

    Ok(Some((RuneId { block: self.height.into(), tx: tx_index }, rune)))
  }

  fn mint(&mut self, id: RuneId) -> R<Option<Lot>> {
    let k = key::rune_entry(id);
    let Some(entry) = self.b.get(&k)? else {
      return Ok(None);
    };

    let mut rune_entry = load_entry(&entry)?;

    let Ok(amount) = rune_entry.mintable(self.height.into()) else {
      return Ok(None);
    };

    rune_entry.mints += 1;

    self.b.put(&k, &rune_entry.store())?;

    Ok(Some(Lot(amount)))
  }

  fn tx_commits_to_rune(&self, tx: &Transaction, rune: Rune, spent: &[Coin]) -> R<bool> {
    let commitment = rune.commitment();

    for (i, input) in tx.input.iter().enumerate() {
      // extracting a tapscript does not indicate that the input being spent
      // was actually a taproot output. this is checked below, when we load the
      // output's entry from the database
      let Some(tapscript) = script::tapscript(input.witness.as_slice()) else {
        continue;
      };

      for instruction in script::instructions(tapscript) {
        // ignore errors, since the extracted script may not be valid
        let Ok(instruction) = instruction else {
          break;
        };

        let Instruction::PushBytes(pushbytes) = instruction else {
          continue;
        };

        if pushbytes != commitment.as_slice() {
          continue;
        }

        // ord: get_raw_transaction_info_ext(previous_output.txid), sonst panic
        let cant = || format!("ord: can't get input transaction: {}", crate::inscriptions::inscription_id::txid_hex(&input.previous_output.txid));
        let (script, commit_tx_height) = match (spent.get(i), self.lookup) {
          (Some(coin), _) => (coin.script.clone(), coin.height),
          (None, Some(lookup)) => lookup(&input.previous_output.txid, input.previous_output.vout)?.ok_or_else(cant)?,
          (None, None) => return Err(cant()),
        };

        let taproot = is_p2tr(&script);

        if !taproot {
          continue;
        }

        let confirmations = self.height.checked_sub(commit_tx_height).ok_or("ord: Commit-Tx hoeher als der Block")? + 1;

        if confirmations >= u32::from(Runestone::COMMIT_CONFIRMATIONS) {
          return Ok(true);
        }
      }
    }

    Ok(false)
  }

  fn unallocated(&mut self, tx: &Transaction) -> R<HashMap<RuneId, Lot>> {
    // map of rune ID to un-allocated balance of that rune
    let mut unallocated: HashMap<RuneId, Lot> = HashMap::new();

    // increment unallocated runes with the runes in tx inputs
    for input in &tx.input {
      let k = key::rune_balances(&OutPoint { txid: input.previous_output.txid, vout: input.previous_output.vout });
      if let Some(buffer) = self.b.get(&k)? {
        self.b.delete(&k)?;
        let mut i = 0;
        while i < buffer.len() {
          let ((id, balance), len) = decode_rune_balance(&buffer[i..])?;
          i += len;
          *unallocated.entry(id).or_default() += balance;
        }
      }
    }

    Ok(unallocated)
  }
}

/// Die Genesis-Rune von LTC mainnet (ord index.rs beim Anlegen des Index mit --index-runes auf Chain::Mainnet)
pub fn genesis_rune(b: &mut Batch) -> R<()> {
  use crate::runes::{Terms, SUBSIDY_HALVING_INTERVAL};

  let rune = Rune(2055900680524219742);

  let id = RuneId { block: 1, tx: 0 };
  let etching: Txid = [0; 32];

  b.put(&key::rune_to_id(rune), &rune_id_store(id))?;

  b.put(&key::statistic(Statistic::Runes), &1u64.to_be_bytes())?;

  b.put(
    &key::rune_entry(id),
    &RuneEntry {
      block: id.block,
      burned: 0,
      divisibility: 0,
      etching,
      terms: Some(Terms {
        amount: Some(1),
        cap: Some(u128::MAX),
        height: (Some(2675600), Some((2675600 + SUBSIDY_HALVING_INTERVAL).into())),
        offset: (None, None),
      }),
      mints: 0,
      number: 0,
      premine: 0,
      spaced_rune: SpacedRune { rune, spacers: 128 },
      symbol: Some('\u{29C9}'),
      timestamp: 0,
      turbo: true,
    }
    .store(),
  )?;

  b.put(&key::tx_rune(&etching), &rune.0.to_be_bytes())?;

  Ok(())
}

