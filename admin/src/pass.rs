//! Pepecoin-Testnet: chaind fuehrt alles, was die Chain betrifft (stage.rs, index.rs, arcade.rs in chaind): die
//! Coins, die Guthaben je Adresse, Inschriften, App-Karten, Tausch, @names, Nachrichten (arcm) und die Liste der
//! eigenen Transaktionen. Diese Box fragt nur noch: Guthaben mit getaddresscoins (utxo.rs), Inhalte mit
//! getinscriptioncontent (content.rs), und die drei Zustaende der Arcade-Regeln mit arcadestate, sobald sich ihre
//! Fassung bei chaind geaendert hat (hier). Kein eigener Index, keine eigenen Dateien dafuer, kein getrawtransaction
//! fuer alte Transaktionen.
//!
//! Ohne einen solchen Knoten (arcadeinfo unbekannt) laufen die alten Leser wie bisher (Rueckweg: alter Knoten).

use super::*;

/// Pepecoin-Testnet fragt immer chaind (kein eigener Index, kein Rueckweg auf alte Leser)
pub fn on() -> bool {
    true
}

/// Die Fragen an chaind starten: Fortschritt fuer die Guthaben und den Monitor, eigene Transaktionen anmelden
pub fn start(app: Arc<App>) {
    log("Pepecoin-Testnet: chaind fuehrt Guthaben, Inschriften, @names und Nachrichten; diese Box fragt nur");
    let a = app.clone();
    std::thread::spawn(move || utxo::run(a)); // die anderen Ketten und index-progress.json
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
    let mut watched = false;
    let mut about = std::time::Instant::now() - Duration::from_secs(60);
    loop {
        let step = (|| -> Result<(), String> {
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
            if about.elapsed() > Duration::from_secs(30) {
                app.write_about();
                about = std::time::Instant::now();
            }
            Ok(())
        })();
        if let Err(e) = step {
            log(&format!("chaind: {e}"));
        }
        std::thread::sleep(Duration::from_secs(3));
    }
}
