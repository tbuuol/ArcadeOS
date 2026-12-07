//! Port von ord-metaprotocols 0.1.1 (ynohtna92, Commit 2ba64ac): LTC-20, .ltc-Namen und .litemap auf Litecoin, mit
//! eigener Inscription-Engine (Schritt 6, Nutzer 2026-12-06: E1 = B, voller Umfang, erst nur Litecoin). Zustand in
//! chaind's LMDB-Umgebung (Tabellen `meta`/`meta_undo`), Block fuer Block im selben Schreibvorgang wie der Index.

pub mod activity;
pub mod chain;
pub mod codec;
pub mod config;
pub mod envelope;
pub mod error;
pub mod event_hash;
pub mod indexer;
pub mod plugins;
pub mod protocol;
pub mod routes;
pub mod rpc;
pub mod state_hash;
pub mod store;
pub mod types;
pub mod view;

#[cfg(test)]
mod tests;
