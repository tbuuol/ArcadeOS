//! Zusatz-Indizes eines Moduls (Omni zuerst, docs: /state/log/omni-plan-2026-12-02.md): was ausser den Muenzen aus den
//! Bloecken einer Kette gelesen wird, laeuft im SELBEN Durchlauf wie der Index des Moduls, in derselben Datenbank
//! und derselben Schreib-Transaktion. So kommt ein Zusatz-Index nie vor oder hinter den Index (ein Absturz mitten in
//! einem Stapel nimmt beide zurueck), und er sieht, was nur der Index beim Eintragen weiss: welche Muenzen ein Block
//! ausgibt, mit Skript, Betrag und Hoehe (die Absender, die etwa Omni braucht; einen txindex gibt es nicht).

use crate::mempool::Coin;
use arcade_chain::Block;

/// Die rohen Bloecke der aktiven Kette, gelesen und zerlegt: fuer einen Zusatz-Index, der selbst Bloecke nachliest
pub trait BlockSource {
    /// Der Block der aktiven Kette an `height`, None = nicht auf der Platte
    fn block(&self, height: u32) -> Option<Block>;
}

pub trait BlockSink: Send + Sync {
    /// Kurzname (fuer Meldungen und die Tabellen-Namen)
    fn name(&self) -> &'static str;
    /// Die eigenen Tabellen in der Umgebung des Moduls anlegen (einmal beim Start)
    fn open(&self, env: &crate::kv::Env, w: &mut crate::kv::RwTxn) -> Result<(), String>;
    /// Ein Block ist eingetragen: `spent[i]` sind die Muenzen, die Transaktion i ausgibt, in der Reihenfolge ihrer
    /// Eingaenge (die Coinbase gibt keine aus). Ein Fehler haelt den Index an (wie ein Regelbruch).
    fn connect(&self, w: &mut crate::kv::RwTxn, block: &Block, height: u32, spent: &[Vec<Coin>]) -> Result<(), String>;
    /// Der Block an `height` wird zurueckgenommen (eine Reorg), der hoechste zuerst
    fn disconnect(&self, w: &mut crate::kv::RwTxn, height: u32) -> Result<(), String>;
    /// Eigene Arbeit in Stuecken (z.B. ein Neu-Einlesen aus `blocks`), je Aufruf ein Stueck in einer eigenen
    /// Schreib-Transaktion; `indexed` = der Block, den der Index haelt. Der Index ruft das vor jedem Stapel; true = es
    /// bleibt Arbeit, dann traegt er keine neuen Bloecke ein, bis es false ist.
    fn pending_work(&self, _w: &mut crate::kv::RwTxn, _blocks: &dyn BlockSource, _indexed: u32) -> Result<bool, String> {
        Ok(false)
    }
    /// Bloecke bis einschliesslich `height` sind "gesetzt" (Kopf-Spitze − Rueckweg-Tiefe des Index): kein Reorg kommt
    /// mehr dorthin, sie brauchen keinen Rueckweg (wie ord: Savepoints nur nahe der Spitze; arcade-v1: settled height).
    /// Der Index sagt es vor jedem Stapel; ohne eigene Umsetzung schreibt der Sink seinen Rueckweg wie bisher.
    fn set_settled(&self, _height: u32) {}
    /// Bestaetigungen, die ein Block haben muss, bevor dieser Sink ihn bekommt (0 = sofort). Ein Sink mit Abstand
    /// schreibt keinen Rueckweg: der Index gibt ihm Block h, wenn er Block h + lag eintraegt (die ausgegebenen Muenzen
    /// aus seinem eigenen Rueckweg), und haelt laut an, wenn ein Reorg tiefer reicht als der Abstand.
    fn lag(&self) -> u32 {
        0
    }
    /// Bei einem Sink mit Abstand: der letzte Block, den er bekommen hat
    fn done(&self, _r: &crate::kv::RoTxn) -> Result<u32, String> {
        Ok(0)
    }
    /// Schreib-Puffer (crate::cache) beim Aufholen: ab jetzt duerfen Aenderungen im Speicher bleiben, bis `buffer_flush`
    /// sie in dieselbe Schreib-Transaktion schreibt oder `buffer_drop` sie mit ihr verwirft. Ohne eigene Umsetzung
    /// schreibt der Sink wie bisher direkt.
    fn buffer_begin(&self) {}
    /// Was der Puffer gerade an Speicher haelt
    fn buffered(&self) -> u64 {
        0
    }
    fn buffer_flush(&self, _w: &mut crate::kv::RwTxn) -> Result<(), String> {
        Ok(())
    }
    fn buffer_drop(&self) {}
    /// Kann der Sink eine neue (leere) Tabelle selbst nachziehen (pending_work aus dem, was andere Sinks schon
    /// eintrugen)? Dann darf er an einen Index gehaengt werden, der schon Bloecke haelt.
    fn catches_up(&self) -> bool {
        false
    }
}

/// What an index of its own behind the coin index (Omni, step 3 of the index rebuild) reads from the coin index: its
/// database (for tables written in its pass, such as the Omni list), how far it is, and the id it keeps of a recent block
pub trait IndexReader: Send + Sync {
    fn env(&self) -> &crate::kv::Env;
    fn indexed(&self) -> u32;
    /// The id of the block at `h` as the coin index keeps it (its last blocks), in a reader's transaction
    fn id_in(&self, r: &crate::kv::RoTxn, h: u32) -> Option<[u8; 32]>;
}
