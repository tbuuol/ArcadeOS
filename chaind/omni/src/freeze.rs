//! Etappe 3d: Einfrieren (71, 72, 185, 186; omnicore.cpp 321-405, tx.cpp 2393-2618) und Delegierte (73, 74; tx.cpp
//! 2621-2732, dbspinfo.cpp), Spezifikation /state/log/omni-state-3d-spec.md §3, §4.
//!
//! Schluessel:
//!   z + Property u32 BE + liveBlock u32 BE        -> (leer) Einfrieren erlaubt ab liveBlock (mehrere je Property moeglich)
//!   f + Adresse + 0 + Property u32 BE             -> (leer) eingefroren (state.rs)
//!   D + Property u32 BE                           -> Delegierter + Geschichte (JSON), "DE-<id>": live ohne Rueckweg
//!                                                    (Omni Core setzt DE- bei einer normalen Reorg nicht zurueck)
//! Der Frost-Stand (z, f) geht ueber den Rueckweg: er aendert sich nur durch 71/72/185/186, und eine Reorg darueber ist
//! in Omni Core ein volles Neu-Einlesen (dasselbe Ergebnis).

use crate::state::{k_addr, k_prop, Ctx, TxIn, R};
use serde_json::{json, Value};

pub(crate) fn k_delegate(prop: u32) -> Vec<u8> {
    k_prop(b'D', prop, &[])
}

impl Ctx<'_, '_, '_> {
    // -------------------------------------------------------------- Delegierte

    /// DE-<id>: {"delegate", "historical_delegates": [[Block, idx, Adresse oder ""], ...]} nach (Block, idx)
    pub(crate) fn delegate_entry(&self, prop: u32) -> R<Option<Value>> {
        Ok(self.b.get(&k_delegate(prop))?.and_then(|v| serde_json::from_slice(&v).ok()))
    }

    /// getDelegate(block) (dbspinfo.cpp 121-137): das Feld, dann die Geschichte bis zum ersten Eintrag hinter dem Block
    pub(crate) fn delegate_at(&self, prop: u32, block: u32) -> R<String> {
        let Some(d) = self.delegate_entry(prop)? else { return Ok(String::new()) };
        let mut out = d["delegate"].as_str().unwrap_or_default().to_string();
        for e in d["historical_delegates"].as_array().cloned().unwrap_or_default() {
            if e[0].as_i64().unwrap_or(0) > block as i64 {
                break;
            }
            out = e[2].as_str().unwrap_or_default().to_string();
        }
        Ok(out)
    }

    /// addDelegate/removeDelegate + updateSP: (Block, idx) -> Adresse ("" = entfernt), das Feld wird dieselbe Adresse
    fn set_delegate(&mut self, prop: u32, idx: usize, addr: &str) -> R<()> {
        let mut d = self.delegate_entry(prop)?.unwrap_or_else(|| json!({"delegate": "", "historical_delegates": []}));
        let mut hist: Vec<Value> = d["historical_delegates"].as_array().cloned().unwrap_or_default();
        let key = (self.height as i64, idx as i64);
        hist.retain(|e| (e[0].as_i64().unwrap_or(0), e[1].as_i64().unwrap_or(0)) != key);
        hist.push(json!([self.height, idx, addr]));
        hist.sort_by_key(|e| (e[0].as_i64().unwrap_or(0), e[1].as_i64().unwrap_or(0)));
        d["historical_delegates"] = json!(hist);
        d["delegate"] = json!(addr);
        self.b.put_raw(&k_delegate(prop), d.to_string().as_bytes())
    }

    /// Wer 55/185/186 darf: der Delegierte, wenn es einen gibt, sonst der Herausgeber (tx.cpp 2195-2210)
    pub(crate) fn may_issue(&self, prop: u32, issuer: Option<&str>, sender: &str) -> R<bool> {
        // OmniLite: nur der Herausgeber (D9)
        if self.lite() {
            return Ok(issuer == Some(sender));
        }
        let delegate = self.delegate_at(prop, self.height)?;
        Ok(if delegate.is_empty() { issuer == Some(sender) } else { delegate == sender })
    }

    /// Die gemeinsamen Pruefungen 1-3 von 71-74, 185, 186: (Code, Herausgeber)
    fn managed_checks(&self, t: &TxIn, prop: u32, tx_type: u16) -> R<Result<Option<String>, i32>> {
        if !self.type_allowed(self.height, prop, tx_type, t.version)? {
            return Ok(Err(-82022));
        }
        if !self.id_valid(prop) {
            return Ok(Err(-82024));
        }
        let Some(sp) = self.property(prop)? else { return Ok(Err(-82042)) };
        if sp["manual"].as_bool() != Some(true) {
            return Ok(Err(-82042));
        }
        Ok(Ok(sp["issuer"].as_str().map(String::from)))
    }

    /// Typ 73 (logicMath_AddDelegate): nur der Herausgeber; ein vorhandener Delegierter wird ersetzt
    pub(crate) fn add_delegate(&mut self, t: &TxIn, prop: u32) -> R<i32> {
        let issuer = match self.managed_checks(t, prop, 73)? {
            Ok(i) => i,
            Err(c) => return Ok(c),
        };
        if issuer.as_deref() != Some(t.sender) {
            return Ok(-82043);
        }
        if t.receiver.is_empty() {
            return Ok(-82045);
        }
        self.set_delegate(prop, t.idx, t.receiver)?;
        Ok(0)
    }

    /// Typ 74 (logicMath_RemoveDelegate): Herausgeber oder Delegierter; die Referenz muss der Delegierte sein
    pub(crate) fn remove_delegate(&mut self, t: &TxIn, prop: u32) -> R<i32> {
        let issuer = match self.managed_checks(t, prop, 74)? {
            Ok(i) => i,
            Err(c) => return Ok(c),
        };
        let delegate = self.delegate_at(prop, self.height)?;
        if issuer.as_deref() != Some(t.sender) && delegate != t.sender {
            return Ok(-82043);
        }
        if t.receiver.is_empty() {
            return Ok(-82045);
        }
        if t.receiver != delegate {
            return Ok(-82046);
        }
        self.set_delegate(prop, t.idx, "")?;
        Ok(0)
    }

    // -------------------------------------------------------------- Einfrieren

    /// Die Eintraege (Property, liveBlock) einer Property, aufsteigend
    fn freeze_entries(&self, prop: u32) -> R<Vec<u32>> {
        let pre = k_prop(b'z', prop, &[]);
        Ok(self.b.prefix(&pre)?.into_iter().map(|(k, _)| u32::from_be_bytes(k[5..9].try_into().unwrap())).collect())
    }

    /// isFreezingEnabled(p, block)
    pub(crate) fn freezing_enabled(&self, prop: u32, block: u32) -> R<bool> {
        Ok(self.freeze_entries(prop)?.iter().any(|live| block >= *live))
    }

    /// Typ 71 (logicMath_EnableFreezing): nur der Herausgeber; mit Feature 14 erst nach der Wartezeit
    pub(crate) fn enable_freezing(&mut self, t: &TxIn, prop: u32) -> R<i32> {
        let issuer = match self.managed_checks(t, prop, 71)? {
            Ok(i) => i,
            Err(c) => return Ok(c),
        };
        if issuer.as_deref() != Some(t.sender) {
            return Ok(-82043);
        }
        if self.freezing_enabled(prop, self.height)? {
            return Ok(-82049);
        }
        let live = if self.feature(crate::state::Rule::FreezeNotice, self.height)? { self.height as i64 + self.net.freeze_wait as i64 } else { self.height as i64 };
        self.b.put(&k_prop(b'z', prop, &(live as u32).to_be_bytes()), &[])?;
        Ok(0)
    }

    /// Typ 72 (logicMath_DisableFreezing, disableFreezing omnicore.cpp 347-372). Die asserts des C++: folgt auf ein
    /// aufgetautes Paar ein weiteres im Satz, oder bleibt ein zweiter Eintrag der Property, haelt Omni Core an (hier der
    /// Index); ist das aufgetaute Paar das letzte des Satzes (UB im C++), geht es weiter wie im Funktionstest.
    pub(crate) fn disable_freezing(&mut self, t: &TxIn, prop: u32) -> R<i32> {
        let issuer = match self.managed_checks(t, prop, 72)? {
            Ok(i) => i,
            Err(c) => return Ok(c),
        };
        if issuer.as_deref() != Some(t.sender) {
            return Ok(-82043);
        }
        if !self.freezing_enabled(prop, self.height)? {
            return Ok(-82047);
        }
        let entries = self.freeze_entries(prop)?;
        let live = *entries.last().expect("freezing enabled");
        self.b.delete(&k_prop(b'z', prop, &live.to_be_bytes()))?;
        let all = self.b.prefix(b"f")?;
        for (i, (k, _)) in all.iter().enumerate() {
            if u32::from_be_bytes(k[k.len() - 4..].try_into().unwrap()) != prop {
                continue;
            }
            self.b.delete(k)?;
            if i + 1 < all.len() {
                return Err(format!("omni: 72 #{prop}: assert(!isAddressFrozen) im C++ schlaegt fehl, Omni Core haelt hier an"));
            }
        }
        if entries.len() > 1 {
            return Err(format!("omni: 72 #{prop}: assert(!isFreezingEnabled) im C++ schlaegt fehl (zweiter Eintrag), Omni Core haelt hier an"));
        }
        Ok(0)
    }

    /// Typ 185/186 (logicMath_FreezeTokens/UnfreezeTokens): Delegierter, sonst Herausgeber; die Adresse aus der Nutzlast
    pub(crate) fn freeze_tokens(&mut self, t: &TxIn, prop: u32, address: &str, freeze: bool) -> R<i32> {
        let issuer = match self.managed_checks(t, prop, if freeze { 185 } else { 186 })? {
            Ok(i) => i,
            Err(c) => return Ok(c),
        };
        if !self.may_issue(prop, issuer.as_deref(), t.sender)? {
            return Ok(-82043);
        }
        if !self.freezing_enabled(prop, self.height)? {
            return Ok(-82047);
        }
        let key = k_addr(b'f', address, prop);
        let frozen = self.b.get(&key)?.is_some();
        if freeze {
            if frozen {
                return Ok(-82050);
            }
            self.b.put(&key, &[])?;
        } else {
            if !frozen {
                return Ok(-82048);
            }
            self.b.delete(&key)?;
        }
        Ok(0)
    }
}
