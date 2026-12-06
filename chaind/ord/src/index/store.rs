//! Der Ordinals-Zustand in der LMDB-Umgebung des ltcmain-Index (Kopie von chaind-omni store.rs): eine Tabelle `ord`
//! (Schluessel mit Vorsilbe je Art, Datenmodell in /state/log/ordinals-plan-2026-12-06.md) und ein Rueckweg `ord_undo`.
//! Jede Aenderung in einem Block schreibt vorher den alten Wert in den Rueckweg (Hoehe + laufende Nummer); disconnect
//! spielt ihn rueckwaerts ab (ord selbst nimmt Reorgs mit redb-Savepoints zurueck: gleiches Ergebnis).

use heed::types::Bytes;
use heed::{Database, Env, RoTxn, RwTxn};
use std::sync::atomic::{AtomicU32, Ordering};

pub struct Store {
    kv: Database<Bytes, Bytes>,
    undo: Database<Bytes, Bytes>,
    /// Bloecke bis hierhin sind gesetzt (BlockSink::set_settled): ihre Batches schreiben keinen Rueckweg
    settled: AtomicU32,
}

fn e(x: heed::Error) -> String {
    x.to_string()
}

impl Store {
    pub fn open(env: &Env, w: &mut RwTxn) -> Result<Store, String> {
        let kv = env.create_database(w, Some("ord")).map_err(e)?;
        let undo = env.create_database(w, Some("ord_undo")).map_err(e)?;
        Ok(Store { kv, undo, settled: AtomicU32::new(0) })
    }

    /// Eine weitere Tabelle mit eigenem Rueckweg in derselben Umgebung (ord-metaprotocols: `meta` / `meta_undo`)
    pub fn open_named(env: &Env, w: &mut RwTxn, kv: &str, undo: &str) -> Result<Store, String> {
        let kv = env.create_database(w, Some(kv)).map_err(e)?;
        let undo = env.create_database(w, Some(undo)).map_err(e)?;
        Ok(Store { kv, undo, settled: AtomicU32::new(0) })
    }

    /// Nur lesend an bestehende Tabellen haengen (Vergleichswerkzeug): legt nichts an
    pub fn open_ro(env: &Env, r: &RoTxn) -> Result<Store, String> {
        let kv = env.open_database(r, Some("ord")).map_err(e)?.ok_or("ord: Tabelle fehlt")?;
        let undo = env.open_database(r, Some("ord_undo")).map_err(e)?.ok_or("ord_undo: Tabelle fehlt")?;
        Ok(Store { kv, undo, settled: AtomicU32::new(0) })
    }

    pub fn get(&self, r: &RoTxn, key: &[u8]) -> Result<Option<Vec<u8>>, String> {
        Ok(self.kv.get(r, key).map_err(e)?.map(|v| v.to_vec()))
    }

    /// Alle Eintraege, in Schluessel-Reihenfolge (fuer Vergleiche in den Tests)
    #[cfg(test)]
    pub fn all(&self, r: &RoTxn) -> Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
        let mut out = Vec::new();
        for x in self.kv.iter(r).map_err(e)? {
            let (k, v) = x.map_err(e)?;
            out.push((k.to_vec(), v.to_vec()));
        }
        Ok(out)
    }

    /// Alle Eintraege mit dieser Vorsilbe, in Schluessel-Reihenfolge
    pub fn prefix(&self, r: &RoTxn, pre: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
        let mut out = Vec::new();
        for x in self.kv.prefix_iter(r, pre).map_err(e)? {
            let (k, v) = x.map_err(e)?;
            out.push((k.to_vec(), v.to_vec()));
        }
        Ok(out)
    }


    /// Eintraege mit start <= Schluessel < end, in Schluessel-Reihenfolge
    pub fn range(&self, r: &RoTxn, start: &[u8], end: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
        use std::ops::Bound;
        let mut out = Vec::new();
        if start >= end {
            return Ok(out);
        }
        let bounds = (Bound::Included(start), Bound::Excluded(end));
        for x in self.kv.range(r, &bounds).map_err(e)? {
            let (k, v) = x.map_err(e)?;
            out.push((k.to_vec(), v.to_vec()));
        }
        Ok(out)
    }

    /// Eintraege von `lower` (einschliesslich) bis `upper`, vorwaerts oder rueckwaerts; der Besucher beendet mit false
    pub fn visit(
        &self,
        r: &RoTxn,
        lower: &[u8],
        upper: std::ops::Bound<&[u8]>,
        rev: bool,
        f: &mut dyn FnMut(&[u8], &[u8]) -> Result<bool, String>,
    ) -> Result<(), String> {
        let bounds = (std::ops::Bound::Included(lower), upper);
        if rev {
            for x in self.kv.rev_range(r, &bounds).map_err(e)? {
                let (k, v) = x.map_err(e)?;
                if !f(k, v)? {
                    break;
                }
            }
        } else {
            for x in self.kv.range(r, &bounds).map_err(e)? {
                let (k, v) = x.map_err(e)?;
                if !f(k, v)? {
                    break;
                }
            }
        }
        Ok(())
    }

    /// Anzahl der Eintraege (LMDB-Statistik, ohne Lesen)
    pub fn len(&self, r: &RoTxn) -> Result<u64, String> {
        self.kv.len(r).map_err(e)
    }

    /// Der Rueckweg: (Bloecke, Bytes, niedrigste Hoehe)
    pub fn undo_stats(&self, r: &RoTxn) -> Result<(u64, u64, Option<u32>), String> {
        let (mut blocks, mut bytes, mut first, mut last) = (0u64, 0u64, None, None);
        for x in self.undo.iter(r).map_err(e)? {
            let (k, v) = x.map_err(e)?;
            let height = u32::from_be_bytes(k.get(..4).ok_or("ord: kaputter Rueckweg")?.try_into().unwrap());
            first.get_or_insert(height);
            if last != Some(height) {
                blocks += 1;
                last = Some(height);
            }
            bytes += v.len() as u64;
        }
        Ok((blocks, bytes, first))
    }

    /// Alle Eintraege, in Schluessel-Reihenfolge
    pub fn iter_all(&self, r: &RoTxn) -> Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
        let mut out = Vec::new();
        for x in self.kv.iter(r).map_err(e)? {
            let (k, v) = x.map_err(e)?;
            out.push((k.to_vec(), v.to_vec()));
        }
        Ok(out)
    }
    /// Aenderungen fuer den Block an `height` (mit Rueckweg)
    pub fn batch<'a, 't>(&'a self, w: &'a mut RwTxn<'t>, height: u32) -> Batch<'a, 't> {
        let log = height > self.settled.load(Ordering::Relaxed);
        Batch { s: self, w, height, seq: 0, log }
    }

    /// Plan Schritt 10.2: Bloecke bis `height` brauchen keinen Rueckweg (kein Reorg kommt dorthin)
    pub fn set_settled(&self, height: u32) {
        self.settled.store(height, Ordering::Relaxed);
    }

    /// Ein gesetzter Block (ohne Rueckweg) bekommt diese Marke im Rueckweg, damit ein Zuruecknehmen laut scheitert statt
    /// still nichts zu tun: Schluessel Hoehe + u32::MAX, leerer Wert. forget_block raeumt sie mit weg.
    fn mark_settled(&self, w: &mut RwTxn, height: u32) -> Result<(), String> {
        let mut k = height.to_be_bytes().to_vec();
        k.extend_from_slice(&u32::MAX.to_be_bytes());
        self.undo.put(w, &k, &[]).map_err(e)
    }

    /// Den Rueckweg eines alten Blocks vergessen (tiefer als der Index zuruecknehmen kann, braucht ihn keiner)
    pub fn forget_block(&self, w: &mut RwTxn, height: u32) -> Result<(), String> {
        let pre = height.to_be_bytes();
        let keys: Vec<Vec<u8>> = self.undo.prefix_iter(w, &pre).map_err(e)?.filter_map(|x| x.ok().map(|(k, _)| k.to_vec())).collect();
        for k in keys {
            self.undo.delete(w, &k).map_err(e)?;
        }
        Ok(())
    }

    /// Alle Rueckweg-Zeilen (nur Tests: Plan Schritt 10.2)
    #[cfg(test)]
    pub fn kv_entries(&self, r: &RoTxn) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.kv.iter(r).unwrap().map(|x| x.map(|(k, v)| (k.to_vec(), v.to_vec())).unwrap()).collect()
    }

    #[cfg(test)]
    pub fn undo_entries(&self, r: &RoTxn) -> Vec<(Vec<u8>, Vec<u8>)> {
        self.undo.iter(r).unwrap().map(|x| x.map(|(k, v)| (k.to_vec(), v.to_vec())).unwrap()).collect()
    }

    /// Den Block an `height` zuruecknehmen: die alten Werte rueckwaerts zurueckschreiben
    pub fn undo_block(&self, w: &mut RwTxn, height: u32) -> Result<(), String> {
        let pre = height.to_be_bytes();
        let mut log = Vec::new();
        for x in self.undo.prefix_iter(w, &pre).map_err(e)? {
            let (k, v) = x.map_err(e)?;
            if k.len() == 8 && k[4..] == u32::MAX.to_be_bytes() {
                return Err(format!("ord: Block {height} wurde ohne Rueckweg eingetragen (gesetzt); ein so tiefer Reorg braucht einen Neuaufbau"));
            }
            log.push((k.to_vec(), v.to_vec()));
        }
        for (k, v) in log.iter().rev() {
            let (key, old) = decode_undo(v).ok_or("ord: kaputter Rueckweg")?;
            match old {
                Some(o) => self.kv.put(w, key, o).map_err(e)?,
                None => {
                    self.kv.delete(w, key).map_err(e)?;
                }
            }
            self.undo.delete(w, k).map_err(e)?;
        }
        Ok(())
    }
}

/// Rueckweg-Eintrag: Schluessellaenge u16 BE, Schluessel, 1 + alter Wert oder 0 (gab es nicht)
fn encode_undo(key: &[u8], old: Option<&[u8]>) -> Vec<u8> {
    let mut v = Vec::with_capacity(3 + key.len() + old.map_or(0, |o| o.len()));
    v.extend_from_slice(&(key.len() as u16).to_be_bytes());
    v.extend_from_slice(key);
    match old {
        Some(o) => {
            v.push(1);
            v.extend_from_slice(o);
        }
        None => v.push(0),
    }
    v
}

fn decode_undo(v: &[u8]) -> Option<(&[u8], Option<&[u8]>)> {
    let n = u16::from_be_bytes(v.get(..2)?.try_into().ok()?) as usize;
    let key = v.get(2..2 + n)?;
    match *v.get(2 + n)? {
        0 => Some((key, None)),
        _ => Some((key, Some(&v[3 + n..]))),
    }
}

pub struct Batch<'a, 't> {
    s: &'a Store,
    pub w: &'a mut RwTxn<'t>,
    height: u32,
    seq: u32,
    /// false: der Block ist gesetzt, kein Rueckweg (nur die Marke beim ersten Schreiben)
    log: bool,
}

impl Batch<'_, '_> {
    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, String> {
        self.s.get(self.w, key)
    }

    pub fn prefix(&self, pre: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
        self.s.prefix(self.w, pre)
    }

    pub fn visit(
        &self,
        lower: &[u8],
        upper: std::ops::Bound<&[u8]>,
        rev: bool,
        f: &mut dyn FnMut(&[u8], &[u8]) -> Result<bool, String>,
    ) -> Result<(), String> {
        self.s.visit(self.w, lower, upper, rev, f)
    }

    fn log(&mut self, key: &[u8]) -> Result<(), String> {
        if !self.log {
            if self.seq == 0 && self.height > 0 {
                self.s.mark_settled(self.w, self.height)?;
                self.seq = 1;
            }
            return Ok(());
        }
        let old = self.s.kv.get(self.w, key).map_err(e)?.map(|v| v.to_vec());
        let mut k = self.height.to_be_bytes().to_vec();
        k.extend_from_slice(&self.seq.to_be_bytes());
        self.seq += 1;
        self.s.undo.put(self.w, &k, &encode_undo(key, old.as_deref())).map_err(e)
    }

    pub fn put(&mut self, key: &[u8], val: &[u8]) -> Result<(), String> {
        self.log(key)?;
        self.s.kv.put(self.w, key, val).map_err(e)
    }

    pub fn delete(&mut self, key: &[u8]) -> Result<(), String> {
        self.log(key)?;
        self.s.kv.delete(self.w, key).map_err(e)?;
        Ok(())
    }

    /// Schreiben OHNE Rueckweg: fuer das, was Omni Core nur im Speicher haelt und bei einer Reorg nicht zuruecksetzt
    /// (Ausschuettungs-Schwellen, Spezifikation 3c §11)
    pub fn put_raw(&mut self, key: &[u8], val: &[u8]) -> Result<(), String> {
        self.s.kv.put(self.w, key, val).map_err(e)
    }

    pub fn delete_raw(&mut self, key: &[u8]) -> Result<(), String> {
        self.s.kv.delete(self.w, key).map_err(e)?;
        Ok(())
    }
}

impl Store {
    /// Schreiben und Loeschen ohne Rueckweg (ausserhalb eines Blocks, z.B. nach dem Zuruecknehmen)
    pub fn put_raw(&self, w: &mut RwTxn, key: &[u8], val: &[u8]) -> Result<(), String> {
        self.kv.put(w, key, val).map_err(e)
    }

    pub fn delete_raw(&self, w: &mut RwTxn, key: &[u8]) -> Result<(), String> {
        self.kv.delete(w, key).map_err(e)?;
        Ok(())
    }

    /// clear_all_state fuer ein Neu-Einlesen: alles leeren (auch den ganzen Rueckweg) bis auf die Eintraege mit diesen
    /// Vorsilben
    pub fn clear_except(&self, w: &mut RwTxn, keep: &[&[u8]]) -> Result<(), String> {
        let mut gone = Vec::new();
        for x in self.kv.iter(w).map_err(e)? {
            let (k, _) = x.map_err(e)?;
            if !keep.iter().any(|p| k.starts_with(p)) {
                gone.push(k.to_vec());
            }
        }
        for k in gone {
            self.kv.delete(w, &k).map_err(e)?;
        }
        self.undo.clear(w).map_err(e)
    }
}

impl Store {
    /// Gibt es einen Eintrag mit dieser Vorsilbe? (ohne alle zu lesen)
    pub fn any(&self, r: &RoTxn, pre: &[u8]) -> Result<bool, String> {
        Ok(self.kv.prefix_iter(r, pre).map_err(e)?.next().is_some())
    }

    /// Die Eintraege mit dieser Vorsilbe von hinten (die letzten zuerst), hoechstens `max`
    pub fn prefix_rev(&self, r: &RoTxn, pre: &[u8], max: usize) -> Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
        let mut out = Vec::new();
        for x in self.kv.rev_prefix_iter(r, pre).map_err(e)? {
            if out.len() >= max {
                break;
            }
            let (k, v) = x.map_err(e)?;
            out.push((k.to_vec(), v.to_vec()));
        }
        Ok(out)
    }
}

impl Store {
    /// Wie viele Eintraege mit dieser Vorsilbe
    pub fn count(&self, r: &RoTxn, pre: &[u8]) -> Result<u64, String> {
        let mut n = 0;
        for x in self.kv.prefix_iter(r, pre).map_err(e)? {
            x.map_err(e)?;
            n += 1;
        }
        Ok(n)
    }
}
