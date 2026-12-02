//! Die Omni-Netze, die chaind kennt: wo Omni beginnt, die Exodus-Adresse, die Adressformen der Kette und welcher
//! Regelsatz gilt. Werte aus OmniLite 0.18.1 (omnilite-standalone: rules.cpp, chainparams.cpp, omnicore.cpp) und Omni Core
//! (github OmniLayer/omnicore master: rules.cpp, omnicore.cpp), Spezifikation /state/log/omni-decoder-spec.md.

/// Welche Transaktionstypen der Parser kennt
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rules {
    /// OmniLite (Litecoin): ohne MetaDEx (25-28) und ohne Delegierte (73/74)
    OmniLite,
    /// Omni Core (Bitcoin): mit MetaDEx und Delegierten
    OmniCore,
}

/// Ein Omni-Netz auf einer Kette
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OmniNet {
    /// Kurzname (Tabellen, Meldungen)
    pub name: &'static str,
    /// der Schluessel der Kette in arcade-chain (params.rs key)
    pub chain: &'static str,
    pub rules: Rules,
    /// ab diesem Block zaehlt Omni (GENESIS_BLOCK; davor wird nichts gelesen)
    pub start: u32,
    /// die Exodus-Adresse (Base58, wie die Kette sie schreibt)
    pub exodus: &'static str,
    /// Adressversion P2PKH der Kette (Absender, Empfaenger, Exodus)
    pub p2pkh: u8,
    /// Adressversion, mit der P2SH-Absender und -Empfaenger geschrieben werden (OmniLite: SCRIPT_ADDRESS2, 50/58)
    pub p2sh: u8,
    /// Adressversion P2SH, die Freeze/Unfreeze in der Nutzlast nennen duerfen (SCRIPT_ADDRESS, 5/196)
    pub p2sh_payload: u8,
    /// ab diesem Block zaehlen P2SH-Eingaenge und -Ausgaenge (SCRIPTHASH_BLOCK)
    pub scripthash_block: u32,
    /// ab diesem Block zaehlt Class C, OP_RETURN (NULLDATA_BLOCK)
    pub nulldata_block: u32,
    /// ein Testnetz
    pub test: bool,
    /// Omni Core: ab diesem Block geht der Exodus-Kauf an diese Adresse statt an Exodus (moneyman, Regtest/Testnet)
    pub moneyman: Option<(&'static str, u32)>,
    /// Der Exodus-Verkauf (TXExodusFundraiser): BTC an die Kauf-Adresse ergibt OMNI + TOMNI
    pub sale: Option<ExodusSale>,
    /// Dev-OMNI am Ende jedes Blocks an Exodus (calculate_and_update_devmsc)
    pub dev_omni: bool,
    /// MIN_ACTIVATION_BLOCKS / MAX_ACTIVATION_BLOCKS (Fenster einer Aktivierung, 65534) und OMNI_FREEZE_WAIT_PERIOD (71 mit
    /// Feature 14), C++ int
    pub min_activation: i32,
    pub max_activation: i32,
    pub freeze_wait: i32,
    /// Wer aktivieren/deaktivieren (65534/65533, CheckActivationAuthorization/CheckDeactivationAuthorization) und
    /// Hinweise senden (65535, CheckAlertAuthorization) darf; "any" = jeder (-omni...allowsender=any)
    pub activation_senders: &'static [&'static str],
    pub deactivation_senders: &'static [&'static str],
    pub alert_senders: &'static [&'static str],
}

/// Omni Core, eingebaut (activation.cpp 140-251, notifications.cpp 86-122): auf JEDEM Netz dieselben Mainnet-Adressen
const CORE_ACTIVATION: &[&str] = &["3Fc5gWzEQh1YGeqVXH6E4GDEGgbZJREJQ3", "33jx18123xJS59hnHwCgsr6zvYPfiCussh"];
const CORE_DEACTIVATION: &[&str] = &["34kwkVRSvFVEoUwcQSgpQ4ZUasuZ54DJLD"];
const CORE_ALERT: &[&str] = &[
    "17xr7sbehYY4YSZX9yuJe6gK9rrdRrZx26",
    "16oDZYCspsczfgKXVj3xyvsxH21NpEj94F",
    "1883ZMsRJfzKNozUBJBTCxQ7EaiNioNDWz",
    "1HHv91gRxqBzQ3gydMob3LU8hqXcWoLfvd",
    "34kwkVRSvFVEoUwcQSgpQ4ZUasuZ54DJLD",
];

/// Der Exodus-Verkauf (Omni Core rules.cpp: exodusReward, exodusBonusPerWeek, exodusDeadline, LAST_EXODUS_BLOCK)
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ExodusSale {
    pub last: u32,
    pub reward: i64,
    pub bonus_per_week: f64,
    pub deadline: u32,
}

impl Eq for ExodusSale {}

/// OmniLite auf Litecoin-Mainnet
pub const OMNILITE_LTC: OmniNet = OmniNet {
    name: "omnilite", chain: "ltc", rules: Rules::OmniLite, start: 2_010_500, exodus: "LTceXoduS2cetpWJSe47M25i5oKjEccN1h",
    p2pkh: 48, p2sh: 50, p2sh_payload: 5, scripthash_block: 2_010_500, nulldata_block: 2_010_500, test: false,
    // OmniLite hat keinen Exodus-Verkauf und kein Dev-OMNI (omni-omnilite-spec.md D13)
    moneyman: None, sale: None, dev_omni: false,
    min_activation: 8192, max_activation: 49152, freeze_wait: 4096,
    activation_senders: OMNILITE_AUTH, deactivation_senders: OMNILITE_AUTH, alert_senders: OMNILITE_AUTH,
};

/// OmniLite, eingebaut (activation.cpp 141-220, notifications.cpp 86-105): nur diese Mainnet-Adresse (D6)
const OMNILITE_AUTH: &[&str] = &["MJDAXHQMxdRfKS2b3hECsSCf4iyx1G8CCT"];

/// OmniLite 0.18.1 auf Litecoin testnet4 (tLTC, omni-omnilite-spec.md §3): Start 101, Exodus P2SH (also nur Class C).
/// Aktivieren, deaktivieren und Hinweise: niemand, wie die offiziellen Knoten ohne -omni...allowsender (Nutzer
/// 2026-12-02)
pub const OMNILITE_LTCTEST: OmniNet = OmniNet {
    name: "omnilite-testnet", chain: "ltctest", rules: Rules::OmniLite, start: 101, exodus: "QeVAq4mudsSSvyM6mBkd7cUuPsgBBrLq83",
    p2pkh: 111, p2sh: 58, p2sh_payload: 196, scripthash_block: 0, nulldata_block: 0, test: true,
    moneyman: None, sale: None, dev_omni: false,
    min_activation: 0, max_activation: 9_999_999, freeze_wait: 0,
    activation_senders: &[], deactivation_senders: &[], alert_senders: &[],
};

/// OmniLite 0.18.1 auf Litecoin regtest: der Pruefstand des OmniLite-Regelsatzes. Aktivieren, deaktivieren und
/// Hinweise: jeder (wie btcregtest, allowsender=any; Nutzer 2026-12-02)
pub const OMNILITE_LTCREGTEST: OmniNet = OmniNet {
    name: "omnilite-regtest", chain: "ltcregtest", rules: Rules::OmniLite, start: 101, exodus: "QMSH3Dp8raecReSw7hBbbCCfDpUGXQUz1m",
    p2pkh: 111, p2sh: 58, p2sh_payload: 196, scripthash_block: 0, nulldata_block: 0, test: true,
    moneyman: None, sale: None, dev_omni: false,
    min_activation: 5, max_activation: 10, freeze_wait: 10,
    activation_senders: &["any"], deactivation_senders: &["any"], alert_senders: &["any"],
};

/// Omni Core auf Bitcoin-Mainnet (laeuft erst mit einer eigenen BTC-Mainnet-Kette)
pub const OMNI_BTC: OmniNet = OmniNet {
    name: "omni", chain: "btc", rules: Rules::OmniCore, start: 249_498, exodus: "1EXoDusjGwvnjZUyKkxZ4UHEf77z6A5S4P",
    p2pkh: 0, p2sh: 5, p2sh_payload: 5, scripthash_block: 322_000, nulldata_block: 395_000, test: false,
    moneyman: None,
    sale: Some(ExodusSale { last: 255_365, reward: 100, bonus_per_week: 0.10, deadline: 1_377_993_600 }),
    dev_omni: true,
    min_activation: 2048, max_activation: 12288, freeze_wait: 4096,
    activation_senders: CORE_ACTIVATION, deactivation_senders: CORE_DEACTIVATION, alert_senders: CORE_ALERT,
};

/// Unser eigenes, offenes Omni auf Bitcoin testnet4 (Nutzer 2026-12-02, gilt fuer immer): ab Block 164.000, Exodus
/// msAELzWWnMGAAJ5PKuoYwTjyBZt4rmD7pT; Regeln wie Omni Core auf testnet3 (alles von Anfang an)
pub const OMNI_BTCTEST4: OmniNet = OmniNet {
    name: "omni-testnet4", chain: "btctest", rules: Rules::OmniCore, start: 164_000, exodus: "msAELzWWnMGAAJ5PKuoYwTjyBZt4rmD7pT",
    p2pkh: 111, p2sh: 196, p2sh_payload: 196, scripthash_block: 0, nulldata_block: 0, test: true,
    // TOMNI aus Test-BTC und der Schluessel zu msAELz...: erst bei testnet4 live (Plan, Schritt 3) entschieden
    moneyman: None, sale: None, dev_omni: false,
    // Aktivierungen: bis Schritt 3 wie Omni Core ohne -omni...allowsender (die eingebauten Mainnet-Adressen, die hier
    // nie Absender sein koennen: niemand darf); Fenster und Wartezeit wie testnet3, bis Schritt 3 sie festlegt
    min_activation: 0, max_activation: 999_999, freeze_wait: 0,
    activation_senders: CORE_ACTIVATION, deactivation_senders: CORE_DEACTIVATION, alert_senders: CORE_ALERT,
};

/// Omni Core regtest (rules.cpp CRegTestConsensusParams, omnicore.cpp): der Pruefstand von Etappe 3, Schritt 1+2.
/// Werte wie Omni Core, damit ein echtes Omni Core auf Regtest daneben verglichen werden kann.
pub const OMNI_BTCREGTEST: OmniNet = OmniNet {
    name: "omni-regtest", chain: "btcregtest", rules: Rules::OmniCore, start: 101, exodus: "mpexoDuSkGGqvqrkrjiFng38QPkJQVFyqv",
    p2pkh: 111, p2sh: 196, p2sh_payload: 196, scripthash_block: 0, nulldata_block: 0, test: true,
    moneyman: Some(("moneyqMan7uh8FqdCA2BV5yZ8qVrc9ikLP", 101)),
    sale: Some(ExodusSale { last: i32::MAX as u32, reward: 100, bonus_per_week: 0.0, deadline: 1_377_993_600 }),
    dev_omni: true,
    min_activation: 5, max_activation: 10, freeze_wait: 10,
    // wie die Funktionstests (-omniactivationallowsender=any, -omnialertallowsender=any; Nutzer 2026-12-02)
    activation_senders: &["any"], deactivation_senders: &["any"], alert_senders: &["any"],
};

pub const ALL: &[OmniNet] = &[OMNILITE_LTC, OMNILITE_LTCTEST, OMNILITE_LTCREGTEST, OMNI_BTC, OMNI_BTCTEST4, OMNI_BTCREGTEST];

/// Das Omni-Netz einer Kette (nach ihrem Schluessel in arcade-chain), falls es eins gibt
pub fn for_chain(chain_key: &str) -> Option<&'static OmniNet> {
    ALL.iter().find(|n| n.chain == chain_key)
}

impl OmniNet {
    /// Die Adresse, an die BTC einen Exodus-Kauf macht (ExodusCrowdsaleAddress)
    pub fn sale_address(&self, height: u32) -> &'static str {
        match self.moneyman {
            Some((m, from)) if height >= from => m,
            _ => self.exodus,
        }
    }

    /// (Version, hash160) der Exodus-Adresse
    pub fn exodus_hash(&self) -> (u8, [u8; 20]) {
        let v = crate::base58::decode_check(self.exodus).expect("exodus address");
        (v[0], v[1..21].try_into().unwrap())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_chain_has_at_most_one_omni_and_testnet4_is_as_fixed() {
        assert_eq!(for_chain("btctest").unwrap().start, 164_000);
        assert_eq!(for_chain("btctest").unwrap().exodus, "msAELzWWnMGAAJ5PKuoYwTjyBZt4rmD7pT");
        assert_eq!(for_chain("ltc").unwrap().start, 2_010_500);
        assert_eq!(for_chain("btc").unwrap().start, 249_498);
        assert_eq!(for_chain("ltctest").unwrap().start, 101);
        assert_eq!(for_chain("ltctest").unwrap().exodus, "QeVAq4mudsSSvyM6mBkd7cUuPsgBBrLq83");
        assert_eq!(for_chain("ltcregtest").unwrap().exodus, "QMSH3Dp8raecReSw7hBbbCCfDpUGXQUz1m");
        let mut keys: Vec<_> = ALL.iter().map(|n| n.chain).collect();
        keys.dedup();
        assert_eq!(keys.len(), ALL.len());
    }

    #[test]
    fn exodus_addresses_decode_to_the_known_hashes() {
        let (v, h) = OMNILITE_LTC.exodus_hash();
        assert_eq!((v, h.to_vec()), (48, hex("5c0bc5abc545e8c7387934507bcd20ea0fcb2ff2")));
        let (v, h) = OMNI_BTC.exodus_hash();
        assert_eq!((v, h.to_vec()), (0, hex("946cb2e08075bcbaf157e47bcb67eb2b2339d242")));
        assert_eq!(OMNI_BTCTEST4.exodus_hash().0, 111);
        // die Hashes aus omni-decoder-spec.md §6
        assert_eq!(OMNILITE_LTCTEST.exodus_hash(), (58, hex("c4284d13af388833be3e5b87b5cc1edee57e8976").try_into().unwrap()));
        assert_eq!(OMNILITE_LTCREGTEST.exodus_hash(), (58, hex("0922192eda61246ca4d2dd56dad90e034dd5a78f").try_into().unwrap()));
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }
}
