//! Pepecoin-Testnet: chaind fuehrt alles, was die Chain betrifft (stage.rs, index.rs, arcade.rs in chaind): die
//! Coins, die Guthaben je Adresse, Inschriften, App-Karten, Tausch, @names, Nachrichten (arcm) und die Liste der
//! eigenen Transaktionen. Diese Box fragt nur noch: Guthaben mit getaddresscoins (utxo.rs), Inhalte mit
//! getinscriptioncontent (content.rs), und die drei Zustaende der Arcade-Regeln mit arcadestate, sobald sich ihre
//! Fassung bei chaind geaendert hat (hier). Kein eigener Index, keine eigenen Dateien dafuer, kein getrawtransaction
//! fuer alte Transaktionen.
//!
//! Ohne einen solchen Knoten (arcadeinfo unbekannt) laufen die alten Leser wie bisher (Rueckweg: alter Knoten).

use super::*;
use std::sync::OnceLock;

static ON: OnceLock<bool> = OnceLock::new();

/// Fragt die Box chaind? (erst nach der Entscheidung beim Start; vorher: nein)
pub fn on() -> bool {
    ON.get().copied().unwrap_or(false)
}

/// Kennt der Knoten arcadeinfo? Wartet, bis er antwortet (beim Booten startet er nach uns).
fn decide(app: &App) -> bool {
    loop {
        match rpc(&app.cfg, "arcadeinfo", json!([])) {
            Ok(v) => return !v.is_null(),
            Err(e) if e.to_ascii_lowercase().contains("method") || e.contains("-32601") => return false,
            Err(_) => std::thread::sleep(Duration::from_secs(5)),
        }
    }
}

/// Die Leser starten: chaind fragen, oder (alter Knoten) die vier alten Leser
pub fn start(app: Arc<App>) {
    let on = decide(&app);
    let _ = ON.set(on);
    if !on {
        log("Pepecoin-Testnet: Knoten ohne Arcade-Index, die bisherigen Leser laufen");
        let a = app.clone();
        std::thread::spawn(move || indexer(a));
        let a = app.clone();
        std::thread::spawn(move || msgs::run(a));
        let a = app.clone();
        std::thread::spawn(move || appindex::run(a));
        utxo::run(app);
        return;
    }
    log("Pepecoin-Testnet: chaind fuehrt Guthaben, Inschriften, @names und Nachrichten; diese Box fragt nur");
    let a = app.clone();
    std::thread::spawn(move || utxo::run(a)); // nur noch die anderen Ketten und index-progress.json
    run(app);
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
            log(&format!("chaind: {} eigene Transaktionen angemeldet, {found} in Bloecken", ids.len()));
        }
        Err(e) => log(&format!("chaind: watchtx: {e}")),
    }
}

fn run(app: Arc<App>) {
    let mut have: [Option<u64>; 3] = [None; 3];
    let mut watched = false;
    let mut logged = false;
    loop {
        let step = (|| -> Result<bool, String> {
            let si = rpc(&app.cfg, "getstageinfo", json!([]))?;
            let written = si["written"].as_u64().unwrap_or(0) as u32;
            let headers = si["headers"].as_u64().unwrap_or(0).max(si["network_height"].as_u64().unwrap_or(0)) as u32;
            let live = si["stage"].as_str() == Some("live");
            // bereit (Guthaben zeigen) erst, wenn chaind alles gelesen hat
            app.utxo.lock().unwrap().set_progress(if live { written } else { written.min(headers.saturating_sub(1)) }, headers.max(written));
            if live && !watched {
                watch_history(&app);
                watched = true;
            }
            let mut changed = false;
            for (i, kind) in ["apps", "msgs", "names"].iter().enumerate() {
                let r = rpc(&app.cfg, "arcadestate", json!([kind, have[i]]))?;
                let Some(s) = r.get("state") else { continue };
                match i {
                    0 => appindex::replace(arcrules::apps::Idx::from_value(s).0),
                    1 => *app.msgs.lock().unwrap() = arcrules::msgs::Msgs::from_value(s),
                    _ => {
                        *app.index.lock().unwrap() = Index::from_value(s);
                        app.write_about();
                    }
                }
                have[i] = r["version"].as_u64();
                changed = true;
            }
            Ok(changed)
        })();
        match step {
            Ok(changed) => {
                if changed && !logged {
                    let (h, n, _) = appindex::progress();
                    log(&format!("chaind: Arcade-Index bis Block {h}, {n} Inschriften, {} Apps, {} Namen", appindex::cards().len(), app.index.lock().unwrap().tags.len()));
                    logged = true;
                }
            }
            Err(e) => log(&format!("chaind: {e}")),
        }
        std::thread::sleep(Duration::from_secs(3));
    }
}
