//! state_hash.rs (ord-metaprotocols 0.1.1): eingefrorene Zustands-Hashes v1, Zeile fuer Zeile. Anpassungen:
//! bitcoin::hashes::sha256 durch sha2::Sha256 (gleiche Bytes, Hex vorwaerts wie sha256::Hash); Txid/OutPoint der
//! Referenz durch die Anzeige-Hilfen aus types.rs. Nicht portiert: `fetch` (CLI-Abruf per reqwest) und der
//! Doginals-Teil (`doginals/partial/`, nur Dogecoin; auf Litecoin gibt es diese Schluessel nie).
use crate::meta::{
    config::{Chain, Network},
    types::{txid_string, BlockRef, Counters, Inscription, Location, Mark},
};
use crate::meta::error::{bail, ensure, Context, Result};
use sha2::{Digest, Sha256};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub type RecordVisitor<'a> = dyn FnMut(&[u8], &[u8]) -> Result<()> + 'a;
pub type RangeVisitor<'a> = dyn FnMut(&[u8], &[u8]) -> Result<bool> + 'a;
pub trait HashView {
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>>;
    fn scan(&self, prefix: &[u8], visit: &mut RecordVisitor<'_>) -> Result<()>;
    /// Ordered half-open logical range. A false visitor result ends the page.
    /// Storage adapters override this with seeks and bounded iteration.
    fn scan_range(
        &self,
        start: &[u8],
        end: &[u8],
        key_len: Option<usize>,
        visit: &mut RangeVisitor<'_>,
    ) -> Result<()> {
        let mut active = true;
        self.scan(b"", &mut |key, value| {
            if active && key >= start && key < end && key_len.is_none_or(|len| key.len() == len) {
                active = visit(key, value)?;
            }
            Ok(())
        })
    }
    fn last_before(&self, prefix: &[u8], exclusive: &[u8]) -> Result<Option<Vec<u8>>> {
        let mut found = None;
        self.scan(prefix, &mut |key, value| {
            if key < exclusive {
                found = Some(value.to_vec());
            }
            Ok(())
        })?;
        Ok(found)
    }
    fn inscription(&self, id: &str) -> Result<Inscription>;
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HashContext {
    pub chain: Chain,
    pub network: Network,
    pub start_height: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StateDigest {
    pub schema: String,
    pub hash: String,
    pub records: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PluginDigest {
    pub id: String,
    pub version: String,
    pub parameters: Value,
    #[serde(flatten)]
    pub digest: StateDigest,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HashReport {
    pub algorithm: String,
    pub encoding: String,
    pub application_version: String,
    pub index_ruleset: String,
    pub context: HashContext,
    pub checkpoint: Option<BlockRef>,
    pub engine: Option<StateDigest>,
    pub plugins: Vec<PluginDigest>,
    pub state_hash: String,
    pub checkpoint_commitment: String,
}

/// Type-tagged canonical value encoding. Numbers are *integers only*. Token
/// quantities are decimal strings, so no floating-point rounding is involved.
pub fn canonical(value: &Value) -> Result<Vec<u8>> {
    fn length(out: &mut Vec<u8>, bytes: &[u8]) {
        out.extend((bytes.len() as u64).to_le_bytes());
        out.extend(bytes);
    }
    fn write(value: &Value, out: &mut Vec<u8>) -> Result<()> {
        match value {
            Value::Null => out.push(0),
            Value::Bool(false) => out.push(1),
            Value::Bool(true) => out.push(2),
            Value::Number(number) => {
                out.push(3);
                let n = if let Some(n) = number.as_i64() {
                    n.to_string()
                } else if let Some(n) = number.as_u64() {
                    n.to_string()
                } else {
                    bail!("state hash v1 permits only i64/u64 integer numbers")
                };
                length(out, n.as_bytes());
            }
            Value::String(text) => {
                out.push(4);
                length(out, text.as_bytes());
            }
            Value::Array(values) => {
                out.push(5);
                out.extend((values.len() as u64).to_le_bytes());
                for value in values {
                    write(value, out)?;
                }
            }
            Value::Object(values) => {
                out.push(6);
                out.extend((values.len() as u64).to_le_bytes());
                let mut keys: Vec<_> = values.keys().collect();
                keys.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
                for key in keys {
                    length(out, key.as_bytes());
                    write(&values[key], out)?;
                }
            }
        }
        Ok(())
    }
    let mut bytes = Vec::new();
    write(value, &mut bytes)?;
    Ok(bytes)
}

pub struct HashWriter {
    engine: Sha256,
    records: u64,
}
impl HashWriter {
    pub fn new(context: &HashContext, id: &str, schema: &str, parameters: Value) -> Result<Self> {
        let mut writer = Self {
            engine: Sha256::new(),
            records: 0,
        };
        // Frozen encoding domain: app/package renames must not change state hashes.
        writer.engine.update(b"ord-metaprotocol/state/v1\0");
        writer.frame(b"context",&canonical(&json!({"chain":context.chain,"network":context.network.core_name(),"start_height":context.start_height,"id":id,"schema":schema,"parameters":parameters}))?);
        Ok(writer)
    }
    fn frame(&mut self, key: &[u8], value: &[u8]) {
        self.engine.update(&[1]);
        self.engine.update(&(key.len() as u64).to_le_bytes());
        self.engine.update(key);
        self.engine.update(&(value.len() as u64).to_le_bytes());
        self.engine.update(value);
    }
    pub fn record(&mut self, key: &str, value: Value) -> Result<()> {
        self.frame(key.as_bytes(), &canonical(&value)?);
        self.records = self
            .records
            .checked_add(1)
            .context("state hash record count overflow")?;
        Ok(())
    }
    pub fn finish(mut self, schema: &str) -> StateDigest {
        self.engine.update(&[255]);
        self.engine.update(&self.records.to_le_bytes());
        StateDigest {
            schema: schema.into(),
            hash: hex::encode(self.engine.finalize()),
            records: self.records,
        }
    }
}

pub fn inscription(value: &Inscription) -> Result<Value> {
    let location = match &value.location {
        Location::Output { outpoint, offset } => {
            // bitcoin::OutPoint::from_str: "txid:vout", Txid 64 Hex-Zeichen, Anzeige klein
            let (txid, vout) = outpoint.rsplit_once(':').context("invalid outpoint")?;
            ensure!(
                txid.len() == 64 && txid.bytes().all(|b| b.is_ascii_hexdigit()),
                "invalid outpoint txid"
            );
            let vout: u32 = vout.parse()?;
            json!([
                "output",
                txid.to_ascii_lowercase(),
                vout,
                offset.to_string()
            ])
        }
        Location::Burned => json!(["burned"]),
        Location::Lost => json!(["lost"]),
        Location::Unbound => json!(["unbound"]),
        Location::Untrackable => json!(["untrackable"]),
    };
    let owner_script = value
        .owner
        .as_ref()
        .map(|o| script(&o.script))
        .transpose()?;
    Ok(
        json!({"id":value.id,"sequence":value.sequence.to_string(),"number":value.number.to_string(),"height":value.height,"transaction_index":value.transaction_index,"envelope_index":value.envelope_index,"cursed":value.cursed,"vindicated":value.vindicated,"owner_script":owner_script,"location":location}),
    )
}

pub fn script(value: &str) -> Result<String> {
    Ok(hex::encode(hex::decode(value)?))
}

pub(crate) fn engine_for_profile(
    view: &dyn HashView,
    context: &HashContext,
    anchor: Value,
    standard: bool,
) -> Result<StateDigest> {
    let schema = if standard {
        "opi-inscription-engine-v1"
    } else {
        "inscription-engine-v1"
    };
    let mut writer = HashWriter::new(context, "engine", schema, json!({}))?;
    writer.record("anchor", anchor)?;
    let counters: Counters = view
        .get(b"counters")?
        .map(|b| bincode::deserialize(&b))
        .transpose()?
        .unwrap_or_default();
    writer.record("counters",json!({"blessed":counters.blessed.to_string(),"cursed":counters.cursed.to_string(),"sequence":counters.sequence.to_string()}))?;
    view.scan(b"u",&mut |key,bytes| {
        ensure!(key.len()==37 && bytes.len()>=8,"invalid inscription output in hash snapshot");
        let txid=txid_string(&key[1..33].try_into()?);
        let vout=u32::from_be_bytes(key[33..].try_into()?);
        let mut marks:Vec<Mark>=if bytes.len()==8 {Vec::new()} else {bincode::deserialize(&bytes[8..])?};
        marks.sort_by(|a,b|a.id.cmp(&b.id));
        let marks:Vec<_>=marks.into_iter().map(|m|json!({"id":m.id,"sequence":m.sequence.to_string(),"number":m.number.to_string(),"offset":m.offset.to_string(),"cursed":m.cursed,"vindicated":m.vindicated,"tracked":m.tracked})).collect();
        // Output order is the frozen binary key order: internal txid bytes then
        // big-endian vout. Values use human txids; neither depends on redb pages.
        writer.record(&format!("output/{txid}/{vout}"),json!({"value":u64::from_le_bytes(bytes[..8].try_into()?).to_string(),"inscriptions":marks}))
    })?;
    view.scan(b"inscription/", &mut |key, bytes| {
        let item: Inscription = bincode::deserialize(bytes)?;
        writer.record(std::str::from_utf8(key)?, inscription(&item)?)
    })?;
    if standard {
        view.scan(b"opi_ordinal/", &mut |key, bytes| {
            let first_spend_pending: bool = bincode::deserialize(bytes)?;
            writer.record(
                std::str::from_utf8(key)?,
                json!({"first_spend_pending":first_spend_pending}),
            )
        })?;
    }
    Ok(writer.finish(schema))
}

pub fn combine(
    context: &HashContext,
    ruleset: &str,
    checkpoint: Option<BlockRef>,
    engine: Option<StateDigest>,
    plugins: Vec<PluginDigest>,
) -> Result<HashReport> {
    let mut writer = HashWriter::new(context, "combined", "combined-state-v1", json!({}))?;
    if let Some(engine) = &engine {
        writer.record("engine", json!({"schema":engine.schema,"hash":engine.hash}))?;
    }
    for plugin in &plugins {
        writer.record(
            &format!("plugin/{}", plugin.id),
            json!({"schema":plugin.digest.schema,"hash":plugin.digest.hash}),
        )?;
    }
    let state_hash = writer.finish("combined-state-v1").hash;
    let checkpoint_commitment=hex::encode(Sha256::digest(canonical(&json!({"domain":"ord-metaprotocol/checkpoint/v1","state_hash":state_hash,"height":checkpoint.as_ref().map(|p|p.height),"block_hash":checkpoint.as_ref().map(|p|&p.hash)}))?));
    Ok(HashReport {
        algorithm: "sha256".into(),
        encoding: "ord-metaprotocol-state-v1".into(),
        application_version: env!("CARGO_PKG_VERSION").into(),
        index_ruleset: ruleset.into(),
        context: context.clone(),
        checkpoint,
        engine,
        plugins,
        state_hash,
        checkpoint_commitment,
    })
}

