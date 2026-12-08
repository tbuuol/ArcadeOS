//! @names leben auf ARCADE, der Heimat (Plan arcade-heimat): Claim und Uebergabe sind ARCADE-Transaktionen im
//! v1-Format (main.rs build_claim -> arcpay.rs), gelesen aus dem eigenen Ledger (arcgit.rs). Ein Schluessel = eine
//! Person: Adressen werden ueber den hash160 verglichen (home.rs), der Besitzer erscheint in ARCADE-Form.

use serde_json::{json, Value};

use crate::App;

/// Ist der Namens-Index (der ARCADE-Ledger) auf dem Stand der Kette?
pub fn ready(_app: &App) -> bool {
    crate::arcgit::caught_up()
}

/// Hoehe des Namens-Index (Block des ARCADE-Ledgers)
pub fn height(_app: &App) -> u64 {
    crate::arcgit::height().unwrap_or(0) as u64
}

/// Der @name des Schluessels hinter `addr` (Adresse irgendeiner bekannten Chain)
pub fn tag_of(_app: &App, addr: &str) -> Option<String> {
    crate::arcgit::tag_of_address(&crate::home::arc_address(addr)?)
}

/// Wo ein Name gehalten wird
#[derive(Clone, Debug, PartialEq)]
pub struct Holder {
    /// die ARCADE-Adresse des Schluessels
    pub address: String,
    pub height: u64,
}

/// Wer den Namen haelt
pub fn holder(_app: &App, tag: &str) -> Option<Holder> {
    let (a, h) = crate::arcgit::tag_holder(tag)?;
    Some(Holder { address: crate::home::norm(&a), height: h as u64 })
}

/// Haelt der Schluessel von `addr` den Namen?
pub fn holds(_app: &App, tag: &str, addr: &str) -> bool {
    let Some(me) = crate::home::key_hash(addr) else { return false };
    crate::arcgit::tag_holder(tag).is_some_and(|(a, _)| crate::home::key_hash(&a) == Some(me))
}

/// Alle bekannten Namen als ARCADE-Adresse -> Name
pub fn all_by_addr(_app: &App) -> std::collections::HashMap<String, String> {
    crate::arcgit::all_tags().into_iter().map(|(t, a)| (crate::home::norm(&a), t)).collect()
}

/// Kann `addr` den Namen claimen? Err: warum nicht (fuer die Seite)
pub fn claim_check(_app: &App, tag: &str, addr: &str) -> Result<(), String> {
    match crate::arcgit::tag_holder(tag) {
        Some((a, _)) if crate::home::key_hash(&a) == crate::home::key_hash(addr) => Err("already yours".into()),
        Some(_) => Err("taken".into()),
        None => Ok(()),
    }
}

/// Stand fuer die Seiten (Admin-Status)
pub fn status(_app: &App) -> Value {
    json!({"chain": crate::arc::NET, "height": crate::arcgit::height(), "names": crate::arcgit::all_tags().len(), "ready": crate::arcgit::caught_up()})
}
