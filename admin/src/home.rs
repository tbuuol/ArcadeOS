//! Die Heimat-Chain dieser Arcade: wo @names geclaimt, Apps eingeschrieben, Coins gesendet und getauscht werden
//! (Plan /state/log/kotia-arcade-umstellung-plan-2026-12-07.md, Schritt 1). Bisher fest Pepecoin Testnet (Konstanten in
//! main.rs); jetzt eine Beschreibung, die <state>/config waehlt:
//!
//!   HOME=kot    Kotia Mainnet ueber den eigenen Knoten (chaind-ng, Lese-Port ohne Cookie: Bloecke, Coins einer
//!               Adresse, Weitergeben fertig signierter Transaktionen)
//!   HOME=test   Pepecoin Testnet (geliehen, chain.rs/utxo.rs) - der bisherige Stand, Rueckweg
//!
//! Ein Schluessel = eine Person auf allen Chains: Konten, Namen und Zustimmungen haengen am hash160 des Konto-Schluessels.
//! Dieselben 12 Woerter haben auf Kotia (Version 46), auf ARCADE (0x53) und auf Pepecoin Testnet (113) dieselbe
//! Schluessel-Kennung; `norm` macht aus jeder P2PKH/P2SH-Adresse die Form der Heimat.
//!
//! Gelesen wird in der Reihenfolge Kotia -> ARCADE (names.rs); geschrieben werden Nachrichten auf ARCADE (msgs.rs,
//! arcwrite.rs), alles andere auf der Heimat.

use std::sync::OnceLock;

use arcade_chain::params::ChainParams;

use crate::{b58check, dsha};

#[derive(Debug)]
pub struct Home {
    /// Netz-Kuerzel wie in wallets.rs/appnets.rs ("kot", "test")
    pub net: &'static str,
    pub name: &'static str,
    pub unit: &'static str,
    pub mainnet: bool,
    pub pkh: u8,
    pub p2sh: u8,
    /// Praefix von Core "signmessage" auf dieser Chain
    pub sig_magic: &'static str,
    /// erster Block, ab dem @names gelesen werden
    pub tag_start: u64,
    pub params: Option<&'static ChainParams>,
    /// Lese-Port des eigenen Knotens (None: die bisherige Kettenquelle rpc()/chain.rs)
    pub port: Option<&'static str>,
    /// kleinste Gebuehr je angefangenem kB und Staubgrenze (kleinste Einheit)
    pub fee_per_kb: u64,
    pub dust: u64,
}

/// Pepecoin Testnet, wie bisher (dogecoin-arcade config.py TESTNET, fees.py)
pub static TEST: Home = Home {
    net: "test",
    name: "Pepecoin Testnet",
    unit: "tPEP",
    mainnet: false,
    pkh: 113,
    p2sh: 196,
    sig_magic: "Pepecoin Signed Message:\n",
    tag_start: 1_496_133,
    params: None,
    port: None,
    fee_per_kb: crate::COIN / 100,
    dust: crate::COIN / 100,
};

/// Kotia Mainnet (Kotia Core main.cpp strMessageMagic "kotia Signed Message:\n"; Adressen 46/45; Gebuehr wie
/// wallets.rs fee_policy "kot": chaind kotia min_fee_per_kb 10000, Staub 0,01 KOT). Namen ab dem Block, ab dem die
/// Arcade-Indexe Kotia lesen (ChainParams.index_start): davor gab es kein Arcade-Format auf Kotia.
pub static KOT: Home = Home {
    net: "kot",
    name: "Kotia",
    unit: "KOT",
    mainnet: true,
    pkh: 46,
    p2sh: 45,
    sig_magic: "kotia Signed Message:\n",
    tag_start: 1_530_000,
    params: Some(&arcade_chain::params::KOTIA_MAIN),
    port: Some("127.0.0.1:44884"),
    fee_per_kb: 10_000,
    dust: 1_000_000,
};

static HOME: OnceLock<&'static Home> = OnceLock::new();

/// Die Heimat aus <state>/config (HOME=kot|test); ohne Angabe Pepecoin Testnet. Einmal beim Start.
pub fn init(state: &std::path::Path) {
    let conf = std::fs::read_to_string(state.join("config")).unwrap_or_default();
    let v = std::env::var("ADMIN_HOME").ok().or_else(|| conf.lines().find_map(|l| l.strip_prefix("HOME=")).map(|v| v.trim().to_string()));
    let h = match v.as_deref() {
        Some("kot") => &KOT,
        _ => &TEST,
    };
    let _ = HOME.set(h);
}

pub fn home() -> &'static Home {
    HOME.get().copied().unwrap_or(&TEST)
}

pub fn is_kot() -> bool {
    home().net == "kot"
}

/// (Version, hash160) einer Base58-Adresse (Pruefsumme geprueft), auf welcher Chain auch immer
pub fn decode(addr: &str) -> Option<(u8, [u8; 20])> {
    let a = bs58::decode(addr.trim()).into_vec().ok()?;
    if a.len() != 25 || dsha(&a[..21])[..4] != a[21..] {
        return None;
    }
    let mut h = [0u8; 20];
    h.copy_from_slice(&a[1..21]);
    Some((a[0], h))
}

/// Die P2PKH-Kennung (hash160) einer Adresse, wenn sie P2PKH auf einer der Chains ist, die die Arcade kennt
/// (Heimat, ARCADE Testnet, Pepecoin Testnet): ein Schluessel, eine Person
pub fn key_hash(addr: &str) -> Option<[u8; 20]> {
    let (v, h) = decode(addr)?;
    [home().pkh, TEST.pkh, KOT.pkh, crate::arc::params().p2pkh_version].contains(&v).then_some(h)
}

/// Gehoeren zwei Adressen (gleich auf welcher bekannten Chain) demselben Schluessel?
pub fn same_key(a: &str, b: &str) -> bool {
    key_hash(a).is_some() && key_hash(a) == key_hash(b)
}

/// Die P2PKH-Adresse der Heimat zu einem hash160
pub fn address(h: &[u8; 20]) -> String {
    b58check(home().pkh, h)
}

/// Dieselbe Adresse in der Form der Heimat (P2PKH bleibt P2PKH, P2SH bleibt P2SH); Unbekanntes bleibt, wie es ist
pub fn norm(addr: &str) -> String {
    let Some((v, h)) = decode(addr) else { return addr.to_string() };
    let arc = crate::arc::params();
    if [TEST.pkh, KOT.pkh, arc.p2pkh_version].contains(&v) {
        b58check(home().pkh, &h)
    } else if [TEST.p2sh, KOT.p2sh, arc.p2sh_version].contains(&v) {
        b58check(home().p2sh, &h)
    } else {
        addr.to_string()
    }
}

/// Die ARCADE-Testnet-Adresse (P2PKH) desselben Schluessels
pub fn arc_address(addr: &str) -> Option<String> {
    Some(b58check(crate::arc::params().p2pkh_version, &key_hash(addr)?))
}

/// Ist das eine Adresse der Heimat (P2PKH oder P2SH)? Andere Netze (Mainnets anderer Chains, Testnetze) nicht.
pub fn is_home_address(addr: &str) -> bool {
    decode(addr).is_some_and(|(v, _)| v == home().pkh || v == home().p2sh)
}

/// Das Ausgabe-Skript (hex) einer Adresse der Heimat: P2PKH oder P2SH. Adressen anderer Netze: None (dorthin wird
/// von hier nicht gezahlt).
pub fn script_of(addr: &str) -> Option<String> {
    let (v, h) = decode(addr)?;
    if v == home().pkh {
        Some(format!("76a914{}88ac", hex::encode(h)))
    } else if v == home().p2sh {
        Some(format!("a914{}87", hex::encode(h)))
    } else {
        None
    }
}

/// Stand der Heimat fuer die Seiten
pub fn describe() -> serde_json::Value {
    let h = home();
    serde_json::json!({"net": h.net, "name": h.name, "unit": h.unit, "mainnet": h.mainnet, "pkh": h.pkh, "p2sh": h.p2sh, "sig_magic": h.sig_magic})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_key_on_every_chain() {
        let h = [7u8; 20];
        let pep = b58check(TEST.pkh, &h);
        let kot = b58check(KOT.pkh, &h);
        let arc = b58check(crate::arc::params().p2pkh_version, &h);
        assert!(kot.starts_with('K'));
        for a in [&pep, &kot, &arc] {
            assert_eq!(key_hash(a), Some(h));
        }
        // ohne Einstellung: Pepecoin Testnet (der bisherige Stand)
        assert_eq!(home().net, "test");
        assert_eq!(norm(&kot), pep);
        assert_eq!(norm(&arc), pep);
        assert_eq!(arc_address(&kot).as_deref(), Some(arc.as_str()));
        assert!(is_home_address(&pep) && !is_home_address(&kot));
        // Bitcoin-Mainnet-Adresse: keine bekannte Chain
        assert_eq!(key_hash(&b58check(0, &h)), None);
        assert_eq!(norm("kaputt"), "kaputt");
    }
}
