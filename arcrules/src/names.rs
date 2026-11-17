//! @names (dogecoin-arcade tags.py, state.py _tag): who holds which name, from claims and transfers on the chain.
use crate::{KIND_TRANSFER, ACTIVATION};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

#[derive(Default, Clone)]
pub struct Index {
    pub height: u64,
    pub hash: String,
    pub tags: BTreeMap<String, (String, String, u64)>, // tag -> (address, txid, height)
    pub by_addr: HashMap<String, String>,
    /// chaind: what this block changed (old values first); None in arcadeos-admin
    pub journal: Option<Journal>,
}

#[derive(Default, Clone)]
pub struct Journal {
    pub tags: BTreeMap<String, Option<(String, String, u64)>>,
    pub by_addr: BTreeMap<String, Option<String>>,
}

impl Index {
    pub fn from_value(v: &Value) -> Index {
        let mut ix = Index { height: ACTIVATION - 1, ..Default::default() };
        if let (Some(h), Some(hash), Some(t)) = (v["height"].as_u64(), v["hash"].as_str(), v["tags"].as_object()) {
            ix.height = h;
            ix.hash = hash.to_string();
            for (tag, e) in t {
                let (a, tx, ht) = (e[0].as_str().unwrap_or(""), e[1].as_str().unwrap_or(""), e[2].as_u64().unwrap_or(0));
                ix.tags.insert(tag.clone(), (a.into(), tx.into(), ht));
                ix.by_addr.insert(a.into(), tag.clone());
            }
        }
        ix
    }
    pub fn to_value(&self) -> Value {
        let tags: serde_json::Map<String, Value> = self.tags.iter().map(|(t, (a, tx, h))| (t.clone(), json!([a, tx, h]))).collect();
        json!({"height": self.height, "hash": self.hash, "tags": tags})
    }
    pub fn load(path: &PathBuf) -> Index {
        match std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
            Some(v) => Index::from_value(&v),
            None => Index { height: ACTIVATION - 1, ..Default::default() },
        }
    }
    pub fn save(&self, path: &PathBuf) {
        let tmp = path.with_extension("new");
        if std::fs::write(&tmp, self.to_value().to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
    fn j_tag(&mut self, t: &str) {
        if let Some(j) = self.journal.as_mut() {
            if !j.tags.contains_key(t) {
                j.tags.insert(t.to_string(), self.tags.get(t).cloned());
            }
        }
    }
    fn j_addr(&mut self, a: &str) {
        if let Some(j) = self.journal.as_mut() {
            if !j.by_addr.contains_key(a) {
                j.by_addr.insert(a.to_string(), self.by_addr.get(a).cloned());
            }
        }
    }

    pub fn undo(&mut self, j: &Journal) {
        for (t, old) in &j.tags {
            match old {
                Some(v) => {
                    self.tags.insert(t.clone(), v.clone());
                }
                None => {
                    self.tags.remove(t);
                }
            }
        }
        for (a, old) in &j.by_addr {
            match old {
                Some(v) => {
                    self.by_addr.insert(a.clone(), v.clone());
                }
                None => {
                    self.by_addr.remove(a);
                }
            }
        }
    }

    /// Rules as dogecoin-arcade state.py _tag
    pub fn apply(&mut self, kind: u8, tag: &str, sender: &str, reference: Option<&str>, txid: &str, height: u64) {
        // every row this may touch, before it changes
        self.j_tag(tag);
        self.j_addr(sender);
        if let Some(r) = reference {
            self.j_addr(r);
        }
        if let Some(old) = self.by_addr.get(sender).cloned() {
            self.j_tag(&old);
        }
        let held = self.tags.get(tag).map(|e| e.0.clone());
        if kind == KIND_TRANSFER {
            let Some(to) = reference else { return };
            if held.as_deref() != Some(sender) || to == sender || self.by_addr.contains_key(to) {
                return;
            }
            self.by_addr.remove(sender);
            self.tags.insert(tag.into(), (to.into(), txid.into(), height));
            self.by_addr.insert(to.into(), tag.into());
            return;
        }
        if held.is_some() {
            return; // taken (or already the sender's own)
        }
        if let Some(old) = self.by_addr.remove(sender) {
            self.tags.remove(&old); // a new name frees the old one
        }
        self.tags.insert(tag.into(), (sender.into(), txid.into(), height));
        self.by_addr.insert(sender.into(), tag.into());
    }
}

/// The receiver of a transfer (tx.py determine_reference): the only output address, or of several the last that is
/// not the sender's first (change) output
pub fn reference_of(addrs: &[String], sender: &str) -> Option<String> {
    match addrs.len() {
        0 => None,
        1 => Some(addrs[0].clone()),
        _ => {
            let mut r = None;
            let mut change_removed = false;
            for a in addrs {
                if a == sender && !change_removed {
                    change_removed = true;
                    continue;
                }
                r = Some(a.clone());
            }
            r
        }
    }
}
