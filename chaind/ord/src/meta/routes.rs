//! Die uebrigen Routen der Referenz-API ohne HTTP (Schritt 6, Nutzer 2026-12-06 "Ja, alles portieren"):
//! api/routes/status.rs (status, plugins), state_hashes.rs, claims.rs, events.rs, token_queries.rs,
//! tokens/query.rs + tickers.rs + addresses.rs (ticker, tickers, ticker/holders, address/balances) und search.rs.
//! Zeile fuer Zeile; Fehler tragen die Texte der Referenz und ihren HTTP-Status als Vorsilbe-Klasse (rpc.rs).
//! Nicht portiert, weil nur BRC-20 auf Bitcoin (dort gibt es sie, auf Litecoin antwortet die Referenz 404):
//! ticker/by_contract, explorer/*, die programmierbaren Spalten (prog_*: hier ihre Leerwerte 0/null wie die Referenz
//! ohne BRC-20-Engine). Nicht portiert, weil es den Aufrufer-Socket braucht: /v1/{plugin}/ip (metadata.rs).

use crate::meta::{
    activity::{self, tokens::TokenQuery, ActivityQuery},
    config::{Chain, ChainParams, RULESET},
    error::{bail, ensure, Context, Result},
    plugins::{PluginKind, Registry},
    state_hash::{HashReport, HashView},
    store::{aux_get, stored_block, tip, BLOCKS, EVENTS, LOOKUPS, META, OWNERS, OWNER_IDS},
    types::{Anchor, BlockRef},
    view::{MetaRead, ReadView},
};
use serde_json::{json, Value};
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BinaryHeap, HashMap},
    sync::atomic::{AtomicBool, AtomicUsize, Ordering as Atomic},
    time::{Duration, Instant},
};

/// Referenz-Paketname und -Version (env!("CARGO_PKG_NAME"/"CARGO_PKG_VERSION") dort)
pub const APP: &str = "ord-metaprotocols";
pub const APP_VERSION: &str = "0.1.1";

/// api/mod.rs HASH_JOBS (Semaphore 1): eine Zustands-Durchsicht zur Zeit
static HASH_JOBS: AtomicBool = AtomicBool::new(false);
pub struct Permit(&'static AtomicBool);
impl Drop for Permit {
    fn drop(&mut self) {
        self.0.store(false, Atomic::SeqCst);
    }
}
fn hash_job(message: &str) -> Result<Permit> {
    if HASH_JOBS.swap(true, Atomic::SeqCst) {
        bail!("{message}");
    }
    Ok(Permit(&HASH_JOBS))
}
/// Semaphore::new(4) der Aktivitaets- und Token-Abfragen
pub struct Slot(&'static AtomicUsize);
impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Atomic::SeqCst);
    }
}
fn slot(jobs: &'static AtomicUsize, message: &str) -> Result<Slot> {
    if jobs.fetch_add(1, Atomic::SeqCst) >= 4 {
        jobs.fetch_sub(1, Atomic::SeqCst);
        bail!("{message}");
    }
    Ok(Slot(jobs))
}

/// Was jede Route braucht: der Lesezugriff auf `meta`, die Plugins, das Netz
pub struct Ctx<'v, 'a, 't> {
    pub read: &'v MetaRead<'a, 't>,
    pub registry: &'v Registry,
    pub params: ChainParams,
}

impl Ctx<'_, '_, '_> {
    fn start_height(&self) -> u32 {
        self.params.first_inscription()
    }
    /// Store::manifest (logischer Teil)
    pub fn manifest(&self) -> Value {
        json!({"schema":4,"start_height":self.start_height(),"network":self.params.network,"ruleset":RULESET,
            "plugins":self.registry.info(),"chain":self.registry.chain(),"plugin_setup":self.registry.setup()})
    }
    /// api/mod.rs ready: das Plugin ist an
    fn ready(&self, plugin: &str) -> Result<()> {
        ensure!(
            self.registry.info().iter().any(|info| info.id == plugin),
            "plugin is disabled"
        );
        Ok(())
    }
    fn tip(&self) -> Result<Option<BlockRef>> {
        Ok(tip(self.read)?.map(|s| s.block))
    }
    /// Der Anker (Block vor der Wiedergabe-Untergrenze): wie die Referenz ihn beim ersten Block prueft
    fn anchor(&self) -> Result<Option<Anchor>> {
        let start = self.start_height();
        if start == 0 {
            return Ok(Some(Anchor {
                height: 0,
                hash: self.params.genesis(),
            }));
        }
        Ok(stored_block(self.read, start)?.map(|first| Anchor {
            height: start - 1,
            hash: first.block.previous_hash,
        }))
    }
}

/// progress.rs block_time: RFC 3339 in UTC (jiff Timestamp::to_string)
pub fn block_time(timestamp: u32) -> String {
    let seconds = i64::from(timestamp);
    let days = seconds.div_euclid(86_400);
    let rest = seconds.rem_euclid(86_400);
    // civil_from_days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// Was chaind zum Status beitraegt: Kettenspitze, Rueckweg und Dateigroesse des Index
pub struct Runtime {
    pub source_tip: u32,
    pub undo_blocks: u64,
    pub undo_bytes: u64,
    pub undo_start_height: Option<u32>,
    pub undo_retention_blocks: u32,
    pub database_bytes: u64,
    pub total_rows: u64,
}

/// status.rs status + Store::status
pub fn status(ctx: &Ctx<'_, '_, '_>, runtime: &Runtime) -> Result<Value> {
    let indexed_tip = ctx.tip()?;
    let timestamp = indexed_tip.as_ref().map(|tip| tip.timestamp);
    let anchor = ctx.anchor()?;
    let start_height = ctx.start_height();
    let activity_enabled = activity::status(ctx.read)?.is_some();
    let count = |table| activity::count(ctx.read, table);
    let blocks = count(BLOCKS)?;
    let metadata = count(META)?;
    let (owners, owner_ids, activity_events, activity_lookups) = if activity_enabled {
        (count(OWNERS)?, count(OWNER_IDS)?, count(EVENTS)?, count(LOOKUPS)?)
    } else {
        (0, 0, 0, 0)
    };
    let metrics = count(crate::meta::store::METRICS)?;
    // alle Zeilen der Tabelle `meta` minus die Hilfstabellen = STATE der Referenz
    let state = runtime
        .total_rows
        .saturating_sub(blocks + metadata + owners + owner_ids + activity_events + activity_lookups + metrics);
    let undo = runtime.undo_blocks;
    let rows = json!({"state":state,"blocks":blocks,"undo":undo,"metadata":metadata,"owners":owners,"owner_ids":owner_ids,
        "activity_events":activity_events,"activity_lookups":activity_lookups,
        "total":state+blocks+undo+metadata+owners+owner_ids+activity_events+activity_lookups});
    let identity = aux_get(ctx.read, META, b"identity")?
        .map(|v| serde_json::from_slice::<Value>(&v))
        .transpose()?
        .context("missing index identity")?;
    let anchor_kind = if start_height == 0 { "genesis" } else { "predecessor" };
    let index = json!({"manifest":ctx.manifest(),"identity":identity,"indexed_tip":indexed_tip,"anchor":anchor,"anchor_kind":anchor_kind,
        "indexed_block_timestamp":timestamp,"indexed_block_time":timestamp.map(block_time),"undo_blocks":undo,"undo_bytes":runtime.undo_bytes,
        "undo_start_height":runtime.undo_start_height,"undo_retention_blocks":runtime.undo_retention_blocks,"database_bytes":runtime.database_bytes,
        "database_rows":rows,"storage_format":"chaind-lmdb","activity":activity::status(ctx.read)?,"initial_sync":null});
    let indexed_height = indexed_tip.as_ref().map(|tip| tip.height);
    let lag = indexed_height
        .map(|h| runtime.source_tip.saturating_sub(h))
        .unwrap_or_else(|| {
            runtime
                .source_tip
                .checked_sub(start_height)
                .map(|distance| distance.saturating_add(1))
                .unwrap_or(0)
        });
    // chaind schreibt die Bloecke in derselben Transaktion wie seinen Index: "tip", wenn er die Kette erreicht hat
    let phase = if lag == 0 { "tip" } else { "indexing" };
    let runtime_json = json!({"phase":phase,"source_tip":runtime.source_tip,"source_online":true,"last_error":null,"last_reorg_depth":0});
    let indexed_blocks = indexed_height.map_or(0, |h| u64::from(h.saturating_sub(start_height)) + 1);
    let total_blocks = u64::from(runtime.source_tip.saturating_sub(start_height)) + 1;
    let progress = json!({"initial_sync":null,"start_height":start_height,"indexed_height":indexed_height,"indexed_block_timestamp":timestamp,
        "indexed_block_time":timestamp.map(block_time),"source_tip":runtime.source_tip,"indexed_blocks":indexed_blocks,"total_blocks":total_blocks,
        "remaining_blocks":total_blocks.saturating_sub(indexed_blocks),"progress_percent":(indexed_blocks as f64 * 100.0 / total_blocks as f64).min(100.0),"phase":phase});
    Ok(
        json!({"app":APP,"version":APP_VERSION,"chain":ctx.registry.chain(),"anchor":anchor,"anchor_kind":anchor_kind,"indexed_block_timestamp":timestamp,
            "indexed_block_time":timestamp.map(block_time),"index":index,"runtime":runtime_json,"lag_blocks":lag,"progress":progress}),
    )
}

/// Store::open: die Index-Identitaet beim Anlegen, jede neue Version in opened_with_versions (Metadaten "identity")
pub fn record_identity(b: &mut dyn crate::meta::store::Kv) -> Result<()> {
    let mut identity = match aux_get(&*b, META, b"identity")? {
        Some(v) => serde_json::from_slice::<Value>(&v)?,
        None => json!({"created_by":APP,"created_with_version":APP_VERSION,"provenance":"recorded_on_create","opened_with_versions":[]}),
    };
    let versions = identity["opened_with_versions"]
        .as_array_mut()
        .context("invalid index identity")?;
    if !versions.iter().any(|v| v == APP_VERSION) {
        versions.push(APP_VERSION.into());
        crate::meta::store::aux_put(b, META, b"identity", &serde_json::to_vec(&identity)?)?;
    }
    Ok(())
}

/// status.rs plugins
pub fn plugins(registry: &Registry) -> Value {
    let plugins:Vec<_>=registry.iter().map(|p|json!({"id":p.info().id,"version":p.info().version,"chain":p.chain(),"kind":p.kind(),"parameters":p.parameters()})).collect();
    json!({"plugins":plugins})
}

/// state_hashes.rs state_hashes / plugin_state_hash + Store::state_hashes (Checkpoint-Pruefung)
pub fn state_hashes(
    ctx: &Ctx<'_, '_, '_>,
    plugin: Option<&str>,
    expected_height: Option<u32>,
    expected_hash: Option<&str>,
) -> Result<HashReport> {
    let plugin = plugin.map(|p| if p == "ltc-names" { "ltc_names" } else { p });
    if let Some(id) = plugin {
        ctx.ready(id)?;
    }
    let _permit = hash_job("a state hash scan is already running; retry later")?;
    let checkpoint = ctx.tip()?;
    ensure!(
        expected_height.is_none_or(|h| checkpoint.as_ref().is_some_and(|p| p.height == h))
            && expected_hash.is_none_or(|h| checkpoint.as_ref().is_some_and(|p| p.hash == h)),
        "checkpoint changed; request hashes again at a matching height and block hash"
    );
    let anchor = if ctx.start_height() == 0 { None } else { ctx.anchor()? };
    crate::meta::view::state_hashes(
        ctx.read,
        ctx.registry,
        ctx.params,
        ctx.start_height(),
        plugin,
        checkpoint,
        anchor,
    )
}

/// Store::query_snapshot (api/mod.rs lookup)
fn lookup(ctx: &Ctx<'_, '_, '_>, key: String) -> Result<Value> {
    let data = ctx
        .read
        .get(key.as_bytes())?
        .map(|v| serde_json::from_slice::<Value>(&v))
        .transpose()?
        .unwrap_or(Value::Null);
    ensure!(!data.is_null(), "record not found at the indexed tip");
    Ok(json!({"indexed_tip":ctx.tip()?,"data":data,"next_cursor":null}))
}

/// claims.rs claim (`/v1/{plugin}/{key}`)
pub fn claim(ctx: &Ctx<'_, '_, '_>, plugin: &str, key: &str) -> Result<Value> {
    let plugin = if plugin == "ltc-names" { "ltc_names" } else { plugin };
    ctx.ready(plugin)?;
    let implementation = ctx.registry.plugin(plugin).expect("enabled plugin");
    match implementation.kind() {
        PluginKind::Names => {
            let parameters = implementation.parameters();
            let suffix = parameters["suffix"]
                .as_str()
                .context("name plugin has no namespace")?;
            // (das SNS-Profil der Referenz gibt es nur auf Bitcoin)
            let name = if implementation.standard() {
                crate::meta::plugins::names::sns_name(key)
                    .filter(|name| parameters["all_domains"] == true || name.ends_with(suffix))
            } else {
                crate::meta::plugins::names::normalize_suffix(key, suffix)
            }
            .with_context(|| format!("bad request: invalid {suffix} name"))?;
            lookup(ctx, format!("plugin/{plugin}/name/{name}"))
        }
        PluginKind::Maps => {
            let height: u32 = key.parse().context("bad request: invalid block height")?;
            lookup(ctx, format!("plugin/{plugin}/claim/{height}"))
        }
        _ => bail!("unknown query"),
    }
}

/// events.rs request (`/v1/{plugin}/events`)
pub fn events(ctx: &Ctx<'_, '_, '_>, plugin: &str, query: ActivityQuery) -> Result<Value> {
    static JOBS: AtomicUsize = AtomicUsize::new(0);
    let plugin = match plugin {
        "ltc-names" => "ltc_names",
        _ => plugin,
    };
    ctx.ready(plugin)?;
    let _slot = slot(&JOBS, "activity queries are busy; retry later")?;
    activity::address_activity(
        ctx.read,
        &ctx.registry.setup(),
        ctx.params,
        ctx.start_height(),
        plugin,
        query,
    )
}

/// token_queries.rs (ticker/statistics = token, tickers/statistics = tokens, address/transfers = notes,
/// inscription/transaction = transaction)
pub fn token_statistics(ctx: &Ctx<'_, '_, '_>, plugin: &str, kind: &str, query: TokenQuery) -> Result<Value> {
    static JOBS: AtomicUsize = AtomicUsize::new(0);
    ensure!(
        ctx.registry
            .plugin(plugin)
            .is_some_and(|p| p.kind() == PluginKind::Tokens),
        "token plugin is disabled"
    );
    let _slot = slot(&JOBS, "query capacity exceeded")?;
    activity::tokens::token_query(ctx.read, &ctx.registry.setup(), ctx.params, plugin, kind, query)
}

// ---- tokens/query.rs, tickers.rs, addresses.rs ----

/// tokens/query.rs Parameters: nur die bekannten Namen, andere werden uebergangen
#[derive(Default)]
pub struct Parameters(HashMap<String, String>);
impl Parameters {
    /// Ein JSON-Objekt hat jeden Namen nur einmal; `name[...]` lehnt die Referenz ab wie doppelte Werte
    pub fn parse(query: &HashMap<String, String>) -> Result<Self> {
        let mut values = HashMap::new();
        for (key, value) in query {
            let base = key.split('[').next().unwrap_or_default();
            if ![
                "ticker",
                "contract_address",
                "sort",
                "order",
                "search",
                "offset",
                "limit",
                "address",
                "q",
                "items_count",
            ]
            .contains(&base)
            {
                continue;
            }
            ensure!(
                base == key && !values.contains_key(base),
                "bad request: {base} must be a single value"
            );
            values.insert(key.clone(), value.clone());
        }
        Ok(Self(values))
    }
    fn optional(&self, key: &str, max: usize) -> Result<Option<&str>> {
        let value = self.0.get(key).map(String::as_str);
        if let Some(value) = value {
            ensure!(
                value.len() <= max && !value.contains('\0'),
                "bad request: {key} must be at most {max} bytes without NUL"
            );
        }
        Ok(value)
    }
    fn required(&self, key: &str, max: usize) -> Result<&str> {
        self.optional(key, max)?
            .filter(|v| !v.is_empty())
            .with_context(|| format!("bad request: {key} is required"))
    }
    fn integer(&self, key: &str, default: usize, min: usize, max: usize) -> Result<usize> {
        let Some(value) = self.0.get(key) else {
            return Ok(default);
        };
        let parsed =
            (!value.is_empty() && value.len() <= 18 && value.bytes().all(|b| b.is_ascii_digit()))
                .then(|| value.parse::<usize>().ok())
                .flatten();
        parsed
            .filter(|n| (min..=max).contains(n))
            .with_context(|| format!("bad request: {key} must be an integer from {min} to {max}"))
    }
    fn page(&self) -> Result<Page> {
        Ok(Page {
            offset: self.integer("offset", 0, 0, 1_000_000_000)?,
            limit: self.integer("limit", 100, 1, 500)?,
        })
    }
}
struct Page {
    offset: usize,
    limit: usize,
}
impl Page {
    fn finish(&self, mut result: Value, rows: Vec<Value>, field: &str) -> Value {
        let has_more = rows.len().saturating_sub(self.offset) > self.limit;
        result[field] = json!(rows
            .into_iter()
            .skip(self.offset)
            .take(self.limit)
            .collect::<Vec<_>>());
        result["offset"] = json!(self.offset);
        result["limit"] = json!(self.limit);
        result["has_more"] = json!(has_more);
        result
    }
}

/// Die Aktionen von tokens/query.rs, die es ohne BRC-20 gibt
pub const CATALOG: &[&str] = &["ticker", "tickers", "ticker/holders", "address/balances"];

/// tokens/query.rs request: Plugin-/Profil-Pruefung, Validierung, ein Lesestand
pub fn catalog(ctx: &Ctx<'_, '_, '_>, plugin: &str, action: &str, query: &HashMap<String, String>) -> Result<Value> {
    let Some(implementation) = ctx.registry.plugin(plugin) else {
        bail!("plugin is disabled");
    };
    if implementation.kind() != PluginKind::Tokens {
        bail!("endpoint is unavailable for this plugin");
    }
    if !implementation.standard() {
        bail!("Standard protocol rules are not enabled");
    }
    let params = &Parameters::parse(query)?;
    validate(params, action)?;
    let _permit = hash_job("a snapshot query is running; retry later")?;
    let tip = ctx.tip()?.context("query unavailable: no indexed blocks")?;
    let view = ReadView {
        read: ctx.read,
        prefix: Vec::new(),
    };
    let catalog = Catalog {
        plugin,
        ctx,
        view: &view,
        tip: &tip,
    };
    catalog.query(action, params)
}

fn validate(p: &Parameters, action: &str) -> Result<()> {
    match action {
        "ticker" | "ticker/holders" => {
            p.required("ticker", 256)?;
            if action.ends_with("holders") {
                p.page()?;
            }
        }
        "tickers" => {
            p.page()?;
            sort(p)?;
            p.optional("search", 256)?;
        }
        "address/balances" => {
            p.required("address", 128)?;
            p.page()?;
        }
        _ => bail!("bad request: unknown endpoint"),
    }
    Ok(())
}
fn sort(p: &Parameters) -> Result<(&str, bool)> {
    let sort = p.optional("sort", 256)?.unwrap_or("holders");
    ensure!(["holders","prog_holders","max_supply","mint_progress","deploy_height"].contains(&sort),"bad request: sort must be one of holders, prog_holders, max_supply, mint_progress, deploy_height");
    let order = p.optional("order", 256)?.unwrap_or("desc");
    ensure!(
        ["asc", "desc"].contains(&order),
        "bad request: order must be asc or desc"
    );
    Ok((sort, order == "asc"))
}
fn is_evm(address: &str) -> bool {
    address.len() == 42
        && address.starts_with("0x")
        && address[2..].bytes().all(|b| b.is_ascii_hexdigit())
}
fn amount(row: &Value, field: &str) -> Result<u128> {
    Ok(row[field]
        .as_str()
        .context("missing balance amount")?
        .parse()?)
}
fn scaled(value: u128, decimals: u8) -> Result<String> {
    Ok(crate::meta::event_hash::scaled(value, decimals)?.to_string())
}

struct Catalog<'a, 'v, 'r, 't> {
    plugin: &'a str,
    ctx: &'a Ctx<'v, 'r, 't>,
    view: &'a dyn HashView,
    tip: &'a BlockRef,
}
struct Ticker {
    token: crate::meta::plugins::tokens::Token,
    value: Value,
}
impl Catalog<'_, '_, '_, '_> {
    fn normalize(&self, value: &str) -> String {
        self.ctx
            .registry
            .plugin(self.plugin)
            .expect("enabled token plugin")
            .normalize_ticker(value)
    }

    fn query(&self, action: &str, p: &Parameters) -> Result<Value> {
        match action {
            "ticker" => {
                let tick = self.normalize(p.required("ticker", 256)?);
                let mut result = self.require_token(&tick)?.value;
                // first_contract: nur mit BRC-20-Engine
                result["prog_contract_address"] = Value::Null;
                result["block_height"] = json!(self.tip.height);
                Ok(result)
            }
            "tickers" => {
                let (sort, asc) = sort(p)?;
                let page = p.page()?;
                let search = p
                    .optional("search", 256)?
                    .map(|v| self.normalize(v))
                    .unwrap_or_default();
                let mut rows = self.all_tokens(&search)?;
                rows.retain(|row| row.token.ticker.starts_with(&search));
                rows.sort_by(|a, b| {
                    let order = match sort {
                        "max_supply" => {
                            crate::meta::event_hash::scaled(a.token.maximum.0, a.token.decimals)
                                .expect("validated supply")
                                .cmp(
                                    &crate::meta::event_hash::scaled(b.token.maximum.0, b.token.decimals)
                                        .expect("validated supply"),
                                )
                        }
                        "mint_progress" => fractions(
                            a.token.minted.0,
                            a.token.maximum.0,
                            b.token.minted.0,
                            b.token.maximum.0,
                        ),
                        _ => {
                            let field = if sort == "deploy_height" {
                                "deploy_block_height"
                            } else {
                                sort
                            };
                            a.value[field].as_u64().cmp(&b.value[field].as_u64())
                        }
                    };
                    (if asc { order } else { order.reverse() })
                        .then_with(|| a.token.ticker.cmp(&b.token.ticker))
                });
                Ok(page.finish(json!({"sort":sort,"order":if asc {"asc"} else {"desc"},"block_height":self.tip.height}),rows.into_iter().map(|r|r.value).collect(),"tickers"))
            }
            "ticker/holders" => {
                let ticker = self.normalize(p.required("ticker", 256)?);
                let token = self.require_token(&ticker)?;
                let page = p.page()?;
                let rows = self.holders(&ticker, page.offset + page.limit + 1)?;
                Ok(page.finish(json!({"ticker":ticker,"decimals":18,"ticker_decimals":token.token.decimals,"block_height":self.tip.height}),rows,"holders"))
            }
            "address/balances" => self.address_balances(p),
            _ => bail!("bad request: unknown endpoint"),
        }
    }

    // tickers.rs
    fn token(&self, tick: &str) -> Result<Option<Ticker>> {
        let Some(value) = crate::meta::protocol::read(self.view, &format!("plugin/{}/token/{tick}", self.plugin))? else {
            return Ok(None);
        };
        let t: crate::meta::plugins::tokens::Token = serde_json::from_value(value)?;
        let (height, deploy) = deployment(self.view, self.plugin, &t)?;
        let original = deploy["original_tick"]
            .as_str()
            .context("missing original deploy ticker")?;
        // (Modul-Halter `module` nur bei brc20)
        let value = json!({"tick":t.ticker,"original_tick":original,"decimals":18,"ticker_decimals":t.decimals,
            "max_supply":scaled(t.maximum.0,t.decimals)?,"minted_supply":scaled(t.minted.0,t.decimals)?,
            "remaining_supply":scaled(t.maximum.0.checked_sub(t.minted.0).context("invalid minted supply")?,t.decimals)?,
            "burned_supply":scaled(t.burned.0,t.decimals)?,"limit_per_mint":scaled(t.mint_limit.0,t.decimals)?,
            "is_self_mint":t.self_mint,"deploy_inscription_id":t.deployment,"deploy_block_height":height,
            "holders":t.holders,"prog_holders":0});
        Ok(Some(Ticker { token: t, value }))
    }

    fn require_token(&self, ticker: &str) -> Result<Ticker> {
        self.token(ticker)?.context("not found: ticker not found")
    }

    fn all_tokens(&self, prefix: &str) -> Result<Vec<Ticker>> {
        let mut rows = Vec::new();
        self.view.scan(
            format!("plugin/{}/token/{prefix}", self.plugin).as_bytes(),
            &mut |_, value| {
                let token: crate::meta::plugins::tokens::Token = serde_json::from_slice(value)?;
                rows.push(self.require_token(&token.ticker)?);
                Ok(())
            },
        )?;
        Ok(rows)
    }

    fn holders(&self, ticker: &str, capacity: usize) -> Result<Vec<Value>> {
        ensure!(
            capacity <= 100_000,
            "query unavailable: holder page exceeds query memory budget; use a smaller offset"
        );
        let mut rows = HolderPage::new(capacity);
        self.view.scan(format!("opi/{}/holder/{}/",self.plugin,hex::encode(ticker.as_bytes())).as_bytes(),&mut |_,bytes| {
            let row:Value=serde_json::from_slice(bytes)?;
            let script=row["pkscript"].as_str().context("missing holder script")?;
            let total=amount(&row,"overall_balance")?;
            if total==0 {return Ok(())}
            let address=chain_address(self.ctx.params,script)?;
            // ohne Programm-Guthaben: keine EVM-Zuordnung (prog 0)
            rows.push(json!({"address":address,"pkscript":script,"evm_address":null,"balance":total.to_string(),
                "available_balance":amount(&row,"available_balance")?.to_string(),"prog_balance":"0",
                "total_balance":total.to_string()}))?; Ok(())
        })?;
        Ok(rows.finish())
    }

    // addresses.rs
    fn native_balances(&self, address: &str) -> Result<BTreeMap<String, Value>> {
        let Ok(script) = crate::meta::chain::script_for_owner(address, self.ctx.params) else {
            return Ok(BTreeMap::new());
        };
        // OPI selects its wallet column by the supplied chain address. The
        // native owner parser also accepts raw scripts, which this route must
        // not treat as addresses.
        if chain_address(self.ctx.params, &script)?.as_deref() != Some(address) {
            return Ok(BTreeMap::new());
        }
        let prefix = format!("opi/{}/balance/{script}/", self.plugin);
        let mut start = prefix.clone().into_bytes();
        let mut end = prefix.clone().into_bytes();
        end.push(255);
        let mut rows = BTreeMap::new();
        loop {
            let Some((key, row)) = first(self.view, &start, &end)? else {
                break;
            };
            let rest = std::str::from_utf8(&key)?
                .strip_prefix(&prefix)
                .context("balance escaped range")?;
            let ticker_hex = rest.split('/').next().context("missing balance ticker")?;
            let tick = String::from_utf8(hex::decode(ticker_hex)?)?;
            if !rest.contains('/') && amount(&row, "overall_balance")? > 0 {
                rows.insert(tick, row);
            }
            start = format!("{prefix}{ticker_hex}0").into_bytes();
        }
        Ok(rows)
    }

    fn address_balances(&self, p: &Parameters) -> Result<Value> {
        let asked = p.required("address", 128)?;
        // EVM-Adressen haben ohne Programm-Zuordnungen keine Kettenadresse
        let (address, evm) = if is_evm(asked) {
            (None::<String>, Some(asked.to_ascii_lowercase()))
        } else {
            (Some(asked.to_string()), None)
        };
        let native = address
            .as_deref()
            .map(|address| self.native_balances(address))
            .transpose()?
            .unwrap_or_default();
        let mut balances: BTreeMap<String, (u128, u128, u128)> = BTreeMap::new();
        for (tick, row) in native {
            balances.insert(
                tick,
                (
                    amount(&row, "overall_balance")?,
                    amount(&row, "available_balance")?,
                    0,
                ),
            );
        }
        let rows=balances.into_iter().map(|(tick,(balance,available,prog))| -> Result<Value> {
            let token=crate::meta::protocol::read(self.view,&format!("plugin/{}/token/{tick}",self.plugin))?;
            Ok(json!({"tick":tick,"decimals":18,"ticker_decimals":token.as_ref().map(|t|t["decimals"].clone()),"balance":balance.to_string(),"available_balance":available.to_string(),"prog_balance":prog.to_string(),"total_balance":balance.checked_add(prog).context("wallet balance overflow")?.to_string()}))
        }).collect::<Result<Vec<_>>>()?;
        Ok(p.page()?.finish(
            json!({"address":address,"evm_address":evm,"block_height":self.tip.height}),
            rows,
            "balances",
        ))
    }
}

fn deployment(view: &dyn HashView, plugin: &str, token: &crate::meta::plugins::tokens::Token) -> Result<(u32, Value)> {
    let prefix = format!("opi/{plugin}/event/{}/", token.deployment);
    let mut found = None;
    view.scan(prefix.as_bytes(), &mut |key, bytes| {
        let row: Value = serde_json::from_slice(bytes)?;
        if row["event_type"] == "deploy-inscribe" {
            let height = std::str::from_utf8(key)?
                .strip_prefix(&prefix)
                .context("deployment escaped range")?
                .split('/')
                .next()
                .context("missing deploy height")?
                .parse()?;
            found = Some((height, row));
        }
        Ok(())
    })?;
    found.context("missing retained deployment event")
}
fn first(view: &dyn HashView, start: &[u8], end: &[u8]) -> Result<Option<(Vec<u8>, Value)>> {
    let mut result = None;
    view.scan_range(start, end, None, &mut |key, value| {
        result = Some((key.to_vec(), serde_json::from_slice(value)?));
        Ok(false)
    })?;
    Ok(result)
}
/// query.rs chain_address: nur Standard-Skripte (p2pkh, p2sh, p2wpkh, p2wsh, p2tr) haben eine Adresse
fn chain_address(params: ChainParams, script: &str) -> Result<Option<String>> {
    let script = hex::decode(script)?;
    let standard = crate::meta::chain::is_p2pkh(&script)
        || crate::meta::chain::is_p2sh(&script)
        || (script.len() == 22 && script[0] == 0x00 && script[1] == 0x14)
        || (script.len() == 34 && script[0] == 0x00 && script[1] == 0x20)
        || (script.len() == 34 && script[0] == 0x51 && script[1] == 0x20);
    if !standard {
        return Ok(None);
    }
    Ok(crate::meta::chain::address(&script, params))
}
fn holder_key(row: &Value) -> &str {
    row["address"]
        .as_str()
        .or(row["pkscript"].as_str())
        .or(row["evm_address"].as_str())
        .expect("holder identity")
}
struct RankedHolder {
    amount: u128,
    identity: String,
    script: Option<String>,
    evm: Option<String>,
    row: Value,
}
impl PartialEq for RankedHolder {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for RankedHolder {}
impl Ord for RankedHolder {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .amount
            .cmp(&self.amount)
            .then_with(|| self.identity.cmp(&other.identity))
            .then_with(|| self.script.cmp(&other.script))
            .then_with(|| self.evm.cmp(&other.evm))
    }
}
impl PartialOrd for RankedHolder {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
struct HolderPage {
    heap: BinaryHeap<RankedHolder>,
    capacity: usize,
}
impl HolderPage {
    fn new(capacity: usize) -> Self {
        Self {
            heap: BinaryHeap::new(),
            capacity,
        }
    }
    fn push(&mut self, row: Value) -> Result<()> {
        let rank = RankedHolder {
            amount: amount(&row, "total_balance")?,
            identity: holder_key(&row).into(),
            script: row["pkscript"].as_str().map(String::from),
            evm: row["evm_address"].as_str().map(String::from),
            row,
        };
        if self.heap.len() < self.capacity {
            self.heap.push(rank)
        } else if self.heap.peek().is_some_and(|worst| rank < *worst) {
            self.heap.pop();
            self.heap.push(rank);
        }
        Ok(())
    }
    fn finish(self) -> Vec<Value> {
        self.heap
            .into_sorted_vec()
            .into_iter()
            .map(|r| r.row)
            .collect()
    }
}
// Compare nonnegative fractions exactly without multiplying two 128-bit amounts.
fn fractions(mut a: u128, mut b: u128, mut c: u128, mut d: u128) -> Ordering {
    if b == 0 {
        a = 0;
        b = 1
    }
    if d == 0 {
        c = 0;
        d = 1
    }
    let mut reversed = false;
    loop {
        let order = (a / b).cmp(&(c / d));
        if order != Ordering::Equal {
            return if reversed { order.reverse() } else { order };
        }
        let (r, s) = (a % b, c % d);
        if r == 0 || s == 0 {
            let order = r.cmp(&s);
            return if reversed { order.reverse() } else { order };
        }
        (a, b, c, d) = (b, r, d, s);
        reversed = !reversed;
    }
}

// ---- search.rs ----

const MAX_ROWS: usize = 100_000;
pub struct SearchQuery {
    prefix: String,
    namespace: Option<String>,
    after: Option<String>,
    limit: usize,
}
impl SearchQuery {
    pub fn parse(raw: &HashMap<String, String>) -> Result<Self> {
        let mut values = HashMap::new();
        for (key, value) in raw {
            let base = key.split('[').next().unwrap_or_default();
            if !["prefix", "namespace", "after", "limit"].contains(&base) {
                continue;
            }
            ensure!(
                base == key && !values.contains_key(base),
                "bad request: {base} must be a single value"
            );
            values.insert(key.clone(), value.clone());
        }
        let prefix = values
            .remove("prefix")
            .filter(|v| !v.is_empty())
            .context("bad request: prefix is required")?;
        for (key, value) in values
            .iter()
            .map(|(k, v)| (k.as_str(), v))
            .chain(std::iter::once(("prefix", &prefix)))
        {
            if key != "limit" {
                ensure!(
                    value.len() <= 2048 && !value.contains('\0'),
                    "bad request: {key} must be at most 2048 bytes without NUL"
                );
            }
        }
        let limit = values
            .remove("limit")
            .map(|s| integer(&s, "limit", 1, 500))
            .transpose()?
            .unwrap_or(100) as usize;
        Ok(Self {
            prefix,
            namespace: values.remove("namespace").filter(|s| !s.is_empty()),
            after: values.remove("after"),
            limit,
        })
    }
}
fn integer(s: &str, name: &str, min: u64, max: u64) -> Result<u64> {
    let value = (!s.is_empty() && s.len() <= 18 && s.bytes().all(|c| c.is_ascii_digit()))
        .then(|| s.parse::<u64>().ok())
        .flatten();
    value
        .filter(|v| (min..=max).contains(v))
        .with_context(|| format!("bad request: {name} must be an integer from {min} to {max}"))
}

/// search.rs request (`/v1/{plugin}/search`), Litecoin-Aliase
pub fn search(ctx: &Ctx<'_, '_, '_>, alias: &str, raw: &HashMap<String, String>) -> Result<Value> {
    let chain = ctx.registry.chain();
    let plugin = match (chain, alias) {
        (Chain::Litecoin, "ltc-names" | "ltc_names") => "ltc_names",
        (Chain::Litecoin, "litemaps") => "litemaps",
        _ => bail!("search is unavailable for this plugin"),
    };
    let Some(implementation) = ctx.registry.plugin(plugin) else {
        bail!("plugin is disabled");
    };
    if !implementation.standard() {
        bail!("search requires a standard name or map index");
    }
    let query = SearchQuery::parse(raw)?;
    let _permit = hash_job("a snapshot query is running; retry later")?;
    let maps = implementation.kind() == PluginKind::Maps;
    let mut budget = Budget {
        rows: 0,
        deadline: Instant::now() + Duration::from_secs(2),
    };
    let checkpoint = ctx.tip()?;
    let view = ReadView {
        read: ctx.read,
        prefix: format!("plugin/{plugin}/").into_bytes(),
    };
    if maps {
        bitmaps(&view, &query, checkpoint.map_or(0, |b| b.height), &mut budget)
    } else {
        names(&view, &query, &mut budget, crate::meta::plugins::classic_unicode::lowercase)
    }
}
struct Budget {
    rows: usize,
    deadline: Instant,
}
impl Budget {
    fn step(&mut self) -> Result<()> {
        self.rows += 1;
        ensure!(
            self.rows <= MAX_ROWS && Instant::now() < self.deadline,
            "search budget exceeded; use a more specific prefix or namespace"
        );
        Ok(())
    }
}
fn prefix_end(prefix: &[u8]) -> Vec<u8> {
    let mut end = prefix.to_vec();
    while end.last() == Some(&255) {
        end.pop();
    }
    *end.last_mut().expect("nonempty textual prefix") += 1;
    end
}
fn projected(record: &Value, map_number: Option<&str>) -> Result<Value> {
    let inscription = &record["inscription"];
    ensure!(
        inscription["id"].is_string()
            && inscription["number"].is_i64()
            && inscription["height"].is_u64(),
        "invalid search inscription"
    );
    let mut row = json!({"inscription_id":inscription["id"],"inscription_number":inscription["number"],"block_height":inscription["height"]});
    if let Some(number) = map_number {
        row[number] = record["claimed_height"].clone();
        ensure!(row[number].is_u64(), "invalid map registration");
    } else {
        let name = record["name"]
            .as_str()
            .context("invalid name registration")?;
        row["name"] = json!(name);
        row["namespace"] = json!(name.split_once('.').context("invalid name registration")?.1);
    }
    Ok(row)
}
fn forms(first: String, second: String) -> Vec<String> {
    if first == second {
        vec![first]
    } else {
        vec![first, second]
    }
}
fn names(
    view: &dyn HashView,
    query: &SearchQuery,
    budget: &mut Budget,
    lowercase: fn(&str) -> String,
) -> Result<Value> {
    let closed = lowercase(&query.prefix);
    let mut open = lowercase(&format!("{}a", query.prefix));
    open.pop();
    let prefixes = forms(closed, open);
    let namespaces = query
        .namespace
        .as_ref()
        .map(|n| forms(lowercase(n), lowercase(&format!("a.{n}"))[2..].to_owned()));
    let mut rows = BTreeMap::new();
    for prefix in &prefixes {
        let base = format!("name/{prefix}").into_bytes();
        let end = prefix_end(&base);
        let mut start = base.clone();
        if let Some(after) = query.after.as_ref().filter(|s| !s.is_empty()) {
            let mut cursor = format!("name/{after}").into_bytes();
            cursor.push(0);
            if cursor > start {
                start = cursor;
            }
        }
        if start >= end {
            continue;
        }
        let mut matched = 0;
        view.scan_range(&start, &end, None, &mut |key, bytes| {
            budget.step()?;
            let record: Value = serde_json::from_slice(bytes)?;
            let row = projected(&record, None)?;
            ensure!(
                key == format!(
                    "name/{}",
                    row["name"].as_str().context("missing search name")?
                )
                .as_bytes(),
                "search name differs from index key"
            );
            if namespaces
                .as_ref()
                .is_none_or(|ns| ns.iter().any(|n| row["namespace"] == *n))
            {
                rows.insert(
                    row["name"]
                        .as_str()
                        .context("missing search name")?
                        .to_owned(),
                    row,
                );
                matched += 1;
            }
            Ok(matched <= query.limit)
        })?;
    }
    let has_more = rows.len() > query.limit;
    let names: Vec<_> = rows.into_values().take(query.limit).collect();
    let next = if has_more {
        names.last().map(|r| r["name"].clone())
    } else {
        None
    };
    Ok(
        json!({"prefix":prefixes[0],"namespace":namespaces.as_ref().map(|n|&n[0]),"limit":query.limit,"has_more":has_more,"next_after":next,"names":names}),
    )
}
fn ranges(prefix: &str) -> Result<Vec<(u64, u64)>> {
    ensure!(
        !prefix.is_empty() && prefix.len() <= 10 && prefix.bytes().all(|b| b.is_ascii_digit()),
        "bad request: prefix must be 1 to 10 decimal digits"
    );
    if prefix.starts_with('0') {
        return Ok(if prefix == "0" {
            vec![(0, 0)]
        } else {
            Vec::new()
        });
    }
    let value = prefix.parse::<u64>()?;
    let mut scale = 1;
    let mut ranges = Vec::new();
    for _ in prefix.len()..=10 {
        let low = value * scale;
        if low > i32::MAX as u64 {
            break;
        }
        ranges.push((low, ((value + 1) * scale - 1).min(i32::MAX as u64)));
        scale *= 10;
    }
    Ok(ranges)
}
fn bitmaps(view: &dyn HashView, query: &SearchQuery, height: u32, budget: &mut Budget) -> Result<Value> {
    // Litecoin: litemap_number / litemaps
    let (number, collection) = ("litemap_number", "litemaps");
    let ranges = ranges(&query.prefix)?;
    let after = query
        .after
        .as_ref()
        .map(|s| integer(s, "after", 0, i32::MAX as u64))
        .transpose()?;
    let mut rows = Vec::new();
    for (low, high) in ranges {
        let high = high.min(u64::from(height));
        let low = low.max(after.map_or(0, |n| n + 1));
        if low > high {
            continue;
        }
        let start = format!("claim/{low}").into_bytes();
        let mut end = format!("claim/{high}").into_bytes();
        end.push(0);
        view.scan_range(&start, &end, Some(start.len()), &mut |key, bytes| {
            budget.step()?;
            let record: Value = serde_json::from_slice(bytes)?;
            let row = projected(&record, Some(number))?;
            ensure!(
                key == format!(
                    "claim/{}",
                    row[number].as_u64().context("invalid bitmap number")?
                )
                .as_bytes(),
                "search bitmap differs from index key"
            );
            rows.push(row);
            Ok(rows.len() <= query.limit)
        })?;
        if rows.len() > query.limit {
            break;
        }
    }
    let has_more = rows.len() > query.limit;
    rows.truncate(query.limit);
    let next = if has_more {
        rows.last().map(|r| r[number].clone())
    } else {
        None
    };
    let mut result =
        json!({"prefix":query.prefix,"limit":query.limit,"has_more":has_more,"next_after":next});
    result[collection] = json!(rows);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn holder_selection_is_bounded_and_preserves_exact_amount_and_identity_order() {
        let mut page = HolderPage::new(3);
        for (address, amount) in [
            ("z", u128::MAX),
            ("b", u128::MAX - 1),
            ("a", u128::MAX - 1),
            ("low", 1),
            ("c", u128::MAX - 1),
        ] {
            page.push(json!({"address":address,"pkscript":null,"evm_address":null,"total_balance":amount.to_string()})).unwrap();
            assert!(page.heap.len() <= 3);
        }
        assert_eq!(
            page.finish()
                .iter()
                .map(|r| r["address"].as_str().unwrap())
                .collect::<Vec<_>>(),
            vec!["z", "a", "b"]
        );
    }
    #[test]
    fn progress_comparison_never_rounds_or_overflows() {
        for (a, b, c, d) in [
            (1, 3, 2, 5),
            (1, 2, 2, 4),
            (2, 3, 1, 2),
            (0, 1, 1, 1),
            (1, 1, 0, 1),
        ] {
            assert_eq!(fractions(a, b, c, d), (a * d).cmp(&(c * b)));
        }
        assert_eq!(
            fractions(u128::MAX - 1, u128::MAX, u128::MAX - 2, u128::MAX - 1),
            Ordering::Greater
        );
    }
    #[test]
    fn block_time_matches_rfc3339() {
        assert_eq!(block_time(0), "1970-01-01T00:00:00Z");
        assert_eq!(block_time(1296688602), "2011-02-02T23:16:42Z");
        assert_eq!(block_time(u32::MAX), "2106-02-07T06:28:15Z");
    }
}
