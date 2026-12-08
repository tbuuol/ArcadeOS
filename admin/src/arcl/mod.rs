//! Die Regeln des ARCADE-Ledgers fuer @tags und Repositories, unveraendert aus arcade-v1 (crates/arcade-ledger,
//! MIT-Lizenz, Copyright die Autoren von arcade-v1): Skripte lesen, Arcade-Transaktion auslesen (Absender,
//! Empfaenger, Nutzlast), Nutzlast-Kopf, @tags samt Ablauf, Repositories. Den Ablauf ueber Bloecke (engine.rs der
//! Vorlage) baut arcgit.rs nach.
#![allow(dead_code)]

pub mod address;
pub mod aproto;
pub mod extract;
pub mod payload;
pub mod repos;
pub mod script;
pub mod tags;
