//! Lesen der Tabelle `meta` (logische Schluessel, siehe store.rs) und Store::state_hashes / ReadView der Referenz
//! (store.rs). Checkpoint (letzter Block) und Anker (Block vor der Wiedergabe-Untergrenze) gibt der Aufrufer, weil sie
//! hier nicht in einer eigenen Tabelle liegen, sondern im chaind-Index.

use crate::index::store::Store as Table;
use crate::meta::{
    config::{ChainParams, RULESET},
    error::{ensure, Context, Result},
    plugins::Registry,
    state_hash::{HashContext, HashReport, HashView, PluginDigest, RangeVisitor, RecordVisitor},
    store::{logical, logical_prefix, logical_value, physical_key, SHORT},
    types::{Anchor, BlockRef, Inscription},
};
use heed::RoTxn;

/// Logischer Lesezugriff auf `meta`
pub struct MetaRead<'a, 't> {
    pub table: &'a Table,
    pub r: &'a RoTxn<'t>,
}

impl MetaRead<'_, '_> {
    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        Ok(self
            .table
            .get(self.r, &physical_key(key))
            .map_err(crate::meta::error::store)?
            .map(|v| logical_value(key, v))
            .transpose()
            .map_err(crate::meta::error::store)?)
    }
    pub fn prefix(&self, pre: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        logical_prefix(pre, |p| self.table.prefix(self.r, p)).map_err(crate::meta::error::store)
    }
    /// start <= Schluessel < end (logisch)
    pub fn range(&self, start: &[u8], end: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        // physisch: lange Schluessel tragen ihre ersten SHORT Byte vorn; die Grenzen auf SHORT gekuerzt (Ende +1 Byte
        // 0xff dahinter, damit kein gekuerzter Schluessel herausfaellt) und danach logisch gefiltert
        let lower = &start[..start.len().min(SHORT)];
        let mut upper = end[..end.len().min(SHORT)].to_vec();
        if end.len() > SHORT {
            upper.push(0xff);
        }
        let mut out = Vec::new();
        let mut long = false;
        for (k, v) in self.table.range(self.r, lower, &upper).map_err(crate::meta::error::store)? {
            long |= k.len() == crate::meta::store::LONG;
            let (k, v) = logical(k, v).map_err(crate::meta::error::store)?;
            if k.as_slice() >= start && k.as_slice() < end {
                out.push((k, v));
            }
        }
        if long {
            out.sort_by(|a, b| a.0.cmp(&b.0));
        }
        Ok(out)
    }
}

pub struct ReadView<'v, 'a, 't> {
    pub read: &'v MetaRead<'a, 't>,
    pub prefix: Vec<u8>,
}

impl HashView for ReadView<'_, '_, '_> {
    fn scan_range(
        &self,
        start: &[u8],
        end: &[u8],
        key_len: Option<usize>,
        visit: &mut RangeVisitor<'_>,
    ) -> Result<()> {
        ensure!(start <= end, "invalid search range");
        let lower = [self.prefix.as_slice(), start].concat();
        let upper = [self.prefix.as_slice(), end].concat();
        for (key, value) in self.read.range(&lower, &upper)? {
            let relative = key
                .strip_prefix(self.prefix.as_slice())
                .context("search escaped namespace")?;
            if key_len.is_some_and(|len| relative.len() != len) {
                continue;
            }
            if !visit(relative, &value)? {
                return Ok(());
            }
        }
        Ok(())
    }
    fn last_before(&self, prefix: &[u8], exclusive: &[u8]) -> Result<Option<Vec<u8>>> {
        let start = [self.prefix.as_slice(), prefix].concat();
        let end = [self.prefix.as_slice(), exclusive].concat();
        ensure!(start <= end, "invalid history range");
        Ok(self.read.range(&start, &end)?.pop().map(|(_, v)| v))
    }
    fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        self.read.get(&[self.prefix.as_slice(), key].concat())
    }
    fn scan(&self, prefix: &[u8], visit: &mut RecordVisitor<'_>) -> Result<()> {
        let start = [self.prefix.as_slice(), prefix].concat();
        for (key, value) in self.read.prefix(&start)? {
            visit(&key[self.prefix.len()..], &value)?;
        }
        Ok(())
    }
    fn inscription(&self, id: &str) -> Result<Inscription> {
        let key = crate::meta::types::inscription_key(id);
        let value = self
            .read
            .get(&key)?
            .context("missing inscription for active token reservation")?;
        Ok(bincode::deserialize(&value)?)
    }
}

/// Store::state_hashes. `checkpoint` = der zuletzt eingetragene Block, `anchor` = der Block vor `start_height`
/// (bei start_height 0: Genesis der Kette, wie die Referenz).
pub fn state_hashes(
    read: &MetaRead<'_, '_>,
    registry: &Registry,
    params: ChainParams,
    start_height: u32,
    plugin: Option<&str>,
    checkpoint: Option<BlockRef>,
    anchor: Option<Anchor>,
) -> Result<HashReport> {
    ensure!(
        registry.chain() == params.chain,
        "hash registry does not match index configuration"
    );
    if let Some(id) = plugin {
        ensure!(registry.plugin(id).is_some(), "plugin is not enabled");
    }
    let context = HashContext {
        chain: params.chain,
        network: params.network,
        start_height,
    };
    let engine = if plugin.is_none() {
        let anchor = if start_height == 0 {
            Some(Anchor {
                height: 0,
                hash: params.genesis(),
            })
        } else {
            anchor
        };
        Some(crate::meta::state_hash::engine_for_profile(
            &ReadView {
                read,
                prefix: Vec::new(),
            },
            &context,
            serde_json::to_value(anchor)?,
            registry.iter().any(|plugin| plugin.standard()),
        )?)
    } else {
        None
    };
    let mut plugins = Vec::new();
    for implementation in registry
        .iter()
        .filter(|p| plugin.is_none_or(|id| p.info().id == id))
    {
        let info = implementation.info();
        let view = ReadView {
            read,
            prefix: format!("plugin/{}/", info.id).into_bytes(),
        };
        plugins.push(PluginDigest {
            id: info.id,
            version: info.version,
            parameters: implementation.parameters(),
            digest: implementation.state_hash(&context, &view)?,
        });
    }
    crate::meta::state_hash::combine(&context, RULESET, checkpoint, engine, plugins)
}

impl crate::meta::store::Tables for MetaRead<'_, '_> {
    fn state(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        self.get(key)
    }
    fn rows(&self, pre: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>> {
        self.prefix(pre)
    }
    fn range(
        &self,
        lower: &[u8],
        upper: std::ops::Bound<&[u8]>,
        rev: bool,
        f: &mut crate::meta::store::RawVisitor<'_>,
    ) -> Result<()> {
        crate::meta::store::visit_short(lower, upper, f, |l, u, f| self.table.visit(self.r, l, u, rev, f))
            .map_err(crate::meta::error::store)
    }
}
