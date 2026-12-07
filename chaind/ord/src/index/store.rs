//! Der Ordinals-Zustand in der LMDB-Umgebung des ltcmain-Index: eine Tabelle `ord` (Schluessel mit Vorsilbe je Art,
//! Datenmodell in /state/log/ordinals-plan-2026-12-06.md). Ohne Rueckweg (Nutzer 2026-12-06): der Ord-Index traegt
//! nur Bloecke mit `OrdSink::lag` Bestaetigungen ein, bis dorthin kommt kein Reorg (ein tieferer haelt laut an und
//! braucht einen Neuaufbau). ord selbst nimmt Reorgs mit redb-Savepoints zurueck; hier gibt es nichts zurueckzunehmen.

use heed::types::Bytes;
use heed::{Database, Env, RoTxn, RwTxn};

pub struct Store {
    kv: Database<Bytes, Bytes>,
}

fn e(x: heed::Error) -> String {
    x.to_string()
}

impl Store {
    pub fn open(env: &Env, w: &mut RwTxn) -> Result<Store, String> {
        Store::open_named(env, w, "ord")
    }

    /// Eine weitere Tabelle in derselben Umgebung (ord-metaprotocols: `ordmeta`)
    pub fn open_named(env: &Env, w: &mut RwTxn, kv: &str) -> Result<Store, String> {
        let kv = env.create_database(w, Some(kv)).map_err(e)?;
        Ok(Store { kv })
    }

    /// Nur lesend an eine bestehende Tabelle haengen (Vergleichswerkzeug): legt nichts an
    pub fn open_ro(env: &Env, r: &RoTxn) -> Result<Store, String> {
        Store::open_ro_named(env, r, "ord")
    }

    pub fn open_ro_named(env: &Env, r: &RoTxn, name: &str) -> Result<Store, String> {
        let kv = env.open_database(r, Some(name)).map_err(e)?.ok_or_else(|| format!("{name}: Tabelle fehlt"))?;
        Ok(Store { kv })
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

    /// Alle Eintraege, in Schluessel-Reihenfolge
    pub fn iter_all(&self, r: &RoTxn) -> Result<Vec<(Vec<u8>, Vec<u8>)>, String> {
        let mut out = Vec::new();
        for x in self.kv.iter(r).map_err(e)? {
            let (k, v) = x.map_err(e)?;
            out.push((k.to_vec(), v.to_vec()));
        }
        Ok(out)
    }

    /// Aenderungen fuer einen Block (die Hoehe nur noch als Angabe fuer Meldungen)
    pub fn batch<'a, 't>(&'a self, w: &'a mut RwTxn<'t>, _height: u32) -> Batch<'a, 't> {
        Batch { s: self, w }
    }
}

pub struct Batch<'a, 't> {
    s: &'a Store,
    pub w: &'a mut RwTxn<'t>,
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

    pub fn put(&mut self, key: &[u8], val: &[u8]) -> Result<(), String> {
        self.s.kv.put(self.w, key, val).map_err(e)
    }

    pub fn delete(&mut self, key: &[u8]) -> Result<(), String> {
        self.s.kv.delete(self.w, key).map_err(e)?;
        Ok(())
    }

    /// Wie `put` (frueher: ohne Rueckweg; es gibt keinen mehr)
    pub fn put_raw(&mut self, key: &[u8], val: &[u8]) -> Result<(), String> {
        self.put(key, val)
    }

    pub fn delete_raw(&mut self, key: &[u8]) -> Result<(), String> {
        self.delete(key)
    }
}

impl Store {
    /// Schreiben und Loeschen ausserhalb eines Blocks
    pub fn put_raw(&self, w: &mut RwTxn, key: &[u8], val: &[u8]) -> Result<(), String> {
        self.kv.put(w, key, val).map_err(e)
    }

    pub fn delete_raw(&self, w: &mut RwTxn, key: &[u8]) -> Result<(), String> {
        self.kv.delete(w, key).map_err(e)?;
        Ok(())
    }

    /// clear_all_state fuer ein Neu-Einlesen: alles leeren bis auf die Eintraege mit diesen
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
        Ok(())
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

