//! Ordinals im chaind-Index, Zeile fuer Zeile aus ord-litecoin 0.29.1 (ynohtna92/ord-litecoin, = ord 0.29.1 mit
//! LTC-Konstanten) portiert. Plan: /state/log/ordinals-plan-2026-12-06.md. Quellen: /state/research/src/ol.
//!
//! Schritt 0: die Sat-Rechnung (`crates/ordinals`: Sat, Epoch, Height, Rarity, Degree, DecimalSat, Charm).
//! Schritt 1: Skript/Witness wie rust-bitcoin 0.32.102 (`script`), Umschlaege und Felder (`inscriptions`).
//! Schritt 2: der Inscriptions-Index als BlockSink (`index`: updater = inscription_updater.rs + updater.rs).
//! Schritt 3: die JSON-Methoden ord_* (`rpc`: server.rs/api.rs mit Accept: application/json).
//! Schritt 5a: Runen-Typen und Runestone-Decoder (`runes`: crates/ordinals rune*, runestone, edict, etching ...).
//! Schritt 5b: der Runen-Index im selben Durchlauf (`index`: rune_updater.rs, lot.rs, RuneEntry; --index-runes =
//! `OrdSink::with_runes`), mit ord's 79 Tests aus src/runes.rs.
//! Schritt 5c: ord_runes / ord_rune und die Runen-Felder in ord_status, ord_output, ord_block, ord_inscription.

pub mod sat;

pub use sat::{charm::Charm, decimal_sat::DecimalSat, degree::Degree, epoch::Epoch, height::Height, rarity::Rarity, sat::Sat};
pub mod inscriptions;
pub mod properties;
pub mod script;
pub mod varint;
pub mod index;
pub mod rpc;
pub mod runes;
pub mod meta;
