//! Pepecoin-Testnet in EINEM Durchlauf (wenn der Knoten ein chaind mit CHAIND_INDEX ist, siehe chaind index.rs).
//!
//! chaind liest die Chain einmal, Block fuer Block, mit seiner einen Coin-Tabelle; im selben Durchlauf schreibt er
//! den Adressindex (Guthaben) und je Daten-Transaktion (OP_RETURN, Class B) die Coins, die ihre Inputs ausgeben
//! (Wert, Skript). Hier holt EIN Leser diese Daten-Transaktionen (getdatatxs) und gibt jeden Block an alle drei
//! Leser der Arcade-Regeln: App-Index (Inschriften, Karten, Tausch), Messenger (arcm) und @names. Absender und
//! Betraege der Inputs kommen aus dem Durchlauf; niemand fragt mehr nach alten Transaktionen (chaind hat keinen
//! Transaktions-Index). Guthaben fragt utxo.rs direkt bei chaind (getaddresscoins), statt einen eigenen Index zu
//! halten.
//!
//! Ohne einen solchen Knoten (getdatatxs unbekannt) laufen die alten Leser wie bisher (Rueckweg: alter Knoten).

use super::*;
use crate::utxo::{internal, Tx, Txid};
use std::sync::OnceLock;

/// Eine Daten-Transaktion eines Blocks: Position, die Transaktion, Absender-Adresse und Betrag jedes Inputs
pub struct PTx<'a> {
    pub pos: u32,
    pub tx: Tx<'a>,
    pub ins: Vec<(Option<String>, u64)>,
}

pub struct PBlock<'a> {
    pub h: u32,
    pub hash: Txid,
    pub hash_shown: String,
    pub prev: Txid,
    pub txs: Vec<PTx<'a>>,
}

impl PTx<'_> {
    /// Fuer appindex: Absender und Betrag der Ausgabe (txid, n), die diese Transaktion ausgibt
    pub fn look(&self, t: &Txid, n: u32) -> Option<(Option<String>, u64)> {
        self.tx.ins.iter().position(|i| i.prev == (*t, n)).and_then(|i| self.ins.get(i).cloned())
    }
}

static ON: OnceLock<bool> = OnceLock::new();

/// Laeuft der eine Durchlauf? (erst nach der Entscheidung beim Start; vorher: nein)
pub fn on() -> bool {
    ON.get().copied().unwrap_or(false)
}

/// Kennt der Knoten getdatatxs? Wartet, bis er antwortet (beim Booten startet er nach uns).
fn decide(app: &App) -> bool {
    loop {
        match rpc(&app.cfg, "getdatatxs", json!([1, 1])) {
            Ok(_) => return true,
            Err(e) if e.contains("-32601") || e.contains("Method not found") || e.contains("unknown method") => return false,
            Err(e) => {
                // unbekannte Methode meldet chaind als Fehler mit Text; alles andere: Knoten noch nicht da
                if e.to_ascii_lowercase().contains("method") {
                    return false;
                }
                std::thread::sleep(Duration::from_secs(5));
            }
        }
    }
}

/// Die Leser starten: der eine Durchlauf, oder (alter Knoten) die vier alten Leser
pub fn start(app: Arc<App>) {
    let on = decide(&app);
    let _ = ON.set(on);
    if !on {
        log("Pepecoin-Testnet: Knoten ohne getdatatxs, die bisherigen Leser laufen");
        let a = app.clone();
        std::thread::spawn(move || indexer(a));
        let a = app.clone();
        std::thread::spawn(move || msgs::run(a));
        let a = app.clone();
        std::thread::spawn(move || appindex::run(a));
        utxo::run(app);
        return;
    }
    log("Pepecoin-Testnet: ein Durchlauf (chaind getdatatxs, getaddresscoins); eigener UTXO-Index und alte Leser aus");
    let a = app.clone();
    std::thread::spawn(move || utxo::run(a)); // nur noch die anderen Ketten und index-progress.json
    run(app);
}

fn parse<'a>(raws: &'a [(u32, Vec<u8>, Vec<(Option<String>, u64)>)]) -> Result<Vec<PTx<'a>>, String> {
    raws.iter().map(|(pos, raw, ins)| Ok(PTx { pos: *pos, tx: utxo::parse_tx(raw)?, ins: ins.clone() })).collect()
}

/// Die eigenen Transaktionen aus der Zeit vor der Watch-Liste dem Knoten nennen (einmal; er sucht sie ab ACTIVATION)
fn watch_history(app: &App) {
    fn walk(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(m) => {
                for (k, x) in m {
                    if k == "txid" {
                        if let Some(s) = x.as_str().filter(|s| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit())) {
                            out.push(s.to_ascii_lowercase());
                        }
                    }
                    walk(x, out);
                }
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    let mut ids = Vec::new();
    for f in ["accounts.json", "admin.json", "sendreqs.json"] {
        if let Some(v) = std::fs::read_to_string(app.cfg.state.join(f)).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
            walk(&v, &mut ids);
        }
    }
    ids.sort();
    ids.dedup();
    if ids.is_empty() {
        return;
    }
    match rpc(&app.cfg, "watchtx", json!([ids, ACTIVATION])) {
        Ok(v) => {
            let found = v.as_object().map(|m| m.values().filter(|h| h.as_u64().unwrap_or(0) > 0).count()).unwrap_or(0);
            log(&format!("Durchlauf: {} eigene Transaktionen beim Knoten angemeldet, {found} in Bloecken", ids.len()));
        }
        Err(e) => log(&format!("Durchlauf: watchtx: {e}")),
    }
}

fn run(app: Arc<App>) {
    let marker = msgs::marker();
    let paths = (app.cfg.state.join("appindex.json"), app.cfg.state.join("arcm.json"), app.cfg.state.join("tags.json"));
    appindex::pass_init(&paths.0);
    msgs::pass_init(&app, &paths.1);
    watch_history(&app);
    let mut logged = false;
    loop {
        let step = (|| -> Result<bool, String> {
            let from = appindex::progress().0.min(msgs::pass_height(&app)).min(app.index.lock().unwrap().height as u32) + 1;
            let r = rpc(&app.cfg, "getdatatxs", json!([from, 500]))?;
            let tip = r["tip"].as_u64().unwrap_or(0) as u32;
            let info = rpc(&app.cfg, "getblockchaininfo", json!([])).ok();
            let headers = info.as_ref().and_then(|i| i["headers"].as_u64()).unwrap_or(tip as u64) as u32;
            app.utxo.lock().unwrap().set_progress(tip, headers.max(tip));
            let list = r["blocks"].as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                return Ok(false);
            }
            // erst alles roh einsammeln (die Transaktionen leihen sich die Bytes)
            let mut raws: Vec<Vec<(u32, Vec<u8>, Vec<(Option<String>, u64)>)>> = Vec::with_capacity(list.len());
            let mut heads = Vec::with_capacity(list.len());
            for b in &list {
                let hash_shown = b["hash"].as_str().unwrap_or("").to_string();
                heads.push((b["height"].as_u64().unwrap_or(0) as u32, internal(&hash_shown)?, hash_shown, internal(b["prev"].as_str().unwrap_or(""))?));
                let mut v = Vec::new();
                for t in b["txs"].as_array().into_iter().flatten() {
                    let raw = hex::decode(t["hex"].as_str().unwrap_or("")).map_err(|e| e.to_string())?;
                    let ins = t["ins"].as_array().into_iter().flatten()
                        .map(|i| (hex::decode(i[1].as_str().unwrap_or("")).ok().and_then(|s| script_address(&s)), i[0].as_u64().unwrap_or(0)))
                        .collect();
                    v.push((t["pos"].as_u64().unwrap_or(0) as u32, raw, ins));
                }
                raws.push(v);
            }
            let mut blocks = Vec::with_capacity(list.len());
            for ((h, hash, hash_shown, prev), r) in heads.into_iter().zip(&raws) {
                blocks.push(PBlock { h, hash, hash_shown, prev, txs: parse(r)? });
            }
            let mut again = appindex::pass_feed(&app, &blocks, &paths.0, &marker)?;
            again |= msgs::pass_feed(&app, &blocks, &paths.1, &marker)?;
            again |= names_feed(&app, &blocks, &paths.2)?;
            let last = blocks.last().map(|b| b.h).unwrap_or(0);
            Ok(again || last < tip)
        })();
        match step {
            Ok(true) => continue,
            Ok(false) => {
                if !logged {
                    let (h, n, _) = appindex::progress();
                    log(&format!("Durchlauf: bis Block {h} gelesen, {n} Inschriften, {} Apps, {} Namen", appindex::cards().len(), app.index.lock().unwrap().tags.len()));
                    logged = true;
                }
                std::thread::sleep(Duration::from_secs(3));
            }
            Err(e) => {
                log(&format!("Durchlauf: {e}"));
                std::thread::sleep(Duration::from_secs(10));
            }
        }
    }
}

/// @names (wie index_block): Claim/Uebergabe im OP_RETURN; Absender = Besitzer des ersten Inputs (aus dem Durchlauf)
fn names_feed(app: &App, blocks: &[PBlock], path: &PathBuf) -> Result<bool, String> {
    let mut ix = app.index.lock().unwrap();
    let mut changed = false;
    for b in blocks {
        if (b.h as u64) <= ix.height {
            continue;
        }
        if b.h as u64 != ix.height + 1 {
            return Err(format!("@names: Luecke vor Block {}", b.h));
        }
        if ix.height >= ACTIVATION && !ix.hash.is_empty() && utxo::shown(&b.prev) != ix.hash {
            log("Chain hat sich umgebaut: Namens-Index neu");
            *ix = Index { height: ACTIVATION - 1, ..Default::default() };
            return Ok(true);
        }
        for t in &b.txs {
            let mut found = None;
            for (_, s) in &t.tx.outs {
                if let Some(d) = op_return_data(s) {
                    if d.starts_with(MARKER) {
                        found = parse_tag_data(&d);
                        break;
                    }
                }
            }
            let Some((kind, tag)) = found else { continue };
            let Some(sender) = t.ins.first().and_then(|i| i.0.clone()) else { continue };
            let addrs: Vec<String> = t.tx.outs.iter().filter_map(|(_, s)| script_address(s)).collect();
            let reference = match addrs.len() {
                0 => None,
                1 => Some(addrs[0].clone()),
                _ => {
                    let mut r = None;
                    let mut change_removed = false;
                    for a in &addrs {
                        if *a == sender && !change_removed {
                            change_removed = true;
                            continue;
                        }
                        r = Some(a.clone());
                    }
                    r
                }
            };
            let txid = utxo::shown(&t.tx.txid);
            ix.apply(kind, &tag, &sender, reference.as_deref(), &txid, b.h as u64);
            log(&format!("Block {}: @{tag} {} {sender}", b.h, if kind == KIND_CLAIM { "beansprucht von" } else { "uebergeben von" }));
            changed = true;
        }
        ix.height = b.h as u64;
        ix.hash = b.hash_shown.clone();
        if ix.height % 2000 == 0 {
            ix.save(path);
        }
    }
    if changed || blocks.last().is_some_and(|b| b.h as u64 == ix.height) {
        ix.save(path);
    }
    drop(ix);
    if changed {
        app.write_about();
    }
    Ok(false)
}
