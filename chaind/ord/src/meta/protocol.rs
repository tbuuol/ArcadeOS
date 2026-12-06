//! Die OPI-Aktionen der Referenz-API ("Protocol endpoints" in docs/api.md) ohne HTTP: api/routes/protocol.rs (request,
//! read, rows, ProtocolQuery, plugin_alias), hashes.rs, sns.rs, bitmap.rs, tokens/protocol.rs und inscriptions.rs
//! (by_inscription, by_inscriptions, events_by_inscriptions), Zeile fuer Zeile. Fehler tragen die Texte der Referenz
//! ("bad request: ...", "checkpoint changed ...", "response too large", "plugin is disabled" ...); rpc.rs macht daraus
//! JSON-RPC-Fehler. Ergebnis = das `result` der Referenz-Antwort (Text-Aktionen block_height/extras_block_height/
//! event_hash_version als Zahl). `indexer_version` nennt diesen Port.

use crate::meta::{
    chain,
    config::{Chain, ChainParams},
    error::{anyhow, bail, ensure, Context, Result},
    plugins::{PluginKind, Registry},
    state_hash::HashView,
    types::BlockRef,
    view::{MetaRead, ReadView},
};
use serde_json::{json, Value};
use std::collections::HashMap;

/// indexer_version (Referenz: CARGO_PKG_NAME CARGO_PKG_VERSION)
pub const VERSION: &str = "ord-metaprotocols 0.1.1 (chaind port)";

/// Die Aktionen je Art (die GET-Routen der Referenz; `db_version` und `by_inscription` mit ihren Sonderfaellen)
pub const ACTIONS: &[&str] = &[
    "block_height",
    "get_hash_of_all_activity",
    "get_hash_of_all_current_balances",
    "get_hash_of_all_bitmaps",
    "get_hash_of_all_registered_names",
    "by_inscription",
    "get_info_of_sns",
    "get_inscriptions_of_domain",
    "get_registered_namespaces",
    "get_inscription_id_of_bitmap",
    "db_version",
    "extras_block_height",
    "event_hash_version",
    "get_current_balance_of_wallet",
    "balance_on_block",
    "activity_on_block",
    "event",
    "holders",
    "get_valid_tx_notes_of_wallet",
    "get_valid_tx_notes_of_ticker",
];

pub fn read(view: &dyn HashView, key: &str) -> Result<Option<Value>> {
    view.get(key.as_bytes())?
        .map(|b| Ok(serde_json::from_slice(&b)?))
        .transpose()
}
pub fn rows(view: &dyn HashView, prefix: &[u8]) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    view.scan(prefix, &mut |_, bytes| {
        ensure!(rows.len() < 10_000, "response too large");
        rows.push(serde_json::from_slice(bytes)?);
        Ok(())
    })?;
    Ok(rows)
}

pub struct ProtocolQuery<'a> {
    pub view: &'a dyn HashView,
    pub tip: &'a BlockRef,
    pub query: &'a HashMap<String, String>,
    pub params: ChainParams,
    pub action: &'a str,
    pub kind: PluginKind,
    pub native_brc20: bool,
}
impl ProtocolQuery<'_> {
    pub fn required(&self, key: &str) -> Result<&str> {
        self.query
            .get(key)
            .map(String::as_str)
            .with_context(|| format!("bad request: {key} is required"))
    }
    pub fn height(&self) -> Result<u32> {
        self.required("block_height")?
            .parse()
            .context("bad request: invalid block_height")
    }
    pub fn normalize(&self, value: &str) -> String {
        if self.native_brc20 {
            crate::meta::plugins::brc20::unicode::lowercase(value)
        } else {
            crate::meta::plugins::classic_unicode::lowercase(value)
        }
    }
    pub fn version(&self) -> String {
        VERSION.into()
    }
}
pub fn plugin_alias(registry: &Registry, alias: &str) -> String {
    match alias {
        "bitmap" if registry.chain() == Chain::Bitcoin => "bitmaps".into(),
        "sns" if registry.chain() == Chain::Bitcoin => "bns".into(),
        "ltc-names" => "ltc_names".into(),
        _ => alias.into(),
    }
}

/// protocol.rs request: eine Aktion fuer ein Plugin auf dem Stand `tip`
pub fn request(
    read_meta: &MetaRead<'_, '_>,
    registry: &Registry,
    params: ChainParams,
    tip: Option<&BlockRef>,
    alias: &str,
    action: &str,
    query: &HashMap<String, String>,
) -> Result<Value> {
    let plugin = plugin_alias(registry, alias);
    let Some(implementation) = registry.plugin(&plugin) else {
        bail!("plugin is disabled");
    };
    if !implementation.standard() {
        bail!("Standard protocol rules are not enabled; replay with --protocol-profile standard");
    }
    let kind = implementation.kind();
    let native_brc20 = implementation.engine().is_some();
    let needs = match action {
        "get_hash_of_all_current_balances"
        | "get_current_balance_of_wallet"
        | "balance_on_block"
        | "activity_on_block"
        | "event"
        | "holders"
        | "get_valid_tx_notes_of_wallet"
        | "get_valid_tx_notes_of_ticker"
        | "extras_block_height"
        | "db_version"
        | "event_hash_version" => Some(PluginKind::Tokens),
        "get_hash_of_all_bitmaps" | "get_inscription_id_of_bitmap" => Some(PluginKind::Maps),
        "get_hash_of_all_registered_names"
        | "get_info_of_sns"
        | "get_inscriptions_of_domain"
        | "get_registered_namespaces" => Some(PluginKind::Names),
        _ => None,
    };
    if needs.is_some_and(|k| k != kind) {
        bail!("endpoint is unavailable for this plugin");
    }
    if action == "by_inscription" && kind == PluginKind::Tokens {
        bail!("endpoint is unavailable for this plugin");
    }
    if action == "db_version" {
        // This adapter advertises the OPI wire schema it implements. The
        // embedded storage version remains available in /v1/status.
        if native_brc20 {
            return Ok(json!("7"));
        }
        bail!("OPI database version is not declared for this profile");
    }
    if action == "by_inscription" {
        let id = query
            .get("inscription_id")
            .filter(|id| !id.is_empty() && id.len() <= 128 && !id.contains('\0'))
            .context("bad request: inscription_id must contain 1..128 bytes")?;
        let value = lookup(read_meta, registry, &plugin, kind, id)?;
        if value.is_null() {
            bail!(
                "{}",
                if kind == PluginKind::Maps {
                    "bitmap not found"
                } else {
                    "sns name not found"
                }
            );
        }
        return Ok(value);
    }
    let view = ReadView {
        read: read_meta,
        prefix: format!("opi/{plugin}/").into_bytes(),
    };
    let tip = tip.context("bad request: no indexed blocks")?;
    let request = ProtocolQuery {
        view: &view,
        tip,
        query,
        params,
        action,
        kind,
        native_brc20,
    };
    match action {
        "block_height"
        | "extras_block_height"
        | "event_hash_version"
        | "get_hash_of_all_activity"
        | "get_hash_of_all_current_balances"
        | "get_hash_of_all_bitmaps"
        | "get_hash_of_all_registered_names" => hashes(&request),
        "get_info_of_sns" | "get_inscriptions_of_domain" | "get_registered_namespaces" => {
            sns(&request)
        }
        "get_inscription_id_of_bitmap" => bitmap(&request),
        _ => tokens(&request),
    }
}

/// hashes.rs query
fn hashes(request: &ProtocolQuery<'_>) -> Result<Value> {
    match request.action {
        "block_height" | "extras_block_height" => Ok(json!(request.tip.height)),

        "event_hash_version" => Ok(json!(3)),

        "get_hash_of_all_activity" => {
            let h = request.height()?;
            ensure!(
                h <= request.tip.height,
                "bad request: block not indexed yet"
            );
            let bytes = request
                .view
                .get(format!("hash/{h:010}").as_bytes())?
                .context("bad request: block hash history unavailable")?;
            let hash: crate::meta::event_hash::BlockHashes = serde_json::from_slice(&bytes)?;
            if let Some(expected) = request.query.get("block_hash") {
                ensure!(
                    expected == &hash.block_hash,
                    "checkpoint changed; block hash differs"
                );
            }
            let mut result = json!({"block_height":request.required("block_height")?,"block_event_hash":hash.block_event_hash,"cumulative_event_hash":hash.cumulative_event_hash,"indexer_version":request.version()});
            if request.kind == PluginKind::Tokens {
                let traces = request
                    .view
                    .get(format!("trace/{h:010}").as_bytes())?
                    .map(|bytes| serde_json::from_slice::<Value>(&bytes))
                    .transpose()?;
                result["block_trace_hash"] = traces
                    .as_ref()
                    .map(|v| v["block_trace_hash"].clone())
                    .unwrap_or(json!(""));
                result["cumulative_trace_hash"] = traces
                    .as_ref()
                    .map(|v| v["cumulative_trace_hash"].clone())
                    .unwrap_or(json!(""));
            }
            Ok(result)
        }

        "get_hash_of_all_current_balances"
        | "get_hash_of_all_bitmaps"
        | "get_hash_of_all_registered_names" => {
            if let Some(h) = request.query.get("block_height") {
                ensure!(
                    h.parse::<u32>().ok() == Some(request.tip.height),
                    "checkpoint changed; current-state hash is available only at the indexed tip"
                );
            }
            if let Some(h) = request.query.get("block_hash") {
                ensure!(
                    h == &request.tip.hash,
                    "checkpoint changed; block hash differs"
                );
            }
            let mut stream = crate::meta::event_hash::Stream::default();
            request.view.scan(b"ledger/", &mut |_, bytes| {
                let row: String = serde_json::from_slice(bytes)?;
                if !row.is_empty() {
                    stream.push(row.as_bytes());
                }
                Ok(())
            })?;
            let key = match request.kind {
                PluginKind::Tokens => "current_balances_hash",
                PluginKind::Maps => "current_bitmaps_hash",
                _ => "current_sns_names_hash",
            };
            let mut result =
                json!({"block_height":request.tip.height,"indexer_version":request.version()});
            result[key] = json!(stream.finish());
            Ok(result)
        }

        _ => bail!("bad request: unknown endpoint"),
    }
}

/// sns.rs query
fn sns(request: &ProtocolQuery<'_>) -> Result<Value> {
    match request.action {
        "get_info_of_sns" => {
            let name = request.required("name")?;
            let record = read(request.view, &format!("registration/{name}"))?
                .context("bad request: sns name not found")?;
            Ok(
                json!({"inscription_id":record["inscription_id"],"inscription_number":record["inscription_number"],"domain":name.split_once('.').context("invalid stored name")?.1,"sns_name":name}),
            )
        }

        "get_inscriptions_of_domain" => {
            let domain = request.required("domain")?;
            let mut rows = Vec::new();
            request.view.scan(b"registration/",&mut |_,bytes|{
                        let row:Value=serde_json::from_slice(bytes)?;
                        let name=row["name"].as_str().context("missing name")?;
                        if name.split_once('.').is_some_and(|(_,d)|d==domain) {rows.push(json!({"inscription_id":row["inscription_id"],"inscription_number":row["inscription_number"],"sns_name":name}));ensure!(rows.len()<=10_000,"response too large");} Ok(())
                    })?;
            rows.sort_by_key(|row| row["inscription_number"].as_i64());
            Ok(json!(rows))
        }

        "get_registered_namespaces" => {
            let mut records = rows(request.view, b"namespace/")?;
            records.sort_by_key(|row| row["inscription_number"].as_i64());
            Ok(json!(records))
        }

        _ => bail!("bad request: unknown endpoint"),
    }
}

/// bitmap.rs query
fn bitmap(request: &ProtocolQuery<'_>) -> Result<Value> {
    match request.action {
        "get_inscription_id_of_bitmap" => {
            let number = request.required("bitmap_number")?;
            let height: u32 = number
                .parse()
                .context("bad request: invalid bitmap_number")?;
            let record = read(request.view, &format!("claim/{height}"))?
                .context("bad request: bitmap not found")?;
            Ok(json!({"inscription_id":record["inscription_id"],"bitmap_number":number}))
        }

        _ => bail!("bad request: unknown endpoint"),
    }
}

/// tokens/protocol.rs query
fn tokens(request: &ProtocolQuery<'_>) -> Result<Value> {
    match request.action {
        "get_current_balance_of_wallet" | "balance_on_block" => {
            let tick = request.normalize(request.required("ticker")?);
            let script = if request.action == "get_current_balance_of_wallet"
                && request.query.get("address").is_some_and(|a| !a.is_empty())
            {
                chain::script_for_owner(request.required("address")?, request.params)
                    .context("bad request: invalid address")?
            } else {
                request.required("pkscript")?.to_string()
            };
            let key = format!("balance/{script}/{}", hex::encode(tick.as_bytes()));
            let mut balance = if request.action == "balance_on_block" {
                let h = request.height()?;
                ensure!(
                    h <= request.tip.height.saturating_add(1),
                    "bad request: block not indexed yet"
                );
                request
                    .view
                    .last_before(
                        format!("{key}/").as_bytes(),
                        format!("{key}/{h:010}").as_bytes(),
                    )?
                    .map(|bytes| serde_json::from_slice(&bytes))
                    .transpose()?
            } else {
                read(request.view, &key)?
            }
            .context("bad request: no balance found")?;
            if request.action == "get_current_balance_of_wallet" {
                balance["block_height"] = json!(request.tip.height);
            }
            Ok(balance)
        }

        "activity_on_block" => {
            let h = request.height()?;
            ensure!(
                h <= request.tip.height,
                "bad request: block not indexed yet"
            );
            Ok(json!(rows(
                request.view,
                format!("activity/{h:010}/").as_bytes()
            )?))
        }

        "event" => Ok(json!(rows(
            request.view,
            format!("event/{}/", request.required("inscription_id")?).as_bytes()
        )?)),

        "holders" => {
            let ticker = request.normalize(request.required("ticker")?);
            let mut holders = rows(
                request.view,
                format!("holder/{}/", hex::encode(ticker.as_bytes())).as_bytes(),
            )?;
            ensure!(!holders.is_empty(), "bad request: no unused tx found");
            holders.retain(|row| row["overall_balance"].as_str() != Some("0"));
            holders.sort_by(|a, b| {
                let amount = |row: &Value| {
                    row["overall_balance"]
                        .as_str()
                        .and_then(|s| s.parse::<u128>().ok())
                        .unwrap_or(0)
                };
                amount(b)
                    .cmp(&amount(a))
                    .then_with(|| a["pkscript"].as_str().cmp(&b["pkscript"].as_str()))
            });
            for row in &mut holders {
                row["wallet"] = json!(chain::address(
                    &hex::decode(row["pkscript"].as_str().context("invalid holder script")?)?,
                    request.params
                )
                .unwrap_or_default());
            }
            Ok(json!({"unused_txes":holders,"block_height":request.tip.height}))
        }

        "get_valid_tx_notes_of_wallet" | "get_valid_tx_notes_of_ticker" => {
            let prefix = if request.action == "get_valid_tx_notes_of_ticker" {
                format!(
                    "notes/ticker/{}/",
                    hex::encode(request.normalize(request.required("ticker")?).as_bytes())
                )
            } else {
                let script = if request.query.get("address").is_some_and(|a| !a.is_empty()) {
                    chain::script_for_owner(request.required("address")?, request.params)
                        .context("bad request: invalid address")?
                } else {
                    request.required("pkscript")?.to_string()
                };
                format!("notes/wallet/{script}/")
            };
            let mut notes = rows(request.view, prefix.as_bytes())?;
            ensure!(!notes.is_empty(), "bad request: no unused tx found");
            for row in &mut notes {
                if request.action == "get_valid_tx_notes_of_wallet" {
                    row.as_object_mut()
                        .context("invalid note")?
                        .remove("current_holder_pkscript");
                    row.as_object_mut()
                        .context("invalid note")?
                        .remove("current_holder_wallet");
                } else {
                    row.as_object_mut().context("invalid note")?.remove("tick");
                }
            }
            Ok(json!({"unused_txes":notes,"block_height":request.tip.height}))
        }

        _ => bail!("bad request: unknown endpoint"),
    }
}

/// inscriptions.rs inscription_ids: `{"inscription_ids":[...]}` mit 1..500 Ids
pub fn inscription_ids(body: &Value) -> Result<Vec<String>> {
    let shape = || {
        anyhow!("the body must be JSON {{\"inscription_ids\":[...]}} with 1 to 500 inscription ids")
    };
    let list = body
        .get("inscription_ids")
        .and_then(Value::as_array)
        .filter(|list| (1..=500).contains(&list.len()))
        .ok_or_else(shape)?;
    list.iter().enumerate().map(|(i,item)| {
        let parse = || {
            let text = item.as_str()?;
            let txid = text.get(..64)?;
            let index = text.get(64..)?.strip_prefix('i')?;
            if !txid.bytes().all(|c| c.is_ascii_hexdigit()) || index.is_empty()
                || index.len() > 10 || !index.bytes().all(|c| c.is_ascii_digit()) { return None; }
            let index = index.parse::<u32>().ok()?;
            Some(format!("{}i{index}", txid.to_ascii_lowercase()))
        };
        parse().with_context(||format!("inscription_ids[{i}] must be an inscription id <txid>i<index> (64 hex digits, `i` and a 32-bit index)"))
    }).collect()
}

/// inscriptions.rs name
pub fn name(view: &dyn HashView, id: &str) -> Result<Value> {
    let Some(key) = read(view, &format!("asset/{id}"))? else {
        return Ok(Value::Null);
    };
    let record = read(view, key.as_str().context("invalid inscription lookup")?)?
        .context("missing inscription registration")?;
    let name = record["name"]
        .as_str()
        .context("invalid name registration")?;
    Ok(
        json!({"inscription_id":id, "inscription_number":record["inscription"]["number"],
        "name":name, "namespace":name.split_once('.').context("invalid name registration")?.1,
        "block_height":record["inscription"]["height"]}),
    )
}

/// inscriptions.rs request: by_inscriptions (Namen) und events_by_inscriptions (Token-Events)
pub fn by_inscriptions(
    read_meta: &MetaRead<'_, '_>,
    registry: &Registry,
    tip: Option<&BlockRef>,
    alias: &str,
    kind: PluginKind,
    body: &Value,
) -> Result<Value> {
    let ids = inscription_ids(body).map_err(|e| anyhow!("bad request: {e}"))?;
    let plugin = plugin_alias(registry, alias);
    let Some(implementation) = registry.plugin(&plugin) else {
        bail!("plugin is disabled");
    };
    if implementation.kind() != kind {
        bail!("endpoint is unavailable for this plugin");
    }
    if !implementation.standard() {
        bail!("Standard protocol rules are not enabled; replay with --protocol-profile standard");
    }
    // Resolve each distinct id once, then reproduce the caller's order and duplicates.
    let mut by_id = HashMap::new();
    if kind == PluginKind::Names {
        let view = ReadView {
            read: read_meta,
            prefix: format!("plugin/{plugin}/").into_bytes(),
        };
        for id in &ids {
            if !by_id.contains_key(id) {
                by_id.insert(id.clone(), name(&view, id)?);
            }
        }
    } else {
        let view = ReadView {
            read: read_meta,
            prefix: format!("opi/{plugin}/").into_bytes(),
        };
        let mut count = 0;
        for id in &ids {
            if !by_id.contains_key(id) {
                let events = rows(&view, format!("event/{id}/").as_bytes())?;
                count += events.len();
                ensure!(count <= 10_000, "response too large");
                by_id.insert(id.clone(), json!(events));
            }
        }
    }
    if kind == PluginKind::Tokens {
        let expanded: usize = ids
            .iter()
            .map(|id| by_id[id].as_array().map_or(0, Vec::len))
            .sum();
        ensure!(expanded <= 10_000, "response too large");
    }
    let entries: Vec<_> = ids
        .into_iter()
        .map(|id| {
            let value = by_id.get(&id).expect("requested id resolved");
            if kind == PluginKind::Names {
                json!({"inscription_id":id,"name":value})
            } else {
                json!({"inscription_id":id,"events":value})
            }
        })
        .collect();
    let field = if kind == PluginKind::Names {
        "names"
    } else {
        "inscriptions"
    };
    let mut result = json!({"block_height":tip.map(|tip|tip.height)});
    result[field] = json!(entries);
    Ok(result)
}

/// inscriptions.rs lookup (by_inscription fuer Namen und Karten)
pub fn lookup(
    read_meta: &MetaRead<'_, '_>,
    registry: &Registry,
    plugin: &str,
    kind: PluginKind,
    id: &str,
) -> Result<Value> {
    let view = ReadView {
        read: read_meta,
        prefix: format!("plugin/{plugin}/").into_bytes(),
    };
    let Some(key) = read(&view, &format!("asset/{id}"))? else { return Ok(Value::Null); };
    let key = key.as_str().context("invalid inscription lookup")?;
    let record = read(&view, key)?.context("missing inscription registration")?;
    let inscription = &record["inscription"];
    ensure!(inscription["id"] == id, "inscription registration differs");
    let mut value = json!({"inscription_id":id,"inscription_number":inscription["number"],"block_height":inscription["height"]});
    if kind == PluginKind::Maps {
        let number = if registry.chain() == Chain::Litecoin { "litemap_number" } else { "bitmap_number" };
        value[number] = record["claimed_height"].clone();
    } else {
        let name = record["name"].as_str().context("invalid name registration")?;
        value["name"] = json!(name);
        value["namespace"] = json!(name.split_once('.').context("invalid name registration")?.1);
    }
    Ok(value)
}
