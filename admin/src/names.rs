//! @names ueber die Chains. Entscheidung 2026-12-08 (Plan names-nur-arcade): bei der Heimat Kotia leben @names NUR auf
//! ARCADE - Claim und Uebergabe sind ARCADE-Transaktionen im v1-Format (main.rs build_claim -> arcpay.rs), gelesen
//! aus dem eigenen Ledger (arcgit.rs). Name-Eintraege auf Kotia zaehlen nicht. Ein Schluessel = eine Person: Adressen
//! werden ueber den hash160 verglichen (home.rs), der Besitzer erscheint in der Form der Heimat.
//!
//! * Heimat Pepecoin Testnet (Rueckweg): der bisherige Index in main.rs (app.index) zuerst, dann ARCADE; ein Name,
//!   den auf ARCADE ein ANDERER Schluessel haelt, kann dort nicht geclaimt werden (E1).

use serde_json::{json, Value};

use crate::App;


/// Ist der Namens-Index auf dem Stand der Kette? (Kotia: der ARCADE-Ledger)
pub fn ready(app: &App) -> bool {
    if crate::home::is_kot() {
        return crate::arcgit::caught_up();
    }
    crate::chain_tip(app).map(|t| app.index.lock().unwrap().height + 1 >= t).unwrap_or(false)
}

/// Hoehe des Namens-Index (Kotia: Block des ARCADE-Ledgers)
pub fn height(app: &App) -> u64 {
    if crate::home::is_kot() {
        return crate::arcgit::height().unwrap_or(0) as u64;
    }
    app.index.lock().unwrap().height
}

fn home_tag_of(app: &App, home_addr: &str) -> Option<String> {
    if crate::home::is_kot() {
        return None;
    }
    app.index.lock().unwrap().by_addr.get(home_addr).cloned()
}

fn home_holder(app: &App, tag: &str) -> Option<(String, String, u64)> {
    if crate::home::is_kot() {
        return None;
    }
    app.index.lock().unwrap().tags.get(tag).cloned()
}

/// Der @name des Schluessels hinter `addr` (Adresse irgendeiner bekannten Chain): Heimat, dann ARCADE
pub fn tag_of(app: &App, addr: &str) -> Option<String> {
    let h = crate::home::key_hash(addr)?;
    home_tag_of(app, &crate::home::address(&h)).or_else(|| crate::arcgit::tag_of_address(&crate::b58check(crate::arc::params().p2pkh_version, &h)))
}

/// Wo ein Name gehalten wird
#[derive(Clone, Debug, PartialEq)]
pub struct Holder {
    /// die Adresse des Schluessels in der Form der Heimat
    pub address: String,
    /// "home" (die Heimat-Chain) oder "arcade"
    pub chain: &'static str,
    pub txid: String,
    pub height: u64,
}

/// Wer den Namen haelt: Heimat, dann ARCADE
pub fn holder(app: &App, tag: &str) -> Option<Holder> {
    if let Some((a, tx, h)) = home_holder(app, tag) {
        return Some(Holder { address: crate::home::norm(&a), chain: "home", txid: tx, height: h });
    }
    let (a, h) = crate::arcgit::tag_holder(tag)?;
    Some(Holder { address: crate::home::norm(&a), chain: "arcade", txid: String::new(), height: h as u64 })
}

/// Haelt der Schluessel von `addr` den Namen (auf irgendeiner der Chains)?
pub fn holds(app: &App, tag: &str, addr: &str) -> bool {
    let Some(me) = crate::home::key_hash(addr) else { return false };
    home_holder(app, tag).is_some_and(|(a, _, _)| crate::home::key_hash(&a) == Some(me))
        || crate::arcgit::tag_holder(tag).is_some_and(|(a, _)| crate::home::key_hash(&a) == Some(me))
}

/// Alle bekannten Namen als Adresse (Heimat-Form) -> Name: Heimat gewinnt vor ARCADE
pub fn all_by_addr(app: &App) -> std::collections::HashMap<String, String> {
    let mut m: std::collections::HashMap<String, String> = crate::arcgit::all_tags().into_iter().map(|(t, a)| (crate::home::norm(&a), t)).collect();
    if !crate::home::is_kot() {
        let home: Vec<(String, String)> = app.index.lock().unwrap().by_addr.iter().map(|(a, t)| (a.clone(), t.clone())).collect();
        m.extend(home);
    }
    m
}

/// Kann `addr` den Namen claimen? Kotia: auf ARCADE frei. Pepecoin Testnet: frei auf der Heimat UND, nach E1, auf
/// ARCADE frei oder schon derselbe Schluessel. Err: warum nicht (fuer die Seite)
pub fn claim_check(app: &App, tag: &str, addr: &str) -> Result<(), String> {
    if crate::home::is_kot() {
        return match crate::arcgit::tag_holder(tag) {
            Some((a, _)) if crate::home::key_hash(&a) == crate::home::key_hash(addr) => Err("already yours".into()),
            Some(_) => Err("taken".into()),
            None => Ok(()),
        };
    }
    if let Some((a, _, _)) = home_holder(app, tag) {
        let mine = crate::home::key_hash(&a) == crate::home::key_hash(addr);
        return Err(if mine { "already yours".into() } else { "taken".into() });
    }
    if let Some((a, _)) = crate::arcgit::tag_holder(tag) {
        if crate::home::key_hash(&a) != crate::home::key_hash(addr) {
            return Err("taken on the ARCADE chain by someone else".into());
        }
    }
    Ok(())
}

/// Stand fuer die Seiten (Admin-Status)
pub fn status(app: &App) -> Value {
    if crate::home::is_kot() {
        return json!({"chain": crate::arc::NET, "height": crate::arcgit::height(), "names": crate::arcgit::all_tags().len(), "ready": crate::arcgit::caught_up()});
    }
    let ix = app.index.lock().unwrap();
    json!({"chain": "test", "height": ix.height, "names": ix.tags.len()})
}
