//! Zusatz-Indizes eines Moduls (Omni zuerst, docs: /state/log/omni-plan-2026-12-02.md): was ausser den Muenzen aus den
//! Bloecken einer Kette gelesen wird, laeuft im SELBEN Durchlauf wie der Index des Moduls, in derselben LMDB-Umgebung
//! und derselben Schreib-Transaktion. So kommt ein Zusatz-Index nie vor oder hinter den Index (ein Absturz mitten in
//! einem Stapel nimmt beide zurueck), und er sieht, was nur der Index beim Eintragen weiss: welche Muenzen ein Block
//! ausgibt, mit Skript, Betrag und Hoehe (die Absender, die etwa Omni braucht; einen txindex gibt es nicht).

use crate::mempool::Coin;
use arcade_chain::Block;

pub trait BlockSink: Send + Sync {
    /// Kurzname (fuer Meldungen und die Tabellen-Namen)
    fn name(&self) -> &'static str;
    /// Die eigenen Tabellen in der Umgebung des Moduls anlegen (einmal beim Start)
    fn open(&self, env: &heed::Env, w: &mut heed::RwTxn) -> Result<(), String>;
    /// Ein Block ist eingetragen: `spent[i]` sind die Muenzen, die Transaktion i ausgibt, in der Reihenfolge ihrer
    /// Eingaenge (die Coinbase gibt keine aus). Ein Fehler haelt den Index an (wie ein Regelbruch).
    fn connect(&self, w: &mut heed::RwTxn, block: &Block, height: u32, spent: &[Vec<Coin>]) -> Result<(), String>;
    /// Der Block an `height` wird zurueckgenommen (eine Reorg), der hoechste zuerst
    fn disconnect(&self, w: &mut heed::RwTxn, height: u32) -> Result<(), String>;
}
