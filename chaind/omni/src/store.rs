//! Der Omni-Zustand in der Datenbank des Index: eine Tabelle `omni` (Schluessel mit Vorsilbe je Art) und ein
//! Rueckweg `omni_undo`. Jede Aenderung in einem Block schreibt vorher den alten Wert in den Rueckweg
//! (Hoehe + laufende Nummer); disconnect spielt ihn rueckwaerts ab. So bleibt jede spaetere Etappe (Crowdsales, DEx, ...)
//! von selbst reorg-fest, ohne eigenen Rueckweg.

use chaind_core::kv::{self, Env, RoTxn, RwTxn, Table};

pub struct Store {
    kv: Table,
    undo: Table,
}

fn e(x: kv::Error) -> String {
    x.to_string()
}

impl Store {
    pub fn open(env: &Env, w: &mut RwTxn) -> Result<Store, String> {
        let kv = env.create_table(w, "omni").map_err(e)?;
        let undo = env.create_table(w, "omni_undo").map_err(e)?;
        Ok(Store { kv, undo })
    }

    /// Beim Aufholen (der eigene Omni-Index, crate::run): beide Tabellen fuer diese Schreib-Transaktion in den Speicher,
    /// wenn sie zusammen hoechstens `max` Bytes halten; dann fragt kein Lesen mehr die Platte. false = zu gross.
    pub fn hold(&self, w: &mut RwTxn, max: u64) -> Result<bool, String> {
        Ok(self.kv.hold(w, max).map_err(e)? && self.undo.hold(w, max).map_err(e)?)
    }

    /// Nur lesend an bestehende Tabellen haengen (Vergleichswerkzeug): legt nichts an
    pub fn open_ro(env: &Env) -> Result<Store, String> {
        let kv = env.open_table("omni").ok_or("omni: Tabelle fehlt")?;
        let undo = env.open_table("omni_undo").ok_or("omni_undo: Tabelle fehlt")?;
        Ok(Store { kv, undo })
    }

    pub fn get(&self, r: &RoTxn, key: &[u8]) -> Result<Option<Vec<u8>>, String> {
        self.kv.get(r, key).map_err(e)
    }

    /// Alle Eintraege, in Schluessel-Reihenfolge (fuer Vergleiche in den Tests)
    #[cfg(test)]
    pub fn all(&self, r: &RoTxn) -> Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
        let mut out = Vec::new();
        for x in self.kv.iter(r).map_err(e)? {
            let (k, v) = x.map_err(e)?;
            out.push((k, v));
        }
        Ok(out)
    }

    /// Alle Eintraege mit dieser Vorsilbe, in Schluessel-Reihenfolge
    pub fn prefix(&self, r: &RoTxn, pre: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
        let mut out = Vec::new();
        for x in self.kv.prefix_iter(r, pre).map_err(e)? {
            let (k, v) = x.map_err(e)?;
            out.push((k, v));
        }
        Ok(out)
    }

    /// Aenderungen fuer den Block an `height` (mit Rueckweg)
    pub fn batch<'a, 't>(&'a self, w: &'a mut RwTxn<'t>, height: u32) -> Batch<'a, 't> {
        Batch { s: self, w, height, seq: 0 }
    }

    /// Den Rueckweg eines alten Blocks vergessen (tiefer als der Index zuruecknehmen kann, braucht ihn keiner)
    pub fn forget_block(&self, w: &mut RwTxn, height: u32) -> Result<(), String> {
        let pre = height.to_be_bytes();
        let keys: Vec<Vec<u8>> = self.undo.prefix_iter(w, &pre).map_err(e)?.filter_map(|x| x.ok().map(|(k, _)| k)).collect();
        for k in keys {
            self.undo.delete(w, &k).map_err(e)?;
        }
        Ok(())
    }

    /// Den Block an `height` zuruecknehmen: die alten Werte rueckwaerts zurueckschreiben
    pub fn undo_block(&self, w: &mut RwTxn, height: u32) -> Result<(), String> {
        let pre = height.to_be_bytes();
        let mut log = Vec::new();
        for x in self.undo.prefix_iter(w, &pre).map_err(e)? {
            let (k, v) = x.map_err(e)?;
            log.push((k, v));
        }
        for (k, v) in log.iter().rev() {
            let (key, old) = decode_undo(v).ok_or("omni: kaputter Rueckweg")?;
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
}

impl Batch<'_, '_> {
    pub fn get(&self, key: &[u8]) -> Result<Option<Vec<u8>>, String> {
        self.s.get(self.w, key)
    }

    pub fn prefix(&self, pre: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
        self.s.prefix(self.w, pre)
    }

    fn log(&mut self, key: &[u8]) -> Result<(), String> {
        let old = self.s.kv.get(self.w, key).map_err(e)?;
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
                gone.push(k);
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
            out.push((k, v));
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
