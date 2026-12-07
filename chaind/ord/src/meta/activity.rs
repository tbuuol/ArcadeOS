//! activity.rs (ord-metaprotocols 0.1.1): abgeleiteter Aktivitaets-Verlauf je Adresse ("Derived audit indexes.
//! These records never enter protocol/state hashes."). Zeile fuer Zeile wie die Referenz; Speicherform statt redb:
//! - die Tabellen activity_events / activity_lookups / owners / owner_ids / metadata liegen in `meta` unter
//!   `store::AUX` (siehe store.rs) und werden ohne Rueckweg geschrieben; `rollback` nimmt sie zurueck wie die Referenz
//!   (Schluessel/Werte wie dort: Position code+Hoehe BE+Index BE, bincode-Records; owners-Schluessel = Id u64 BE,
//!   owner_ids-Wert = Id u64 BE statt redb-u64)
//! - das Besitzer-Woerterbuch (normalized.rs `Writer::intern`, `OwnerRecord`) ist hier eingebaut
//! - backfill_activity_batch liest den Zustand in derselben Schreib-Transaktion (die Referenz: eigener Lese-Snapshot
//!   des zuletzt festgeschriebenen Stands; ausserhalb eines Blocks ist das derselbe Stand)
//! - der Aktivierungs-Fortschritt `checkpoint_initial_sync` (sync_time.rs, Laufzeit-Statistik des Daemons) entfaellt
pub mod tokens;

use crate::meta::{
    config::ChainParams,
    error::{bail, ensure, Context, Result},
    plugins::{PluginKind, PluginSetup},
    store::{
        aux_delete, aux_get, aux_put, aux_visit, stored_block, tip, Kv, State, StoredBlock, Tables, EVENTS, LOOKUPS,
        META, OWNERS, OWNER_IDS,
    },
    types::{BlockRef, InscriptionEvent},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;

const META_KEY: &[u8] = b"activity_v1";
const ACTOR: u8 = 1;
const SENDER: u8 = 2;
const RECEIVER: u8 = 4;

pub(crate) fn plugin_code(id: &str) -> Result<u8> {
    Ok(match id {
        "brc20" => 1,
        "ltc20" => 2,
        "drc20" => 3,
        "bns" => 4,
        "ltc_names" => 5,
        "bitmaps" => 6,
        "litemaps" => 7,
        "dogemaps" => 8,
        _ => bail!("bad request: activity is unavailable for this plugin"),
    })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Progress {
    version: u32,
    live_from: u32,
    cursors: BTreeMap<String, Option<String>>,
    complete: BTreeSet<String>,
    #[serde(default)]
    coverage_from: BTreeMap<String, u32>,
}

fn progress<T: Tables + ?Sized>(metadata: &T) -> Result<Option<Progress>> {
    let result = aux_get(metadata, META, META_KEY)?
        .map(|v| serde_json::from_slice::<Progress>(&v))
        .transpose()?;
    ensure!(
        result.as_ref().is_none_or(|p| p.version == 1),
        "unsupported activity index version"
    );
    Ok(result)
}

pub(crate) fn enabled<T: Tables + ?Sized>(write: &T) -> Result<bool> {
    Ok(progress(write)?.is_some())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum Source {
    History(u64),
    Inline {
        transaction: String,
        inscription_id: String,
        data: String,
    },
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum Action {
    Deploy,
    Mint,
    Reserve,
    Settle,
    Register,
    Move,
    Namespace,
}
impl Action {
    fn name(self) -> &'static str {
        match self {
            Self::Deploy => "deploy",
            Self::Mint => "mint",
            Self::Reserve => "transfer-inscribe",
            Self::Settle => "transfer-settle",
            Self::Register => "register",
            Self::Move => "move",
            Self::Namespace => "namespace-register",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Record {
    source: Source,
    action: Action,
    ticker: Option<String>,
    amount: Option<String>,
    decimals: Option<u8>,
    fee_refund: bool,
    // One dictionary ID per distinct participant; self-transfers combine roles.
    participants: Vec<(u64, u8)>,
}

struct Pending {
    record: Record,
    participants: Vec<(String, u8)>,
}

fn script(value: &Value) -> Option<String> {
    value
        .get("script")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn token_record(
    history: &Value,
    index: u64,
    protocol_index: u64,
    standard: bool,
    fallback_owner: Option<String>,
    mut read: impl FnMut(&str) -> Result<Option<Value>>,
) -> Result<Option<Pending>> {
    let data = &history["data"];
    if data["valid"] == false || history["action"] == "invalid-operation" {
        return Ok(None);
    }
    let action = match history["action"].as_str() {
        Some("deploy") => Action::Deploy,
        Some("mint") => Action::Mint,
        Some("transfer") => Action::Reserve,
        Some("settle-transfer") => Action::Settle,
        _ => bail!("unsupported token history action; refusing incomplete activity backfill"),
    };
    let ticker = data["ticker"]
        .as_str()
        .context("token history has no ticker")?
        .to_owned();
    let token = read(&format!("token/{ticker}"))?.context("activity token is missing")?;
    let decimals = token["decimals"]
        .as_u64()
        .filter(|d| *d <= 18)
        .context("invalid token precision")? as u8;
    let protocol = if standard {
        let row = read(&format!(
            "@activity/{:010}/{protocol_index:010}",
            history["height"].as_u64().context("missing height")?
        ))?
        .context("token activity/history mismatch; refusing incomplete backfill")?;
        ensure!(
            row["inscription_id"] == history["inscription_id"],
            "token activity/history inscription mismatch"
        );
        let expected = match action {
            Action::Deploy => "deploy-inscribe",
            Action::Mint => "mint-inscribe",
            Action::Reserve => "transfer-inscribe",
            _ => "transfer-transfer",
        };
        ensure!(
            row["event_type"] == expected && row["tick"] == ticker,
            "token activity/history operation mismatch"
        );
        Some(row)
    } else {
        None
    };
    let mut participants = Vec::new();
    let amount = match action {
        Action::Deploy => {
            let owner = protocol.as_ref().and_then(|p| p["deployer_pkScript"].as_str()).map(str::to_owned).or(fallback_owner)
                .context("historical token deployment has no owner; a protocol replay is required for complete address activity")?;
            participants.push((owner, ACTOR));
            None
        }
        Action::Mint => {
            participants.push((
                script(&data["owner"]).context("mint history has no owner")?,
                RECEIVER,
            ));
            Some(
                data["amount"]
                    .as_str()
                    .context("mint history has no amount")?
                    .to_owned(),
            )
        }
        Action::Reserve => {
            let id = history["inscription_id"]
                .as_str()
                .context("missing transfer inscription")?;
            let reservation =
                read(&format!("transfer/{id}"))?.context("transfer reservation history missing")?;
            participants.push((
                script(&reservation["sender"]).context("transfer history has no sender")?,
                ACTOR,
            ));
            Some(
                reservation["amount"]
                    .as_str()
                    .context("transfer history has no amount")?
                    .to_owned(),
            )
        }
        Action::Settle => {
            participants.push((
                script(&data["sender"]).context("settlement history has no sender")?,
                SENDER,
            ));
            if let Some(receiver) = script(&data["receiver"]) {
                participants.push((receiver, RECEIVER));
            }
            Some(
                data["amount"]
                    .as_str()
                    .context("settlement history has no amount")?
                    .to_owned(),
            )
        }
        _ => unreachable!(),
    };
    if let Some(amount) = &amount {
        amount.parse::<u128>().context("invalid activity amount")?;
    }
    Ok(Some(Pending {
        record: Record {
            source: Source::History(index),
            action,
            ticker: Some(ticker),
            amount,
            decimals: Some(decimals),
            fee_refund: data["sent_as_fee"] == true,
            participants: Vec::new(),
        },
        participants,
    }))
}

fn verify_event_count<T: Tables + ?Sized>(table: &T, plugin: &str, height: u32, count: u64) -> Result<()> {
    let key = format!("opi/{plugin}/hash/{height:010}");
    let value = table
        .state(key.as_bytes())?
        .context("missing token block activity hash")?;
    let hashes: crate::meta::event_hash::BlockHashes = serde_json::from_slice(&value)?;
    ensure!(
        hashes.event_count == count,
        "token activity count differs from block hash record; refusing incomplete backfill"
    );
    Ok(())
}

fn verify_empty_blocks<T: Tables + ?Sized>(table: &T, plugin: &str, from: u32, to: u32) -> Result<()> {
    if from >= to {
        return Ok(());
    }
    let start = format!("opi/{plugin}/hash/{from:010}");
    let end = format!("opi/{plugin}/hash/{to:010}");
    let mut expected = from;
    let mut failure = None;
    table.range(start.as_bytes(), Bound::Excluded(end.as_bytes()), false, &mut |_, value| {
        let result = (|| -> Result<()> {
            let hashes: crate::meta::event_hash::BlockHashes = serde_json::from_slice(value)?;
            ensure!(
                hashes.block_height == expected && hashes.event_count == 0,
                "missing accepted token activity; refusing incomplete backfill"
            );
            expected = expected
                .checked_add(1)
                .context("activity height overflow")?;
            Ok(())
        })();
        match result {
            Ok(()) => Ok(true),
            Err(error) => {
                failure = Some(error);
                Ok(false)
            }
        }
    })?;
    if let Some(error) = failure {
        return Err(error);
    }
    ensure!(
        expected == to,
        "missing token block activity hash; refusing incomplete backfill"
    );
    Ok(())
}

/// Die Schreibseite: Zaehler je Plugin und das Netz fuer die Adressen des Woerterbuchs (die Tabellen liegen im Kv)
pub struct ActivityWriter {
    counts: BTreeMap<String, u64>,
    params: ChainParams,
}

fn position(code: u8, height: u32, index: u64) -> Vec<u8> {
    [
        vec![code],
        height.to_be_bytes().to_vec(),
        index.to_be_bytes().to_vec(),
    ]
    .concat()
}

fn lookup_prefix(code: u8, owner: Option<u64>, ticker: Option<&str>) -> Vec<u8> {
    let mut key = vec![
        code,
        match (owner, ticker) {
            (Some(_), Some(_)) => 3,
            (Some(_), None) => 1,
            (None, Some(_)) => 2,
            _ => 0,
        },
    ];
    if let Some(id) = owner {
        key.extend(id.to_be_bytes());
    }
    if let Some(ticker) = ticker {
        key.push(ticker.len() as u8);
        key.extend(ticker.as_bytes());
    }
    key
}

fn lookup_keys(code: u8, height: u32, index: u64, record: &Record) -> Vec<Vec<u8>> {
    let mut prefixes = Vec::new();
    if let Some(ticker) = &record.ticker {
        prefixes.push(lookup_prefix(code, None, Some(ticker)));
    }
    for (owner, _) in &record.participants {
        prefixes.push(lookup_prefix(code, Some(*owner), None));
        if let Some(ticker) = &record.ticker {
            prefixes.push(lookup_prefix(code, Some(*owner), Some(ticker)));
        }
    }
    prefixes
        .into_iter()
        .map(|mut p| {
            p.extend(height.to_be_bytes());
            p.extend(index.to_be_bytes());
            p
        })
        .collect()
}

/// normalized.rs OwnerRecord: Skriptlaenge u16 LE + Skript + Adresse (leer, wenn keine)
#[derive(Clone, Debug)]
pub struct OwnerRecord {
    pub script: Vec<u8>,
    pub address: String,
}
impl OwnerRecord {
    fn new(script: &[u8], params: ChainParams) -> Self {
        Self {
            script: script.to_vec(),
            address: crate::meta::chain::address(script, params).unwrap_or_default(),
        }
    }
    fn bytes(&self) -> Result<Vec<u8>> {
        ensure!(self.script.len() <= 10000, "owner script exceeds limit");
        let mut b = (self.script.len() as u16).to_le_bytes().to_vec();
        b.extend(&self.script);
        b.extend(self.address.as_bytes());
        Ok(b)
    }
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let n = u16::from_le_bytes(
            bytes
                .get(..2)
                .context("truncated owner record")?
                .try_into()?,
        ) as usize;
        ensure!(n <= 10000, "owner script exceeds limit");
        let script = bytes
            .get(2..2 + n)
            .context("truncated owner script")?
            .to_vec();
        let address = std::str::from_utf8(bytes.get(2 + n..).context("truncated owner address")?)?
            .to_string();
        ensure!(address.len() <= 1024, "owner address exceeds limit");
        Ok(Self { script, address })
    }
}

/// normalized.rs Writer::intern
pub(crate) fn intern(b: &mut dyn Kv, params: ChainParams, script: &[u8]) -> Result<u64> {
    if let Some(id) = owner_id(&*b, script)? {
        return Ok(id);
    }
    let id = crate::meta::store::aux_last(&*b, OWNERS)?
        .map(|(k, _)| -> Result<u64> { Ok(u64::from_be_bytes(k.as_slice().try_into()?)) })
        .transpose()?
        .unwrap_or(0)
        .checked_add(1)
        .context("owner ID overflow")?;
    aux_put(b, OWNERS, &id.to_be_bytes(), &OwnerRecord::new(script, params).bytes()?)?;
    aux_put(b, OWNER_IDS, script, &id.to_be_bytes())?;
    Ok(id)
}

pub(crate) fn owner_id<T: Tables + ?Sized>(t: &T, script: &[u8]) -> Result<Option<u64>> {
    aux_get(t, OWNER_IDS, script)?
        .map(|v| Ok(u64::from_be_bytes(v.as_slice().try_into()?)))
        .transpose()
}

impl ActivityWriter {
    pub(crate) fn open<T: Tables + ?Sized>(write: &T, params: ChainParams) -> Result<Option<Self>> {
        if !enabled(write)? {
            return Ok(None);
        }
        Ok(Some(Self {
            counts: BTreeMap::new(),
            params,
        }))
    }
    fn insert(
        &mut self,
        b: &mut dyn Kv,
        plugin: &str,
        height: u32,
        explicit_index: Option<u64>,
        mut pending: Pending,
    ) -> Result<()> {
        let code = plugin_code(plugin)?;
        let count = self.counts.entry(plugin.into()).or_default();
        let index = explicit_index.unwrap_or(*count);
        *count = index
            .checked_add(1)
            .context("activity event index overflow")?;
        let mut owners = BTreeMap::new();
        for (script, roles) in pending.participants {
            let bytes = hex::decode(&script).context("invalid activity owner script")?;
            let id = intern(b, self.params, &bytes)?;
            *owners.entry(id).or_insert(0) |= roles;
        }
        pending.record.participants = owners.into_iter().collect();
        let key = position(code, height, index);
        let bytes = bincode::serialize(&pending.record)?;
        if let Some(previous) = aux_get(&*b, EVENTS, &key)? {
            ensure!(
                previous == bytes,
                "conflicting activity event; refusing overwrite"
            );
            return Ok(());
        }
        for lookup in lookup_keys(code, height, index, &pending.record) {
            aux_put(b, LOOKUPS, &lookup, &[0])?;
        }
        tokens::insert(b, &key, &pending.record)?;
        aux_put(b, EVENTS, &key, &bytes)?;
        Ok(())
    }
}

impl State<'_> {
    pub(crate) fn activity_history(
        &mut self,
        plugin: &str,
        kind: PluginKind,
        standard: bool,
        index: u64,
        history: &Value,
        event: &InscriptionEvent,
    ) -> Result<()> {
        if self.activity.is_none() {
            return Ok(());
        }
        let pending = if kind == PluginKind::Tokens {
            let owner = event
                .inscription
                .owner
                .as_ref()
                .or(event.destination.as_ref())
                .map(|o| o.script.clone());
            // Native protocol-only events (predeploys, execution receipts)
            // advance the protocol stream without creating token history.
            // The history source/derived position must keep its own index.
            let protocol_index = if standard {
                self.latest_protocol_event_index(plugin)?
            } else {
                index
            };
            token_record(history, index, protocol_index, standard, owner, |key| {
                let full = if let Some(key) = key.strip_prefix('@') {
                    format!("opi/{plugin}/{key}")
                } else {
                    format!("plugin/{plugin}/{key}")
                };
                self.bytes(full.as_bytes())?
                    .map(|b| serde_json::from_slice(&b).map_err(Into::into))
                    .transpose()
            })?
        } else if matches!(kind, PluginKind::Names | PluginKind::Maps)
            && history["action"] == "register"
        {
            Some(Pending {
                record: Record {
                    source: Source::History(index),
                    action: Action::Register,
                    ticker: None,
                    amount: None,
                    decimals: None,
                    fee_refund: false,
                    participants: Vec::new(),
                },
                participants: event
                    .inscription
                    .owner
                    .as_ref()
                    .map(|o| vec![(o.script.clone(), RECEIVER)])
                    .unwrap_or_default(),
            })
        } else {
            None
        };
        if let Some(pending) = pending {
            let height = self.height;
            self.activity.as_mut().expect("activity enabled").insert(
                &mut *self.b,
                plugin,
                height,
                (kind == PluginKind::Tokens).then_some(index),
                pending,
            )?;
        }
        Ok(())
    }

    pub(crate) fn activity_move(
        &mut self,
        plugin: &str,
        event: &InscriptionEvent,
        previous: Option<&crate::meta::types::Owner>,
        data: Value,
        namespace: bool,
    ) -> Result<()> {
        if plugin_code(plugin).is_err() {
            return Ok(());
        }
        let height = self.height;
        let Some(writer) = &mut self.activity else {
            return Ok(());
        };
        let mut participants = Vec::new();
        if let Some(owner) = previous {
            participants.push((owner.script.clone(), SENDER));
        }
        if let Some(owner) = event
            .inscription
            .owner
            .as_ref()
            .or(namespace.then_some(event.destination.as_ref()).flatten())
        {
            participants.push((
                owner.script.clone(),
                if namespace { ACTOR } else { RECEIVER },
            ));
        }
        writer.insert(
            &mut *self.b,
            plugin,
            height,
            None,
            Pending {
                record: Record {
                    source: Source::Inline {
                        transaction: event.transaction.clone(),
                        inscription_id: event.inscription.id.clone(),
                        data: serde_json::to_string(&data)?,
                    },
                    action: if namespace {
                        Action::Namespace
                    } else {
                        Action::Move
                    },
                    ticker: None,
                    amount: None,
                    decimals: None,
                    fee_refund: false,
                    participants: Vec::new(),
                },
                participants,
            },
        )
    }
}

/// Ende des Textbereichs mit dieser Vorsilbe (alle Vorsilben hier enden auf '/')
fn prefix_end(prefix: &str) -> Vec<u8> {
    let mut end = prefix.as_bytes().to_vec();
    *end.last_mut().expect("nonempty prefix") += 1;
    end
}

/// Store::backfill_activity_batch: beim Start, begrenzt und fortsetzbar; laedt und schreibt keine Bloecke.
/// `setup`/`start_height` = Manifest der Referenz (Registry::setup, erste Inscription-Hoehe).
pub fn backfill_activity_batch(
    b: &mut dyn Kv,
    setup: &[PluginSetup],
    params: ChainParams,
    start_height: u32,
    limit: usize,
) -> Result<bool> {
    ensure!(
        (1..=2000).contains(&limit),
        "invalid activity backfill batch size"
    );
    let mut p = match progress(&*b)? {
        Some(p) => p,
        None => {
            let tip = tip(&*b)?.map(|s| s.block.height);
            Progress {
                version: 1,
                live_from: tip
                    .map(|h| h.saturating_add(1))
                    .unwrap_or(start_height),
                cursors: setup
                    .iter()
                    .filter(|p| p.kind == PluginKind::Tokens)
                    .map(|p| (p.id.clone(), None))
                    .collect(),
                complete: BTreeSet::new(),
                coverage_from: BTreeMap::new(),
            }
        }
    };
    let job = p
        .cursors
        .keys()
        .find(|id| !p.complete.contains(*id))
        .cloned();
    if let Some(plugin) = job {
        let standard = setup.iter().find(|s| s.id == plugin).is_some_and(|s| {
            serde_json::from_str::<Value>(&s.parameters)
                .is_ok_and(|v| v["profile"] == crate::meta::event_hash::PROFILE)
        });
        // Walk the authoritative accepted-event stream. A missing history
        // record must fail rather than silently disappear from an audit.
        let prefix = if standard {
            format!("opi/{plugin}/activity/")
        } else {
            format!("plugin/{plugin}/history/")
        };
        let after = p.cursors[&plugin].clone();
        let start = after.as_deref().unwrap_or(&prefix).as_bytes().to_vec();
        // Persist initialization before opening the writer in this transaction.
        aux_put(b, META, META_KEY, &serde_json::to_vec(&p)?)?;
        // Die Referenz liest aus einem Lese-Snapshot waehrend sie schreibt; hier zuerst die Zeilen dieser Runde
        // (hoechstens limit + 1), dann schreiben
        let mut rows = Vec::new();
        let end = prefix_end(&prefix);
        b.range(&start, Bound::Excluded(&end), false, &mut |key, value| {
            if after.as_deref().is_some_and(|after| key <= after.as_bytes()) {
                return Ok(true);
            }
            rows.push((key.to_vec(), value.to_vec()));
            Ok(rows.len() <= limit)
        })?;
        let mut writer = ActivityWriter {
            counts: BTreeMap::new(),
            params,
        };
        let mut count = 0;
        let mut exhausted = true;
        let mut previous = after
            .as_deref()
            .map(|key| -> Result<(u32, u64)> {
                let (h, i) = key
                    .strip_prefix(&prefix)
                    .context("invalid activity backfill cursor")?
                    .split_once('/')
                    .context("invalid activity backfill cursor")?;
                Ok((h.parse()?, i.parse()?))
            })
            .transpose()?;
        for (key, value) in rows {
            if count == limit {
                exhausted = false;
                break;
            }
            let key = std::str::from_utf8(&key)?;
            let tail = key.strip_prefix(&prefix).context("invalid history key")?;
            let (height, index) = tail.split_once('/').context("invalid history position")?;
            let height = height.parse::<u32>()?;
            let index = index.parse::<u64>()?;
            if standard {
                ensure!(
                    height >= start_height && height < p.live_from,
                    "token activity outside indexed range"
                );
                if let Some((previous_height, previous_index)) = previous {
                    if previous_height == height {
                        ensure!(
                            previous_index.checked_add(1) == Some(index),
                            "missing accepted token activity; refusing incomplete backfill"
                        );
                    } else {
                        verify_event_count(
                            &*b,
                            &plugin,
                            previous_height,
                            previous_index
                                .checked_add(1)
                                .context("activity index overflow")?,
                        )?;
                        verify_empty_blocks(&*b, &plugin, previous_height.saturating_add(1), height)?;
                        ensure!(index == 0, "missing first accepted token activity");
                    }
                } else {
                    verify_empty_blocks(&*b, &plugin, start_height, height)?;
                    ensure!(index == 0, "missing first accepted token activity");
                }
                previous = Some((height, index));
            }
            let history: Value = if standard {
                let full = format!("plugin/{plugin}/history/{height:010}/{index:010}");
                let value = b.state(full.as_bytes())?.context(
                    "token activity source history is missing; refusing incomplete backfill",
                )?;
                serde_json::from_slice(&value)?
            } else {
                serde_json::from_slice(&value)?
            };
            ensure!(history["height"] == height, "token history height mismatch");
            let pending = {
                let read = &*b;
                token_record(&history, index, index, standard, None, |key| {
                    let full = if let Some(key) = key.strip_prefix('@') {
                        format!("opi/{plugin}/{key}")
                    } else {
                        format!("plugin/{plugin}/{key}")
                    };
                    read.state(full.as_bytes())?
                        .map(|v| Ok(serde_json::from_slice(&v)?))
                        .transpose()
                })?
            };
            if let Some(pending) = pending {
                writer.insert(b, &plugin, height, Some(index), pending)?;
            }
            p.cursors.insert(plugin.clone(), Some(key.into()));
            count += 1;
        }
        if exhausted {
            if standard {
                let from = if let Some((height, index)) = previous {
                    verify_event_count(
                        &*b,
                        &plugin,
                        height,
                        index.checked_add(1).context("activity index overflow")?,
                    )?;
                    height.saturating_add(1)
                } else {
                    start_height
                };
                verify_empty_blocks(&*b, &plugin, from, p.live_from)?;
            }
            p.complete.insert(plugin.clone());
        }
        crate::meta::error::debug!("Activity backfill {plugin}: {count} history records, complete={exhausted}");
    }
    let complete = p.complete.len() == p.cursors.len();
    aux_put(b, META, META_KEY, &serde_json::to_vec(&p)?)?;
    if complete {
        tokens::initialize(b)?;
    }
    Ok(complete)
}

pub(crate) fn rollback(b: &mut dyn Kv, height: u32) -> Result<()> {
    let Some(mut p) = progress(&*b)? else {
        return Ok(());
    };
    // An immutable event's height identifies its complete rollback footprint.
    for code in 1..=8 {
        let lower = position(code, height, 0);
        let upper = position(code, height, u64::MAX);
        let mut rows = Vec::new();
        aux_visit(&*b, EVENTS, &lower, Some(&upper), false, &mut |k, v| {
            rows.push((k.to_vec(), v.to_vec()));
            Ok(true)
        })?;
        for (key, value) in rows {
            let record: Record = bincode::deserialize(&value)?;
            let index = u64::from_be_bytes(key[5..].try_into()?);
            for lookup in lookup_keys(code, height, index, &record) {
                aux_delete(b, LOOKUPS, &lookup)?;
            }
            aux_delete(b, EVENTS, &key)?;
            tokens::remove(b, &key, &record)?;
        }
    }
    p.live_from = p.live_from.min(height);
    aux_put(b, META, META_KEY, &serde_json::to_vec(&p)?)?;
    Ok(())
}

pub(crate) fn status<T: Tables + ?Sized>(metadata: &T) -> Result<Option<Value>> {
    Ok(progress(metadata)?.map(|p| json!({"version":p.version,"live_from_height":p.live_from,"token_backfill_complete":p.cursors.len()==p.complete.len(),"completed_token_plugins":p.complete})))
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivityQuery {
    pub address: Option<String>,
    pub pkscript: Option<String>,
    pub ticker: Option<String>,
    pub from_height: Option<u32>,
    pub to_height: Option<u32>,
    pub order: Option<Order>,
    pub limit: Option<usize>,
    pub cursor: Option<String>,
    pub action: Option<String>,
    pub page: Option<u32>,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Order {
    #[default]
    Asc,
    Desc,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Filter {
    plugin: String,
    script: Option<String>,
    ticker: Option<String>,
    from: u32,
    to: Option<u32>,
    order: Order,
    #[serde(default)]
    action: Option<String>,
}
#[derive(Serialize, Deserialize)]
struct Cursor {
    version: u32,
    filter: Filter,
    checkpoint: BlockRef,
    last: Vec<u8>,
}

struct ResponseBudget(usize);
impl std::io::Write for ResponseBudget {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0 = self
            .0
            .checked_sub(bytes.len())
            .ok_or_else(|| std::io::Error::other("response exceeds budget"))?;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn negative(amount: &str) -> String {
    if amount == "0" {
        "0".into()
    } else {
        format!("-{amount}")
    }
}

fn block_ref<T: Tables + ?Sized>(t: &T, height: u32) -> Result<Option<BlockRef>> {
    Ok(stored_block(t, height)?.map(|s| s.block))
}

/// Store::address_activity (`setup` = Manifest-Plugins, `start_height` = Wiedergabe-Untergrenze)
pub fn address_activity<T: Tables + ?Sized>(
    read: &T,
    setup: &[PluginSetup],
    params: ChainParams,
    start_height: u32,
    plugin: &str,
    query: ActivityQuery,
) -> Result<Value> {
    use sha2::{Digest, Sha256};
    let code = plugin_code(plugin)?;
    let setup = setup
        .iter()
        .find(|s| s.id == plugin)
        .context("bad request: plugin is disabled")?;
    ensure!(
        !(query.address.is_some() && query.pkscript.is_some()),
        "bad request: provide address or pkscript, not both"
    );
    let owner_script = match (query.address.as_deref(), query.pkscript.as_deref()) {
        (Some(address), _) => Some(hex::decode(
            crate::meta::chain::script_for_owner(address, params)
                .context("bad request: invalid address")?,
        )?),
        (_, Some(script)) => {
            Some(hex::decode(script).context("bad request: invalid pkscript")?)
        }
        _ => None,
    };
    ensure!(
        owner_script.as_ref().is_none_or(|s| s.len() <= 10000),
        "bad request: pkscript exceeds limit"
    );
    ensure!(
        query.ticker.is_none() || setup.kind == PluginKind::Tokens,
        "bad request: ticker requires a token plugin"
    );
    let ticker = query
        .ticker
        .map(|t| crate::meta::plugins::classic_unicode::lowercase(&t));
    ensure!(
        ticker
            .as_ref()
            .is_none_or(|t| !t.is_empty() && t.len() <= 16 && !t.contains('\0')),
        "bad request: invalid ticker"
    );
    let limit = query.limit.unwrap_or(50);
    ensure!(
        (1..=200).contains(&limit),
        "bad request: limit must be between 1 and 200"
    );
    ensure!(
        query.action.as_deref().is_none_or(|a| [
            "deploy",
            "mint",
            "transfer-inscribe",
            "transfer-settle"
        ]
        .contains(&a)),
        "bad request: invalid activity action"
    );
    let page = query.page.unwrap_or(1);
    ensure!(
        (1..=100_000).contains(&page) && (query.cursor.is_none() || page == 1),
        "bad request: invalid activity page"
    );
    let mut skip = (page as usize - 1) * limit;
    let filter = Filter {
        plugin: plugin.into(),
        script: owner_script
            .as_ref()
            .map(|s| hex::encode(Sha256::digest(s))),
        ticker,
        from: query.from_height.unwrap_or(start_height),
        to: query.to_height,
        order: query.order.unwrap_or_default(),
        action: query.action,
    };
    ensure!(
        filter.to.is_none_or(|h| h >= filter.from),
        "bad request: invalid height range"
    );
    let cursor = query
        .cursor
        .as_deref()
        .map(|s| -> Result<Cursor> {
            ensure!(s.len() <= 8192, "bad request: cursor too long");
            let cursor: Cursor =
                serde_json::from_slice(&hex::decode(s).context("bad request: invalid cursor")?)
                    .context("bad request: invalid cursor")?;
            ensure!(
                cursor.version == 1 && cursor.filter == filter,
                "bad request: cursor belongs to another query"
            );
            Ok(cursor)
        })
        .transpose()?;
    let p = progress(read)?.context("activity index is not initialized")?;
    ensure!(
        p.cursors.len() == p.complete.len(),
        "activity index backfill is incomplete"
    );
    let indexed_tip = tip(read)?.map(|s| s.block);
    let checkpoint = if let Some(cursor) = &cursor {
        let canonical = block_ref(read, cursor.checkpoint.height)?;
        ensure!(
            canonical
                .as_ref()
                .is_some_and(|b| b.hash == cursor.checkpoint.hash),
            "checkpoint changed: activity cursor was invalidated by a reorg"
        );
        canonical
    } else {
        let height = indexed_tip
            .as_ref()
            .map(|t| filter.to.unwrap_or(t.height).min(t.height));
        height
            .map(|h| block_ref(read, h))
            .transpose()?
            .flatten()
    };
    let coverage_from = if setup.kind == PluginKind::Tokens {
        start_height
    } else {
        p.coverage_from.get(plugin).copied().unwrap_or(p.live_from)
    };
    let coverage = json!({"from_height":coverage_from,"through_height":checkpoint.as_ref().map(|b|b.height),"complete_for_requested_range":filter.from>=coverage_from,"accepted_activity_only":true});
    let mut data = Vec::new();
    let mut response_budget = ResponseBudget(8 * 1024 * 1024);
    let mut next_cursor = None;
    if let Some(checkpoint) = &checkpoint {
        let owner_id = owner_script
            .as_ref()
            .map(|s| owner_id(read, s))
            .transpose()?;
        // A missing address is an empty result, never a protocol-wide scan.
        if !matches!(owner_id, Some(None)) {
            let owner_id = owner_id.flatten();
            let lookup = owner_id.is_some() || filter.ticker.is_some();
            let prefix = if lookup {
                lookup_prefix(code, owner_id, filter.ticker.as_deref())
            } else {
                vec![code]
            };
            let from = filter.from.max(coverage_from);
            if from <= checkpoint.height {
                let mut lower = prefix.clone();
                lower.extend(from.to_be_bytes());
                lower.extend(0u64.to_be_bytes());
                let mut upper = prefix.clone();
                upper.extend(checkpoint.height.to_be_bytes());
                upper.extend(u64::MAX.to_be_bytes());
                if let Some(cursor) = &cursor {
                    ensure!(
                        cursor.last.len() == prefix.len() + 12
                            && cursor.last.starts_with(&prefix)
                            && cursor.last >= lower
                            && cursor.last <= upper,
                        "bad request: invalid cursor position"
                    );
                    if filter.order == Order::Asc {
                        lower = cursor.last.clone();
                    } else {
                        upper = cursor.last.clone();
                    }
                }
                let table = if lookup { LOOKUPS } else { EVENTS };
                let mut last: Option<Vec<u8>> = None;
                aux_visit(read, table, &lower, Some(&upper), filter.order == Order::Desc, &mut |key, _| {
                    if cursor.as_ref().is_some_and(|c| c.last == key) {
                        return Ok(true);
                    }
                    let tail = &key[key.len() - 12..];
                    let height = u32::from_be_bytes(tail[..4].try_into()?);
                    let index = u64::from_be_bytes(tail[4..].try_into()?);
                    let event_key = position(code, height, index);
                    let record: Record = bincode::deserialize(
                        &aux_get(read, EVENTS, &event_key)?.context("activity reference is missing")?,
                    )?;
                    if filter
                        .action
                        .as_deref()
                        .is_some_and(|a| a != record.action.name())
                    {
                        return Ok(true);
                    }
                    if skip > 0 {
                        skip -= 1;
                        return Ok(true);
                    }
                    if data.len() == limit {
                        next_cursor = Some(hex::encode(serde_json::to_vec(&Cursor {
                            version: 1,
                            filter: filter.clone(),
                            checkpoint: checkpoint.clone(),
                            last: last.clone().context("missing activity cursor position")?,
                        })?));
                        return Ok(false);
                    }
                    let block: StoredBlock =
                        stored_block(read, height)?.context("activity block is missing")?;
                    let history = match &record.source {
                        Source::History(source_index) => {
                            let key = format!(
                                "plugin/{plugin}/history/{height:010}/{source_index:010}"
                            );
                            let value = read
                                .state(key.as_bytes())?
                                .context("activity source history is missing")?;
                            serde_json::from_slice::<Value>(&value)?
                        }
                        Source::Inline {
                            transaction,
                            inscription_id,
                            data,
                        } => {
                            json!({"transaction":transaction,"inscription_id":inscription_id,"data":serde_json::from_str::<Value>(data)?})
                        }
                    };
                    let mut participants = Vec::new();
                    for (id, roles) in &record.participants {
                        let owner = OwnerRecord::parse(
                            &aux_get(read, OWNERS, &id.to_be_bytes())?
                                .context("activity owner is missing")?,
                        )?;
                        let mut names = Vec::new();
                        if roles & ACTOR != 0 {
                            names.push("actor");
                        }
                        if roles & SENDER != 0 {
                            names.push("sender");
                        }
                        if roles & RECEIVER != 0 {
                            names.push("receiver");
                        }
                        let mut available = "0".to_owned();
                        let mut reserved = "0".to_owned();
                        if let Some(amount) = &record.amount {
                            match record.action {
                                Action::Mint => {
                                    available = amount.clone();
                                }
                                Action::Reserve => {
                                    available = negative(amount);
                                    reserved = amount.clone();
                                }
                                Action::Settle => {
                                    if roles & SENDER != 0 {
                                        reserved = negative(amount);
                                    }
                                    if roles & RECEIVER != 0 {
                                        available = amount.clone();
                                    }
                                }
                                _ => {}
                            }
                        }
                        participants.push(json!({"pkscript":hex::encode(owner.script),"address":owner.address,"roles":names,"available_delta":available,"reserved_delta":reserved}));
                    }
                    participants
                        .sort_by(|a, b| a["pkscript"].as_str().cmp(&b["pkscript"].as_str()));
                    let row = json!({"event_id":format!("{plugin}:{height}:{index}"),"protocol":plugin,"height":height,"block_hash":block.block.hash,"timestamp":block.block.timestamp,
                        "transaction":history["transaction"],"inscription_id":history["inscription_id"],"action":record.action.name(),"ticker":record.ticker,"amount":record.amount,"decimals":record.decimals,
                        "fee_refund":record.fee_refund,"participants":participants,"data":history["data"]});
                    serde_json::to_writer(&mut response_budget, &row)
                        .context("activity response exceeds 8 MiB; reduce limit")?;
                    data.push(row);
                    last = Some(key.to_vec());
                    Ok(true)
                })?;
            }
        }
    }
    Ok(
        json!({"indexed_tip":indexed_tip,"checkpoint":checkpoint,"coverage":coverage,"data":data,"next_cursor":next_cursor}),
    )
}

/// Der Wiedergabe-Zustand der Hilfstabellen fuer Status (DatabaseRows der Referenz, ohne Plattenzaehlung)
pub(crate) fn count<T: Tables + ?Sized>(t: &T, table: u8) -> Result<u64> {
    let mut n = 0u64;
    aux_visit(t, table, &[], None, false, &mut |_, _| {
        n += 1;
        Ok(true)
    })?;
    Ok(n)
}
