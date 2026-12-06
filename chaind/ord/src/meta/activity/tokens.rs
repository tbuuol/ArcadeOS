//! activity/tokens.rs (ord-metaprotocols 0.1.1): "Live token queries. Only small per-token counters are derived;
//! balances, reservations and history stay in their authoritative native indexes." Tabelle token_query_metrics_v1
//! unter `store::METRICS`, ihr Bereit-Eintrag in den Metadaten (`store::META`), ohne Rueckweg wie activity.rs.
use super::*;
use crate::meta::plugins::tokens::Token;
use crate::meta::store::METRICS;
use crate::meta::types::Inscription;

const READY: &[u8] = b"token_query_metrics_v1";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(crate) struct Metrics {
    transactions: u64,
    mint_start: Option<Vec<u8>>,
    mint_end: Option<Vec<u8>>,
}
fn metric_key(code: u8, ticker: &str) -> Vec<u8> {
    [vec![code], ticker.as_bytes().to_vec()].concat()
}
fn accumulate(m: &mut Metrics, key: &[u8], record: &Record) -> Result<()> {
    m.transactions = m
        .transactions
        .checked_add(1)
        .context("token transaction count overflow")?;
    if matches!(record.action, Action::Mint) {
        if m.mint_start.as_deref().is_none_or(|p| key < p) {
            m.mint_start = Some(key.to_vec());
        }
        if m.mint_end.as_deref().is_none_or(|p| key > p) {
            m.mint_end = Some(key.to_vec());
        }
    }
    Ok(())
}
pub(super) fn insert(table: &mut dyn Kv, key: &[u8], record: &Record) -> Result<()> {
    let Some(ticker) = &record.ticker else {
        return Ok(());
    };
    let mk = metric_key(key[0], ticker);
    let mut value = aux_get(&*table, METRICS, &mk)?
        .map(|v| bincode::deserialize(&v))
        .transpose()?
        .unwrap_or_default();
    accumulate(&mut value, key, record)?;
    aux_put(table, METRICS, &mk, &bincode::serialize(&value)?)?;
    Ok(())
}
/// Referenz: (metrics, events, lookups) einer Schreib-Transaktion; hier alle im Kv
pub(super) fn remove(table: &mut dyn Kv, key: &[u8], record: &Record) -> Result<()> {
    let Some(ticker) = &record.ticker else {
        return Ok(());
    };
    let mk = metric_key(key[0], ticker);
    let Some(mut value) = aux_get(&*table, METRICS, &mk)?
        .map(|v| bincode::deserialize::<Metrics>(&v))
        .transpose()?
    else {
        return Ok(());
    };
    value.transactions = value
        .transactions
        .checked_sub(1)
        .context("token count underflow")?;
    let prefix = lookup_prefix(key[0], None, Some(ticker));
    let mut upper = prefix.clone();
    upper.extend([255; 12]);
    for first in [true, false] {
        let edge = if first {
            &mut value.mint_start
        } else {
            &mut value.mint_end
        };
        if edge.as_deref() != Some(key) {
            continue;
        }
        *edge = None;
        let read = &*table;
        aux_visit(read, LOOKUPS, &prefix, Some(&upper), !first, &mut |k, _| {
            let tail = &k[k.len() - 12..];
            let event = [vec![key[0]], tail.to_vec()].concat();
            let r: Record = bincode::deserialize(
                &aux_get(read, EVENTS, &event)?.context("missing token activity")?,
            )?;
            if matches!(r.action, Action::Mint) {
                *edge = Some(event);
                return Ok(false);
            }
            Ok(true)
        })?;
    }
    if value.transactions == 0 {
        aux_delete(table, METRICS, &mk)?;
    } else {
        aux_put(table, METRICS, &mk, &bincode::serialize(&value)?)?;
    }
    Ok(())
}
/// One-time native counter upgrade, serialized with block commits. Streams the
/// existing compact event index; does not replay protocol rules or copy events.
pub(super) fn initialize(write: &mut dyn Kv) -> Result<()> {
    let tip = tip(&*write)?.map(|b| b.block.hash);
    if aux_get(&*write, META, READY)?.is_some_and(|v| {
        serde_json::from_slice::<Option<String>>(&v).is_ok_and(|old| old == tip)
    }) {
        return Ok(());
    }
    let mut values = BTreeMap::<Vec<u8>, Metrics>::new();
    aux_visit(&*write, EVENTS, &[], None, false, &mut |key, bytes| {
        let record: Record = bincode::deserialize(bytes)?;
        if let Some(ticker) = &record.ticker {
            accumulate(
                values.entry(metric_key(key[0], ticker)).or_default(),
                key,
                &record,
            )?;
        }
        Ok(true)
    })?;
    let mut old = Vec::new();
    aux_visit(&*write, METRICS, &[], None, false, &mut |k, _| {
        old.push(k.to_vec());
        Ok(true)
    })?;
    for key in old {
        aux_delete(write, METRICS, &key)?;
    }
    for (key, value) in &values {
        aux_put(write, METRICS, key, &bincode::serialize(value)?)?;
    }
    aux_put(write, META, READY, &serde_json::to_vec(&tip)?)?;
    Ok(())
}

/// Keep the upgrade checkpoint in the same transaction as every block/reorg.
/// A temporary rollback to an older binary is detected at the next startup.
pub(crate) fn checkpoint(write: &mut dyn Kv) -> Result<()> {
    if aux_get(&*write, META, READY)?.is_none() {
        return Ok(());
    }
    let tip = tip(&*write)?.map(|b| b.block.hash);
    aux_put(write, META, READY, &serde_json::to_vec(&tip)?)?;
    Ok(())
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TokenQuery {
    pub ticker: Option<String>,
    pub address: Option<String>,
    pub transaction: Option<String>,
    pub sort: Option<String>,
    pub page: Option<usize>,
    pub limit: Option<usize>,
}

struct View<'a, T: Tables + ?Sized> {
    read: &'a T,
}
impl<T: Tables + ?Sized> View<'_, T> {
    fn bytes(&self, key: &[u8]) -> Result<Option<Vec<u8>>> {
        self.read.state(key)
    }
    fn get(&self, key: &str) -> Result<Option<Value>> {
        self.bytes(key.as_bytes())?
            .map(|v| Ok(serde_json::from_slice(&v)?))
            .transpose()
    }
    fn rows(&self, prefix: &str) -> Result<Vec<(String, Value)>> {
        let mut values = Vec::new();
        for (k, v) in self.read.rows(prefix.as_bytes())? {
            values.push((String::from_utf8(k)?, serde_json::from_slice(&v)?));
        }
        Ok(values)
    }
    fn inscription(&self, id: &str) -> Result<Inscription> {
        Ok(bincode::deserialize(
            &self
                .bytes(&crate::meta::types::inscription_key(id))?
                .context("missing inscription")?,
        )?)
    }
    fn mint_id(&self, plugin: &str, key: Option<&[u8]>) -> Result<Option<String>> {
        let Some(key) = key else { return Ok(None) };
        let record: Record = bincode::deserialize(
            &aux_get(self.read, EVENTS, key)?.context("missing mint event")?,
        )?;
        let id = match record.source {
            Source::History(index) => {
                let height = u32::from_be_bytes(key[1..5].try_into()?);
                self.get(&format!("plugin/{plugin}/history/{height:010}/{index:010}"))?
                    .context("missing mint history")?["inscription_id"]
                    .as_str()
                    .context("missing mint inscription")?
                    .to_owned()
            }
            Source::Inline { inscription_id, .. } => inscription_id,
        };
        Ok(Some(id))
    }
    fn deployment_order(&self, plugin: &str, id: &str) -> Result<String> {
        for (key, row) in self.rows(&format!("opi/{plugin}/event/{id}/"))? {
            if row["event_type"] == "deploy-inscribe" {
                let parts = key.rsplit('/').take(2).collect::<Vec<_>>();
                ensure!(parts.len() == 2, "missing deployment order");
                return Ok(format!("{}/{}", parts[1], parts[0]));
            }
        }
        bail!("missing deployment event")
    }
    fn metrics(&self, plugin: &str, ticker: &str) -> Result<Option<Metrics>> {
        aux_get(self.read, METRICS, &metric_key(plugin_code(plugin)?, ticker))?
            .map(|v| Ok(bincode::deserialize::<Metrics>(&v)?))
            .transpose()
    }
    fn token(&self, plugin: &str, ticker: &str) -> Result<Option<Value>> {
        let Some(raw) = self.get(&format!("plugin/{plugin}/token/{ticker}"))? else {
            return Ok(None);
        };
        let t: Token = serde_json::from_value(raw)?;
        let metrics = self
            .metrics(plugin, ticker)?
            .context("token query counters missing")?;
        Ok(Some(
            json!({"ticker":t.ticker,"deploy_inscription":t.deployment,"deploy_inscription_num":null,"deployment_order":self.deployment_order(plugin,&t.deployment)?,
            "supply":decimal(t.maximum.0,t.decimals),"supply_minted":decimal(t.minted.0,t.decimals),"limit_mint":decimal(t.mint_limit.0,t.decimals),
            "decimals":t.decimals,"holders":t.holders,"transactions":metrics.transactions,
            "mint_start_id":self.mint_id(plugin,metrics.mint_start.as_deref())?,"mint_end_id":self.mint_id(plugin,metrics.mint_end.as_deref())?,"inscription_mint_start":null,"inscription_mint_end":null}),
        ))
    }
}
fn decimal(units: u128, precision: u8) -> String {
    if precision == 0 {
        return units.to_string();
    }
    let scale = 10u128.pow(precision.into());
    let fraction = format!("{:0width$}", units % scale, width = precision.into());
    let fraction = fraction.trim_end_matches('0');
    if fraction.is_empty() {
        (units / scale).to_string()
    } else {
        format!("{}.{fraction}", units / scale)
    }
}
fn amount(row: &Value, field: &str) -> Result<u128> {
    Ok(row[field].as_str().context("missing amount")?.parse()?)
}

/// Store::token_query (`setup`/`params` = Manifest der Referenz)
pub fn token_query<T: Tables + ?Sized>(
    read: &T,
    setup: &[PluginSetup],
    params: ChainParams,
    plugin: &str,
    kind: &str,
    q: TokenQuery,
) -> Result<Value> {
    ensure!(
        setup
            .iter()
            .any(|s| s.id == plugin && s.kind == PluginKind::Tokens),
        "bad request: token plugin is disabled"
    );
    let limit = q.limit.unwrap_or(24);
    let page = q.page.unwrap_or(1);
    ensure!(
        (1..=200).contains(&limit) && (1..=100_000).contains(&page),
        "bad request: invalid page or limit"
    );
    let ticker = crate::meta::plugins::classic_unicode::lowercase(q.ticker.as_deref().unwrap_or(""));
    ensure!(
        ticker.len() <= 16 && !ticker.contains('\0'),
        "bad request: invalid ticker"
    );
    ensure!(
        aux_get(read, META, READY)?.is_some(),
        "activity index token counters are initializing"
    );
    let tip = tip(read)?.map(|b| b.block);
    let counters_tip = aux_get(read, META, READY)?
        .map(|v| serde_json::from_slice::<Option<String>>(&v))
        .transpose()?
        .context("activity index token counters are initializing")?;
    ensure!(
        counters_tip == tip.as_ref().map(|t| t.hash.clone()),
        "activity index token counters do not match committed tip"
    );
    let view = View { read };
    let mut rows = Vec::new();
    let mut total_override = None;
    let mut already_paged = false;
    let data = match kind {
        "token" => view.token(plugin, &ticker)?.unwrap_or(Value::Null),
        "tokens" => {
            for (_, token) in view.rows(&format!("plugin/{plugin}/token/"))? {
                let ticker = token["ticker"].as_str().context("missing token ticker")?;
                let deployment = token["deployment"].as_str().context("missing deployment")?;
                let stats = view
                    .metrics(plugin, ticker)?
                    .context("missing token counters")?;
                rows.push(json!({"ticker":ticker,"holders":token["holders"],"transactions":stats.transactions,"deployment_order":view.deployment_order(plugin,deployment)?}));
            }
            let sort = q.sort.as_deref().unwrap_or("id");
            ensure!(
                ["id", "holders", "transactions"].contains(&sort),
                "bad request: invalid token sort"
            );
            rows.sort_by(|a, b| {
                let ordering = match sort {
                    "holders" | "transactions" => b[sort].as_u64().cmp(&a[sort].as_u64()),
                    _ => a["deployment_order"]
                        .as_str()
                        .cmp(&b["deployment_order"].as_str()),
                };
                ordering.then_with(|| a["ticker"].as_str().cmp(&b["ticker"].as_str()))
            });
            total_override = Some(rows.len());
            already_paged = true;
            rows = rows
                .into_iter()
                .skip((page - 1) * limit)
                .take(limit)
                .map(|t| {
                    view.token(plugin, t["ticker"].as_str().unwrap())?
                        .context("missing token")
                })
                .collect::<Result<Vec<_>>>()?;
            Value::Null
        }
        "notes" => {
            let address = q
                .address
                .as_deref()
                .context("bad request: address required")?;
            let script = crate::meta::chain::script_for_owner(address, params)
                .context("bad request: invalid address")?;
            ensure!(!ticker.is_empty(), "bad request: ticker required");
            for (_, row) in view.rows(&format!(
                "opi/{plugin}/notes/wallet/{script}/{}/",
                hex::encode(ticker.as_bytes())
            ))? {
                let id = row["inscription_id"]
                    .as_str()
                    .context("missing note inscription")?;
                let inscription = view.inscription(id)?;
                let block: StoredBlock =
                    stored_block(read, inscription.height)?.context("missing note block")?;
                rows.push(json!({"inscription_id":id,"ticker":ticker,"amount":decimal(amount(&row,"amount")?,18),"genesis_address":address,"height":inscription.height,"timestamp":block.block.timestamp,
                    "inscription_num":inscription.number,"inscription_number":inscription.number,"sequence":inscription.sequence,"action":"transfer","valid":true,"spent":false}));
            }
            rows.sort_by(|a, b| {
                a["sequence"]
                    .as_u64()
                    .cmp(&b["sequence"].as_u64())
                    .then_with(|| {
                        a["inscription_id"]
                            .as_str()
                            .cmp(&b["inscription_id"].as_str())
                    })
            });
            for row in &mut rows {
                row.as_object_mut().unwrap().remove("sequence");
            }
            Value::Null
        }
        "transaction" => {
            let tx = q
                .transaction
                .as_deref()
                .context("bad request: transaction required")?;
            ensure!(
                tx.len() == 64 && hex::decode(tx).is_ok(),
                "bad request: invalid transaction"
            );
            let prefix = format!("opi/{plugin}/event/{tx}i");
            let mut id = None;
            for (_, row) in view.rows(&prefix)? {
                if row["event_type"] != "transfer-transfer" {
                    id = row["inscription_id"].as_str().map(str::to_owned);
                    if id.is_some() {
                        break;
                    }
                }
            }
            json!(id)
        }
        _ => bail!("bad request: unknown token query"),
    };
    let total = total_override.unwrap_or(rows.len());
    let data = if ["token", "transaction"].contains(&kind) {
        data
    } else if already_paged {
        json!(rows)
    } else {
        json!(rows
            .into_iter()
            .skip((page - 1) * limit)
            .take(limit)
            .collect::<Vec<_>>())
    };
    let result = json!({"indexed_tip":tip,"data":data,"total":total,"page":page,"limit":limit,"next_cursor":null});
    ensure!(
        serde_json::to_vec(&result)?.len() <= 8 * 1024 * 1024,
        "activity response exceeds 8 MiB; reduce limit"
    );
    Ok(result)
}
