//! Der Omni-Stand (Spezifikationen /state/log/omni-state-3a-spec.md und -3b-spec.md, aus Omni Core master).
//! 3a: Guthaben (tally), Properties, der Exodus-Kauf (moneyman auf Regtest), Dev-OMNI, Typ 0 (Simple Send), 4 (Send All),
//! 50 (feste Property). 3b: Crowdsales (51, 53, Teilnahme per Versand, Ablauf am Blockbeginn), Send To Owners (3, v0),
//! verwaltete Properties (54, 55, 56) und Herausgeberwechsel (70). 3c (dex.rs, mdex.rs, fees.rs; -3c-spec.md): DEx 20/22
//! mit BTC-Zahlung und Ablauf der Annahmen, MetaDEx 25-28, Gebuehren-Topf, STO v1. 3d (activation.rs, nft.rs, freeze.rs;
//! -3d-spec.md): Aktivierungen 65533-65535 (die Hoehen kommen aus dem Stand), eindeutige Tokens 5/201 und ihre
//! Zuteilung, Einfrieren 71/72/185/186, Delegierte 73/74, Typ 200.
//!
//! Laeuft als BlockSink im Durchlauf des Index (selbe LMDB-Transaktion). Reorgs wie Omni Core (Entscheidung des Nutzers
//! 2026-12-02): was Omni Core aus dem Stand am Abzweig laedt, geht ueber den Rueckweg (store.rs); was es bei einer
//! normalen Reorg stehen laesst (Schwellen, Buch-Eintraege, NFT-Bereiche, DE-/UE-, Aktivierungen), liegt live ohne
//! Rueckweg. Eine Reorg ueber 71/72/185/186 ist in Omni Core ein volles Neu-Einlesen (clear_all_state, dann ab dem
//! Omni-Start neu): hier Weg 2 (pending_work), in Stuecken, aus den rohen Bloecken und den gemerkten Eingaengen (`I`);
//! der Index traegt so lange keine neuen Bloecke ein (Plan /state/log/omni-index-plan-2026-12-02.md).
//!
//! Schluessel in der Tabelle `omni`:
//!   b + Adresse + 0 + Property u32 BE  -> [Guthaben, Verkaufs-Reserve, Annahme-Reserve, MetaDEx-Reserve] je i64 BE
//!   o + Property u32 BE + Adresse      -> (leer) Adresse hat einen Eintrag fuer die Property (Eigentuemer fuer STO)
//!   n + Property u32 BE                -> i64 BE, alle Einheiten der Property (getTotalTokens ohne Gebuehren-Topf)
//!   p + Property u32 BE                -> Property (JSON)
//!   c + Adresse                        -> laufender Crowdsale dieses Herausgebers (JSON)
//!   x + Property u32 BE + txid         -> Teilnahme [eingezahlt, Zeit, Nutzer, Herausgeber] / Zuteilung [zugeteilt, entzogen]
//!   i + txid                           -> Property u32 BE, die diese Transaktion angelegt hat
//!   t + txid                           -> Omni-Transaktion (JSON)
//!   h + Hoehe u32 BE                   -> die Omni-Transaktionen des Blocks (JSON-Liste der txids)
//!   f + Adresse + 0 + Property u32 BE  -> eingefroren (leer; erst Etappe 3d schreibt es)
//!   g                                  -> naechste Property-Nummern und Dev-OMNI bisher (JSON)
//!   d + Verkaeufer + 0 + Property u32 BE           -> DEx-Angebot (JSON)
//!   a + Verkaeufer + 0 + Property u32 BE + Kaeufer -> DEx-Annahme (JSON)
//!   m + Property u32 BE + Preis (24 Bytes) + Block u32 BE + idx u32 BE -> MetaDEx-Order (JSON), sortiert wie das Buch
//!   F + Property u32 BE                -> Gebuehren-Topf, i64 BE
//!   T + Property u32 BE                -> Ausschuettungs-Schwelle, i64 BE (OHNE Rueckweg: Omni Core haelt sie im Speicher)
//!   E + Property u32 BE                -> die Property hat einen Eintrag im MetaDEx-Buch (OHNE Rueckweg, nach Reorg neu)
//!   A                                  -> Aktivierungs-Stand (JSON: Parameter, ausstehend, erledigt, Hinweise), live
//!   N + Property + Art + Anfang + Ende -> NFT-Bereich (nft.rs), live
//!   U + Property u32 BE                -> (leer) Property ist eindeutig ("UE-<id>"), live
//!   D + Property u32 BE                -> Delegierter + Geschichte ("DE-<id>", freeze.rs), live
//!   z + Property u32 BE + liveBlock    -> Einfrieren erlaubt ab liveBlock (freeze.rs)
//!   I + txid                           -> die Eingaenge (Skript, Betrag) einer Transaktion mit Omni-Klasse (Weg 1 merkt sie,
//!                                         Weg 2 liest sie; ohne Rueckweg, bleiben beim Neu-Einlesen)
//!   !r                                 -> eine Reorg ueber 71/72/185/186: Neu-Einlesen steht an (ohne Rueckweg)
//!   !p                                 -> Neu-Einlesen laeuft: der naechste Block, u32 BE (ohne Rueckweg)
//!   w + Adresse + 0 + Hoehe u32 BE + idx u32 BE -> txid: der Verlauf je Adresse (omni_listtransactions, rpc.rs), mit
//!                                         Rueckweg wie `t`, nicht im Konsens-Hash. Zugeordnet wird, was OmniLites
//!                                         Wallet-Sicht zeigt (walletfetchtxs.cpp: jede Omni-Transaktion, die die Wallet
//!                                         belastet oder bezahlt, plus die STO-Empfaenge aus dem STO-Verzeichnis): die
//!                                         Adressen aller Eingaenge und aller Ausgaenge (decode::destination: P2PKH, P2SH
//!                                         in Omni-Form, P2PK als P2PKH) und die STO-Empfaenger (rec.sto.receivers)
//!   !v                                 -> Schema der Zusatz-Schluessel (SCHEMA, u32 BE, ohne Rueckweg): ein Stand ohne den
//!                                         aktuellen Wert wird beim Oeffnen einmal neu eingelesen (Weg 2), damit `w`
//!                                         vom Omni-Start an da ist
use crate::crowd;
use crate::decode::{self, Kind, Parsed};
use crate::params::OmniNet;
use crate::payload::{interpret, Body, Sp};
use crate::store::{Batch, Store};
use arcade_chain::{Block, Tx};
use chaind_core::mempool::Coin;
use chaind_core::sink::BlockSource;
use chaind_core::kv::{Env, RoTxn, RwTxn};
use std::time::{Duration, Instant};
use serde_json::{json, Value};
use std::sync::OnceLock;

pub const OMNI: u32 = 1;
pub const TOMNI: u32 = 2;
/// die erste Property des Test-Oekosystems, die angelegt wird (0x80000000-2 werden nie vergeben)
pub const TEST_ECO_FIRST: u32 = 0x8000_0003;
/// MAX_INT_8_BYTES
pub const MAX_AMOUNT: u64 = i64::MAX as u64;
/// so tief kann der Index zuruecknehmen (chaind-ltc UNDO_KEEP); aelterer Rueckweg wird vergessen
pub const UNDO_KEEP: u32 = 300;

pub(crate) const BALANCE: usize = 0;
pub(crate) const SELLOFFER: usize = 1;
pub(crate) const ACCEPT: usize = 2;
pub(crate) const METADEX: usize = 3;

pub fn is_test_eco(p: u32) -> bool {
    p == TOMNI || p >= TEST_ECO_FIRST
}

pub fn is_main_eco(p: u32) -> bool {
    p != 0 && !is_test_eco(p)
}

// ------------------------------------------------------------------ Schluessel

pub(crate) fn k_addr(pre: u8, addr: &str, prop: u32) -> Vec<u8> {
    let mut k = Vec::with_capacity(addr.len() + 6);
    k.push(pre);
    k.extend_from_slice(addr.as_bytes());
    k.push(0);
    k.extend_from_slice(&prop.to_be_bytes());
    k
}

fn k_addr_all(addr: &str) -> Vec<u8> {
    let mut k = vec![b'b'];
    k.extend_from_slice(addr.as_bytes());
    k.push(0);
    k
}

pub(crate) fn k_id(pre: u8, id: &[u8]) -> Vec<u8> {
    let mut k = vec![pre];
    k.extend_from_slice(id);
    k
}

pub(crate) fn k_prop(pre: u8, prop: u32, rest: &[u8]) -> Vec<u8> {
    let mut k = vec![pre];
    k.extend_from_slice(&prop.to_be_bytes());
    k.extend_from_slice(rest);
    k
}

pub fn tally_decode(v: &[u8]) -> [i64; 4] {
    let mut t = [0i64; 4];
    for (i, x) in t.iter_mut().enumerate() {
        *x = v.get(i * 8..i * 8 + 8).map(|b| i64::from_be_bytes(b.try_into().unwrap())).unwrap_or(0);
    }
    t
}

fn tally_encode(t: &[i64; 4]) -> Vec<u8> {
    t.iter().flat_map(|x| x.to_be_bytes()).collect()
}

/// Die globalen Zaehler (persistence.cpp write_globals_state)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Globals {
    pub next_main: u32,
    pub next_test: u32,
    pub exodus_prev: i64,
}

impl Default for Globals {
    fn default() -> Self {
        Globals { next_main: 3, next_test: TEST_ECO_FIRST, exodus_prev: 0 }
    }
}

fn globals_from(v: Option<Vec<u8>>) -> Globals {
    let Some(v) = v else { return Globals::default() };
    let j: Value = serde_json::from_slice(&v).unwrap_or(Value::Null);
    Globals {
        next_main: j["next_main"].as_u64().unwrap_or(3) as u32,
        next_test: j["next_test"].as_u64().unwrap_or(TEST_ECO_FIRST as u64) as u32,
        exodus_prev: j["exodus_prev"].as_i64().unwrap_or(0),
    }
}

pub(crate) fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

// ------------------------------------------------------------------ Regeln

/// Die Parameter von rules.h (MSC_*_BLOCK, *_FEATURE_BLOCK); welche Werte gelten, steht in activation.rs (je Netz, und was
/// 65534/65533 daraus machen)
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rule {
    ClassC,
    Alert,
    Send,
    SendAll,
    Sp,
    ManualSp,
    Sto,
    StoV1,
    GrantEffects,
    Crossover,
    NonFungible,
    Delegated,
    Dex,
    MetaDex,
    DexMath,
    TradeAllPairs,
    Fees,
    FreeDex,
    FreezeNotice,
    AnyData,
    Bet,
    /// OmniLite: NONFUNGIBLETOKEN_ISSUER_DATA (Feature 18)
    NftIssuer,
}

/// Was eine Transaktion mitbringt
pub(crate) struct TxIn<'s> {
    pub(crate) txid: &'s str,
    pub(crate) idx: usize,
    pub(crate) version: u16,
    pub(crate) sender: &'s str,
    pub(crate) receiver: &'s str,
}

/// Ein Block in Arbeit: Aenderungen mit Rueckweg
pub(crate) struct Ctx<'a, 'b, 't> {
    pub(crate) b: &'b mut Batch<'a, 't>,
    pub(crate) net: &'static OmniNet,
    pub(crate) g: Globals,
    pub(crate) height: u32,
    pub(crate) time: u32,
    pub(crate) block_hash: String,
}

pub(crate) type R<T> = Result<T, String>;

impl Ctx<'_, '_, '_> {
    /// Rechnet dieses Netz nach OmniLite 0.18.1 (Spezifikation omni-omnilite-spec.md)?
    pub(crate) fn lite(&self) -> bool {
        self.net.rules == crate::params::Rules::OmniLite
    }

    /// Der Code, wenn eine NFT-Property abgelehnt wird: Omni Core -82027, OmniLite -85021 (D7)
    pub(crate) fn nft_reject(&self) -> i32 {
        if self.lite() { -85021 } else { -82027 }
    }

    pub(crate) fn tally(&self, addr: &str, prop: u32) -> R<[i64; 4]> {
        Ok(self.b.get(&k_addr(b'b', addr, prop))?.map(|v| tally_decode(&v)).unwrap_or([0; 4]))
    }

    pub(crate) fn balance(&self, addr: &str, prop: u32) -> R<i64> {
        Ok(self.tally(addr, prop)?[BALANCE])
    }

    pub(crate) fn frozen(&self, addr: &str, prop: u32) -> R<bool> {
        Ok(self.b.get(&k_addr(b'f', addr, prop))?.is_some())
    }

    /// Alle Einheiten einer Property (Summe aller Plaetze ueber alle Adressen)
    pub(crate) fn units(&self, prop: u32) -> R<i64> {
        Ok(self.b.get(&k_prop(b'n', prop, &[]))?.and_then(|v| v.try_into().ok()).map(i64::from_be_bytes).unwrap_or(0))
    }

    /// update_tally_map(BALANCE)
    pub(crate) fn add(&mut self, addr: &str, prop: u32, amount: i64) -> R<()> {
        self.add_slot(addr, prop, BALANCE, amount)
    }

    /// update_tally_map (tally.cpp updateMoney): 0 und Ueberlauf und ein negativer Platz sind Fehler im Ablauf (im C++
    /// assert), sie halten den Index an; eine BALANCE-Abbuchung von eingefrorenem auch. Fuehrt die Summe aller vier Plaetze
    /// (n) und den Eigentuemer-Index (o) mit.
    pub(crate) fn add_slot(&mut self, addr: &str, prop: u32, slot: usize, amount: i64) -> R<()> {
        if amount == 0 {
            return Err(format!("omni: Betrag 0 fuer {addr} #{prop}"));
        }
        if slot == BALANCE && amount < 0 && self.frozen(addr, prop)? {
            return Err(format!("omni: Abbuchung von eingefrorenem {addr} #{prop}"));
        }
        let key = k_addr(b'b', addr, prop);
        let old = self.b.get(&key)?;
        let mut t = old.as_deref().map(tally_decode).unwrap_or([0; 4]);
        let now = t[slot].checked_add(amount).filter(|n| *n >= 0).ok_or_else(|| format!("omni: Platz {slot} {addr} #{prop} wuerde {} + {amount}", t[slot]))?;
        t[slot] = now;
        self.b.put(&key, &tally_encode(&t))?;
        if old.is_none() {
            self.b.put(&k_prop(b'o', prop, addr.as_bytes()), &[])?;
        }
        let n = self.units(prop)?.checked_add(amount).filter(|n| *n >= 0).ok_or_else(|| format!("omni: Summe #{prop} ueberlaeuft"))?;
        self.b.put(&k_prop(b'n', prop, &[]), &n.to_be_bytes())
    }

    /// Alle Properties einer Adresse mit Eintrag (auch 0), aufsteigend
    fn props_of(&self, addr: &str) -> R<Vec<(u32, [i64; 4])>> {
        let pre = k_addr_all(addr);
        Ok(self
            .b
            .prefix(&pre)?
            .into_iter()
            .filter_map(|(k, v)| Some((u32::from_be_bytes(k.get(pre.len()..pre.len() + 4)?.try_into().ok()?), tally_decode(&v))))
            .collect())
    }

    /// Alle Adressen mit Eintrag fuer eine Property
    pub(crate) fn owners_of(&self, prop: u32) -> R<Vec<String>> {
        let pre = k_prop(b'o', prop, &[]);
        Ok(self.b.prefix(&pre)?.into_iter().map(|(k, _)| text(&k[pre.len()..])).collect())
    }

    /// getSP: der Eintrag, dazu "unique" aus UE- und der Delegierte aus DE- (dbspinfo.cpp 330-396)
    pub(crate) fn property(&self, id: u32) -> R<Option<Value>> {
        let Some(mut p) = self.b.get(&k_id(b'p', &id.to_be_bytes()))?.and_then(|v| serde_json::from_slice::<Value>(&v).ok()) else { return Ok(None) };
        overlay(&mut p, self.b.get(&k_prop(b'U', id, &[]))?.is_some(), self.delegate_entry(id)?);
        Ok(Some(p))
    }

    /// updateSP: der Eintrag ohne das, was in UE-/DE- steht
    fn put_property(&mut self, id: u32, p: &Value) -> R<()> {
        let mut p = p.clone();
        if let Some(o) = p.as_object_mut() {
            for k in ["unique", "delegate", "historical_delegates"] {
                o.remove(k);
            }
        }
        self.b.put(&k_id(b'p', &id.to_be_bytes()), p.to_string().as_bytes())
    }

    /// Herausgeber (getIssuer am laufenden Block = das Feld; 1 und 2: Exodus)
    pub(crate) fn issuer(&self, id: u32) -> R<Option<String>> {
        if id == OMNI || id == TOMNI {
            return Ok(Some(self.net.exodus.to_string()));
        }
        Ok(self.property(id)?.and_then(|p| p["issuer"].as_str().map(String::from)))
    }

    /// isPropertyNonFungible: es gibt sie und sie ist "unique" (eine fehlende gilt als nicht-NFT)
    pub(crate) fn is_nft(&self, id: u32) -> R<bool> {
        Ok(self.property(id)?.is_some_and(|p| p["unique"].as_bool() == Some(true)))
    }

    /// isPropertyDivisible: ohne Eintrag teilbar (auch 1, 2), sonst Typ 2, 66, 130
    fn is_divisible(&self, id: u32) -> R<bool> {
        Ok(match self.property(id)? {
            None => true,
            Some(p) => matches!(p["prop_type"].as_u64(), Some(2 | 66 | 130)),
        })
    }

    /// getTotalTokens (omnicore.cpp 425-463): 0 fuer eine Property, die es nicht gibt (1 und 2 gibt es immer, nicht fest);
    /// eine feste ihre Anzahl; sonst alle vier Plaetze ueber alle Adressen plus der Gebuehren-Topf
    pub(crate) fn total_tokens(&self, id: u32) -> R<i64> {
        if id != OMNI && id != TOMNI {
            let Some(p) = self.property(id)? else { return Ok(0) };
            if p["fixed"].as_bool() == Some(true) {
                return Ok(p["num_tokens"].as_i64().unwrap_or(0));
            }
        }
        Ok(self.units(id)? + self.fee_cache(id)?)
    }

    /// IsPropertyIdValid: nicht 0 und kleiner als die naechste Nummer ihres Oekosystems
    pub(crate) fn id_valid(&self, id: u32) -> bool {
        id != 0 && if id < TEST_ECO_FIRST { id < self.g.next_main } else { id < self.g.next_test }
    }

    fn next_id(&mut self, ecosystem: u8) -> u32 {
        if ecosystem == 1 {
            self.g.next_main += 1;
            self.g.next_main - 1
        } else {
            self.g.next_test += 1;
            self.g.next_test - 1
        }
    }

    fn crowd(&self, addr: &str) -> R<Option<Value>> {
        Ok(self.b.get(&k_id(b'c', addr.as_bytes()))?.and_then(|v| serde_json::from_slice(&v).ok()))
    }

    // -------------------------------------------------------------- Exodus, Dev-OMNI

    /// HandleExodusPurchase + TXExodusFundraiser
    fn purchase(&mut self, tx: &Tx, sender: &str) -> R<()> {
        let (height, time) = (self.height, self.time);
        let Some(sale) = self.net.sale else { return Ok(()) };
        if !(self.net.test || height <= sale.last) {
            return Ok(());
        }
        let Some(v) = crate::base58::decode_check(self.net.sale_address(height)) else { return Ok(()) };
        // nur der erste Ausgang an die Kauf-Adresse
        let invested = tx.outputs.iter().find(|o| matches!(decode::kind(&o.script_pubkey), Some(Kind::P2pkh(h)) if v[0] == self.net.p2pkh && v[1..] == h[..])).map(|o| o.value as i64).unwrap_or(0);
        if invested <= 0 || height < self.net.start || height > sale.last {
            return Ok(());
        }
        let left = sale.deadline.wrapping_sub(time) as i32;
        let bonus_pct = sale.bonus_per_week * left as f64 / 604_800.0;
        let bonus = 1.0 + bonus_pct.max(0.0);
        let generated = ((sale.reward * invested) as f64 * bonus).round() as i64;
        if generated > 0 {
            self.add(sender, OMNI, generated)?;
            self.add(sender, TOMNI, generated)?;
        }
        Ok(())
    }

    /// calculate_and_update_devmsc, am Ende jedes Blocks
    fn dev_omni(&mut self) -> R<()> {
        const START: u32 = 1_377_993_874;
        const ALL: i64 = 5_631_623_576_222;
        let time = self.time;
        if time < START {
            return Ok(());
        }
        let years = (time - START) as f64 / 31_556_926.0;
        let part = 1.0 - 0.5f64.powf(years);
        let devmsc = (ALL as f64 * part).abs().round() as u64 as i64;
        let delta = devmsc - self.g.exodus_prev;
        if delta < 0 || devmsc > ALL || devmsc < 0 {
            return Ok(());
        }
        if delta > 0 {
            let ex = self.net.exodus;
            self.add(ex, OMNI, delta)?;
            self.g.exodus_prev = devmsc;
        }
        // omnicore.cpp 573
        self.notify(OMNI)
    }

    // -------------------------------------------------------------- Crowdsales

    /// logicHelper_CrowdsaleParticipation (tx.cpp 1100-1176): nach einem Versand (0) oder einer Zuteilung (55) an einen
    /// Herausgeber mit laufendem Crowdsale fuer genau diese Property. Gibt, was dabei herauskam.
    fn participate(&mut self, t: &TxIn, property: u32, amount: i64) -> R<Option<Value>> {
        let Some(mut c) = self.crowd(t.receiver)? else { return Ok(None) };
        if c["property_desired"].as_u64() != Some(property as u64) {
            return Ok(None);
        }
        let id = c["property"].as_u64().unwrap_or(0) as u32;
        let mut sp = self.property(id)?.ok_or_else(|| format!("omni: Crowdsale ohne Property #{id}"))?;
        let inflate = !self.is_divisible(property)?;
        let total = self.total_tokens(id)?;
        let (user, issuer, close) = crowd::fundraiser(
            inflate,
            amount,
            sp["early_bird"].as_u64().unwrap_or(0) as u8,
            sp["deadline"].as_i64().unwrap_or(0),
            self.time as i64,
            sp["num_tokens"].as_i64().unwrap_or(0),
            sp["percentage"].as_u64().unwrap_or(0) as u8,
            total,
        )?;
        c["user_created"] = json!(c["user_created"].as_i64().unwrap_or(0) + user);
        c["issuer_created"] = json!(c["issuer_created"].as_i64().unwrap_or(0) + issuer);
        self.b.put(&k_prop(b'x', id, t.txid.as_bytes()), json!([amount, self.time, user, issuer]).to_string().as_bytes())?;
        if user > 0 {
            self.add(t.sender, id, user)?;
        }
        if issuer > 0 {
            self.add(t.receiver, id, issuer)?;
        }
        // tx.cpp 1163
        self.notify(id)?;
        if close {
            // eraseMaxedCrowdsale: voll, ohne verpassten Bonus
            sp["close_early"] = json!(true);
            sp["max_tokens"] = json!(true);
            sp["time_closed"] = json!(self.time);
            self.put_property(id, &sp)?;
            self.b.delete(&k_id(b'c', t.receiver.as_bytes()))?;
        } else {
            self.b.put(&k_id(b'c', t.receiver.as_bytes()), c.to_string().as_bytes())?;
        }
        Ok(Some(json!({"property": id, "user_tokens": user, "issuer_tokens": issuer, "closed_max": close})))
    }

    /// Ein Crowdsale endet (53 oder Ablauf): verpasster Herausgeber-Bonus, Felder der Property, Crowdsale weg
    fn end_crowd(&mut self, addr: &str, c: &Value, closed_by: Option<&str>) -> R<i64> {
        let id = c["property"].as_u64().unwrap_or(0) as u32;
        let mut sp = self.property(id)?.ok_or_else(|| format!("omni: Crowdsale ohne Property #{id}"))?;
        let missed = crowd::missed_bonus(sp["percentage"].as_u64().unwrap_or(0) as u8, c["user_created"].as_i64().unwrap_or(0), c["issuer_created"].as_i64().unwrap_or(0))?;
        sp["missed_tokens"] = json!(missed);
        if let Some(txid) = closed_by {
            sp["close_early"] = json!(true);
            sp["time_closed"] = json!(self.time);
            sp["txid_close"] = json!(txid);
        }
        self.put_property(id, &sp)?;
        if missed > 0 {
            let issuer = sp["issuer"].as_str().unwrap_or_default().to_string();
            self.add(&issuer, id, missed)?;
        }
        self.b.delete(&k_id(b'c', addr.as_bytes()))?;
        Ok(missed)
    }

    /// eraseExpiredCrowdsale am Blockbeginn: Blockzeit echt groesser als der Schluss
    fn expire_crowds(&mut self) -> R<()> {
        for (k, v) in self.b.prefix(b"c")? {
            let c: Value = serde_json::from_slice(&v).map_err(|e| e.to_string())?;
            if self.time as i64 > c["deadline"].as_i64().unwrap_or(i64::MAX) {
                self.end_crowd(&text(&k[1..]), &c, None)?;
            }
        }
        Ok(())
    }

    // -------------------------------------------------------------- Typen

    /// Typ 0 (logicMath_SimpleSend), danach die Crowdsale-Teilnahme
    fn simple_send(&mut self, t: &TxIn, property: u32, amount: u64, rec: &mut Value) -> R<i32> {
        if !self.type_allowed(self.height, property, 0, t.version)? {
            return Ok(-60022);
        }
        if self.is_nft(property)? {
            return Ok(self.nft_reject());
        }
        if amount == 0 || amount > MAX_AMOUNT {
            return Ok(-60023);
        }
        if !self.id_valid(property) {
            return Ok(-60024);
        }
        if self.balance(t.sender, property)? < amount as i64 {
            return Ok(-60025);
        }
        self.add(t.sender, property, -(amount as i64))?;
        self.add(t.receiver, property, amount as i64)?;
        if let Some(p) = self.participate(t, property, amount as i64)? {
            rec["crowdsale"] = p;
        }
        Ok(0)
    }

    /// Typ 3 (logicMath_SendToOwners), Version 0 und 1 (Gebuehr in den Gebuehren-Topf)
    fn send_to_owners(&mut self, t: &TxIn, property: u32, amount: u64, distribution: Option<u32>, rec: &mut Value) -> R<Option<i32>> {
        if !self.type_allowed(self.height, property, 3, t.version)? {
            return Ok(Some(-50022));
        }
        if self.is_nft(property)? {
            return Ok(Some(self.nft_reject()));
        }
        if amount == 0 || amount > MAX_AMOUNT {
            return Ok(Some(-50023));
        }
        if !self.id_valid(property) {
            return Ok(Some(-50024));
        }
        if t.version > 0 && !self.id_valid(distribution.unwrap_or(0)) {
            return Ok(Some(-50024));
        }
        if self.balance(t.sender, property)? < amount as i64 {
            return Ok(Some(-50025));
        }
        let distribute_to = if t.version > 0 { distribution.unwrap_or(0) } else { property };
        let receivers = self.sto_receivers(t.sender, distribute_to, amount as i64)?;
        if receivers.is_empty() {
            return Ok(Some(-50026));
        }
        let fee_property = if is_test_eco(property) { TOMNI } else { OMNI };
        let fee = receivers.len() as i64 * if t.version == 0 { 1 } else { 1000 };
        if fee_property != property {
            if self.balance(t.sender, fee_property)? < fee {
                return Ok(Some(-50027));
            }
        } else if (amount as i64).checked_add(fee).is_none_or(|need| self.balance(t.sender, fee_property).is_ok_and(|b| b < need)) {
            return Ok(Some(-50028));
        }
        // Gebuehr: v0 verbrannt, v1 in den Gebuehren-Topf (der dabei gleich ausschuetten kann); dann die Anteile
        // (groesster Betrag zuerst, bei gleichem die kleinere Adresse)
        self.add(t.sender, fee_property, -fee)?;
        // OmniLite: kein Gebuehren-Topf, auch v1 verbrennt (D10)
        if t.version > 0 && !self.lite() {
            if let Some(d) = self.add_fee(fee_property, fee)? {
                rec["fee_distribution"] = d;
            }
        }
        let mut list = Vec::new();
        for (addr, will) in &receivers {
            self.add(t.sender, property, -will)?;
            self.add(addr, property, *will)?;
            list.push(json!([addr, will]));
        }
        rec["sto"] = json!({"fee_property": fee_property, "fee": fee, "receivers": list});
        if t.version == 0 {
            self.notify(OMNI)?;
        }
        Ok(Some(0))
    }

    /// STO_GetReceivers (sto.cpp 35-109): ohne den Absender, je aufgerundet, die groessten Eigentuemer zuerst (bei
    /// gleichem Bestand die kleinere Adresse); Rueckgabe in der Reihenfolge, in der das C++ bucht (Betrag absteigend,
    /// Adresse aufsteigend)
    pub(crate) fn sto_receivers(&self, sender: &str, property: u32, amount: i64) -> R<Vec<(String, i64)>> {
        let mut owners = Vec::new();
        let mut total: i128 = 0;
        for a in self.owners_of(property)? {
            if a == sender {
                continue;
            }
            let t = self.tally(&a, property)?;
            let tokens: i128 = t.iter().map(|x| *x as i128).sum();
            total += tokens;
            if tokens > 0 {
                owners.push((tokens, a));
            }
        }
        owners.sort_by(|x, y| y.0.cmp(&x.0).then(x.1.as_bytes().cmp(y.1.as_bytes())));
        let mut sent: i128 = 0;
        let mut out = Vec::new();
        for (owns, a) in owners {
            let n = owns as u128 * amount as u128;
            let piece = if n == 0 { 0 } else { 1 + (n - 1) / total as u128 } as i128;
            let will = piece.min(amount as i128 - sent);
            if will <= 0 {
                break;
            }
            sent += will;
            out.push((a, will as i64));
        }
        out.sort_by(|x, y| y.1.cmp(&x.1).then(x.0.as_bytes().cmp(y.0.as_bytes())));
        Ok(out)
    }

    /// Typ 4 (logicMath_SendAll); gibt den Code und die gesendeten (Property, Betrag)
    fn send_all(&mut self, t: &TxIn, ecosystem: u8) -> R<(i32, Vec<(u32, i64)>)> {
        let property = ecosystem as u32;
        if !self.type_allowed(self.height, property, 4, t.version)? {
            return Ok((-83022, vec![]));
        }
        // OmniLite ab Feature 18: diese Pruefung entfaellt, NFT-Properties werden unten uebersprungen (D8)
        let skip_nft = self.lite() && self.feature(Rule::NftIssuer, self.height)?;
        if !skip_nft && self.is_nft(property)? {
            return Ok((self.nft_reject(), vec![]));
        }
        let props = self.props_of(t.sender)?;
        if props.is_empty() {
            return Ok((-83054, vec![]));
        }
        let mut sent = Vec::new();
        for (id, _) in props {
            if (ecosystem == 1 && is_test_eco(id)) || (ecosystem == 2 && is_main_eco(id)) || self.frozen(t.sender, id)? {
                continue;
            }
            if skip_nft && self.is_nft(id)? {
                continue;
            }
            // der Stand jetzt (bei Absender == Empfaenger hat sich nichts verschoben)
            let amount = self.balance(t.sender, id)?;
            if amount > 0 {
                self.add(t.sender, id, -amount)?;
                self.add(t.receiver, id, amount)?;
                sent.push((id, amount));
            }
        }
        if sent.is_empty() {
            return Ok((-83055, sent));
        }
        Ok((0, sent))
    }

    /// Der gemeinsame Teil eines Property-Eintrags (50, 51, 54)
    fn new_entry(&self, t: &TxIn, id: u32, sp: &Sp) -> Value {
        json!({
            "id": id, "issuer": t.sender, "txid": t.txid, "ecosystem": sp.ecosystem, "prop_type": sp.prop_type,
            "category": text(&sp.category), "subcategory": text(&sp.subcategory), "name": text(&sp.name),
            "url": text(&sp.url), "data": text(&sp.data), "unique": false,
            "creation_height": self.height, "creation_block": self.block_hash,
            "historical_issuers": [[self.height, t.idx, t.sender]],
        })
    }

    /// Typ 50 (logicMath_CreatePropertyFixed): Code und neue Property
    fn create_fixed(&mut self, t: &TxIn, sp: &Sp, amount: u64) -> R<(i32, Option<u32>)> {
        if sp.ecosystem != 1 && sp.ecosystem != 2 {
            return Ok((-40021, None));
        }
        if !self.type_allowed(self.height, sp.ecosystem as u32, 50, t.version)? {
            return Ok((-40022, None));
        }
        if amount == 0 || amount > MAX_AMOUNT {
            return Ok((-40023, None));
        }
        if sp.prop_type != 1 && sp.prop_type != 2 {
            return Ok((-40036, None));
        }
        if sp.name.is_empty() {
            return Ok((-40037, None));
        }
        let id = self.next_id(sp.ecosystem);
        let mut e = self.new_entry(t, id, sp);
        e["num_tokens"] = json!(amount);
        e["fixed"] = json!(true);
        e["manual"] = json!(false);
        self.put_property(id, &e)?;
        self.b.put(&k_id(b'i', t.txid.as_bytes()), &id.to_be_bytes())?;
        self.add(t.sender, id, amount as i64)?;
        self.notify(id)?;
        Ok((0, Some(id)))
    }

    /// Typ 51 (logicMath_CreatePropertyVariable): ein Crowdsale, noch ohne Einheiten
    #[allow(clippy::too_many_arguments)]
    fn create_crowd(&mut self, t: &TxIn, sp: &Sp, desired: u32, per_unit: u64, deadline: u64, early_bird: u8, percentage: u8) -> R<(i32, Option<u32>)> {
        if sp.ecosystem != 1 && sp.ecosystem != 2 {
            return Ok((-40021, None));
        }
        if self.feature(Rule::Crossover, self.height)? && is_test_eco(sp.ecosystem as u32) != is_test_eco(desired) {
            return Ok((-40050, None));
        }
        if !self.type_allowed(self.height, sp.ecosystem as u32, 51, t.version)? {
            return Ok((-40022, None));
        }
        if per_unit == 0 || per_unit > MAX_AMOUNT {
            return Ok((-40023, None));
        }
        if !self.id_valid(desired) {
            return Ok((-40024, None));
        }
        if sp.prop_type != 1 && sp.prop_type != 2 {
            return Ok((-40036, None));
        }
        if sp.name.is_empty() {
            return Ok((-40037, None));
        }
        let deadline = deadline as i64;
        if deadline == 0 || deadline < self.time as i64 {
            return Ok((-40038, None));
        }
        if self.crowd(t.sender)?.is_some() {
            return Ok((-40039, None));
        }
        let id = self.next_id(sp.ecosystem);
        let mut e = self.new_entry(t, id, sp);
        e["num_tokens"] = json!(per_unit);
        e["fixed"] = json!(false);
        e["manual"] = json!(false);
        e["property_desired"] = json!(desired);
        e["deadline"] = json!(deadline);
        e["early_bird"] = json!(early_bird);
        e["percentage"] = json!(percentage);
        e["close_early"] = json!(false);
        e["max_tokens"] = json!(false);
        e["missed_tokens"] = json!(0);
        e["time_closed"] = json!(0);
        self.put_property(id, &e)?;
        self.b.put(&k_id(b'i', t.txid.as_bytes()), &id.to_be_bytes())?;
        let c = json!({"property": id, "tokens_per_unit": per_unit, "property_desired": desired, "deadline": deadline,
            "early_bird": early_bird, "percentage": percentage, "user_created": 0, "issuer_created": 0, "txid": t.txid});
        self.b.put(&k_id(b'c', t.sender.as_bytes()), c.to_string().as_bytes())?;
        Ok((0, Some(id)))
    }

    /// Typ 53 (logicMath_CloseCrowdsale): gibt Code und verpassten Bonus
    fn close_crowd(&mut self, t: &TxIn, property: u32) -> R<(i32, i64)> {
        if !self.type_allowed(self.height, property, 53, t.version)? {
            return Ok((-40022, 0));
        }
        if self.is_nft(property)? {
            return Ok((self.nft_reject(), 0));
        }
        if !self.id_valid(property) {
            return Ok((-40024, 0));
        }
        let Some(c) = self.crowd(t.sender)? else { return Ok((-40040, 0)) };
        if c["property"].as_u64() != Some(property as u64) {
            return Ok((-40041, 0));
        }
        let missed = self.end_crowd(t.sender, &c, Some(t.txid))?;
        Ok((0, missed))
    }

    /// Typ 54 (logicMath_CreatePropertyManaged): ohne Einheiten
    fn create_managed(&mut self, t: &TxIn, sp: &Sp) -> R<(i32, Option<u32>)> {
        if sp.ecosystem != 1 && sp.ecosystem != 2 {
            return Ok((-40021, None));
        }
        if !self.type_allowed(self.height, sp.ecosystem as u32, 54, t.version)? {
            return Ok((-40022, None));
        }
        if !matches!(sp.prop_type, 1 | 2 | 5) {
            return Ok((-40036, None));
        }
        if sp.prop_type == 5 && !self.feature(Rule::NonFungible, self.height)? {
            return Ok((if self.lite() { -85020 } else { -40022 }, None));
        }
        if sp.name.is_empty() {
            return Ok((-40037, None));
        }
        let id = self.next_id(sp.ecosystem);
        let mut e = self.new_entry(t, id, sp);
        e["num_tokens"] = json!(0);
        e["fixed"] = json!(false);
        e["manual"] = json!(true);
        self.put_property(id, &e)?;
        self.b.put(&k_id(b'i', t.txid.as_bytes()), &id.to_be_bytes())?;
        if sp.prop_type == 5 {
            if self.lite() {
                // OmniLite: "unique" gehoert zum SP-Eintrag und geht mit ihm ueber den Rueckweg (D15)
                self.b.put(&k_prop(b'U', id, &[]), &[])?;
            } else {
                // putSP: UE-<id>, bei einer normalen Reorg nie zurueckgenommen (live ohne Rueckweg)
                self.b.put_raw(&k_prop(b'U', id, &[]), &[])?;
            }
        }
        Ok((0, Some(id)))
    }

    /// Typ 55 (logicMath_GrantTokens, tx.cpp 2158-2257); bei einer eindeutigen Property auch die NFT-Bereiche
    fn grant(&mut self, t: &TxIn, property: u32, amount: u64, data: &[u8], rec: &mut Value) -> R<Option<i32>> {
        if !self.type_allowed(self.height, property, 55, t.version)? {
            return Ok(Some(-82022));
        }
        if amount == 0 || amount > MAX_AMOUNT {
            return Ok(Some(-82023));
        }
        if !self.id_valid(property) {
            return Ok(Some(-82024));
        }
        let sp = self.property(property)?;
        if !sp.as_ref().is_some_and(|p| p["manual"].as_bool() == Some(true)) {
            return Ok(Some(-82042));
        }
        let sp = sp.unwrap();
        // mit Delegiertem darf nur er, sonst der Herausgeber
        if !self.may_issue(property, sp["issuer"].as_str(), t.sender)? {
            return Ok(Some(-82043));
        }
        if amount as i64 > i64::MAX - self.total_tokens(property)? {
            return Ok(Some(-82044));
        }
        self.b.put(&k_prop(b'x', property, t.txid.as_bytes()), json!([amount, 0]).to_string().as_bytes())?;
        if sp["unique"].as_bool() == Some(true) {
            let (s, e) = self.nft_create(property, amount as i64, t.receiver, data)?;
            if !(s > 0 && e > 0 && e >= s) {
                return Err(format!("omni: NFT-Zuteilung #{property} {s}-{e} (assert im C++)"));
            }
            rec["tokenstart"] = json!(s);
            rec["tokenend"] = json!(e);
            rec["grantdata"] = json!(text(data));
        }
        self.add(t.receiver, property, amount as i64)?;
        if !self.feature(Rule::GrantEffects, self.height)? {
            if let Some(p) = self.participate(t, property, amount as i64)? {
                rec["crowdsale"] = p;
            }
        }
        self.notify(property)?;
        Ok(Some(0))
    }

    /// Typ 56 (logicMath_RevokeTokens): jeder Inhaber kann eigene Einheiten verbrennen
    fn revoke(&mut self, t: &TxIn, property: u32, amount: u64) -> R<i32> {
        if !self.type_allowed(self.height, property, 56, t.version)? {
            return Ok(-82022);
        }
        if self.is_nft(property)? {
            return Ok(self.nft_reject());
        }
        if amount == 0 || amount > MAX_AMOUNT {
            return Ok(-82023);
        }
        if !self.id_valid(property) {
            return Ok(-82024);
        }
        if !self.property(property)?.is_some_and(|p| p["manual"].as_bool() == Some(true)) {
            return Ok(-82042);
        }
        if self.balance(t.sender, property)? < amount as i64 {
            return Ok(-82025);
        }
        self.b.put(&k_prop(b'x', property, t.txid.as_bytes()), json!([0, amount]).to_string().as_bytes())?;
        self.add(t.sender, property, -(amount as i64))?;
        self.notify(property)?;
        Ok(0)
    }

    /// Typ 70 (logicMath_ChangeIssuer): auch feste und Crowdsale-Properties; der Empfaenger ist die Referenz (ohne
    /// Vorgabe)
    fn change_issuer(&mut self, t: &TxIn, property: u32, reference: &str) -> R<i32> {
        if !self.type_allowed(self.height, property, 70, t.version)? {
            return Ok(-82022);
        }
        if self.is_nft(property)? {
            return Ok(self.nft_reject());
        }
        if !self.id_valid(property) {
            return Ok(-82024);
        }
        if self.issuer(property)?.as_deref() != Some(t.sender) {
            return Ok(-82043);
        }
        if self.crowd(t.sender)?.is_some() {
            return Ok(-82039);
        }
        if reference.is_empty() {
            return Ok(-82045);
        }
        if self.crowd(reference)?.is_some() {
            return Ok(-82046);
        }
        let Some(mut sp) = self.property(property)? else {
            // 1 und 2 vom Exodus selbst: im C++ ein assert (nicht erreichbar)
            return Err(format!("omni: Herausgeberwechsel von #{property} ohne Eintrag"));
        };
        let mut hist = sp["historical_issuers"].as_array().cloned().unwrap_or_default();
        hist.push(json!([self.height, t.idx, reference]));
        sp["historical_issuers"] = json!(hist);
        sp["issuer"] = json!(reference);
        self.put_property(property, &sp)?;
        Ok(0)
    }
}

/// Die Fehlertexte (errors.h), wie omni_gettransaction sie zeigt
pub fn reason(code: i32) -> &'static str {
    match code {
        0 => "",
        -9003 => "Sender is frozen for the property",
        -9022 | -60022 | -83022 | -40022 | -50022 | -82022 => "Transaction type or version not permitted",
        -9051 => "Sender is not authorized",
        -9054 => "Activation failed",
        -82047 => "Freezing is not enabled for the property",
        -82048 => "Address is not frozen",
        -82049 => "Freezing is already enabled for the property",
        -82050 => "Address is already frozen",
        -60023 | -40023 | -50023 | -82023 => "Value out of range or zero",
        -60024 | -50024 | -82024 => "Property does not exist",
        -60025 | -50025 | -82025 => "Sender has insufficient balance",
        -83054 | -83055 => "Sender has no tokens to send",
        -50026 => "No other owners of the property",
        -50027 => "Sender has insufficient balance to pay for fee",
        -50028 => "Sender has insufficient balance to pay for amount + fee",
        -40020 => "Block is not in the active chain",
        -40021 => "Ecosystem is invalid",
        -40024 => "Desired property does not exist",
        -40036 => "Invalid property type",
        -40037 => "Property name is empty",
        -40038 => "Deadline is in the past",
        -40039 | -82039 => "Sender has an active crowdsale",
        -40040 => "Sender has no active crowdsale",
        -40041 => "Property identifier mismatch",
        -40050 => "Tokens to issue and desired property are not in the same ecosystem",
        -82043 => "Sender is not the issuer of the property",
        -82045 => "Receiver is empty",
        -82046 => "Receiver has an active crowdsale",
        // DEx (errors.h 106-111, 158-206)
        -70022 | -20022 | -80022 => "Transaction type or version not permitted",
        -70023 | -10101 | -20023 => "Value out of range or zero",
        -70047 => "Property for sale must be OMN or TOMN",
        -70048 | -10010 => "Sender already has an active sell offer for the property",
        -70049 | -10011 | -10012 => "Sender has no active sell offer for the property",
        -10025 | -80025 => "Sender has insufficient balance",
        -20015 => "No matching sell offer for accept order found",
        -20205 => "An accept from the sender to the recipient already exists",
        -20105 => "Transaction fee too small",
        -9500 => "Transaction version is not supported",
        -9999 => "Failed to determine subaction",
        // MetaDEx (errors.h 209-256)
        -80021 => "Ecosystem is invalid",
        -80029 => "Property for sale and desired property are not be equal",
        -80030 => "Property for sale and desired property are not in the same ecosystem",
        -80031 => "Property for sale does not exist",
        -80032 => "Property desired does not exist",
        -80033 => "Amount for sale out of range or zero",
        -80034 => "Amount desired out of range or zero",
        -80035 => "One side of the trade must be OMN or TOMN",
        -81020 => "Unknown MetaDEx (Cancel Price) error",
        -81030 => "Unknown MetaDEx (Cancel Pair) error",
        -81040 => "Unknown MetaDEx (Cancel Everything) error",
        _ => "Unknown error",
    }
}

/// getSP: "unique" aus UE-, der Delegierte und seine Geschichte aus DE-
fn overlay(p: &mut Value, unique: bool, d: Option<Value>) {
    p["unique"] = json!(unique);
    let d = d.unwrap_or_else(|| json!({"delegate": "", "historical_delegates": []}));
    p["delegate"] = d["delegate"].clone();
    p["historical_delegates"] = d["historical_delegates"].clone();
}


/// getSP im gelesenen Stand (OmniSink::property, rpc.rs): 1 und 2 fest eingebaut, sonst der Eintrag mit UE-/DE-
pub(crate) fn property_in(net: &OmniNet, s: &Store, r: &RoTxn, id: u32) -> R<Option<Value>> {
    if id == OMNI || id == TOMNI {
        return Ok(Some(json!({
            "id": id, "issuer": net.exodus, "txid": "0".repeat(64), "ecosystem": id, "prop_type": 2,
            "category": "N/A", "subcategory": "N/A", "name": "Reserved", "url": "N/A", "data": "Reserved",
            "unique": false, "num_tokens": 0, "fixed": false, "manual": false,
        })));
    }
    let Some(mut p) = s.get(r, &k_id(b'p', &id.to_be_bytes()))?.and_then(|v| serde_json::from_slice::<Value>(&v).ok()) else { return Ok(None) };
    let d = s.get(r, &crate::freeze::k_delegate(id))?.and_then(|v| serde_json::from_slice(&v).ok());
    overlay(&mut p, s.get(r, &k_prop(b'U', id, &[]))?.is_some(), d);
    Ok(Some(p))
}

/// Die Typen, deren Eintrag (gueltig oder nicht) eine Reorg zum vollen Neu-Einlesen macht (CheckForFreezeTxs)
const FREEZE_TYPES: [u64; 4] = [71, 72, 185, 186];

/// Weg 2 in Stuecken: hoechstens so viele Bloecke bzw. so lange je Schreib-Transaktion
/// (in den Tests klein, damit das Neu-Einlesen in mehreren Stuecken laeuft)
const REPARSE_BLOCKS: u32 = if cfg!(test) { 7 } else { 2000 };
const REPARSE_TIME: Duration = Duration::from_secs(5);

/// Woher die Eingaenge kommen: aus dem gemeinsamen Indexlauf (Weg 1, werden gemerkt) oder aus dem Gemerkten (Weg 2)
enum Inputs<'a> {
    Live(&'a [Vec<Coin>]),
    Stored,
    /// aus der Omni-Liste (crate::list): je Transaktion in `txs` ihre Eingaenge, in derselben Reihenfolge
    Listed(&'a [Vec<(Vec<u8>, u64)>]),
    /// dasselbe beim Neu-Einlesen aus der Liste (Weg 2: darf laufen, waehrend `!r`/`!p` stehen)
    Relisted(&'a [Vec<(Vec<u8>, u64)>]),
}

/// Ein Block, wie der Omni-Index ihn aus der Omni-Liste und dem Block-Kopf bekommt: Zeit, Kennung und die Kandidaten
/// (Position im Block, Transaktion, Eingaenge)
pub struct Listed {
    pub time: u32,
    pub id: arcade_chain::Hash256,
    pub txs: Vec<(usize, Tx, Vec<(Vec<u8>, u64)>)>,
}

/// I-Eintrag: Anzahl u32 BE, je Eingang Betrag u64 BE, Skriptlaenge u32 BE, Skript
pub(crate) fn encode_inputs(coins: &[(Vec<u8>, u64)]) -> Vec<u8> {
    let mut v = (coins.len() as u32).to_be_bytes().to_vec();
    for (script, value) in coins {
        v.extend(value.to_be_bytes());
        v.extend((script.len() as u32).to_be_bytes());
        v.extend(script);
    }
    v
}

pub(crate) fn decode_inputs(v: &[u8]) -> Option<Vec<(Vec<u8>, u64)>> {
    let n = u32::from_be_bytes(v.get(..4)?.try_into().ok()?) as usize;
    let mut p = 4;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let value = u64::from_be_bytes(v.get(p..p + 8)?.try_into().ok()?);
        let len = u32::from_be_bytes(v.get(p + 8..p + 12)?.try_into().ok()?) as usize;
        out.push((v.get(p + 12..p + 12 + len)?.to_vec(), value));
        p += 12 + len;
    }
    (p == v.len()).then_some(out)
}

/// Das Schema der Zusatz-Schluessel (`!v`): 1 = mit dem Verlauf `w`
pub const SCHEMA: u32 = 1;

/// Der Verlauf-Schluessel `w` + Adresse + 0 + Hoehe u32 BE + idx u32 BE
pub fn k_history(addr: &str, height: u32, idx: u32) -> Vec<u8> {
    let mut k = k_history_pre(addr);
    k.extend_from_slice(&height.to_be_bytes());
    k.extend_from_slice(&idx.to_be_bytes());
    k
}

pub fn k_history_pre(addr: &str) -> Vec<u8> {
    let mut k = Vec::with_capacity(addr.len() + 10);
    k.push(b'w');
    k.extend_from_slice(addr.as_bytes());
    k.push(0);
    k
}

/// Die Adressen, denen eine Omni-Transaktion im Verlauf zugeordnet wird (Wallet-Sicht von OmniLite, siehe `w` oben):
/// die Eingaenge, die Ausgaenge, die STO-Empfaenger; jede einmal, in dieser Reihenfolge
pub fn history_addresses(net: &OmniNet, tx: &Tx, coins: &[(Vec<u8>, u64)], rec: &Value) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut add = |a: String| {
        if !out.contains(&a) {
            out.push(a);
        }
    };
    for (script, _) in coins {
        if let Some(a) = decode::destination(net, script) {
            add(a);
        }
    }
    for o in &tx.outputs {
        if let Some(a) = decode::destination(net, &o.script_pubkey) {
            add(a);
        }
    }
    for r in rec["sto"]["receivers"].as_array().into_iter().flatten() {
        if let Some(a) = r[0].as_str() {
            add(a.to_string());
        }
    }
    out
}

/// Den Verlauf einer Omni-Transaktion schreiben (neben ihrem `t`, mit Rueckweg)
#[allow(clippy::too_many_arguments)]
fn put_history(b: &mut Batch, net: &OmniNet, tx: &Tx, coins: &[(Vec<u8>, u64)], rec: &Value, height: u32, idx: usize, txid: &str) -> R<()> {
    for a in history_addresses(net, tx, coins, rec) {
        b.put(&k_history(&a, height, idx as u32), txid.as_bytes())?;
    }
    Ok(())
}

// ------------------------------------------------------------------ Der Zusatz-Index

pub struct OmniSink {
    pub net: &'static OmniNet,
    dev_omni: bool,
    db: OnceLock<(Env, Store)>,
}

impl OmniSink {
    pub fn new(net: &'static OmniNet) -> OmniSink {
        OmniSink { net, dev_omni: net.dev_omni, db: OnceLock::new() }
    }

    /// Nur lesend an eine bestehende Index-Umgebung haengen (Vergleichswerkzeug; schreibt nie)
    pub fn attach_ro(&self, env: &Env) -> R<()> {
        let s = Store::open_ro(env)?;
        let _ = self.db.set((env.clone(), s));
        Ok(())
    }

    /// Ohne Dev-OMNI (wie Omni Core -disabledevmsc=1, nur fuer Regtest-Vergleiche)
    pub fn without_dev_omni(mut self) -> OmniSink {
        self.dev_omni = false;
        self
    }

    /// Ein Block (mastercore_handler_block_begin, _tx, _block_end); die Eingaenge aus dem Indexlauf oder dem Gemerkten
    fn apply(&self, w: &mut RwTxn, block: &Block, height: u32, inputs: Inputs) -> R<()> {
        let txs: Vec<(usize, &Tx)> = block.txs.iter().enumerate().collect();
        self.apply_txs(w, block.header.time, block.id.to_hex(), height, &txs, inputs)
    }

    /// Ein Block aus der Omni-Liste (der eigene Omni-Index, chains/ltc omnirun)
    pub fn connect_listed(&self, w: &mut RwTxn, height: u32, l: &Listed) -> R<()> {
        let txs: Vec<(usize, &Tx)> = l.txs.iter().map(|(i, t, _)| (*i, t)).collect();
        let inputs: Vec<Vec<(Vec<u8>, u64)>> = l.txs.iter().map(|(_, _, c)| c.clone()).collect();
        self.apply_txs(w, l.time, l.id.to_hex(), height, &txs, Inputs::Listed(&inputs))
    }

    /// `txs`: die Transaktionen des Blocks, die Omni ansehen soll, mit ihrer Position im Block (alle oder eine
    /// Obermenge der Omni-Kandidaten)
    fn apply_txs(&self, w: &mut RwTxn, time: u32, block_hash: String, height: u32, txs: &[(usize, &Tx)], inputs: Inputs) -> R<()> {
        let (_, store) = self.db()?;
        if height > UNDO_KEEP {
            store.forget_block(w, height - UNDO_KEEP)?;
        }
        // ein Neu-Einlesen muss fertig sein, bevor der Indexlauf einen neuen Block bringt (pending_work)
        if matches!(inputs, Inputs::Live(_) | Inputs::Listed(_)) && (store.get(w, b"!r")?.is_some() || store.get(w, b"!p")?.is_some()) {
            return Err("omni: ein Neu-Einlesen steht aus, der Index haette warten muessen".into());
        }
        let mut b = store.batch(w, height);
        let g = globals_from(b.get(b"g")?);
        let mut c = Ctx { b: &mut b, net: self.net, g, height, time, block_hash };
        // Blockbeginn: Aktivierungen, die jetzt gelten; abgelaufene Crowdsales (im Rueckweg dieses Blocks)
        c.check_live_activations()?;
        c.expire_crowds()?;
        let mut found = Vec::new();
        if height >= self.net.start {
            // NULLDATA_BLOCK, wie er vor der jeweiligen Transaktion gilt (Feature 1): nur eine Omni-Transaktion kann ihn
            // aendern, also wird er nur nach einer solchen neu gelesen
            let (mut nulldata, mut reread) = (c.param(Rule::ClassC)?, false);
            for (j, &(idx, tx)) in txs.iter().enumerate() {
                if std::mem::take(&mut reread) {
                    nulldata = c.param(Rule::ClassC)?;
                }
                // die Eingaenge liest Omni nur bei einer Omni-Klasse: genau dann merkt Weg 1 sie, und Weg 2 nimmt sie von dort
                if decode::class_at(self.net, tx, height, nulldata).is_none() {
                    continue;
                }
                reread = true;
                let ik = k_id(b'I', tx.txid.to_hex().as_bytes());
                let coins: Vec<(Vec<u8>, u64)> = match inputs {
                    Inputs::Live(spent) => {
                        let coins: Vec<(Vec<u8>, u64)> = spent.get(idx).map(|v| v.iter().map(|c| (c.script.clone(), c.value)).collect()).unwrap_or_default();
                        c.b.put_raw(&ik, &encode_inputs(&coins))?;
                        coins
                    }
                    Inputs::Stored => {
                        let v = c.b.get(&ik)?.ok_or_else(|| format!("omni: Neu-Einlesen: die Eingaenge von {} (Block {height}) fehlen", tx.txid.to_hex()))?;
                        decode_inputs(&v).ok_or_else(|| format!("omni: gemerkte Eingaenge von {} unlesbar", tx.txid.to_hex()))?
                    }
                    // aus der Liste; `I` wie bisher (die RPC liest daraus die Eingaenge bestaetigter Transaktionen)
                    Inputs::Listed(l) | Inputs::Relisted(l) => {
                        let coins = l.get(j).cloned().unwrap_or_default();
                        c.b.put_raw(&ik, &encode_inputs(&coins))?;
                        coins
                    }
                };
                let Some(p) = decode::parse_at(self.net, tx, &coins, height, nulldata) else { continue };
                let sender = match &p {
                    Parsed::Omni(f) => f.sender.clone(),
                    Parsed::DexPayment { sender, .. } => sender.clone(),
                };
                c.purchase(tx, &sender)?;
                let txid = tx.txid.to_hex();
                // rc 1 (Class A ohne Paket): moegliche DEx-Zahlungen (HandleDExPayments)
                let f = match p {
                    Parsed::Omni(f) => f,
                    Parsed::DexPayment { .. } => {
                        let purchases = c.dex_payments(tx, &sender)?;
                        if !purchases.is_empty() {
                            let rec = json!({"txid": txid, "block": height, "idx": idx, "type": "dex_payment", "sender": sender, "purchases": purchases});
                            c.b.put(&k_id(b't', txid.as_bytes()), rec.to_string().as_bytes())?;
                            put_history(c.b, self.net, tx, &coins, &rec, height, idx, &txid)?;
                            found.push(txid);
                        }
                        continue;
                    }
                };
                // -9002: nicht lesbar, wird nicht verbucht
                let Some(pk) = interpret(self.net, &f.payload) else { continue };
                // 0, 4, 5, 55: ohne Referenz an sich selbst; 22, 70, 73, 74 nehmen die Referenz, wie sie ist
                let raw_ref = matches!(pk.body, Body::DexAccept { .. } | Body::AddDelegate { .. } | Body::RemoveDelegate { .. });
                let receiver = if f.reference.is_empty() && !raw_ref { sender.clone() } else { f.reference.clone() };
                let t = TxIn { txid: &txid, idx, version: pk.version, sender: &sender, receiver: &receiver };
                let mut rec = json!({
                    "txid": txid, "block": height, "idx": idx, "type": pk.tx_type, "version": pk.version,
                    "sender": sender, "reference": f.reference, "class": format!("{:?}", f.class), "fee": f.fee,
                });
                let code: Option<i32> = match (&pk.body, frozen_property(&pk.body)) {
                    (_, Some(fp)) if c.frozen(&sender, fp)? => Some(-9003),
                    (Body::SimpleSend { property, amount }, _) => {
                        rec["receiver"] = json!(receiver);
                        rec["property"] = json!(property);
                        rec["amount"] = json!(amount);
                        Some(c.simple_send(&t, *property, *amount, &mut rec)?)
                    }
                    (Body::SendToOwners { property, amount, distribution_property }, _) => {
                        rec["property"] = json!(property);
                        rec["amount"] = json!(amount);
                        if let Some(d) = distribution_property {
                            rec["distribution_property"] = json!(d);
                        }
                        c.send_to_owners(&t, *property, *amount, *distribution_property, &mut rec)?
                    }
                    (Body::SendAll { ecosystem }, _) => {
                        rec["receiver"] = json!(receiver);
                        rec["ecosystem"] = json!(ecosystem);
                        let (code, sent) = c.send_all(&t, *ecosystem)?;
                        rec["subsends"] = json!(sent.iter().map(|(p, a)| json!({"property": p, "amount": a})).collect::<Vec<_>>());
                        rec["amount"] = json!(sent.len());
                        Some(code)
                    }
                    (Body::CreateFixed { sp, amount }, _) => {
                        rec["amount"] = json!(amount);
                        rec["ecosystem"] = json!(sp.ecosystem);
                        let (code, id) = c.create_fixed(&t, sp, *amount)?;
                        if let Some(id) = id {
                            rec["property"] = json!(id);
                        }
                        Some(code)
                    }
                    (Body::CreateCrowdsale { sp, property_desired, tokens_per_unit, deadline, early_bird, issuer_percentage }, _) => {
                        rec["amount"] = json!(tokens_per_unit);
                        rec["ecosystem"] = json!(sp.ecosystem);
                        rec["property_desired"] = json!(property_desired);
                        rec["tokens_per_unit"] = json!(tokens_per_unit);
                        rec["deadline"] = json!(deadline);
                        rec["early_bird"] = json!(early_bird);
                        rec["issuer_percentage"] = json!(issuer_percentage);
                        let (code, id) = c.create_crowd(&t, sp, *property_desired, *tokens_per_unit, *deadline, *early_bird, *issuer_percentage)?;
                        if let Some(id) = id {
                            rec["property"] = json!(id);
                        }
                        Some(code)
                    }
                    (Body::CloseCrowdsale { property }, _) => {
                        rec["property"] = json!(property);
                        rec["amount"] = json!(0);
                        let (code, missed) = c.close_crowd(&t, *property)?;
                        if code == 0 {
                            rec["missed_tokens"] = json!(missed);
                        }
                        Some(code)
                    }
                    (Body::CreateManaged { sp }, _) => {
                        rec["amount"] = json!(0);
                        rec["ecosystem"] = json!(sp.ecosystem);
                        let (code, id) = c.create_managed(&t, sp)?;
                        if let Some(id) = id {
                            rec["property"] = json!(id);
                        }
                        Some(code)
                    }
                    (Body::Grant { property, amount, data }, _) => {
                        rec["receiver"] = json!(receiver);
                        rec["property"] = json!(property);
                        rec["amount"] = json!(amount);
                        c.grant(&t, *property, *amount, data, &mut rec)?
                    }
                    (Body::Revoke { property, amount }, _) => {
                        rec["property"] = json!(property);
                        rec["amount"] = json!(amount);
                        Some(c.revoke(&t, *property, *amount)?)
                    }
                    (Body::ChangeIssuer { property }, _) => {
                        rec["receiver"] = json!(f.reference);
                        rec["property"] = json!(property);
                        rec["amount"] = json!(0);
                        Some(c.change_issuer(&t, *property, &f.reference)?)
                    }
                    (Body::DexSellOffer { property, amount_for_sale, amount_desired, block_time_limit, min_fee, subaction }, _) => {
                        rec["property"] = json!(property);
                        rec["amount"] = json!(amount_for_sale);
                        rec["bitcoin_desired"] = json!(*amount_desired as i64);
                        rec["time_limit"] = json!(block_time_limit);
                        rec["fee_required"] = json!(*min_fee as i64);
                        Some(c.trade_offer(&t, *property, *amount_for_sale, *amount_desired, *block_time_limit, *min_fee, subaction.unwrap_or(0), &mut rec)?)
                    }
                    (Body::DexAccept { property, amount }, _) => {
                        rec["receiver"] = json!(f.reference);
                        rec["property"] = json!(property);
                        rec["amount"] = json!(amount);
                        Some(c.accept_offer(&t, *property, *amount, f.fee as i64, &mut rec)?)
                    }
                    (Body::MetaDexTrade { property, amount, desired_property, desired_amount }, _) => {
                        rec["property"] = json!(property);
                        rec["amount"] = json!(amount);
                        rec["desired_property"] = json!(desired_property);
                        rec["desired_amount"] = json!(desired_amount);
                        Some(c.metadex_trade(&t, *property, *amount, *desired_property, *desired_amount, &mut rec)?)
                    }
                    (Body::MetaDexCancelPrice { property, amount, desired_property, desired_amount }, _) => {
                        rec["property"] = json!(property);
                        rec["amount"] = json!(amount);
                        rec["desired_property"] = json!(desired_property);
                        rec["desired_amount"] = json!(desired_amount);
                        Some(c.metadex_cancel_price(&t, *property, *amount, *desired_property, *desired_amount, &mut rec)?)
                    }
                    (Body::MetaDexCancelPair { property, desired_property }, _) => {
                        rec["property"] = json!(property);
                        rec["desired_property"] = json!(desired_property);
                        rec["amount"] = json!(0);
                        Some(c.metadex_cancel_pair(&t, *property, *desired_property, &mut rec)?)
                    }
                    (Body::MetaDexCancelEcosystem { ecosystem }, _) => {
                        rec["ecosystem"] = json!(ecosystem);
                        rec["amount"] = json!(0);
                        Some(c.metadex_cancel_all(&t, *ecosystem, &mut rec)?)
                    }
                    (Body::SendNonFungible { property, token_start, token_end }, _) => {
                        rec["receiver"] = json!(receiver);
                        rec["property"] = json!(property);
                        rec["tokenstart"] = json!(token_start);
                        rec["tokenend"] = json!(token_end);
                        Some(c.send_nft(&t, *property, *token_start, *token_end)?)
                    }
                    (Body::SetNonFungibleData { property, token_start, token_end, issuer_data, data }, _) => {
                        rec["property"] = json!(property);
                        rec["tokenstart"] = json!(token_start);
                        rec["tokenend"] = json!(token_end);
                        rec["issuer_data"] = json!(issuer_data);
                        rec["data"] = json!(text(data));
                        rec["amount"] = json!(0);
                        Some(c.set_nft_data(&t, *property, *token_start, *token_end, *issuer_data, data)?)
                    }
                    (Body::EnableFreezing { property }, _) => {
                        rec["property"] = json!(property);
                        rec["amount"] = json!(0);
                        Some(c.enable_freezing(&t, *property)?)
                    }
                    (Body::DisableFreezing { property }, _) => {
                        rec["property"] = json!(property);
                        rec["amount"] = json!(0);
                        Some(c.disable_freezing(&t, *property)?)
                    }
                    (Body::Freeze { property, amount, address }, _) | (Body::Unfreeze { property, amount, address }, _) => {
                        let freeze = matches!(pk.body, Body::Freeze { .. });
                        rec["receiver"] = json!(address);
                        rec["property"] = json!(property);
                        rec["amount"] = json!(amount);
                        Some(c.freeze_tokens(&t, *property, address, freeze)?)
                    }
                    (Body::AddDelegate { property }, _) | (Body::RemoveDelegate { property }, _) => {
                        rec["receiver"] = json!(f.reference);
                        rec["property"] = json!(property);
                        rec["amount"] = json!(0);
                        Some(if matches!(pk.body, Body::AddDelegate { .. }) { c.add_delegate(&t, *property)? } else { c.remove_delegate(&t, *property)? })
                    }
                    (Body::AnyData { .. }, _) => {
                        rec["amount"] = json!(0);
                        Some(if c.type_allowed(height, 0, 200, pk.version)? { 0 } else { -84022 })
                    }
                    (Body::Activation { feature, activation_block, min_client_version }, _) => {
                        rec["feature_id"] = json!(feature);
                        rec["activation_block"] = json!(activation_block);
                        rec["min_client_version"] = json!(min_client_version);
                        rec["amount"] = json!(0);
                        Some(c.activation(&t, *feature, *activation_block, *min_client_version, &mut rec)?)
                    }
                    (Body::Deactivation { feature }, _) => {
                        rec["feature_id"] = json!(feature);
                        rec["amount"] = json!(0);
                        Some(c.deactivation(&t, *feature)?)
                    }
                    (Body::Alert { alert_type, expiry, message }, _) => {
                        rec["alert_type"] = json!(alert_type);
                        rec["alert_expiry"] = json!(expiry);
                        rec["alert_message"] = json!(text(message));
                        rec["amount"] = json!(0);
                        Some(c.alert(&t, *alert_type, *expiry, &text(message), &mut rec)?)
                    }
                };
                match code {
                    Some(code) => {
                        rec["valid"] = json!(code == 0);
                        rec["code"] = json!(code);
                        if code != 0 {
                            rec["invalidreason"] = json!(reason(code));
                        }
                    }
                    // seit 3d hat jeder Typ ein Urteil
                    None => return Err(format!("omni: kein Urteil fuer {txid} (Typ {})", pk.tx_type)),
                }
                c.b.put(&k_id(b't', txid.as_bytes()), rec.to_string().as_bytes())?;
                put_history(c.b, self.net, tx, &coins, &rec, height, idx, &txid)?;
                found.push(txid);
            }
        }
        // Blockende (mastercore_handler_block_end): abgelaufene Annahmen, Dev-OMNI, abgelaufene Hinweise, die NFT-Pruefung
        c.expire_accepts()?;
        if self.dev_omni && self.net.dev_omni {
            c.dev_omni()?;
        }
        c.expire_alerts()?;
        c.nft_sanity()?;
        let g = c.g;
        if g != globals_from(b.get(b"g")?) {
            let j = json!({"next_main": g.next_main, "next_test": g.next_test, "exodus_prev": g.exodus_prev});
            b.put(b"g", j.to_string().as_bytes())?;
        }
        if !found.is_empty() {
            b.put(&k_id(b'h', &height.to_be_bytes()), serde_json::to_string(&found).unwrap().as_bytes())?;
        }
        Ok(())
    }

    fn db(&self) -> R<&(Env, Store)> {
        self.db.get().ok_or_else(|| "omni: nicht geoeffnet".to_string())
    }

    /// Die eigene Datenbank des Omni-Index (chains/ltc omnirun): Schreib-Transaktionen dort
    pub fn env(&self) -> R<&Env> {
        Ok(&self.db()?.0)
    }

    /// Beim Aufholen: Omnis Tabellen fuer diese Schreib-Transaktion im Speicher (Store::hold)
    pub fn hold(&self, w: &mut RwTxn, max: u64) -> R<bool> {
        self.db()?.1.hold(w, max)
    }

    /// Der letzte Block, den der Omni-Index eingetragen hat, mit seiner Kennung (`!d`; 0 = keiner)
    pub fn done(&self) -> (u32, Option<[u8; 32]>) {
        let Ok(Some(v)) = self.read(|s, r| s.get(r, b"!d")) else { return (0, None) };
        let h = v.get(..4).and_then(|x| x.try_into().ok()).map(u32::from_be_bytes).unwrap_or(0);
        (h, v.get(4..36).and_then(|x| x.try_into().ok()))
    }

    pub fn set_done(&self, w: &mut RwTxn, height: u32, id: Option<[u8; 32]>) -> R<()> {
        let mut v = height.to_be_bytes().to_vec();
        if let Some(id) = id {
            v.extend(id);
        }
        self.db()?.1.put_raw(w, b"!d", &v)
    }

    /// Weg 2 im eigenen Omni-Index: wie `pending_work`, nur aus der Omni-Liste statt aus Bloecken und `I`, bis
    /// `done` (der Block, den der Omni-Index haelt; `!d` bleibt stehen). Ein Stueck je Aufruf; true = es bleibt Arbeit.
    pub fn reparse_listed(&self, w: &mut RwTxn, done: u32, listed: &dyn Fn(u32) -> R<Listed>) -> R<bool> {
        let (_, store) = self.db()?;
        if store.get(w, b"!r")?.is_some() {
            store.clear_except(w, &[&b"T"[..], b"!v", b"!d"])?;
            store.put_raw(w, b"!p", &self.net.start.max(1).to_be_bytes())?;
        }
        let Some(next) = store.get(w, b"!p")? else { return Ok(false) };
        let mut h = u32::from_be_bytes(next.as_slice().try_into().map_err(|_| "omni: !p unlesbar".to_string())?);
        let t0 = Instant::now();
        let mut n = 0;
        while h <= done && n < REPARSE_BLOCKS && t0.elapsed() < REPARSE_TIME {
            let l = listed(h)?;
            let txs: Vec<(usize, &Tx)> = l.txs.iter().map(|(i, t, _)| (*i, t)).collect();
            let inputs: Vec<Vec<(Vec<u8>, u64)>> = l.txs.iter().map(|(_, _, c)| c.clone()).collect();
            self.apply_txs(w, l.time, l.id.to_hex(), h, &txs, Inputs::Relisted(&inputs))?;
            h += 1;
            n += 1;
        }
        if h > done {
            store.delete_raw(w, b"!p")?;
            return Ok(false);
        }
        store.put_raw(w, b"!p", &h.to_be_bytes())?;
        Ok(true)
    }

    /// Lesen im aktuellen Stand
    pub fn read<T>(&self, f: impl FnOnce(&Store, &RoTxn) -> R<T>) -> R<T> {
        let (env, s) = self.db()?;
        let r = env.read_txn().map_err(|e| e.to_string())?;
        f(s, &r)
    }

    /// Alle Eintraege (fuer den Vergleich Weg 1 = Weg 2 in den Tests)
    #[cfg(test)]
    pub(crate) fn dump(&self) -> R<Vec<(Vec<u8>, Vec<u8>)>> {
        self.read(|s, r| s.all(r))
    }

    /// Steht ein Neu-Einlesen an oder laeuft es (Weg 2)?
    pub fn reparse_pending(&self) -> R<bool> {
        self.read(|s, r| Ok(s.get(r, b"!r")?.is_some() || s.get(r, b"!p")?.is_some()))
    }

    /// omni_dryrun (rpc.rs) und der Vergleich in den Szenarien: der Block auf dem aktuellen Stand in einer
    /// Schreib-Transaktion, die danach verworfen wird; nichts bleibt (auch nicht `I`, `w` oder der Rueckweg). `height`
    /// ist der Block nach dem, den der Index haelt. Gibt die `t`-Eintraege der Omni-Transaktionen des Blocks (wie `h`),
    /// je txid.
    pub fn dry_run(&self, block: &Block, height: u32, spent: &[Vec<Coin>]) -> R<Vec<(String, Value)>> {
        let (env, store) = self.db()?;
        let mut w = env.write_txn().map_err(|e| e.to_string())?;
        if store.get(&w, b"!r")?.is_some() || store.get(&w, b"!p")?.is_some() {
            return Err("omni: der Omni-Stand wird gerade neu eingelesen".into());
        }
        self.apply(&mut w, block, height, Inputs::Live(spent))?;
        let txids: Vec<String> = store.get(&w, &k_id(b'h', &height.to_be_bytes()))?.and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default();
        let mut out = Vec::new();
        for txid in txids {
            let rec = store.get(&w, &k_id(b't', txid.as_bytes()))?.and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or(Value::Null);
            out.push((txid, rec));
        }
        drop(w);
        Ok(out)
    }

    /// Die gemerkten Eingaenge (`I`) einer Transaktion mit Omni-Klasse: (Skript, Betrag) je Eingang
    pub fn stored_inputs(&self, txid: &str) -> R<Option<Vec<(Vec<u8>, u64)>>> {
        self.read(|s, r| Ok(s.get(r, &k_id(b'I', txid.as_bytes()))?.and_then(|v| decode_inputs(&v))))
    }

    pub fn balance(&self, addr: &str, prop: u32) -> R<i64> {
        self.tally(addr, prop).map(|t| t[BALANCE])
    }

    /// [Guthaben, Verkaufs-Reserve, Annahme-Reserve, MetaDEx-Reserve]
    pub fn tally(&self, addr: &str, prop: u32) -> R<[i64; 4]> {
        self.read(|s, r| Ok(s.get(r, &k_addr(b'b', addr, prop))?.map(|v| tally_decode(&v)).unwrap_or([0; 4])))
    }

    /// Alle Einheiten einer Property (Summe ueber alle Adressen)
    pub fn units(&self, prop: u32) -> R<i64> {
        self.read(|s, r| Ok(s.get(r, &k_prop(b'n', prop, &[]))?.and_then(|v| v.try_into().ok()).map(i64::from_be_bytes).unwrap_or(0)))
    }

    pub fn transaction(&self, txid: &str) -> R<Option<Value>> {
        self.read(|s, r| Ok(s.get(r, &k_id(b't', txid.as_bytes()))?.and_then(|v| serde_json::from_slice(&v).ok())))
    }

    /// Lese-API (getSP): 1 und 2 sind fest eingebaut wie implied_omni/implied_tomni (dbspinfo.cpp 94-113, getSP 262-269),
    /// nie gespeichert. Nur hier, nicht in Ctx::property: die Konsenspfade behandeln 1 und 2 schon eigens.
    pub fn property(&self, id: u32) -> R<Option<Value>> {
        let net = self.net;
        self.read(|s, r| property_in(net, s, r, id))
    }

    /// Der Aktivierungs-Stand: {"params": {Feature: Block}, "pending", "completed", "alerts"}
    pub fn activations(&self) -> R<Value> {
        Ok(self.json_at(crate::activation::K_ACT)?.unwrap_or_else(|| json!({"params": {}, "pending": [], "completed": [], "alerts": []})))
    }

    /// Die NFT-Bereiche einer Property und Art (b'R' Eigentuemer, b'G' Zuteilung, b'I' Herausgeber, b'H' Halter) in
    /// Schluessel-Reihenfolge: (Anfang, Ende, Wert)
    pub fn nft_ranges(&self, prop: u32, ty: u8) -> R<Vec<(i64, i64, String)>> {
        self.read(|s, r| Ok(s.prefix(r, &crate::nft::k_nft_pre(prop, ty))?.into_iter().map(|(k, v)| {
            let (a, b) = crate::nft::nft_bounds(&k);
            (a, b, text(&v))
        }).collect()))
    }

    /// (Adresse, Property) eingefroren
    pub fn frozen(&self, addr: &str, prop: u32) -> R<bool> {
        self.read(|s, r| Ok(s.get(r, &k_addr(b'f', addr, prop))?.is_some()))
    }

    /// Die liveBlocks, ab denen Einfrieren fuer die Property erlaubt ist
    pub fn freezing(&self, prop: u32) -> R<Vec<u32>> {
        let pre = k_prop(b'z', prop, &[]);
        self.read(|s, r| Ok(s.prefix(r, &pre)?.into_iter().map(|(k, _)| u32::from_be_bytes(k[5..9].try_into().unwrap())).collect()))
    }

    /// Der laufende Crowdsale einer Adresse
    pub fn crowdsale(&self, addr: &str) -> R<Option<Value>> {
        self.read(|s, r| Ok(s.get(r, &k_id(b'c', addr.as_bytes()))?.and_then(|v| serde_json::from_slice(&v).ok())))
    }

    /// Teilnahmen an einem Crowdsale bzw. Zuteilungen/Entzuege einer Property: (txid, Werte)
    pub fn history(&self, prop: u32) -> R<Vec<(String, Value)>> {
        let pre = k_prop(b'x', prop, &[]);
        self.read(|s, r| Ok(s.prefix(r, &pre)?.into_iter().map(|(k, v)| (text(&k[pre.len()..]), serde_json::from_slice(&v).unwrap_or(Value::Null))).collect()))
    }

    pub fn globals(&self) -> R<Globals> {
        self.read(|s, r| Ok(globals_from(s.get(r, b"g")?)))
    }

    fn json_at(&self, key: &[u8]) -> R<Option<Value>> {
        self.read(|s, r| Ok(s.get(r, key)?.and_then(|v| serde_json::from_slice(&v).ok())))
    }

    fn i64_at(&self, key: &[u8]) -> R<i64> {
        self.read(|s, r| Ok(s.get(r, key)?.and_then(|v| v.try_into().ok()).map(i64::from_be_bytes).unwrap_or(0)))
    }

    /// Das DEx-Angebot einer Adresse fuer eine Property
    pub fn offer(&self, seller: &str, prop: u32) -> R<Option<Value>> {
        self.json_at(&crate::dex::k_offer(seller, prop))
    }

    /// Die DEx-Annahme eines Kaeufers fuer das Angebot (Verkaeufer, Property)
    pub fn accept(&self, seller: &str, prop: u32, buyer: &str) -> R<Option<Value>> {
        self.json_at(&crate::dex::k_accept(seller, prop, buyer))
    }

    /// Alle offenen MetaDEx-Orders in der Reihenfolge des Buchs (Property, Preis, Block, idx)
    pub fn orders(&self) -> R<Vec<Value>> {
        self.read(|s, r| Ok(s.prefix(r, b"m")?.into_iter().filter_map(|(_, v)| serde_json::from_slice(&v).ok()).collect()))
    }

    /// Der Gebuehren-Topf einer Property
    pub fn fee_cache(&self, prop: u32) -> R<i64> {
        self.i64_at(&k_prop(b'F', prop, &[]))
    }

    /// Die Ausschuettungs-Schwelle einer Property (0: nie gesetzt)
    pub fn threshold(&self, prop: u32) -> R<i64> {
        self.i64_at(&k_prop(b'T', prop, &[]))
    }

    /// Nur im Test: (Adresse, Property) einfrieren oder auftauen (das tun erst die Typen 185/186 in Etappe 3d)
    #[cfg(test)]
    pub(crate) fn set_frozen(&self, addr: &str, prop: u32, on: bool) -> R<()> {
        let (env, s) = self.db()?;
        let mut w = env.write_txn().map_err(|e| e.to_string())?;
        let mut b = s.batch(&mut w, 0);
        if on {
            b.put(&k_addr(b'f', addr, prop), &[])?;
        } else {
            b.delete(&k_addr(b'f', addr, prop))?;
        }
        w.commit().map_err(|e| e.to_string())
    }

    /// Die Omni-Transaktionen eines Blocks (txids in Reihenfolge)
    pub fn block_txs(&self, height: u32) -> R<Vec<String>> {
        self.read(|s, r| Ok(s.get(r, &k_id(b'h', &height.to_be_bytes()))?.and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default()))
    }

    /// GetConsensusHash (consensushash.cpp): Guthaben (ohne Nullen), [DEx, MetaDEx: 3c], laufende Crowdsales nach
    /// Property, dann die Properties mit Herausgeber; ausgegeben wie uint256::GetHex (Bytes rueckwaerts)
    pub fn consensus_hash(&self) -> R<String> {
        let net = self.net;
        self.read(|s, r| {
            use sha2::{Digest, Sha256};
            let mut h = Sha256::new();
            for (k, v) in s.prefix(r, b"b")? {
                let t = tally_decode(&v);
                if t == [0; 4] {
                    continue;
                }
                let z = k.len() - 5;
                let addr = std::str::from_utf8(&k[1..z]).map_err(|e| e.to_string())?;
                let prop = u32::from_be_bytes(k[z + 1..].try_into().unwrap());
                // OmniLite: ohne metadex_reserve (D16)
                if net.rules == crate::params::Rules::OmniLite {
                    h.update(format!("{addr}|{prop}|{}|{}|{}", t[0], t[1], t[2]).as_bytes());
                } else {
                    h.update(format!("{addr}|{prop}|{}|{}|{}|{}", t[0], t[1], t[2], t[3]).as_bytes());
                }
            }
            // DEx-Angebote nach txid; der "Verkaeufer" ist der Schluessel "Adresse-Property" ohne seine letzten 2 Zeichen
            // (consensushash.cpp 182, so in Omni Core)
            let json_of = |v: &[u8]| serde_json::from_slice::<Value>(v).map_err(|e| e.to_string());
            let mut lines: Vec<(String, String)> = Vec::new();
            for (_, v) in s.prefix(r, b"d")? {
                let o = json_of(&v)?;
                let combo = format!("{}-{}", o["seller"].as_str().unwrap_or_default(), o["property"]);
                let seller = &combo[..combo.len().saturating_sub(2)];
                let txid = o["txid"].as_str().unwrap_or_default().to_string();
                let line = format!("{txid}|{seller}|{}|{}|{}|{}|{}", o["property"], o["amount"], o["desired"], o["min_fee"], o["time_limit"]);
                lines.push((txid, line));
            }
            lines.sort();
            for (_, line) in lines.drain(..) {
                h.update(line.as_bytes());
            }
            // DEx-Annahmen nach "Angebots-txid-Kaeufer"
            for (_, v) in s.prefix(r, b"a")? {
                let a = json_of(&v)?;
                let (otx, buyer) = (a["offer_txid"].as_str().unwrap_or_default(), a["buyer"].as_str().unwrap_or_default());
                lines.push((format!("{otx}-{buyer}"), format!("{otx}|{buyer}|{}|{}|{}", a["amount"], a["remaining"], a["block"])));
            }
            lines.sort();
            for (_, line) in lines.drain(..) {
                h.update(line.as_bytes());
            }
            // MetaDEx-Orders nach txid
            for (_, v) in s.prefix(r, b"m")? {
                let o = json_of(&v)?;
                let txid = o["txid"].as_str().unwrap_or_default().to_string();
                let line = format!("{txid}|{}|{}|{}|{}|{}|{}", o["address"].as_str().unwrap_or_default(), o["property"], o["amount_forsale"], o["desired_property"], o["amount_desired"], o["remaining"]);
                lines.push((txid, line));
            }
            lines.sort();
            for (_, line) in lines.drain(..) {
                h.update(line.as_bytes());
            }
            let mut crowds: Vec<(u64, String)> = Vec::new();
            for (_, v) in s.prefix(r, b"c")? {
                let c: Value = serde_json::from_slice(&v).map_err(|e| e.to_string())?;
                let id = c["property"].as_u64().unwrap_or(0);
                crowds.push((id, format!("{id}|{}|{}|{}|{}", c["property_desired"], c["deadline"], c["user_created"], c["issuer_created"])));
            }
            crowds.sort();
            for (_, line) in crowds {
                h.update(line.as_bytes());
            }
            let g = globals_from(s.get(r, b"g")?);
            let issuer = |id: u32| -> R<Option<String>> {
                if id == OMNI || id == TOMNI {
                    return Ok(Some(net.exodus.to_string()));
                }
                Ok(s.get(r, &k_id(b'p', &id.to_be_bytes()))?.and_then(|v| serde_json::from_slice::<Value>(&v).ok()).and_then(|p| p["issuer"].as_str().map(String::from)))
            };
            for id in (1..g.next_main).chain(TEST_ECO_FIRST..g.next_test) {
                if let Some(i) = issuer(id)? {
                    h.update(format!("{id}|{i}").as_bytes());
                }
            }
            let d = h.finalize();
            Ok(d.iter().rev().map(|b| format!("{b:02x}")).collect())
        })
    }
}

/// Die Property, die die Frost-Pruefung (interpretPacket) nimmt: was der Leser als `property` setzt
fn frozen_property(body: &Body) -> Option<u32> {
    Some(match body {
        Body::SimpleSend { property, .. } | Body::SendToOwners { property, .. } => *property,
        Body::SendAll { ecosystem } => *ecosystem as u32,
        Body::CreateFixed { .. } | Body::CreateManaged { .. } => 0,
        Body::CreateCrowdsale { property_desired, .. } => *property_desired,
        Body::CloseCrowdsale { property } | Body::Grant { property, .. } | Body::Revoke { property, .. } | Body::ChangeIssuer { property } => *property,
        Body::DexSellOffer { property, .. } | Body::DexAccept { property, .. } | Body::MetaDexTrade { property, .. } | Body::MetaDexCancelPrice { property, .. } | Body::MetaDexCancelPair { property, .. } => *property,
        Body::MetaDexCancelEcosystem { ecosystem } => *ecosystem as u32,
        Body::SendNonFungible { property, .. } | Body::SetNonFungibleData { property, .. } | Body::EnableFreezing { property } | Body::DisableFreezing { property } | Body::AddDelegate { property } | Body::RemoveDelegate { property } | Body::Freeze { property, .. } | Body::Unfreeze { property, .. } => *property,
        // 200, 65533-65535: Property 0, nie eingefroren
        _ => return None,
    })
}

impl chaind_core::sink::BlockSink for OmniSink {
    fn name(&self) -> &'static str {
        "omni"
    }

    fn open(&self, env: &Env, w: &mut RwTxn) -> R<()> {
        let s = Store::open(env, w)?;
        // ein Stand aus der Zeit vor dem aktuellen Schema (ohne `w`): einmal neu einlesen (Weg 2, pending_work); die
        // UTXO- und Block-Seite bleibt, wie sie ist. Ohne Omni-Bloecke (neuer Index) gibt es nichts nachzuholen.
        let want = SCHEMA.to_be_bytes();
        if s.get(w, b"!v")?.as_deref() != Some(&want[..]) {
            if s.any(w, b"h")? {
                s.put_raw(w, b"!r", &[])?;
            }
            s.put_raw(w, b"!v", &want)?;
        }
        let _ = self.db.set((env.clone(), s));
        Ok(())
    }

    fn connect(&self, w: &mut RwTxn, block: &Block, height: u32, spent: &[Vec<Coin>]) -> R<()> {
        self.apply(w, block, height, Inputs::Live(spent))
    }

    /// Weg 2 (RewindDBsAndState nach einer Reorg ueber 71/72/185/186): clear_all_state (stehen bleiben die Schwellen T,
    /// die Omni Core nicht loescht, die gemerkten Eingaenge I und das Schema !v), dann msc_initial_scan ab dem Omni-Start bis zum Block,
    /// den der Index haelt; in Stuecken
    fn pending_work(&self, w: &mut RwTxn, blocks: &dyn BlockSource, indexed: u32) -> R<bool> {
        let (_, store) = self.db()?;
        if store.get(w, b"!r")?.is_some() {
            store.clear_except(w, &[&b"T"[..], b"I", b"!v"])?;
            store.put_raw(w, b"!p", &self.net.start.max(1).to_be_bytes())?;
        }
        let Some(next) = store.get(w, b"!p")? else { return Ok(false) };
        let mut h = u32::from_be_bytes(next.as_slice().try_into().map_err(|_| "omni: !p unlesbar".to_string())?);
        let t0 = Instant::now();
        let mut n = 0;
        while h <= indexed && n < REPARSE_BLOCKS && t0.elapsed() < REPARSE_TIME {
            let b = blocks.block(h).ok_or_else(|| format!("omni: Neu-Einlesen: Block {h} ist nicht da"))?;
            self.apply(w, &b, h, Inputs::Stored)?;
            h += 1;
            n += 1;
        }
        if h > indexed {
            store.delete_raw(w, b"!p")?;
            return Ok(false);
        }
        store.put_raw(w, b"!p", &h.to_be_bytes())?;
        Ok(true)
    }

    fn disconnect(&self, w: &mut RwTxn, height: u32) -> R<()> {
        let (_, store) = self.db()?;
        // CheckForFreezeTxs: ein Eintrag 71/72/185/186 (gueltig oder nicht) in einem zurueckgenommenen Block macht die
        // Reorg in Omni Core zum vollen Neu-Einlesen (am naechsten Blockbeginn)
        let txids: Vec<String> = store.get(w, &k_id(b'h', &height.to_be_bytes()))?.and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default();
        for txid in txids {
            let rec: Value = store.get(w, &k_id(b't', txid.as_bytes()))?.and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or(Value::Null);
            if rec["type"].as_u64().is_some_and(|ty| FREEZE_TYPES.contains(&ty)) {
                store.put_raw(w, b"!r", &[])?;
            }
        }
        store.undo_block(w, height)?;
        // Omni Core laedt bei einer Reorg das MetaDEx-Buch aus dem Stand am Abzweig: nur Properties mit offenen Orders
        // haben dann einen Eintrag (E ohne Rueckweg, neu aus `m`)
        for (k, _) in store.prefix(w, b"E")? {
            store.delete_raw(w, &k)?;
        }
        let mut props: Vec<Vec<u8>> = store.prefix(w, b"m")?.into_iter().map(|(k, _)| k[1..5].to_vec()).collect();
        props.dedup();
        for p in props {
            store.put_raw(w, &k_id(b'E', &p), &[])?;
        }
        // laeuft gerade ein Neu-Einlesen ueber diese Hoehe hinaus, geht es ab hier weiter
        if let Some(next) = store.get(w, b"!p")? {
            if next.as_slice().try_into().map(u32::from_be_bytes).is_ok_and(|p| height < p) {
                store.put_raw(w, b"!p", &height.to_be_bytes())?;
            }
        }
        Ok(())
    }
}
