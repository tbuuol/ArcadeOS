//! Apps dieser Arcade: welche die Nutzer sehen und starten koennen. Standard: ALLE aus - ausser unserer eigenen
//! App LiteWorldsQuest (nicht eingeschrieben, laeuft auf dieser Box), die als Sonderfall an ist. Der Betreiber
//! schaltet in der Admin-Oberflaeche um (signiert mit seinem Konto; <state>/apps.json).
//!
//! Eingeschriebene Apps (App-Karten auf der Chain: Pepecoin Testnet appindex.rs, alle anderen Chains appnets.rs)
//! sind jede zuerst aus; ihr Schalter haengt an Chain, Ersteller und Name (Pepecoin Testnet app:<Ersteller>:<name>,
//! sonst app:<Chain>:<Ersteller>:<name>), so gilt er auch fuer neue Versionen derselben App.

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

pub const BUILTIN: &[BuiltIn] = &[BuiltIn {
    id: "lwq",
    image: "/lwq-cover.svg",
    name: "LiteWorldsQuest",
    url: "/lwq-beta/client/",
    about: "The role-playing game of this arcade (runs here on the box, not inscribed).",
    default_on: true,
}];

fn path(app: &App) -> std::path::PathBuf {
    app.cfg.state.join("apps.json")
}

fn settings(app: &App) -> Value {
    std::fs::read_to_string(path(app)).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(json!({}))
}

fn is_on(v: &Value, id: &str, default_on: bool) -> bool {
    v["apps"][id].as_bool().unwrap_or(default_on)
}

/// Woher der App-Store liest: auf Kotia als Heimat Kotia, dann ARCADE (Plan Schritt 6; Pepecoin Testnet und die
/// anderen geliehenen Chains nicht mehr). Sonst wie bisher: Pepecoin Testnet und alle Chains von appnets.rs.
fn sources() -> Option<[&'static str; 2]> {
    crate::home::is_kot().then_some(["kot", crate::arc::NET])
}

/// Alle eingeschriebenen Apps aller Chains: (Chain, Karte, Schalter). Pepecoin Testnet behaelt app:<Ersteller>:<name>
/// (die gespeicherten Schalter gelten weiter), jede andere Chain app:<Chain>:<Ersteller>:<name> (appnets.rs)
fn inscribed() -> Vec<(&'static str, crate::appindex::Card, String)> {
    let mut v: Vec<(&'static str, crate::appindex::Card, String)> = Vec::new();
    if sources().is_none() {
        v.extend(crate::appindex::cards().into_iter().map(|c| {
            let id = crate::appindex::app_key(&c.creator, c.game["name"].as_str().unwrap_or(""));
            ("test", c, id)
        }));
    }
    let mut other = crate::appnets::cards();
    if let Some(order) = sources() {
        other.retain(|(net, _)| order.contains(net));
        other.sort_by_key(|(net, _)| order.iter().position(|n| n == net));
    }
    for (net, c) in other {
        let id = crate::appindex::app_key(&c.creator, c.game["name"].as_str().unwrap_or("")).replacen("app:", &format!("app:{net}:"), 1);
        v.push((net, c, id));
    }
    v
}

/// Eine Inschrift auf irgendeiner Chain: (Inhaltstyp, Ersteller)
fn insc_any(txid: &str) -> Option<(String, String)> {
    crate::appindex::inscription(txid).map(|i| (i.ctype, i.creator)).or_else(|| crate::appnets::inscription(txid).map(|(_, i)| (i.ctype, i.creator)))
}

fn chain_name(net: &str) -> &'static str {
    if net == "test" { "Pepecoin Testnet" } else { crate::appnets::name_of(net) }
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
        // @name: Pepecoin Testnet wie bisher; mit Kotia als Heimat ueber names.rs (Kotia, dann ARCADE, je Schluessel)
        let tag = if net == "test" || sources().is_some() { names.get(&crate::home::norm(&c.creator)).cloned() } else { None };
        list.push(json!({"id": id, "name": g["name"], "about": g["description"], "version": g["version"], "genre": g["genre"],
            "creator": c.creator, "tag": tag, "txid": c.txid, "height": c.h, "chain": net, "chain_name": chain_name(net),
            "wallet": g["wallet"], "media": g["media"], "multiplayer": g["multiplayer"], "builtin": false, "on": is_on(&v, &id, false)}));
    }
    let mut chains: Vec<Value> = crate::appnets::status();
    let (h, n) = match sources() {
        Some(order) => {
            chains.retain(|c| c["chain"].as_str().is_some_and(|x| order.contains(&x)));
            chains.sort_by_key(|c| order.iter().position(|n| c["chain"].as_str() == Some(*n)));
            let first = chains.first().cloned().unwrap_or(Value::Null);
            (first["height"].as_u64().unwrap_or(0) as u32, first["inscriptions"].as_u64().unwrap_or(0))
        }
        None => {
            let (h, n, _) = crate::appindex::progress();
            chains.insert(0, json!({"chain": "test", "name": "Pepecoin Testnet", "source": if crate::chain::borrowed().is_some() { "borrowed" } else { "own" },
                "height": h, "inscriptions": n, "apps": crate::appindex::cards().len(), "error": ""}));
            (h, n)
        }
    };
    json!({"apps": list, "index": {"height": h, "inscriptions": n}, "chains": chains})
}

/// Bilder einer App-Karte ("cover", "icon": Inschrift-IDs im JSON der Karte, wie die Arcades sie schreiben), als Weg
/// fuer die Seite (/content/<id>); nur Bilder, die als Inschrift im Index sind und ein Bild-Typ haben. Aus dem rohen JSON
/// der Karten-Inschrift gelesen, damit schon gespeicherte Karten (ohne "icon") sie auch haben.
fn card_images(txid: &str) -> (Option<String>, Option<String>) {
    let Some(json) = crate::appindex::inscription(txid).map(|i| i.json).or_else(|| crate::appnets::inscription(txid).map(|(_, i)| i.json)) else { return (None, None) };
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
    let mut list: Vec<Value> = BUILTIN.iter().filter(|b| is_on(&v, b.id, b.default_on)).map(|b| json!({"id": b.id, "name": b.name, "url": b.url, "about": b.about, "cover": b.image, "icon": b.image})).collect();
    // eingeschriebene, die der Betreiber eingeschaltet hat: Karte und die Seite, die Spielen oeffnet (play, sonst die Karte)
    let names = crate::names::all_by_addr(app);
    for (net, c, id) in inscribed() {
        let g = &c.game;
        if !is_on(&v, &id, false) {
            continue;
        }
        let page = g["play"].as_str().filter(|p| insc_any(p).is_some_and(|i| i.1 == c.creator)).unwrap_or(&c.txid).to_string();
        let (cover, icon) = card_images(&c.txid);
        let by = if net == "test" || sources().is_some() { names.get(&crate::home::norm(&c.creator)).cloned() } else { None };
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
