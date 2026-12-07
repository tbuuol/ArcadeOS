//! store.rs (ord-metaprotocols 0.1.1): der logische Schluessel-Wert-Zustand `State` und `commit` (Block-Event-Hashes je
//! Plugin). Gespeichert wird in chaind's LMDB-Umgebung, Tabelle `ordmeta` mit Rueckweg `ordmeta_undo` (wie die ord-Tabellen);
//! der Rueckweg ersetzt die Vorher-Abbilder (`before`/UNDO) der Referenz, das Ergebnis eines Reorgs ist dasselbe.
//! Speicherform wie die Referenz mit `open_packed` (normalized-v1, codec.rs); nicht portiert: Cache, redb.
//! Logische Werte sind die Bytes der Referenz (bincode bzw. JSON, Coins: Wert LE + bincode-Marken).

use crate::index::store::Batch;
use crate::meta::{
    config::ChainParams,
    error::{ensure, store, Context, Result},
    types::{BlockRef, BlockStats, Coin},
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use std::collections::BTreeMap;
use std::ops::Bound;

/// Was der Zustand vom Speicher braucht (chaind Batch; in Tests auch eine Map)
pub trait Kv {
    fn get(&self, key: &[u8]) -> std::result::Result<Option<Vec<u8>>, String>;
    fn prefix(&self, pre: &[u8]) -> std::result::Result<Vec<(Vec<u8>, Vec<u8>)>, String>;
    fn put(&mut self, key: &[u8], val: &[u8]) -> std::result::Result<(), String>;
    fn delete(&mut self, key: &[u8]) -> std::result::Result<(), String>;
    /// Schreiben ohne Rueckweg: die Hilfstabellen (siehe `AUX`) nimmt `rollback` selbst zurueck wie die Referenz
    fn put_raw(&mut self, key: &[u8], val: &[u8]) -> std::result::Result<(), String>;
    fn delete_raw(&mut self, key: &[u8]) -> std::result::Result<(), String>;
    /// Geordneter Bereich ab `lower` (einschliesslich) bis `upper`, vorwaerts oder rueckwaerts, bis der Besucher
    /// false sagt. Nur fuer Bereiche mit kurzen Schluesseln (Hilfstabellen, Verlaufs-/Hash-Zeilen).
    fn visit(
        &self,
        lower: &[u8],
        upper: Bound<&[u8]>,
        rev: bool,
        f: &mut RawVisitor<'_>,
    ) -> std::result::Result<(), String>;
}

pub type RawVisitor<'a> = dyn FnMut(&[u8], &[u8]) -> std::result::Result<bool, String> + 'a;

/// Die uebrigen redb-Tabellen der Referenz (blocks, metadata, activity_events, activity_lookups,
/// token_query_metrics_v1, owners, owner_ids) liegen in derselben Tabelle `meta` unter `AUX` + Kennbyte. Kein
/// logischer Zustandsschluessel der Referenz beginnt mit 0xFF (Text oder 'u' + Txid); Zustands-Hashes lesen nur
/// benannte Vorsilben, der Snapshot-Vergleich nimmt diesen Bereich aus (die Referenz hasht nur STATE).
pub const AUX: u8 = 0xFF;
pub const BLOCKS: u8 = b'b';
pub const META: u8 = b'm';
pub const EVENTS: u8 = b'e';
pub const LOOKUPS: u8 = b'l';
pub const METRICS: u8 = b't';
pub const OWNERS: u8 = b'o';
pub const OWNER_IDS: u8 = b'i';

pub fn aux(table: u8, key: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + key.len());
    out.push(AUX);
    out.push(table);
    out.extend_from_slice(key);
    out
}

/// Lesen von Zustand und Hilfstabellen, im Block (Kv) wie in einer Lese-Transaktion (view::MetaRead)
pub trait Tables {
    fn state(&self, key: &[u8]) -> Result<Option<Vec<u8>>>;
    /// Alle Zustandszeilen mit dieser Vorsilbe (logisch, auch lange Schluessel), in Schluessel-Reihenfolge
    fn rows(&self, pre: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>>;
    fn range(&self, lower: &[u8], upper: Bound<&[u8]>, rev: bool, f: &mut RawVisitor<'_>) -> Result<()>;
}

impl<T: Kv + ?Sized> Tables for T {
    fn state(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        self.get(key).map_err(store)
    }
    fn rows(&self, pre: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        self.prefix(pre).map_err(store)
    }
    fn range(&self, lower: &[u8], upper: Bound<&[u8]>, rev: bool, f: &mut RawVisitor<'_>) -> Result<()> {
        self.visit(lower, upper, rev, f).map_err(store)
    }
}

pub fn aux_get<T: Tables + ?Sized>(t: &T, table: u8, key: &[u8]) -> Result<Option<Vec<u8>>> {
    t.state(&aux(table, key))
}

/// Tabellen-Bereich lower..=upper (None: bis zum Tabellenende); der Besucher sieht tabellen-relative Schluessel
pub fn aux_visit<T: Tables + ?Sized>(
    t: &T,
    table: u8,
    lower: &[u8],
    upper: Option<&[u8]>,
    rev: bool,
    f: &mut dyn FnMut(&[u8], &[u8]) -> Result<bool>,
) -> Result<()> {
    let low = aux(table, lower);
    let high = match upper {
        Some(upper) => aux(table, upper),
        None => vec![AUX, table + 1],
    };
    let bound = if upper.is_some() { Bound::Included(high.as_slice()) } else { Bound::Excluded(high.as_slice()) };
    let mut failure = None;
    t.range(&low, bound, rev, &mut |k, v| match f(&k[2..], v) {
        Ok(more) => Ok(more),
        Err(error) => {
            failure = Some(error);
            Ok(false)
        }
    })?;
    failure.map_or(Ok(()), Err)
}

/// Letzter Eintrag einer Hilfstabelle (redb `last()`)
pub fn aux_last<T: Tables + ?Sized>(t: &T, table: u8) -> Result<Option<(Vec<u8>, Vec<u8>)>> {
    let mut last = None;
    aux_visit(t, table, &[], None, true, &mut |k, v| {
        last = Some((k.to_vec(), v.to_vec()));
        Ok(false)
    })?;
    Ok(last)
}

pub fn aux_put(b: &mut dyn Kv, table: u8, key: &[u8], value: &[u8]) -> Result<()> {
    b.put_raw(&aux(table, key), value).map_err(store)
}

pub fn aux_delete(b: &mut dyn Kv, table: u8, key: &[u8]) -> Result<()> {
    b.delete_raw(&aux(table, key)).map_err(store)
}

/// Store::tip / block: die eingetragenen Bloecke (StoredBlock je Hoehe, Schluessel Hoehe BE)
pub fn stored_block<T: Tables + ?Sized>(t: &T, height: u32) -> Result<Option<StoredBlock>> {
    aux_get(t, BLOCKS, &height.to_be_bytes())?
        .map(|v| Ok(bincode::deserialize(&v)?))
        .transpose()
}

pub fn tip<T: Tables + ?Sized>(t: &T) -> Result<Option<StoredBlock>> {
    aux_last(t, BLOCKS)?
        .map(|(_, v)| Ok(bincode::deserialize(&v)?))
        .transpose()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredBlock {
    pub block: BlockRef,
    pub stats: BlockStats,
}


pub struct State<'a> {
    pub(crate) b: &'a mut (dyn Kv + 'a),
    pub(crate) height: u32,
    pub(crate) protocol_events: BTreeMap<String, crate::meta::event_hash::Stream>,
    pub(crate) params: ChainParams,
    pub(crate) activity: Option<crate::meta::activity::ActivityWriter>,
}

impl State<'_> {
    pub fn logical_keys(&self, prefix: &[u8]) -> Result<Vec<Vec<u8>>> {
        Ok(self.b.prefix(prefix).map_err(store)?.into_iter().map(|(k, _)| k).collect())
    }
    pub(crate) fn coin(&self, key: &[u8]) -> Result<Option<Coin>> {
        self.bytes(key)?
            .map(|payload| {
                let value = u64::from_le_bytes(payload.get(..8).context("truncated coin")?.try_into()?);
                let inscriptions = if payload.len() == 8 {
                    Vec::new()
                } else {
                    bincode::deserialize(&payload[8..])?
                };
                Ok(Coin {
                    value,
                    inscriptions,
                })
            })
            .transpose()
    }
    pub(crate) fn latest_protocol_event_index(&self, plugin: &str) -> Result<u64> {
        self.protocol_events
            .get(plugin)
            .and_then(|stream| stream.records.checked_sub(1))
            .context("token history has no preceding protocol event")
    }
    pub fn protocol_event(
        &mut self,
        plugin: &str,
        row: &str,
        data: serde_json::Value,
    ) -> Result<()> {
        let stream = self.protocol_events.entry(plugin.into()).or_default();
        let index = stream.records;
        stream.push(row.as_bytes());
        let value = serde_json::to_vec(&data)?;
        self.put_bytes(
            format!("opi/{plugin}/activity/{:010}/{index:010}", self.height).as_bytes(),
            &value,
        )?;
        if let Some(id) = data["inscription_id"].as_str() {
            self.put_bytes(
                format!("opi/{plugin}/event/{id}/{:010}/{index:010}", self.height).as_bytes(),
                &value,
            )?;
        }
        Ok(())
    }
    pub fn bytes(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        self.b.get(key).map_err(store)
    }
    pub fn get<T: DeserializeOwned>(&self, key: &[u8]) -> Result<Option<T>> {
        self.bytes(key)?
            .map(|value| Ok(bincode::deserialize(&value)?))
            .transpose()
    }
    pub fn put<T: Serialize>(&mut self, key: &[u8], value: &T) -> Result<()> {
        self.put_bytes(key, &bincode::serialize(value)?)
    }
    pub fn put_bytes(&mut self, key: &[u8], value: &[u8]) -> Result<()> {
        self.b.put(key, value).map_err(store)
    }
    pub fn remove(&mut self, key: &[u8]) -> Result<()> {
        self.b.delete(key).map_err(store)
    }
}

/// Store::commit ohne redb: `apply` im Zustand des Blocks, danach je Plugin mit Profil `standard` der Block-Event-Hash
/// und der kumulative Hash unter `opi/{id}/hash/{hoehe:010}`. `start_height` = Wiedergabe-Untergrenze (erste
/// Inscription-Hoehe); dort beginnt die Hash-Kette.
pub fn commit<F>(
    b: &mut dyn Kv,
    params: ChainParams,
    start_height: u32,
    standard_plugins: &[String],
    block: &BlockRef,
    apply: F,
) -> Result<BlockStats>
where
    F: FnOnce(&mut State<'_>) -> Result<BlockStats>,
{
    match tip(&*b)? {
        Some(previous) => ensure!(
            block.height == previous.block.height + 1 && block.previous_hash == previous.block.hash,
            "block does not extend the committed tip"
        ),
        None => {
            ensure!(
                block.height == start_height,
                "block does not begin at the configured inscription start height"
            );
            if block.height == 0 {
                ensure!(block.hash == params.genesis(), "unexpected genesis");
            }
        }
    }
    let activity = crate::meta::activity::ActivityWriter::open(&*b, params)?;
    let mut state = State {
        b: &mut *b,
        height: block.height,
        protocol_events: BTreeMap::new(),
        params,
        activity,
    };
    let stats = apply(&mut state)?;
    for plugin in standard_plugins {
        let stream = state.protocol_events.remove(plugin).unwrap_or_default();
        let event_count = stream.records;
        let block_event_hash = stream.finish();
        let previous = if block.height == start_height {
            None
        } else {
            let key = format!("opi/{}/hash/{:010}", plugin, block.height - 1);
            let previous: crate::meta::event_hash::BlockHashes = serde_json::from_slice(
                &state
                    .bytes(key.as_bytes())?
                    .context("missing preceding activity hash; replay required")?,
            )?;
            Some(previous.cumulative_event_hash)
        };
        let hashes = crate::meta::event_hash::BlockHashes {
            block_height: block.height,
            block_hash: block.hash.clone(),
            cumulative_event_hash: crate::meta::event_hash::cumulative(
                previous.as_deref(),
                &block_event_hash,
            ),
            block_event_hash,
            event_count,
        };
        state.put_bytes(
            format!("opi/{}/hash/{:010}", plugin, block.height).as_bytes(),
            &serde_json::to_vec(&hashes)?,
        )?;
    }
    drop(state);
    aux_put(
        b,
        BLOCKS,
        &block.height.to_be_bytes(),
        &bincode::serialize(&StoredBlock {
            block: block.clone(),
            stats: stats.clone(),
        })?,
    )?;
    crate::meta::activity::tokens::checkpoint(b)?;
    Ok(stats)
}

/// Store::rollback_tip ohne die Zustands-Zeilen (die nimmt chaind's Rueckweg `meta_undo` zurueck): die Aktivitaet der
/// Hoehe (activity::rollback), der Block-Eintrag und der Zaehler-Stand, wie die Referenz in derselben Transaktion
pub fn rollback(b: &mut dyn Kv, height: u32) -> Result<()> {
    ensure!(
        tip(&*b)?.is_some_and(|tip| tip.block.height == height),
        "rollback is not at the committed tip"
    );
    crate::meta::activity::rollback(b, height)?;
    aux_delete(b, BLOCKS, &height.to_be_bytes())?;
    crate::meta::activity::tokens::checkpoint(b)
}

/// Speicherform (Plan "Groessenpruefung" F2): wie die Referenz mit `open_packed` (normalized-v1, siehe codec.rs).
/// Schluessel: Vorsilben-Code der Referenz (`codec::key`, ordnungserhaltend). LMDB nimmt Schluessel bis 511 Byte,
/// redb beliebig lange: kodierte Schluessel bis `SHORT` Byte liegen unveraendert, laengere unter
/// `erste SHORT Byte + sha256(kodierter Schluessel)` (genau `LONG` Byte), der Wert ist dann
/// `Laenge u32 LE + kodierter Schluessel + Wert`. Werte: Zustandszeilen gepackt/normalisiert wie die Referenz, die
/// Hilfstabellen unter `AUX` roh (eigene redb-Tabellen in der Referenz). Alles Lesen liefert logische Schluessel und
/// Werte, nach logischem Schluessel sortiert, wie redb.
pub const SHORT: usize = 400;
pub const LONG: usize = SHORT + 32;

fn hashed(n: Vec<u8>) -> Vec<u8> {
    if n.len() <= SHORT {
        return n;
    }
    use sha2::{Digest, Sha256};
    let mut physical = n[..SHORT].to_vec();
    physical.extend_from_slice(&Sha256::digest(&n));
    physical
}

/// Gespeicherter Schluessel zu einem logischen
pub fn physical_key(key: &[u8]) -> Vec<u8> {
    hashed(crate::meta::codec::key(key))
}

fn wrap_long(key: &[u8], value: &[u8]) -> Vec<u8> {
    let n = crate::meta::codec::key(key);
    if n.len() <= SHORT {
        return value.to_vec();
    }
    let mut out = Vec::with_capacity(4 + n.len() + value.len());
    out.extend_from_slice(&(n.len() as u32).to_le_bytes());
    out.extend_from_slice(&n);
    out.extend_from_slice(value);
    out
}

/// (logischer Schluessel, gespeicherter Wert) aus einem gespeicherten Paar
pub fn logical(physical: &[u8], value: &[u8]) -> std::result::Result<(Vec<u8>, Vec<u8>), String> {
    let (n, value) = if physical.len() == LONG {
        let len = u32::from_le_bytes(value.get(..4).ok_or("meta: kaputter langer Schluessel")?.try_into().unwrap()) as usize;
        let n = value.get(4..4 + len).ok_or("meta: kaputter langer Schluessel")?;
        (n, &value[4 + len..])
    } else {
        (physical, value)
    };
    let key = crate::meta::codec::logical_key(n).map_err(|e| e.0)?.into_owned();
    Ok((key, value.to_vec()))
}

fn is_aux(key: &[u8]) -> bool {
    key.first() == Some(&AUX)
}

/// Gespeicherte Paare lesen (chaind-Batch im Block, Lese-Transaktion in view.rs)
pub trait Phys {
    fn pget(&self, key: &[u8]) -> std::result::Result<Option<Vec<u8>>, String>;
    fn pvisit(&self, lower: &[u8], upper: Bound<&[u8]>, rev: bool, f: &mut RawVisitor<'_>) -> std::result::Result<(), String>;
}

/// Gespeicherter (gepackter) Wert eines logischen Schluessels
pub fn stored<P: Phys + ?Sized>(p: &P, key: &[u8]) -> std::result::Result<Option<Vec<u8>>, String> {
    let Some(v) = p.pget(&physical_key(key))? else {
        return Ok(None);
    };
    if crate::meta::codec::key(key).len() <= SHORT {
        return Ok(Some(v));
    }
    let (stored, v) = logical(&physical_key(key), &v)?;
    if stored != key {
        return Err("meta: Schluessel-Kollision".into());
    }
    Ok(Some(v))
}

fn owner<P: Phys + ?Sized>(p: &P, id: u64) -> Result<crate::meta::codec::OwnerRecord> {
    crate::meta::codec::OwnerRecord::parse(
        &stored(p, &aux(OWNERS, &id.to_be_bytes())).map_err(store)?.context("missing owner")?,
    )
}

/// Gespeicherten Wert zu einem logischen Schluessel entpacken (normalized::decode)
pub fn decode<P: Phys + ?Sized>(p: &P, key: &[u8], value: Vec<u8>) -> std::result::Result<Vec<u8>, String> {
    if is_aux(key) {
        return Ok(value);
    }
    crate::meta::codec::decode(key, &value, &mut |id| owner(p, id), &mut |target| stored(p, target).map_err(store))
        .map(|v| v.into_owned())
        .map_err(|e| e.0)
}

pub fn lget<P: Phys + ?Sized>(p: &P, key: &[u8]) -> std::result::Result<Option<Vec<u8>>, String> {
    stored(p, key)?.map(|v| decode(p, key, v)).transpose()
}

/// Kleinster Schluessel nach allen mit dieser Vorsilbe (None: keiner)
fn after_prefix(pre: &[u8]) -> Option<Vec<u8>> {
    let mut end = pre.to_vec();
    while let Some(last) = end.pop() {
        if last < 0xff {
            end.push(last + 1);
            return Some(end);
        }
    }
    None
}

/// start <= Schluessel < end (logisch; end None: bis zum Ende), entpackt und logisch sortiert
pub fn lrange<P: Phys + ?Sized>(
    p: &P,
    start: &[u8],
    end: Option<&[u8]>,
) -> std::result::Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
    if end.is_some_and(|end| start >= end) {
        return Ok(Vec::new());
    }
    // physisch: die Kodierung erhaelt die Ordnung; lange Schluessel tragen ihre ersten SHORT Byte vorn, darum die
    // Grenzen auf SHORT gekuerzt (Ende mit 0xff dahinter, damit kein gekuerzter Schluessel herausfaellt), danach
    // logisch gefiltert
    let lower = crate::meta::codec::key(start);
    let lower = &lower[..lower.len().min(SHORT)];
    let upper = end.map(|end| {
        let n = crate::meta::codec::key(end);
        let mut u = n[..n.len().min(SHORT)].to_vec();
        if n.len() > SHORT {
            u.push(0xff);
        }
        u
    });
    let bound = match &upper {
        Some(u) => Bound::Excluded(u.as_slice()),
        None => Bound::Unbounded,
    };
    let mut raw = Vec::new();
    p.pvisit(lower, bound, false, &mut |k, v| {
        raw.push((k.to_vec(), v.to_vec()));
        Ok(true)
    })?;
    let mut out = Vec::new();
    let mut long = false;
    for (k, v) in raw {
        long |= k.len() == LONG;
        let (k, v) = logical(&k, &v)?;
        if k.as_slice() >= start && end.is_none_or(|end| k.as_slice() < end) {
            let v = decode(p, &k, v)?;
            out.push((k, v));
        }
    }
    if long {
        out.sort_by(|a, b| a.0.cmp(&b.0));
    }
    Ok(out)
}

pub fn lprefix<P: Phys + ?Sized>(p: &P, pre: &[u8]) -> std::result::Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
    let end = after_prefix(pre);
    Ok(lrange(p, pre, end.as_deref())?.into_iter().filter(|(k, _)| k.starts_with(pre)).collect())
}

/// Bereich mit kurzen Grenzen in Schluessel-Reihenfolge (vorwaerts/rueckwaerts) bis der Besucher false sagt; ein
/// langer Schluessel darin waere ein Fehler der Schluessel-Form (kommt in den genutzten Bereichen nicht vor)
pub fn lvisit<P: Phys + ?Sized>(
    p: &P,
    lower: &[u8],
    upper: Bound<&[u8]>,
    rev: bool,
    f: &mut RawVisitor<'_>,
) -> std::result::Result<(), String> {
    let lo = crate::meta::codec::key(lower);
    let hi = match upper {
        Bound::Included(u) | Bound::Excluded(u) => Some(crate::meta::codec::key(u)),
        Bound::Unbounded => None,
    };
    if lo.len() > SHORT || hi.as_ref().is_some_and(|h| h.len() > SHORT) {
        return Err("meta: Bereich mit langem Schluessel".into());
    }
    let bound = match (&upper, &hi) {
        (Bound::Included(_), Some(h)) => Bound::Included(h.as_slice()),
        (Bound::Excluded(_), Some(h)) => Bound::Excluded(h.as_slice()),
        _ => Bound::Unbounded,
    };
    p.pvisit(&lo, bound, rev, &mut |k, v| {
        if k.len() == LONG {
            return Err("meta: langer Schluessel im Bereich".into());
        }
        let (k, v) = logical(k, v)?;
        let v = decode(p, &k, v)?;
        f(&k, &v)
    })
}

/// Der chaind-Batch der Tabelle `ordmeta` mit dieser Speicherform; die Kettenparameter fuer die Besitzer-Adressen
pub struct MetaBatch<'b, 'a, 't>(pub &'b mut Batch<'a, 't>, pub ChainParams);

impl Phys for MetaBatch<'_, '_, '_> {
    fn pget(&self, key: &[u8]) -> std::result::Result<Option<Vec<u8>>, String> {
        self.0.get(key)
    }
    fn pvisit(&self, lower: &[u8], upper: Bound<&[u8]>, rev: bool, f: &mut RawVisitor<'_>) -> std::result::Result<(), String> {
        self.0.visit(lower, upper, rev, f)
    }
}

impl MetaBatch<'_, '_, '_> {
    /// State::put_bytes der Referenz: Verweis statt Kopie, sonst normalisiert/gepackt
    fn encode(&mut self, key: &[u8], val: &[u8]) -> std::result::Result<Vec<u8>, String> {
        if is_aux(key) {
            return Ok(wrap_long(key, val));
        }
        if let Some(target) = crate::meta::codec::alias_target(key, val) {
            if lget(self, &target)?.as_deref() == Some(val) {
                let alias = crate::meta::codec::alias(key, &target).map_err(|e| e.0)?;
                return Ok(wrap_long(key, &alias));
            }
        }
        let params = self.1;
        let value = crate::meta::codec::encode(key, val, &mut |script| {
            let id = crate::meta::activity::intern(self, params, script)?;
            Ok((id, owner(self, id)?.address))
        })
        .map_err(|e| e.0)?;
        Ok(wrap_long(key, &value))
    }
}

impl Kv for MetaBatch<'_, '_, '_> {
    fn get(&self, key: &[u8]) -> std::result::Result<Option<Vec<u8>>, String> {
        lget(self, key)
    }
    fn prefix(&self, pre: &[u8]) -> std::result::Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
        lprefix(self, pre)
    }
    fn put(&mut self, key: &[u8], val: &[u8]) -> std::result::Result<(), String> {
        let value = self.encode(key, val)?;
        self.0.put(&physical_key(key), &value)
    }
    fn delete(&mut self, key: &[u8]) -> std::result::Result<(), String> {
        self.0.delete(&physical_key(key))
    }
    fn put_raw(&mut self, key: &[u8], val: &[u8]) -> std::result::Result<(), String> {
        let value = self.encode(key, val)?;
        self.0.put_raw(&physical_key(key), &value)
    }
    fn delete_raw(&mut self, key: &[u8]) -> std::result::Result<(), String> {
        self.0.delete_raw(&physical_key(key))
    }
    fn visit(&self, lower: &[u8], upper: Bound<&[u8]>, rev: bool, f: &mut RawVisitor<'_>) -> std::result::Result<(), String> {
        lvisit(self, lower, upper, rev, f)
    }
}

/// Zum Testen: ein logischer Speicher als Map
#[derive(Default)]
pub struct MapKv(pub BTreeMap<Vec<u8>, Vec<u8>>);

impl Kv for MapKv {
    fn get(&self, key: &[u8]) -> std::result::Result<Option<Vec<u8>>, String> {
        Ok(self.0.get(key).cloned())
    }
    fn prefix(&self, pre: &[u8]) -> std::result::Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
        Ok(self.0.range(pre.to_vec()..).take_while(|(k, _)| k.starts_with(pre)).map(|(k, v)| (k.clone(), v.clone())).collect())
    }
    fn put(&mut self, key: &[u8], val: &[u8]) -> std::result::Result<(), String> {
        self.0.insert(key.to_vec(), val.to_vec());
        Ok(())
    }
    fn delete(&mut self, key: &[u8]) -> std::result::Result<(), String> {
        self.0.remove(key);
        Ok(())
    }
    fn put_raw(&mut self, key: &[u8], val: &[u8]) -> std::result::Result<(), String> {
        self.put(key, val)
    }
    fn delete_raw(&mut self, key: &[u8]) -> std::result::Result<(), String> {
        self.delete(key)
    }
    fn visit(&self, lower: &[u8], upper: Bound<&[u8]>, rev: bool, f: &mut RawVisitor<'_>) -> std::result::Result<(), String> {
        let range = self.0.range::<[u8], _>((Bound::Included(lower), upper));
        if rev {
            for (k, v) in range.rev() {
                if !f(k, v)? {
                    break;
                }
            }
        } else {
            for (k, v) in range {
                if !f(k, v)? {
                    break;
                }
            }
        }
        Ok(())
    }
}
