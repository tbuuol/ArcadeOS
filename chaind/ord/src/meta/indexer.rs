//! indexer.rs (ord-metaprotocols 0.1.1, Zeilen 22-590): die Inscription-Engine, Zeile fuer Zeile. Anpassungen:
//! - Bloecke/Txs sind arcade_chain (`tx.inputs`/`tx.outputs`, `prevout`, `value` in Litoshi, `txid` intern);
//! - die Eingangsbetraege (`InputValues` der Referenz, per RPC/prevouts.rs geholt) kommen aus chaind's `spent`
//!   (Muenzen aller Eingaenge aller Txs des Blocks) - dieselben Werte, ohne Nachladen;
//! - `store.commit` ist `store::commit` ueber den chaind-Batch (Tabelle `meta`), ohne Manifest-/Plattenplatz-Pruefung
//!   und ohne prepare_block/committed_block (nur fuer BRC-20 auf Bitcoin);
//! - Doginals (Dogecoin) nicht portiert: nur Litecoin (Nutzer 2026-12-06), `apply_block` lehnt andere Ketten ab;
//! - Sync-Schleife, Fortschritt, required_inputs/prevouts.rs entfallen (chaind ruft den Block auf).

use crate::meta::{
    chain,
    config::{Chain, ChainParams},
    envelope::{self, Payload},
    error::{ensure, Context, Result},
    plugins::Registry,
    store::{Kv, State},
    types::*,
};
use arcade_chain::{Block, Tx as Transaction};
use chaind_core::mempool::Coin as SpentCoin;
use std::collections::{BTreeMap, HashMap, HashSet};

/// prevouts::InputValues: Betrag je ausgegebenem Ausgang
pub type InputValues = HashMap<OutPoint, u64>;

fn outpoint(prevout: &arcade_chain::OutPoint) -> OutPoint {
    OutPoint {
        txid: prevout.txid.0,
        vout: prevout.vout,
    }
}

/// Die Eingangsbetraege aller Txs des Blocks aus chaind's `spent` (`spent[i]` = Muenzen der Eingaenge von Tx i)
pub fn input_values(block: &Block, spent: &[Vec<SpentCoin>]) -> Result<InputValues> {
    let mut values = InputValues::new();
    for (index, tx) in block.txs.iter().enumerate().skip(1) {
        let coins = spent
            .get(index)
            .with_context(|| format!("missing spent coins for transaction {index}"))?;
        ensure!(
            coins.len() == tx.inputs.len(),
            "transaction {index}: {} inputs, {} spent coins",
            tx.inputs.len(),
            coins.len()
        );
        for (input, coin) in tx.inputs.iter().zip(coins) {
            values.insert(outpoint(&input.prevout), coin.value);
        }
    }
    Ok(values)
}

struct Floating {
    transfer_index: Option<u32>,
    parent_id: Option<String>,
    destination: Option<Owner>,
    inscription: Inscription,
    offset: u64,
    tracked: bool,
    payload: Option<Payload>,
    unbound: bool,
    sent_as_fee: bool,
    transaction: String,
}

struct Engine<'a, 'txn> {
    standard: bool,
    transfer_index: u32,
    state: &'a mut State<'txn>,
    registry: &'a Registry,
    block: BlockRef,
    params: ChainParams,
    counters: Counters,
    fees: Vec<Floating>,
    values: &'a InputValues,
    transactions: &'a [Transaction],
    stats: BlockStats,
}

/// apply_block_with_values: ein Block (ab der ersten Inscription-Hoehe) in den Zustand `b`
pub fn apply_block(
    b: &mut dyn Kv,
    registry: &Registry,
    params: ChainParams,
    height: u32,
    block: &Block,
    spent: &[Vec<SpentCoin>],
    wire_bytes: u64,
) -> Result<BlockStats> {
    ensure!(
        registry.chain() == params.chain && params.chain == Chain::Litecoin,
        "plugin registry does not match database manifest"
    );
    let reference = chain::block_ref(height, block);
    ensure!(
        !block.txs.is_empty() && block.txs[0].is_coinbase(),
        "missing coinbase"
    );
    let values = input_values(block, spent)?;
    // MWEB ist nicht im Ord-Index (Nutzer 2026-12-06): die HogEx-Tx wird uebergangen
    let txs: std::borrow::Cow<[Transaction]> = if block.txs.iter().any(|t| t.hogex) {
        block.txs.iter().filter(|t| !t.hogex).cloned().collect::<Vec<_>>().into()
    } else {
        block.txs.as_slice().into()
    };
    apply(b, registry, params, reference, &txs, &values, wire_bytes)
}

/// Genesis wie die Referenz (Hoehe 0: begin_block/end_block, Zaehler und Hash-Eintrag, keine Transaktionen). chaind
/// traegt erst ab Block 1 ein; noetig nur, wo die Wiedergabe bei 0 beginnt (Regtest).
pub fn apply_genesis(b: &mut dyn Kv, registry: &Registry, params: ChainParams) -> Result<BlockStats> {
    ensure!(
        registry.chain() == params.chain && params.chain == Chain::Litecoin,
        "plugin registry does not match database manifest"
    );
    let reference = BlockRef {
        height: 0,
        hash: params.genesis(),
        previous_hash: "0".repeat(64),
        timestamp: 0,
    };
    apply(b, registry, params, reference, &[], &InputValues::new(), 0)
}

fn apply(
    b: &mut dyn Kv,
    registry: &Registry,
    params: ChainParams,
    reference: BlockRef,
    transactions: &[Transaction],
    values: &InputValues,
    wire_bytes: u64,
) -> Result<BlockStats> {
    let height = reference.height;
    let standard_plugins: Vec<String> = registry
        .iter()
        .filter(|plugin| plugin.standard())
        .map(|plugin| plugin.info().id)
        .collect();
    crate::meta::store::commit(
        b,
        params,
        params.first_inscription(),
        &standard_plugins,
        &reference,
        |state| {
            let begin_events = registry.begin_block(&reference, state)?;
            let counters = state.get(b"counters")?.unwrap_or_default();
            let mut engine = Engine {
                standard: registry.iter().any(|plugin| plugin.standard()),
                transfer_index: 0,
                state,
                registry,
                block: reference.clone(),
                params,
                counters,
                fees: Vec::new(),
                values,
                transactions,
                stats: BlockStats {
                    transactions: transactions.len() as u32,
                    wire_bytes,
                    protocol_events: begin_events,
                    ..Default::default()
                },
            };
            if height != 0 {
                for (index, transaction) in transactions.iter().enumerate().skip(1) {
                    ensure!(!transaction.is_coinbase(), "multiple coinbase transactions");
                    engine.transaction(transaction, index as u32, false)?;
                }
                engine.transaction(&transactions[0], 0, true)?;
            }
            engine.state.put(b"counters", &engine.counters)?;
            registry.end_block(&engine.block, engine.state)?;
            Ok(engine.stats)
        },
    )
}

impl Engine<'_, '_> {
    fn transaction(
        &mut self,
        tx: &Transaction,
        transaction_index: u32,
        coinbase: bool,
    ) -> Result<()> {
        let transaction_id = tx.txid;
        let txid = txid_string(&transaction_id.0);
        let envelopes = if coinbase
            || self.params.chain == Chain::Dogecoin
            || self.block.height < self.params.first_inscription()
        {
            Vec::new()
        } else {
            envelope::from_transaction(tx)
        };
        let mut coins = if coinbase {
            Vec::new()
        } else {
            tx.inputs
                .iter()
                .map(|input| read_coin(self.state, &coin_key(outpoint(&input.prevout))))
                .collect::<Result<Vec<_>>>()?
        };
        if (coinbase && self.fees.is_empty())
            || (!coinbase && envelopes.is_empty() && coins.iter().all(Option::is_none))
        {
            return Ok(());
        }
        let output_total = tx.outputs.iter().try_fold(0u64, |sum, output| {
            sum.checked_add(output.value)
                .context("output sum overflow")
        })?;
        let parents: HashSet<_> = coins
            .iter()
            .flatten()
            .flat_map(|coin| coin.inscriptions.iter().map(|mark| mark.id.clone()))
            .collect();
        let mut floating = Vec::new();
        let mut occupied: BTreeMap<u64, Vec<(bool, bool)>> = BTreeMap::new();
        let mut envelopes = envelopes.into_iter().peekable();
        let mut input_total = 0u64;
        let mut id_counter = 0u32;
        for (input_index, input) in tx.inputs.iter().enumerate() {
            if coinbase {
                break;
            }
            let key = coin_key(outpoint(&input.prevout));
            let coin = if let Some(coin) = coins[input_index].take() {
                self.state.remove(&key)?;
                coin
            } else {
                Coin {
                    value: *self.values.get(&outpoint(&input.prevout)).with_context(|| {
                        format!(
                            "unresolved input value {} at height {}",
                            outpoint(&input.prevout), self.block.height
                        )
                    })?,
                    inscriptions: Vec::new(),
                }
            };
            let input_start = input_total;
            for mark in coin.inscriptions {
                ensure!(
                    mark.offset < coin.value,
                    "stored inscription offset exceeds its output value"
                );
                let absolute = input_start
                    .checked_add(mark.offset)
                    .context("inscription offset overflow")?;
                occupied
                    .entry(absolute)
                    .or_default()
                    .push((mark.cursed, mark.vindicated));
                let inscription = if mark.tracked {
                    self.state
                        .get(&inscription_key(&mark.id))?
                        .context("missing tracked inscription")?
                } else {
                    Inscription {
                        id: mark.id,
                        sequence: mark.sequence,
                        number: mark.number,
                        height: 0,
                        transaction_index: 0,
                        envelope_index: 0,
                        cursed: mark.cursed,
                        vindicated: mark.vindicated,
                        owner: None,
                        location: Location::Output {
                            outpoint: outpoint(&input.prevout).to_string(),
                            offset: mark.offset,
                        },
                    }
                };
                floating.push(Floating {
                    transfer_index: None,
                    parent_id: None,
                    destination: None,
                    inscription,
                    offset: absolute,
                    tracked: mark.tracked,
                    payload: None,
                    unbound: false,
                    sent_as_fee: false,
                    transaction: txid.clone(),
                });
            }
            input_total = input_total
                .checked_add(coin.value)
                .context("input sum overflow")?;
            while envelopes
                .peek()
                .is_some_and(|envelope| envelope.input == input_index as u32)
            {
                let envelope = envelopes.next().expect("peeked envelope");
                let rein = occupied.get(&input_start);
                let reinscription = rein.is_some_and(|marks| {
                    marks.len() > 1
                        || marks
                            .first()
                            .is_some_and(|(cursed, vindicated)| !cursed && !vindicated)
                });
                let cursed = self.params.chain != Chain::Dogecoin
                    && (envelope.payload.unknown_even
                        || envelope.payload.duplicate
                        || envelope.payload.incomplete
                        || envelope.input != 0
                        || envelope.offset != 0
                        || envelope.payload.pointer.is_some()
                        || envelope.pushnum
                        || envelope.stutter
                        || reinscription);
                let vindicated = cursed && self.block.height >= self.params.jubilee();
                let offset = envelope
                    .payload
                    .pointer()
                    .filter(|pointer| *pointer < output_total)
                    .unwrap_or(input_start);
                occupied
                    .entry(offset)
                    .or_default()
                    .push((cursed && !vindicated, vindicated));
                let unbound = coin.value == 0 || envelope.payload.unknown_even;
                let inscription = Inscription {
                    id: envelope
                        .origin
                        .unwrap_or_else(|| format!("{txid}i{id_counter}")),
                    sequence: 0,
                    number: 0,
                    height: self.block.height,
                    transaction_index,
                    envelope_index: id_counter,
                    cursed: cursed && !vindicated,
                    vindicated,
                    owner: None,
                    location: Location::Unbound,
                };
                floating.push(Floating {
                    transfer_index: None,
                    parent_id: (if self.standard {
                        envelope.payload.protocol_parent()
                    } else {
                        envelope.payload.parent()
                    })
                    .filter(|id| parents.contains(id)),
                    destination: None,
                    inscription,
                    offset,
                    tracked: false,
                    payload: Some(envelope.payload),
                    unbound,
                    sent_as_fee: false,
                    transaction: txid.clone(),
                });
                self.stats.inscriptions += 1;
                id_counter = id_counter
                    .checked_add(1)
                    .context("too many inscription envelopes")?;
            }
        }
        if coinbase {
            floating.append(&mut self.fees);
        } else {
            ensure!(
                output_total <= input_total,
                "outputs exceed resolved inputs"
            );
        }
        floating.sort_by_key(|item| item.offset);
        let mut floating = floating.into_iter().peekable();
        let mut output_start = 0u64;
        for (vout, output) in tx.outputs.iter().enumerate() {
            let output_end = output_start
                .checked_add(output.value)
                .context("output offset overflow")?;
            let outpoint = OutPoint {
                txid: transaction_id.0,
                vout: vout as u32,
            };
            let mut marks = Vec::new();
            let mut destination = None;
            while floating.peek().is_some_and(|item| item.offset < output_end) {
                let mut item = floating.next().expect("peeked floating inscription");
                let offset = item.offset - output_start;
                let destination = destination
                    .get_or_insert_with(|| chain::owner(&output.script_pubkey, self.params));
                item.destination = Some(destination.clone());
                let (location, owner) = if item.unbound {
                    (Location::Unbound, None)
                } else if chain::unspendable(&output.script_pubkey) {
                    (Location::Burned, None)
                } else if self.params.chain == Chain::Litecoin
                    && chain::transparent_boundary(&output.script_pubkey)
                {
                    (Location::Untrackable, None)
                } else {
                    (
                        Location::Output {
                            outpoint: outpoint.to_string(),
                            offset,
                        },
                        Some(destination.clone()),
                    )
                };
                self.locate(&mut item, location, owner)?;
                if matches!(item.inscription.location, Location::Output { .. }) {
                    marks.push(Mark {
                        id: item.inscription.id,
                        number: item.inscription.number,
                        sequence: item.inscription.sequence,
                        cursed: item.inscription.cursed,
                        vindicated: item.inscription.vindicated,
                        offset,
                        tracked: item.tracked,
                    });
                }
            }
            if !marks.is_empty() && !chain::unspendable(&output.script_pubkey) {
                marks.sort_by_key(|mark| mark.sequence);
                write_coin(
                    self.state,
                    &coin_key(outpoint),
                    &Coin {
                        value: output.value,
                        inscriptions: marks,
                    },
                )?;
            }
            output_start = output_end;
        }
        if coinbase {
            for mut item in floating {
                self.locate(&mut item, Location::Lost, None)?;
            }
        } else if floating.peek().is_some() {
            let fee_base = self.fee_base(transaction_index as usize)?;
            for mut item in floating {
                item.offset = fee_base
                    .checked_add(item.offset - output_total)
                    .context("fee inscription offset overflow")?;
                item.sent_as_fee = true;
                if self.standard {
                    self.transfer_index = self
                        .transfer_index
                        .checked_add(1)
                        .context("transfer index overflow")?;
                    item.transfer_index = Some(self.transfer_index);
                }
                if item.payload.is_none() && item.tracked {
                    let event = InscriptionEvent {
                        transfer_id: item
                            .transfer_index
                            .map(|index| format!("{}:{index}", self.block.height)),
                        inscription: item.inscription.clone(),
                        parent_id: None,
                        destination: None,
                        transaction: item.transaction.clone(),
                        created: false,
                        sent_as_fee: true,
                        content_type: None,
                        content_encoding: None,
                        body: None,
                    };
                    self.stats.protocol_events += self
                        .registry
                        .apply_fee(&self.block, &event, self.state)?
                        .events;
                }
                self.fees.push(item);
            }
        }
        Ok(())
    }

    fn fee_base(&self, transaction_index: usize) -> Result<u64> {
        let mut base = self.params.subsidy(self.block.height);
        for tx in &self.transactions[1..transaction_index] {
            let inputs = tx.inputs.iter().try_fold(0u64, |sum, input| {
                sum.checked_add(
                    *self
                        .values
                        .get(&outpoint(&input.prevout))
                        .ok_or(FeeInputsNeeded)?,
                )
                .context("fee input sum overflow")
            })?;
            let outputs = tx.outputs.iter().try_fold(0u64, |sum, output| {
                sum.checked_add(output.value)
                    .context("fee output sum overflow")
            })?;
            base = base
                .checked_add(
                    inputs
                        .checked_sub(outputs)
                        .context("negative preceding transaction fee")?,
                )
                .context("coinbase fee offset overflow")?;
        }
        Ok(base)
    }

    fn locate(
        &mut self,
        item: &mut Floating,
        location: Location,
        owner: Option<Owner>,
    ) -> Result<()> {
        let (location, owner) = if item.unbound {
            (Location::Unbound, None)
        } else {
            (location, owner)
        };
        let created = item.payload.is_some();
        if created {
            item.inscription.sequence = self.counters.sequence;
            self.counters.sequence = self
                .counters
                .sequence
                .checked_add(1)
                .context("inscription sequence overflow")?;
            if item.inscription.cursed {
                self.counters.cursed += 1;
                item.inscription.number = -i64::try_from(self.counters.cursed)?;
            } else {
                item.inscription.number = i64::try_from(self.counters.blessed)?;
                self.counters.blessed += 1;
            }
        }
        item.inscription.location = location;
        item.inscription.owner = owner;
        if self.standard {
            let key = format!("opi_ordinal/{}", item.inscription.id);
            let textual = if let Some(payload) = item.payload.as_ref() {
                let mime = payload
                    .content_type
                    .as_deref()
                    .and_then(|bytes| std::str::from_utf8(bytes).ok());
                let is_text = mime.is_some_and(|mime| {
                    matches!(
                        mime.split(';').next(),
                        Some("text/plain" | "application/json")
                    )
                });
                let is_json = payload
                    .body
                    .as_deref()
                    .is_some_and(|bytes| crate::meta::plugins::tokens::token_json(bytes).is_some());
                let textual = !item.unbound && (is_text || is_json);
                if textual {
                    self.state.put(key.as_bytes(), &true)?;
                }
                textual
            } else {
                let textual = self.state.bytes(key.as_bytes())?.is_some();
                if textual {
                    self.state.remove(key.as_bytes())?;
                }
                textual
            };
            if textual && item.transfer_index.is_none() {
                self.transfer_index = self
                    .transfer_index
                    .checked_add(1)
                    .context("transfer index overflow")?;
                item.transfer_index = Some(self.transfer_index);
            }
        }
        if created || item.tracked {
            let payload = item.payload.take();
            let event = InscriptionEvent {
                transfer_id: item
                    .transfer_index
                    .map(|index| format!("{}:{index}", self.block.height)),
                parent_id: item.parent_id.clone(),
                destination: item.destination.clone(),
                inscription: item.inscription.clone(),
                transaction: item.transaction.clone(),
                created,
                sent_as_fee: item.sent_as_fee,
                content_type: payload
                    .as_ref()
                    .and_then(|payload| payload.content_type.as_ref())
                    .and_then(|bytes| String::from_utf8(bytes.clone()).ok()),
                content_encoding: payload
                    .as_ref()
                    .and_then(|payload| payload.content_encoding.clone()),
                body: payload.and_then(|payload| payload.body),
            };
            let applied = self.registry.apply(&self.block, &event, self.state)?;
            item.tracked |= applied.track;
            self.stats.protocol_events += applied.events;
            if item.tracked {
                self.state
                    .put(&inscription_key(&item.inscription.id), &item.inscription)?;
            }
        }
        Ok(())
    }
}

fn read_coin(state: &State<'_>, key: &[u8]) -> Result<Option<Coin>> {
    state.coin(key)
}
fn write_coin(state: &mut State<'_>, key: &[u8], coin: &Coin) -> Result<()> {
    let mut bytes = coin.value.to_le_bytes().to_vec();
    if !coin.inscriptions.is_empty() {
        bytes.extend(bincode::serialize(&coin.inscriptions)?);
    }
    state.put_bytes(key, &bytes)
}

#[derive(Debug)]
struct FeeInputsNeeded;
impl std::fmt::Display for FeeInputsNeeded {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("preceding transaction input values are needed for a fee inscription")
    }
}
impl std::error::Error for FeeInputsNeeded {}

