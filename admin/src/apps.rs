//! Apps dieser Arcade: welche die Nutzer sehen und starten koennen. Standard: ALLE aus - ausser unserer eigenen
//! App LiteWorldsQuest (nicht eingeschrieben, laeuft auf dieser Box), die als Sonderfall an ist. Der Betreiber
//! schaltet in der Admin-Oberflaeche um (signiert mit seinem Konto; <state>/apps.json).
//!
//! Eingeschriebene Apps (App-Karten auf ARCADE, der Heimat, und auf Kotia; appnets.rs) sind jede zuerst aus; ihr
//! Schalter haengt an Chain, Ersteller und Name (app:<Chain>:<Ersteller>:<name>), so gilt er auch fuer neue Versionen
//! derselben App.

use serde_json::{json, Map, Value};

use crate::App;

pub struct BuiltIn {
    pub id: &'static str,
    pub name: &'static str,
    pub url: &'static str,
    pub about: &'static str,
    /// Bild fuer die App-Karte (Weg auf der Seite)
    pub image: &'static str,
    /// an, solange der Betreiber nichts anderes sagt
    pub default_on: bool,
}

pub const BUILTIN: &[BuiltIn] = &[
    BuiltIn {
        id: "lwq",
        image: "/lwq-cover.svg",
        name: "LiteWorldsQuest",
        url: "/lwq-beta/client/",
        about: "The role-playing game of this arcade (runs here on the box, not inscribed).",
        default_on: true,
    },
    // nur ein Schalter, keine App-Karte (url leer): swaps.rs enabled()
    BuiltIn {
        id: "swaps",
        image: "",
        name: "Atomic Swaps",
        url: "",
        about: "HTLC swaps between tARC, tLTC, tBTC, Kotia (own nodes) and Pepecoin (borrowed). KOT and PEP are real coins. The box never holds keys or coins.",
        default_on: true,
    },
];

/// Ist dieser eingebaute Schalter an? (ohne App, z. B. "swaps")
pub fn builtin_on(id: &str) -> bool {
    let v: Value = std::fs::read_to_string(crate::appnets::state_path("apps.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(json!({}));
    BUILTIN.iter().find(|b| b.id == id).is_some_and(|b| is_on(&v, id, b.default_on))
}

fn path(app: &App) -> std::path::PathBuf {
    app.cfg.state.join("apps.json")
}

fn settings(app: &App) -> Value {
    std::fs::read_to_string(path(app)).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(json!({}))
}

fn is_on(v: &Value, id: &str, default_on: bool) -> bool {
    v["apps"][id].as_bool().unwrap_or(default_on)
}

/// Woher der App-Store liest (Plan arcade-heimat Schritt 3): ARCADE, die Heimat, dann Kotia als normale App-Quelle
const SOURCES: [&str; 2] = [crate::arc::NET, "kot"];

/// Alle eingeschriebenen Apps dieser Chains: (Chain, Karte, Schalter app:<Chain>:<Ersteller>:<name>, appnets.rs)
fn inscribed() -> Vec<(&'static str, crate::insc::Card, String)> {
    let mut other = crate::appnets::cards();
    other.retain(|(net, _)| SOURCES.contains(net));
    other.sort_by_key(|(net, _)| SOURCES.iter().position(|n| n == net));
    other.into_iter().map(|(net, c)| {
        let id = crate::insc::app_key(&c.creator, c.game["name"].as_str().unwrap_or("")).replacen("app:", &format!("app:{net}:"), 1);
        (net, c, id)
    }).collect()
}

/// Eine Inschrift auf irgendeiner Chain: (Inhaltstyp, Ersteller)
fn insc_any(txid: &str) -> Option<(String, String)> {
    crate::appnets::inscription(txid).map(|(_, i)| (i.ctype, i.creator))
}

fn chain_name(net: &str) -> &'static str {
    crate::appnets::name_of(net)
}

/// Alle Schalter, die es gibt: eigene Apps und je eingeschriebene App (Chain+Ersteller+Name) eine
fn known_ids() -> Vec<String> {
    let mut v: Vec<String> = BUILTIN.iter().map(|b| b.id.to_string()).collect();
    v.extend(inscribed().into_iter().map(|(_, _, id)| id));
    v
}

/// Fuer die Admin-Oberflaeche: alle Apps mit Schalter
pub fn status(app: &App) -> Value {
    let v = settings(app);
    let mut list: Vec<Value> = BUILTIN
        .iter()
        .map(|b| json!({"id": b.id, "name": b.name, "url": b.url, "about": b.about, "builtin": true, "on": is_on(&v, b.id, b.default_on)}))
        .collect();
    let names = crate::names::all_by_addr(app);
    for (net, c, id) in inscribed() {
        let g = &c.game;
        // @name des Erstellers (names.rs, ARCADE; je Schluessel)
        let tag = names.get(&crate::home::norm(&c.creator)).cloned();
        list.push(json!({"id": id, "name": g["name"], "about": g["description"], "version": g["version"], "genre": g["genre"],
            "creator": c.creator, "tag": tag, "txid": c.txid, "height": c.h, "chain": net, "chain_name": chain_name(net),
            "wallet": g["wallet"], "media": g["media"], "multiplayer": g["multiplayer"], "builtin": false, "on": is_on(&v, &id, false)}));
    }
    let mut chains: Vec<Value> = crate::appnets::status();
    chains.retain(|c| c["chain"].as_str().is_some_and(|x| SOURCES.contains(&x)));
    chains.sort_by_key(|c| SOURCES.iter().position(|n| c["chain"].as_str() == Some(*n)));
    let first = chains.first().cloned().unwrap_or(Value::Null);
    let (h, n) = (first["height"].as_u64().unwrap_or(0) as u32, first["inscriptions"].as_u64().unwrap_or(0));
    json!({"apps": list, "index": {"height": h, "inscriptions": n}, "chains": chains})
}

/// Bilder einer App-Karte ("cover", "icon": Inschrift-IDs im JSON der Karte, wie die Arcades sie schreiben), als Weg
/// fuer die Seite (/content/<id>); nur Bilder, die als Inschrift im Index sind und ein Bild-Typ haben. Aus dem rohen JSON
/// der Karten-Inschrift gelesen, damit schon gespeicherte Karten (ohne "icon") sie auch haben.
fn card_images(txid: &str) -> (Option<String>, Option<String>) {
    let Some(json) = crate::appnets::inscription(txid).map(|(_, i)| i.json) else { return (None, None) };
    let Ok(said) = serde_json::from_str::<Value>(&json) else { return (None, None) };
    let Some(g) = ["app", "game"].iter().find_map(|k| said.get(*k).filter(|x| x.is_object())) else { return (None, None) };
    let pick = |k: &str| -> Option<String> {
        let id = g[k].as_str()?.to_ascii_lowercase();
        if id.len() != 64 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let (ctype, _) = insc_any(&id)?;
        ctype.to_ascii_lowercase().starts_with("image/").then(|| format!("/content/{id}"))
    };
    (pick("cover"), pick("icon"))
}

/// Fuer die Nutzer-Seite und das App-Fenster: nur die eingeschalteten
pub fn public_list(app: &App) -> Value {
    let v = settings(app);
    let mut list: Vec<Value> = BUILTIN.iter().filter(|b| !b.url.is_empty() && is_on(&v, b.id, b.default_on)).map(|b| json!({"id": b.id, "name": b.name, "url": b.url, "about": b.about, "cover": b.image, "icon": b.image})).collect();
    // eingeschriebene, die der Betreiber eingeschaltet hat: Karte und die Seite, die Spielen oeffnet (play, sonst die Karte)
    let names = crate::names::all_by_addr(app);
    for (net, c, id) in inscribed() {
        let g = &c.game;
        if !is_on(&v, &id, false) {
            continue;
        }
        let page = g["play"].as_str().filter(|p| insc_any(p).is_some_and(|i| i.1 == c.creator)).unwrap_or(&c.txid).to_string();
        let (cover, icon) = card_images(&c.txid);
        let by = names.get(&crate::home::norm(&c.creator)).cloned();
        list.push(json!({"id": id, "name": g["name"], "about": g["description"], "card": c.txid, "page": page, "url": format!("/app/?id={}", c.txid),
            "by": by, "chain": net, "wallet": g["wallet"], "media": g["media"], "version": g["version"], "cover": cover, "icon": icon}));
    }
    json!({"apps": list})
}

/// Was der Betreiber signiert: "arcadeos-apps\n<Knoten>\n<Zufallszahl>\napps <id>=1|0 ..." ueber die gesendeten
/// Schalter, nach id sortiert (so baut die Seite sie auch)
pub fn message(node: &str, nonce: &str, apps: &Map<String, Value>) -> String {
    let parts: Vec<String> = apps.iter().map(|(k, v)| format!("{k}={}", if v.as_bool() == Some(true) { 1 } else { 0 })).collect();
    format!("arcadeos-apps\n{node}\n{nonce}\napps {}", parts.join(" "))
}

pub fn save(app: &App, apps: &Map<String, Value>) -> Result<(), String> {
    let known = known_ids();
    if let Some(k) = apps.keys().find(|k| !known.contains(k)) {
        return Err(format!("unbekannte App {k}"));
    }
    let mut v = settings(app);
    if !v["apps"].is_object() {
        v = json!({"apps": {}});
    }
    for (k, on) in apps {
        v["apps"][k] = json!(on.as_bool() == Some(true));
    }
    let p = path(app);
    let tmp = p.with_extension("new");
    std::fs::write(&tmp, serde_json::to_string_pretty(&v).unwrap()).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &p).map_err(|e| e.to_string())
}
