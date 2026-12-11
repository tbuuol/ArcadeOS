//! Omni im chaind-Index (Plan: /state/log/omni-plan-2026-12-02.md, Weg A): EINE Omni-Logik fuer Bitcoin und Litecoin,
//! je Kette ein Parametersatz. Referenz fuer jede Regel: omnilite-standalone (OmniLite 0.18.1, C++) und Omni Core, nur
//! im Test. Spezifikation des Decoders: /state/log/omni-decoder-spec.md.
//!
//! Etappen: params, decode (Klasse, Absender, Empfaenger, Nutzlast), payload (Felder je Typ), dann der Omni-Stand.

pub mod base58;
pub mod createpayload;
pub mod crowd;
pub mod decode;
mod activation;
mod dex;
mod fees;
mod freeze;
mod mdex;
mod nft;
pub mod params;
pub mod payload;
pub mod rpc;
pub mod state;
pub mod store;
pub mod u256;
pub mod list;
pub mod run;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod scenarios;
