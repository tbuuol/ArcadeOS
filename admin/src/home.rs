//! Die Heimat-Chain dieser Arcade: ARCADE Testnet (arctest, tARC), wie arcade-v1
//! (Plan /state/log/arcade-heimat-plan-2026-12-08.md, Schritt 1). Konto, @names, Nachrichten und Schluessel, Zahlungen
//! zwischen Konten, App-Inschriften der Heimat und Git leben dort; es gibt keinen Heimat-Schalter mehr.
//!
//! Ein Schluessel = eine Person: Konten, Namen und Zustimmungen haengen am hash160 des Konto-Schluessels. Dieselben
//! 12 Woerter haben auf ARCADE (0x53), auf Kotia (46) und auf Pepecoin (113, alte Konten) dieselbe Schluessel-Kennung;
//! `norm` macht aus jeder solchen P2PKH/P2SH-Adresse die ARCADE-Form.

use std::sync::OnceLock;

use crate::{b58check, dsha};

/// Praefix von "signmessage", wie arcade-v1 es auch auf ARCADE nutzt (handlegate.rs, sitesvc.rs, Realtime-Nachweis):
/// eine Protokoll-Konstante von v1, keine Heimat (Plan D1). Ohne sie brechen @name-Nachweise in Raeumen und der
/// Besitz-Nachweis gegenueber v1.
pub const V1_SIGN_MAGIC: &str = "Pepecoin Signed Message:\n";

/// Adress-Versionen der frueheren Heimat-Ketten, unter denen Konten noch gespeichert sein koennen (derselbe Schluessel):
/// Kotia 46/45 (Kotia Core), Pepecoin Testnet 113/196
const OTHER_PKH: [u8; 2] = [46, 113];
const OTHER_P2SH: [u8; 2] = [45, 196];

#[derive(Debug)]
pub struct Home {
    /// Netz-Kuerzel wie in wallets.rs/appnets.rs
    pub net: &'static str,
    pub name: &'static str,
    pub unit: &'static str,
    pub pkh: u8,
    pub p2sh: u8,
    pub sig_magic: &'static str,
    /// Gebuehr je kB (anteilig) und Staubgrenze (kleinste Einheit) auf ARCADE, wie arcade-v1 coinsend.rs fee_policy
    /// "arc"/"arctest": das Doppelte des Mindestsatzes und arcade_arc DUST (auch, was v1 sitesvc.rs den Seiten nennt)
    pub fee_per_kb: u64,
    pub dust: u64,
}

pub fn home() -> &'static Home {
    static H: OnceLock<Home> = OnceLock::new();
    H.get_or_init(|| {
        let p = crate::arc::params();
        Home {
            net: crate::arc::NET,
            name: "ARCADE",
            unit: "tARC",
            pkh: p.p2pkh_version,
            p2sh: p.p2sh_version,
            sig_magic: V1_SIGN_MAGIC,
            fee_per_kb: 2 * arcade_arc::params::MIN_FEE_PER_KB,
            dust: arcade_arc::params::DUST,
        }
    })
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

/// Die P2PKH-Kennung (hash160) einer Adresse, wenn sie P2PKH auf ARCADE oder einer der anderen bekannten Chains ist:
/// ein Schluessel, eine Person
pub fn key_hash(addr: &str) -> Option<[u8; 20]> {
    let (v, h) = decode(addr)?;
    (v == home().pkh || OTHER_PKH.contains(&v)).then_some(h)
}

/// Gehoeren zwei Adressen (gleich auf welcher bekannten Chain) demselben Schluessel?
pub fn same_key(a: &str, b: &str) -> bool {
    key_hash(a).is_some() && key_hash(a) == key_hash(b)
}

/// Die ARCADE-Adresse (P2PKH) zu einem hash160
pub fn address(h: &[u8; 20]) -> String {
    b58check(home().pkh, h)
}

/// Dieselbe Adresse in ARCADE-Form (P2PKH bleibt P2PKH, P2SH bleibt P2SH); Unbekanntes bleibt, wie es ist
pub fn norm(addr: &str) -> String {
    let Some((v, h)) = decode(addr) else { return addr.to_string() };
    if v == home().pkh || OTHER_PKH.contains(&v) {
        b58check(home().pkh, &h)
    } else if v == home().p2sh || OTHER_P2SH.contains(&v) {
        b58check(home().p2sh, &h)
    } else {
        addr.to_string()
    }
}

/// Die ARCADE-Adresse (P2PKH) desselben Schluessels
pub fn arc_address(addr: &str) -> Option<String> {
    Some(address(&key_hash(addr)?))
}

/// Das Ausgabe-Skript (hex) einer ARCADE-Adresse: P2PKH oder P2SH. Adressen anderer Netze: None (dorthin wird von
/// hier nicht gezahlt).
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
    serde_json::json!({"net": h.net, "name": h.name, "unit": h.unit, "mainnet": false, "pkh": h.pkh, "p2sh": h.p2sh, "sig_magic": h.sig_magic})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_key_on_every_chain_and_arcade_is_home() {
        let h = [7u8; 20];
        let arc = b58check(crate::arc::params().p2pkh_version, &h);
        let pep = b58check(113, &h);
        let kot = b58check(46, &h);
        assert!(kot.starts_with('K'));
        for a in [&pep, &kot, &arc] {
            assert_eq!(key_hash(a), Some(h));
            assert_eq!(norm(a), arc);
        }
        assert_eq!(home().net, "arctest");
        assert_eq!(home().unit, "tARC");
        assert_eq!(arc_address(&kot).as_deref(), Some(arc.as_str()));
        assert_eq!(script_of(&arc).as_deref(), Some(format!("76a914{}88ac", "07".repeat(20)).as_str()));
        assert_eq!(script_of(&kot), None);
        // P2SH anderer Chains -> ARCADE-P2SH
        assert_eq!(norm(&b58check(196, &h)), b58check(crate::arc::params().p2sh_version, &h));
        // Bitcoin-Mainnet-Adresse: keine bekannte Chain
        assert_eq!(key_hash(&b58check(0, &h)), None);
        assert_eq!(norm("kaputt"), "kaputt");
    }
}
