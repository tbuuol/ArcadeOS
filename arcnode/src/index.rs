//! Index ueber den besten Zweig (Plan Schritt 5): Transaktion -> (Hoehe, Block), Verlauf je Skript (Adresse).
//! Die unverbrauchten Coins je Skript (mit Betrag) liest der Knoten aus der Coin-Menge der Kette selbst
//! (Chain::coins): sie ist immer genau die des Kopfes, auch nach einem Umbau.
//!
//! Gebaut im Speicher aus den Bloecken der Kette (beim Start aus blocks.log), nachgefuehrt bei jedem neuen Kopf:
//! Bloecke, die der beste Zweig verliess, werden zurueckgenommen, neue angefuegt.

use std::collections::{BTreeSet, HashMap};

use arcade_chain::{Hash256, Tx};

#[derive(Default)]
pub struct Index {
    /// txid -> (Hoehe, Block)
    tx: HashMap<Hash256, (u64, Hash256)>,
    /// Skript -> (Hoehe, txid), alle Transaktionen, die an es zahlen oder von ihm ausgeben
    hist: HashMap<Vec<u8>, BTreeSet<(u64, Hash256)>>,
    /// je Block, was er eingetragen hat (zum Zuruecknehmen)
    by_block: HashMap<Hash256, Vec<(Vec<u8>, u64, Hash256)>>,
}

impl Index {
    /// Block `id` auf Hoehe `h` kommt auf den besten Zweig. `script_of` nennt das Skript einer frueheren Ausgabe.
    pub fn join(&mut self, id: Hash256, h: u64, txs: &[Tx], script_of: &dyn Fn(&Hash256, u32) -> Option<Vec<u8>>) {
        let mut rows = Vec::new();
        // Ausgaben dieses Blocks, die ein spaeterer Eingang im selben Block ausgibt
        let mut here: HashMap<(Hash256, u32), Vec<u8>> = HashMap::new();
        for t in txs {
            self.tx.insert(t.txid, (h, id));
            for (n, o) in t.outputs.iter().enumerate() {
                here.insert((t.txid, n as u32), o.script_pubkey.clone());
                rows.push((o.script_pubkey.clone(), h, t.txid));
            }
            if t.is_coinbase() {
                continue;
            }
            for i in &t.inputs {
                let s = here.get(&(i.prevout.txid, i.prevout.vout)).cloned().or_else(|| script_of(&i.prevout.txid, i.prevout.vout));
                if let Some(s) = s {
                    rows.push((s, h, t.txid));
                }
            }
        }
        for (s, h, t) in &rows {
            if !s.is_empty() {
                self.hist.entry(s.clone()).or_default().insert((*h, *t));
            }
        }
        self.by_block.insert(id, rows);
    }

    /// Block `id` verlaesst den besten Zweig
    pub fn undo(&mut self, id: Hash256, txs: &[Tx]) {
        for t in txs {
            if self.tx.get(&t.txid).is_some_and(|x| x.1 == id) {
                self.tx.remove(&t.txid);
            }
        }
        for (s, h, t) in self.by_block.remove(&id).unwrap_or_default() {
            if let Some(set) = self.hist.get_mut(&s) {
                set.remove(&(h, t));
                if set.is_empty() {
                    self.hist.remove(&s);
                }
            }
        }
    }

    pub fn tx(&self, txid: &Hash256) -> Option<(u64, Hash256)> {
        self.tx.get(txid).copied()
    }

    /// Verlauf eines Skripts, aelteste zuerst
    pub fn history(&self, script: &[u8]) -> Vec<(u64, Hash256)> {
        self.hist.get(script).map(|s| s.iter().copied().collect()).unwrap_or_default()
    }

    pub fn txs(&self) -> usize {
        self.tx.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcade_chain::{OutPoint, TxIn, TxOut};

    fn tx(prev: Option<(Hash256, u32)>, to: &[u8], salt: u8) -> Tx {
        let prevout = prev.map(|(txid, vout)| OutPoint { txid, vout }).unwrap_or(OutPoint { txid: Hash256([0; 32]), vout: u32::MAX });
        Tx { version: 1, time: None, inputs: vec![TxIn { prevout, script_sig: vec![salt], sequence: 0, witness: vec![] }],
             outputs: vec![TxOut { value: 5, script_pubkey: to.to_vec() }], lock_time: 0, txid: Hash256([salt; 32]), raw: vec![], hogex: false }
    }

    #[test]
    fn join_and_undo_keep_the_index_to_the_best_branch() {
        let mut ix = Index::default();
        let (b1, b2) = (Hash256([0xb1; 32]), Hash256([0xb2; 32]));
        ix.join(b1, 1, &[tx(None, b"A", 1)], &|_, _| None);
        assert_eq!(ix.history(b"A").len(), 1);
        // ausgegeben in Block 2: der Verlauf von A nennt beide, B die zweite
        let t2 = [tx(None, b"C", 2), tx(Some((Hash256([1; 32]), 0)), b"B", 3)];
        let s = |t: &Hash256, v: u32| (*t == Hash256([1; 32]) && v == 0).then(|| b"A".to_vec());
        ix.join(b2, 2, &t2, &s);
        assert_eq!(ix.history(b"A").len(), 2);
        assert_eq!(ix.history(b"B"), vec![(2, Hash256([3; 32]))]);
        assert_eq!(ix.tx(&Hash256([3; 32])).map(|x| x.0), Some(2));
        ix.undo(b2, &t2);
        assert_eq!(ix.history(b"A").len(), 1);
        assert!(ix.history(b"B").is_empty());
        assert!(ix.tx(&Hash256([3; 32])).is_none());
        assert_eq!(ix.txs(), 1);
    }
}
