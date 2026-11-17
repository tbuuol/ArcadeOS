//! Pepecoin-Testnet: chaind fuehrt alles, was die Chain betrifft (Coins, Guthaben je Adresse, Inschriften, App-Karten,
//! Tausch, @names, Nachrichten, eigene Transaktionen; chaind arcade.rs). Diese Box haelt davon nichts selbst: jede
//! Antwort fragt chaind (hier), ohne Kopie, ohne eigene Dateien.

use super::*;
use crate::appindex::{Card, Insc};

fn ask(app: &App, m: &str, p: Value) -> Option<Value> {
    rpc(&app.cfg, m, p).ok()
}

/// Der @name einer Adresse
pub fn tag_of(app: &App, addr: &str) -> Option<String> {
    ask(app, "gettagof", json!([addr]))?.as_str().map(String::from)
}

/// Wer einen @name haelt: (Adresse, txid, Hoehe)
pub fn holder(app: &App, tag: &str) -> Option<(String, String, u64)> {
    let v = ask(app, "gettag", json!([tag]))?;
    Some((v["address"].as_str()?.to_string(), v["txid"].as_str().unwrap_or("").to_string(), v["height"].as_u64().unwrap_or(0)))
}

/// Alle @names: Adresse -> Name
pub fn tags_by_addr(app: &App) -> HashMap<String, String> {
    let mut m = HashMap::new();
    if let Some(Value::Object(o)) = ask(app, "listtags", json!([])) {
        for (t, e) in o {
            if let Some(a) = e[0].as_str() {
                m.insert(a.to_string(), t);
            }
        }
    }
    m
}

/// Bis wohin chaind die Arcade gelesen hat (geschriebener Block)
pub fn height(app: &App) -> u64 {
    ask(app, "arcadeinfo", json!([])).and_then(|v| v["height"].as_u64()).unwrap_or(0)
}

pub fn info(app: &App) -> Value {
    ask(app, "arcadeinfo", json!([])).unwrap_or(Value::Null)
}

/// Der angekuendigte Schluessel einer Adresse: (pubkey, Hoehe, txid, Name, selbst)
pub fn msg_key(app: &App, addr: &str) -> Option<(String, u32, String, String, bool)> {
    let v = ask(app, "getmsgkey", json!([addr]))?;
    Some((v["pubkey"].as_str()?.to_string(), v["height"].as_u64()? as u32, v["txid"].as_str().unwrap_or("").into(), v["name"].as_str().unwrap_or("").into(), v["own"].as_bool().unwrap_or(false)))
}

/// Alle Schluessel: Adresse -> (pubkey, Hoehe, txid, Name, selbst)
pub fn msg_keys(app: &App) -> Vec<(String, (String, u32, String, String, bool))> {
    let mut out = Vec::new();
    if let Some(Value::Object(o)) = ask(app, "listmsgkeys", json!([])) {
        for (a, k) in o {
            out.push((a, (k["pubkey"].as_str().unwrap_or("").into(), k["height"].as_u64().unwrap_or(0) as u32, k["txid"].as_str().unwrap_or("").into(),
                k["name"].as_str().unwrap_or("").into(), k["own"].as_bool().unwrap_or(false))));
        }
    }
    out
}

/// Nachrichten in Reihenfolge der Chain ab Platz `from` (kind: Byte 5 der Nutzlast, 0 = alle): (Gesamtzahl, Eintraege)
pub fn msgs(app: &App, from: usize, count: usize, kind: u8) -> (usize, Vec<Value>) {
    match ask(app, "listmsgs", json!([from, count, kind])) {
        Some(v) => (v["total"].as_u64().unwrap_or(0) as usize, v["items"].as_array().cloned().unwrap_or_default()),
        None => (0, Vec::new()),
    }
}

pub fn insc_from(v: &Value) -> Option<(String, Insc)> {
    let t = v["txid"].as_str()?.to_string();
    let sha: [u8; 32] = hex::decode(v["sha"].as_str()?).ok()?.try_into().ok()?;
    let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
    let u = |k: &str| v[k].as_u64().unwrap_or(0);
    Some((t, Insc {
        ctype: s("ctype"), total: u("total") as u32, sha, creator: s("creator"), h: u("h") as u32,
        pieces: v["pieces"].as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect(),
        piece_h: v["piece_h"].as_array().into_iter().flatten().filter_map(|x| x.as_u64().map(|h| h as u32)).collect(),
        number: u("number"), owner: s("owner"), json: s("json"), pos: u("pos") as u32,
    }))
}

pub fn inscription(app: &App, txid: &str) -> Option<Insc> {
    insc_from(&ask(app, "getinscription", json!([txid]))?).map(|x| x.1)
}

pub fn by_number(app: &App, n: u64) -> Option<(String, Insc)> {
    insc_from(&ask(app, "getinscriptionbynumber", json!([n]))?)
}

/// Inschriften, neueste zuerst, mit Filtern; (Anzahl, Zeilen)
pub fn query(app: &App, owner: Option<&str>, creator: Option<&str>, after: i64, offset: usize, limit: usize, count_only: bool) -> (usize, Vec<(String, Insc)>) {
    let f = json!({"owner": owner, "creator": creator, "after": after, "offset": offset, "limit": limit, "count_only": count_only});
    match ask(app, "queryinscriptions", json!([f])) {
        Some(v) => (v["count"].as_u64().unwrap_or(0) as usize, v["rows"].as_array().into_iter().flatten().filter_map(insc_from).collect()),
        None => (0, Vec::new()),
    }
}

/// Die App-Karten (je Ersteller und Name die neueste)
pub fn cards(app: &App) -> Vec<Card> {
    ask(app, "listcards", json!([])).and_then(|v| v.as_array().cloned()).unwrap_or_default().iter()
        .map(|c| Card { txid: c["txid"].as_str().unwrap_or("").into(), creator: c["creator"].as_str().unwrap_or("").into(),
            h: c["h"].as_u64().unwrap_or(0) as u32, pos: c["pos"].as_u64().unwrap_or(0) as u32, game: c["game"].clone() })
        .collect()
}

static APP: std::sync::OnceLock<Arc<App>> = std::sync::OnceLock::new();

/// Beim Start einmal: die Box, deren chaind gefragt wird
pub fn set_app(a: Arc<App>) {
    let _ = APP.set(a);
}

pub fn app() -> &'static App {
    APP.get().expect("cx::set_app at start")
}

/// Die Tausch-Vorschau von chaind (arcadesimulate): (Inschrift, Besitzer danach) fuer die Inschriften, die die
/// Transaktion nennt; Eingaenge und Besitzer kennt chaind selbst
pub fn simulate(app: &App, raw: &[u8]) -> Option<Vec<(String, String)>> {
    let v = ask(app, "arcadesimulate", json!([hex::encode(raw)]))?;
    Some(v["inscriptions"].as_object()?.iter().filter_map(|(t, x)| Some((t.clone(), x["after"].as_str()?.to_string()))).collect())
}
