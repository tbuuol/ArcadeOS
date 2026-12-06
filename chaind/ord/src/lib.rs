//! Ordinals im chaind-Index, Zeile fuer Zeile aus ord-litecoin 0.29.1 (ynohtna92/ord-litecoin, = ord 0.29.1 mit
//! LTC-Konstanten) portiert. Plan: /state/log/ordinals-plan-2026-12-06.md. Quellen: /state/research/src/ol.
//!
//! Schritt 0: die Sat-Rechnung (`crates/ordinals`: Sat, Epoch, Height, Rarity, Degree, DecimalSat, Charm).
//! Schritt 1: Skript/Witness wie rust-bitcoin 0.32.102 (`script`), Umschlaege und Felder (`inscriptions`).
//! Schritt 2: der Inscriptions-Index als BlockSink (`index`: updater = inscription_updater.rs + updater.rs).
//! Schritt 3: die JSON-Methoden ord_* (`rpc`: server.rs/api.rs mit Accept: application/json).

pub mod sat;

pub use sat::{charm::Charm, decimal_sat::DecimalSat, degree::Degree, epoch::Epoch, height::Height, rarity::Rarity, sat::Sat};
pub mod inscriptions;
pub mod properties;
pub mod script;
pub mod varint;
pub mod index;
pub mod rpc;
