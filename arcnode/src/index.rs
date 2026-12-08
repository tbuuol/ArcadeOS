//! Index ueber den besten Zweig (Plan Schritt 5): Transaktion -> (Hoehe, Block), Verlauf je Skript (Adresse).
//! Die unverbrauchten Coins je Skript (mit Betrag) liest der Knoten aus der Coin-Menge der Kette selbst
//! (Chain::coins): sie ist immer genau die des Kopfes, auch nach einem Umbau.
//!
//! Liegt auf der NVMe (Plan K3: /state/arcnode/data/index), in LMDB wie die Indizes von chaind: jeder Block ist ein
//! Schreibvorgang (ganz oder gar nicht, auch bei Stromausfall), mit ihm der Stand "bis zu welchem Block". Beim Start
//! wird nur nachgeholt, was fehlt: steht der Index auf einem Block, den der beste Zweig nicht (mehr) hat, wird er
//! bis dorthin zurueckgenommen, wo er wieder passt, dann kommen die neuen Bloecke dazu.
//!
//! Tabellen:
//!   tx    txid -> Hoehe (8, BE) | Block (32)
//!   hist  sha256(Skript) | Hoehe (8, BE) | txid -> leer (je Skript nach Hoehe sortiert)
//!   blk   Block -> Hoehe (8) | Vorgaenger (32) | Anzahl txids (4) | txids | Anzahl Zeilen (4) | hist-Schluessel
//!         (was der Block eingetragen hat, zum Zuruecknehmen)
//!   meta  "form" -> FORM, "tip" -> Hoehe (8) | Block (32), "txs" -> Anzahl (8)

use std::path::Path;

use arcade_chain::hash::sha256;
use arcade_chain::{Hash256, Tx};
use heed::types::Bytes;
use heed::{Database, Env, EnvOpenOptions, RoTxn, RwTxn};

/// Form der Tabellen; eine andere Form wird verworfen und neu gebaut
const FORM: &[u8] = b"arcnode-index-1";
/// Groesse der Abbildung (nur Adressraum, die Datei waechst mit dem Inhalt)
const MAP_BYTES: usize = 16 << 30;
const HKEY: usize = 32 + 8 + 32;

type Db = Database<Bytes, Bytes>;

pub struct Index {
    env: Env,
    tx: Db,
    hist: Db,
    blk: Db,
    meta: Db,
}

fn e(x: heed::Error) -> String {
    format!("index: {x}")
}

fn hkey(script: &[u8], h: u64, txid: &Hash256) -> [u8; HKEY] {
    let mut k = [0u8; HKEY];
    k[..32].copy_from_slice(&sha256(script));
    k[32..40].copy_from_slice(&h.to_be_bytes());
    k[40..].copy_from_slice(&txid.0);
    k
}

fn hash_at(b: &[u8], at: usize) -> Option<Hash256> {
    Some(Hash256(b.get(at..at + 32)?.try_into().ok()?))
}

fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?) as usize)
}

/// Ein blk-Eintrag gelesen: (Hoehe, Vorgaenger, txids, hist-Schluessel)
type BlkRec = (u64, Hash256, Vec<Hash256>, Vec<Vec<u8>>);

fn read_blk(b: &[u8]) -> Option<BlkRec> {
    let h = u64_at(b, 0)?;
    let prev = hash_at(b, 8)?;
    let n = u32_at(b, 40)?;
    let mut at = 44;
    let mut txids = Vec::with_capacity(n);
    for _ in 0..n {
        txids.push(hash_at(b, at)?);
        at += 32;
    }
    let r = u32_at(b, at)?;
    at += 4;
    let mut rows = Vec::with_capacity(r);
    for _ in 0..r {
        rows.push(b.get(at..at + HKEY)?.to_vec());
        at += HKEY;
    }
    Some((h, prev, txids, rows))
}

impl Index {
    /// Den Index in `dir` oeffnen (anlegen, wenn er fehlt; in anderer Form: leeren)
    pub fn open(dir: &Path) -> Result<Index, String> {
        std::fs::create_dir_all(dir).map_err(|x| format!("{}: {x}", dir.display()))?;
        let env = unsafe { EnvOpenOptions::new().map_size(MAP_BYTES).max_dbs(4).open(dir) }.map_err(e)?;
        let mut w = env.write_txn().map_err(e)?;
        let tx: Db = env.create_database(&mut w, Some("tx")).map_err(e)?;
        let hist: Db = env.create_database(&mut w, Some("hist")).map_err(e)?;
        let blk: Db = env.create_database(&mut w, Some("blk")).map_err(e)?;
        let meta: Db = env.create_database(&mut w, Some("meta")).map_err(e)?;
        if meta.get(&w, b"form").map_err(e)? != Some(FORM) {
            for d in [&tx, &hist, &blk, &meta] {
                d.clear(&mut w).map_err(e)?;
            }
            meta.put(&mut w, b"form", FORM).map_err(e)?;
        }
        w.commit().map_err(e)?;
        Ok(Index { env, tx, hist, blk, meta })
    }

    fn read(&self) -> Result<RoTxn<'_>, String> {
        self.env.read_txn().map_err(e)
    }

    /// Bis zu welchem Block der Index reicht (Hoehe, Block); None = leer
    pub fn tip(&self) -> Option<(u64, Hash256)> {
        let r = self.read().ok()?;
        let v = self.meta.get(&r, b"tip").ok()??;
        Some((u64_at(v, 0)?, hash_at(v, 8)?))
    }

    fn set_tip(&self, w: &mut RwTxn, h: u64, id: &Hash256) -> Result<(), String> {
        let mut v = h.to_be_bytes().to_vec();
        v.extend_from_slice(&id.0);
        self.meta.put(w, b"tip", &v).map_err(e)
    }

    fn add_txs(&self, w: &mut RwTxn, by: i64) -> Result<(), String> {
        let n = self.meta.get(w, b"txs").map_err(e)?.and_then(|v| u64_at(v, 0)).unwrap_or(0);
        self.meta.put(w, b"txs", &(n as i64 + by).max(0).to_be_bytes()).map_err(e)
    }

    /// Block `id` auf Hoehe `h` (Vorgaenger `prev`) kommt auf den besten Zweig. `script_of` nennt das Skript einer
    /// frueheren Ausgabe (aus Bloecken vor diesem).
    pub fn join(&mut self, id: Hash256, h: u64, prev: Hash256, txs: &[Tx], script_of: &dyn Fn(&Hash256, u32) -> Option<Vec<u8>>) -> Result<(), String> {
        let mut rows: Vec<[u8; HKEY]> = Vec::new();
        // Ausgaben dieses Blocks, die ein spaeterer Eingang im selben Block ausgibt
        let mut here: std::collections::HashMap<(Hash256, u32), &[u8]> = std::collections::HashMap::new();
        for t in txs {
            for (n, o) in t.outputs.iter().enumerate() {
                here.insert((t.txid, n as u32), &o.script_pubkey);
                if !o.script_pubkey.is_empty() {
                    rows.push(hkey(&o.script_pubkey, h, &t.txid));
                }
            }
            if t.is_coinbase() {
                continue;
            }
            for i in &t.inputs {
                let s = here.get(&(i.prevout.txid, i.prevout.vout)).map(|s| s.to_vec()).or_else(|| script_of(&i.prevout.txid, i.prevout.vout));
                if let Some(s) = s.filter(|s| !s.is_empty()) {
                    rows.push(hkey(&s, h, &t.txid));
                }
            }
        }
        rows.sort_unstable();
        rows.dedup();
        let mut w = self.env.write_txn().map_err(e)?;
        let mut v = h.to_be_bytes().to_vec();
        v.extend_from_slice(&id.0);
        let mut rec = h.to_be_bytes().to_vec();
        rec.extend_from_slice(&prev.0);
        rec.extend_from_slice(&(txs.len() as u32).to_be_bytes());
        let mut added = 0i64;
        for t in txs {
            rec.extend_from_slice(&t.txid.0);
            if self.tx.get(&w, &t.txid.0).map_err(e)?.is_none() {
                added += 1;
            }
            self.tx.put(&mut w, &t.txid.0, &v).map_err(e)?;
        }
        rec.extend_from_slice(&(rows.len() as u32).to_be_bytes());
        for k in &rows {
            rec.extend_from_slice(k);
            self.hist.put(&mut w, k, &[]).map_err(e)?;
        }
        self.blk.put(&mut w, &id.0, &rec).map_err(e)?;
        self.add_txs(&mut w, added)?;
        self.set_tip(&mut w, h, &id)?;
        w.commit().map_err(e)
    }

    /// Der oberste Block `id` verlaesst den besten Zweig; der Index steht danach auf seinem Vorgaenger.
    /// Braucht die Kette nicht (alles steht im blk-Eintrag).
    pub fn undo(&mut self, id: Hash256) -> Result<(), String> {
        let mut w = self.env.write_txn().map_err(e)?;
        let (h, prev, txids, rows) = {
            let raw = self.blk.get(&w, &id.0).map_err(e)?.ok_or_else(|| format!("index: block {} not in the index", id.to_hex()))?;
            read_blk(raw).ok_or("index: unreadable block record")?
        };
        let mut gone = 0i64;
        for t in &txids {
            if self.tx.get(&w, &t.0).map_err(e)?.and_then(|v| hash_at(v, 8)) == Some(id) {
                self.tx.delete(&mut w, &t.0).map_err(e)?;
                gone += 1;
            }
        }
        for k in &rows {
            self.hist.delete(&mut w, k).map_err(e)?;
        }
        self.blk.delete(&mut w, &id.0).map_err(e)?;
        self.add_txs(&mut w, -gone)?;
        self.set_tip(&mut w, h.saturating_sub(1), &prev)?;
        w.commit().map_err(e)
    }

    pub fn tx(&self, txid: &Hash256) -> Option<(u64, Hash256)> {
        let r = self.read().ok()?;
        let v = self.tx.get(&r, &txid.0).ok()??;
        Some((u64_at(v, 0)?, hash_at(v, 8)?))
    }

    /// Verlauf eines Skripts, aelteste zuerst
    pub fn history(&self, script: &[u8]) -> Vec<(u64, Hash256)> {
        let Ok(r) = self.read() else { return Vec::new() };
        let p = sha256(script);
        let Ok(it) = self.hist.prefix_iter(&r, &p) else { return Vec::new() };
        it.filter_map(|x| x.ok()).filter_map(|(k, _)| Some((u64_at(k, 32)?, hash_at(k, 40)?))).collect()
    }

    pub fn txs(&self) -> usize {
        let Ok(r) = self.read() else { return 0 };
        self.meta.get(&r, b"txs").ok().flatten().and_then(|v| u64_at(v, 0)).unwrap_or(0) as usize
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

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("arcnode-index-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn join_and_undo_keep_the_index_to_the_best_branch_and_it_stays_on_disk() {
        let d = dir("join");
        let (b0, b1, b2) = (Hash256([0xb0; 32]), Hash256([0xb1; 32]), Hash256([0xb2; 32]));
        let mut ix = Index::open(&d).unwrap();
        assert!(ix.tip().is_none());
        ix.join(b1, 1, b0, &[tx(None, b"A", 1)], &|_, _| None).unwrap();
        assert_eq!(ix.history(b"A").len(), 1);
        // ausgegeben in Block 2: der Verlauf von A nennt beide, B die zweite
        let t2 = [tx(None, b"C", 2), tx(Some((Hash256([1; 32]), 0)), b"B", 3)];
        let s = |t: &Hash256, v: u32| (*t == Hash256([1; 32]) && v == 0).then(|| b"A".to_vec());
        ix.join(b2, 2, b1, &t2, &s).unwrap();
        assert_eq!(ix.history(b"A"), vec![(1, Hash256([1; 32])), (2, Hash256([3; 32]))]);
        assert_eq!(ix.history(b"B"), vec![(2, Hash256([3; 32]))]);
        assert_eq!(ix.tx(&Hash256([3; 32])), Some((2, b2)));
        assert_eq!((ix.txs(), ix.tip()), (3, Some((2, b2))));
        // wieder geoeffnet: alles noch da
        drop(ix);
        let mut ix = Index::open(&d).unwrap();
        assert_eq!((ix.txs(), ix.tip()), (3, Some((2, b2))));
        assert_eq!(ix.history(b"B").len(), 1);
        ix.undo(b2).unwrap();
        assert_eq!(ix.history(b"A").len(), 1);
        assert!(ix.history(b"B").is_empty());
        assert!(ix.tx(&Hash256([3; 32])).is_none());
        assert_eq!((ix.txs(), ix.tip()), (1, Some((1, b1))));
        ix.undo(b1).unwrap();
        assert_eq!((ix.txs(), ix.tip()), (0, Some((0, b0))));
        assert!(ix.undo(b1).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
