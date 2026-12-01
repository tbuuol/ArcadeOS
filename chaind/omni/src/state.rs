//! Der Omni-Stand (Spezifikationen /state/log/omni-state-3a-spec.md und -3b-spec.md, aus Omni Core master).
//! 3a: Guthaben (tally), Properties, der Exodus-Kauf (moneyman auf Regtest), Dev-OMNI, Typ 0 (Simple Send), 4 (Send All),
//! 50 (feste Property). 3b: Crowdsales (51, 53, Teilnahme per Versand, Ablauf am Blockbeginn), Send To Owners (3, v0),
//! verwaltete Properties (54, 55, 56) und Herausgeberwechsel (70). Andere Typen (und STO v1, NFT-Zuteilungen) werden als
//! "noch nicht umgesetzt" verbucht, ohne den Stand zu aendern.
//!
//! Laeuft als BlockSink im Durchlauf des Index (selbe LMDB-Transaktion); jede Aenderung geht ueber den Rueckweg
//! (store.rs), eine Reorg nimmt also alles genau zurueck.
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

use crate::crowd;
use crate::decode::{self, Kind, Parsed};
use crate::params::OmniNet;
use crate::payload::{interpret, Body, Sp};
use crate::store::{Batch, Store};
use arcade_chain::{Block, Tx};
use chaind_core::mempool::Coin;
use heed::{Env, RoTxn, RwTxn};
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

const BALANCE: usize = 0;

pub fn is_test_eco(p: u32) -> bool {
    p == TOMNI || p >= TEST_ECO_FIRST
}

pub fn is_main_eco(p: u32) -> bool {
    p != 0 && !is_test_eco(p)
}

// ------------------------------------------------------------------ Schluessel

fn k_addr(pre: u8, addr: &str, prop: u32) -> Vec<u8> {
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

fn k_id(pre: u8, id: &[u8]) -> Vec<u8> {
    let mut k = vec![pre];
    k.extend_from_slice(id);
    k
}

fn k_prop(pre: u8, prop: u32, rest: &[u8]) -> Vec<u8> {
    let mut k = vec![pre];
    k.extend_from_slice(&prop.to_be_bytes());
    k.extend_from_slice(rest);
    k
}

fn tally_decode(v: &[u8]) -> [i64; 4] {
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

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

// ------------------------------------------------------------------ Regeln

/// Aktivierungshoehen (rules.cpp: MSC_*_BLOCK und Features) je Netz. Regtest und unser testnet4: alles ab 0 ausser
/// STO v1, Grant-Effekte und Oekosystem-Kreuzung (999999 wie Omni Core Regtest). Bitcoin: Omni Core Mainnet. Litecoin:
/// erst mit dem Diff in Etappe 4 (bis dahin nichts).
#[derive(Clone, Copy)]
enum Rule {
    Send,
    SendAll,
    Sp,
    ManualSp,
    Sto,
    StoV1,
    GrantEffects,
    Crossover,
    NonFungible,
}

fn activation(net: &OmniNet, r: Rule) -> u32 {
    if net.test {
        return match r {
            Rule::StoV1 | Rule::GrantEffects | Rule::Crossover => 999_999,
            _ => 0,
        };
    }
    match (net.chain, r) {
        ("btc", Rule::Send) => 249_498,
        ("btc", Rule::SendAll) => 395_000,
        ("btc", Rule::Sp) => 297_110,
        ("btc", Rule::ManualSp) => 323_230,
        ("btc", Rule::Sto) => 342_650,
        ("btc", Rule::GrantEffects) => 394_500,
        ("btc", Rule::Crossover) => 395_000,
        _ => u32::MAX,
    }
}

fn feature(net: &OmniNet, height: u32, r: Rule) -> bool {
    height >= activation(net, r)
}

/// IsTransactionTypeAllowed (rules.cpp 716-740, Tabelle 34-88): nur die Zeilen der Tabelle, nie Property 0, das
/// Test-Oekosystem immer
fn type_allowed(net: &OmniNet, height: u32, property: u32, tx_type: u16, version: u16) -> bool {
    let rule = match (tx_type, version) {
        (0, 0) => Rule::Send,
        (3, 0) => Rule::Sto,
        (3, 1) => Rule::StoV1,
        (4, 0) => Rule::SendAll,
        (50, 0) | (51, 0) | (51, 1) | (53, 0) => Rule::Sp,
        (54, 0) | (55, 0) | (56, 0) | (70, 0) => Rule::ManualSp,
        _ => return false,
    };
    if property == 0 {
        return false;
    }
    is_test_eco(property) || feature(net, height, rule)
}

/// Was eine Transaktion mitbringt
struct TxIn<'s> {
    txid: &'s str,
    idx: usize,
    version: u16,
    sender: &'s str,
    receiver: &'s str,
}

/// Ein Block in Arbeit: Aenderungen mit Rueckweg
struct Ctx<'a, 'b, 't> {
    b: &'b mut Batch<'a, 't>,
    net: &'static OmniNet,
    g: Globals,
    height: u32,
    time: u32,
    block_hash: String,
}

type R<T> = Result<T, String>;

impl Ctx<'_, '_, '_> {
    fn tally(&self, addr: &str, prop: u32) -> R<[i64; 4]> {
        Ok(self.b.get(&k_addr(b'b', addr, prop))?.map(|v| tally_decode(&v)).unwrap_or([0; 4]))
    }

    fn balance(&self, addr: &str, prop: u32) -> R<i64> {
        Ok(self.tally(addr, prop)?[BALANCE])
    }

    fn frozen(&self, addr: &str, prop: u32) -> R<bool> {
        Ok(self.b.get(&k_addr(b'f', addr, prop))?.is_some())
    }

    /// Alle Einheiten einer Property (Summe aller Plaetze ueber alle Adressen)
    fn units(&self, prop: u32) -> R<i64> {
        Ok(self.b.get(&k_prop(b'n', prop, &[]))?.and_then(|v| v.try_into().ok()).map(i64::from_be_bytes).unwrap_or(0))
    }

    /// update_tally_map(BALANCE): 0 und Ueberlauf und ein negatives Guthaben sind Fehler im Ablauf (im C++ assert),
    /// sie halten den Index an. Fuehrt die Summe (n) und den Eigentuemer-Index (o) mit.
    fn add(&mut self, addr: &str, prop: u32, amount: i64) -> R<()> {
        if amount == 0 {
            return Err(format!("omni: Betrag 0 fuer {addr} #{prop}"));
        }
        if amount < 0 && self.frozen(addr, prop)? {
            return Err(format!("omni: Abbuchung von eingefrorenem {addr} #{prop}"));
        }
        let key = k_addr(b'b', addr, prop);
        let old = self.b.get(&key)?;
        let mut t = old.as_deref().map(tally_decode).unwrap_or([0; 4]);
        let now = t[BALANCE].checked_add(amount).filter(|n| *n >= 0).ok_or_else(|| format!("omni: Guthaben {addr} #{prop} wuerde {} + {amount}", t[BALANCE]))?;
        t[BALANCE] = now;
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
    fn owners_of(&self, prop: u32) -> R<Vec<String>> {
        let pre = k_prop(b'o', prop, &[]);
        Ok(self.b.prefix(&pre)?.into_iter().map(|(k, _)| text(&k[pre.len()..])).collect())
    }

    fn property(&self, id: u32) -> R<Option<Value>> {
        Ok(self.b.get(&k_id(b'p', &id.to_be_bytes()))?.and_then(|v| serde_json::from_slice(&v).ok()))
    }

    fn put_property(&mut self, id: u32, p: &Value) -> R<()> {
        self.b.put(&k_id(b'p', &id.to_be_bytes()), p.to_string().as_bytes())
    }

    /// Herausgeber (getIssuer am laufenden Block = das Feld; 1 und 2: Exodus)
    fn issuer(&self, id: u32) -> R<Option<String>> {
        if id == OMNI || id == TOMNI {
            return Ok(Some(self.net.exodus.to_string()));
        }
        Ok(self.property(id)?.and_then(|p| p["issuer"].as_str().map(String::from)))
    }

    /// isPropertyNonFungible: es gibt sie und sie ist "unique" (eine fehlende gilt als nicht-NFT)
    fn is_nft(&self, id: u32) -> R<bool> {
        Ok(self.property(id)?.is_some_and(|p| p["unique"].as_bool() == Some(true)))
    }

    /// isPropertyDivisible: ohne Eintrag teilbar (auch 1, 2), sonst Typ 2, 66, 130
    fn is_divisible(&self, id: u32) -> R<bool> {
        Ok(match self.property(id)? {
            None => true,
            Some(p) => matches!(p["prop_type"].as_u64(), Some(2 | 66 | 130)),
        })
    }

    /// getTotalTokens: feste Property ihre Anzahl, sonst die Summe (der Gebuehren-Topf kommt in 3c dazu)
    fn total_tokens(&self, id: u32) -> R<i64> {
        if let Some(p) = self.property(id)? {
            if p["fixed"].as_bool() == Some(true) {
                return Ok(p["num_tokens"].as_i64().unwrap_or(0));
            }
        }
        self.units(id)
    }

    /// IsPropertyIdValid: nicht 0 und kleiner als die naechste Nummer ihres Oekosystems
    fn id_valid(&self, id: u32) -> bool {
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
        Ok(())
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
        if !type_allowed(self.net, self.height, property, 0, t.version) {
            return Ok(-60022);
        }
        if self.is_nft(property)? {
            return Ok(-82027);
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

    /// Typ 3 (logicMath_SendToOwners), Version 0; Version 1 (Gebuehren-Topf, 3c) bis zu den Pruefungen
    fn send_to_owners(&mut self, t: &TxIn, property: u32, amount: u64, distribution: Option<u32>, rec: &mut Value) -> R<Option<i32>> {
        if !type_allowed(self.net, self.height, property, 3, t.version) {
            return Ok(Some(-50022));
        }
        if self.is_nft(property)? {
            return Ok(Some(-82027));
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
        if t.version > 0 {
            // die Gebuehr geht in Version 1 in den Gebuehren-Topf: Etappe 3c
            return Ok(None);
        }
        // Gebuehr verbrannt, dann die Anteile (groesster Betrag zuerst, bei gleichem die kleinere Adresse)
        self.add(t.sender, fee_property, -fee)?;
        let mut list = Vec::new();
        for (addr, will) in &receivers {
            self.add(t.sender, property, -will)?;
            self.add(addr, property, *will)?;
            list.push(json!([addr, will]));
        }
        rec["sto"] = json!({"fee_property": fee_property, "fee": fee, "receivers": list});
        Ok(Some(0))
    }

    /// STO_GetReceivers (sto.cpp 35-109): ohne den Absender, je aufgerundet, die groessten Eigentuemer zuerst (bei
    /// gleichem Bestand die kleinere Adresse); Rueckgabe in der Reihenfolge, in der das C++ bucht (Betrag absteigend,
    /// Adresse aufsteigend)
    fn sto_receivers(&self, sender: &str, property: u32, amount: i64) -> R<Vec<(String, i64)>> {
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
        if !type_allowed(self.net, self.height, property, 4, t.version) {
            return Ok((-83022, vec![]));
        }
        if self.is_nft(property)? {
            return Ok((-82027, vec![]));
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
        if !type_allowed(self.net, self.height, sp.ecosystem as u32, 50, t.version) {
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
        Ok((0, Some(id)))
    }

    /// Typ 51 (logicMath_CreatePropertyVariable): ein Crowdsale, noch ohne Einheiten
    #[allow(clippy::too_many_arguments)]
    fn create_crowd(&mut self, t: &TxIn, sp: &Sp, desired: u32, per_unit: u64, deadline: u64, early_bird: u8, percentage: u8) -> R<(i32, Option<u32>)> {
        if sp.ecosystem != 1 && sp.ecosystem != 2 {
            return Ok((-40021, None));
        }
        if feature(self.net, self.height, Rule::Crossover) && is_test_eco(sp.ecosystem as u32) != is_test_eco(desired) {
            return Ok((-40050, None));
        }
        if !type_allowed(self.net, self.height, sp.ecosystem as u32, 51, t.version) {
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
        if !type_allowed(self.net, self.height, property, 53, t.version) {
            return Ok((-40022, 0));
        }
        if self.is_nft(property)? {
            return Ok((-82027, 0));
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
        if !type_allowed(self.net, self.height, sp.ecosystem as u32, 54, t.version) {
            return Ok((-40022, None));
        }
        if !matches!(sp.prop_type, 1 | 2 | 5) {
            return Ok((-40036, None));
        }
        if sp.prop_type == 5 && !feature(self.net, self.height, Rule::NonFungible) {
            return Ok((-40022, None));
        }
        if sp.name.is_empty() {
            return Ok((-40037, None));
        }
        let id = self.next_id(sp.ecosystem);
        let mut e = self.new_entry(t, id, sp);
        e["num_tokens"] = json!(0);
        e["fixed"] = json!(false);
        e["manual"] = json!(true);
        e["unique"] = json!(sp.prop_type == 5);
        self.put_property(id, &e)?;
        self.b.put(&k_id(b'i', t.txid.as_bytes()), &id.to_be_bytes())?;
        Ok((0, Some(id)))
    }

    /// Typ 55 (logicMath_GrantTokens); None: eine NFT-Zuteilung, die erst Etappe 3d bucht
    fn grant(&mut self, t: &TxIn, property: u32, amount: u64, rec: &mut Value) -> R<Option<i32>> {
        if !type_allowed(self.net, self.height, property, 55, t.version) {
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
        // Delegierte (73/74) kommen in Etappe 3d: dann darf nur der Delegierte
        let delegate = sp["delegate"].as_str().unwrap_or("");
        let allowed = if delegate.is_empty() { sp["issuer"].as_str() == Some(t.sender) } else { delegate == t.sender };
        if !allowed {
            return Ok(Some(-82043));
        }
        if amount as i64 > i64::MAX - self.total_tokens(property)? {
            return Ok(Some(-82044));
        }
        if sp["unique"].as_bool() == Some(true) {
            return Ok(None);
        }
        self.b.put(&k_prop(b'x', property, t.txid.as_bytes()), json!([amount, 0]).to_string().as_bytes())?;
        self.add(t.receiver, property, amount as i64)?;
        if !feature(self.net, self.height, Rule::GrantEffects) {
            if let Some(p) = self.participate(t, property, amount as i64)? {
                rec["crowdsale"] = p;
            }
        }
        Ok(Some(0))
    }

    /// Typ 56 (logicMath_RevokeTokens): jeder Inhaber kann eigene Einheiten verbrennen
    fn revoke(&mut self, t: &TxIn, property: u32, amount: u64) -> R<i32> {
        if !type_allowed(self.net, self.height, property, 56, t.version) {
            return Ok(-82022);
        }
        if self.is_nft(property)? {
            return Ok(-82027);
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
        Ok(0)
    }

    /// Typ 70 (logicMath_ChangeIssuer): auch feste und Crowdsale-Properties; der Empfaenger ist die Referenz (ohne
    /// Vorgabe)
    fn change_issuer(&mut self, t: &TxIn, property: u32, reference: &str) -> R<i32> {
        if !type_allowed(self.net, self.height, property, 70, t.version) {
            return Ok(-82022);
        }
        if self.is_nft(property)? {
            return Ok(-82027);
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
        -60022 | -83022 | -40022 | -50022 | -82022 => "Transaction type or version not permitted",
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
        _ => "Unknown error",
    }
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

    /// Ohne Dev-OMNI (wie Omni Core -disabledevmsc=1, nur fuer Regtest-Vergleiche)
    pub fn without_dev_omni(mut self) -> OmniSink {
        self.dev_omni = false;
        self
    }

    fn db(&self) -> R<&(Env, Store)> {
        self.db.get().ok_or_else(|| "omni: nicht geoeffnet".to_string())
    }

    /// Lesen im aktuellen Stand
    pub fn read<T>(&self, f: impl FnOnce(&Store, &RoTxn) -> R<T>) -> R<T> {
        let (env, s) = self.db()?;
        let r = env.read_txn().map_err(|e| e.to_string())?;
        f(s, &r)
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

    pub fn property(&self, id: u32) -> R<Option<Value>> {
        self.read(|s, r| Ok(s.get(r, &k_id(b'p', &id.to_be_bytes()))?.and_then(|v| serde_json::from_slice(&v).ok())))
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
                h.update(format!("{addr}|{prop}|{}|{}|{}|{}", t[0], t[1], t[2], t[3]).as_bytes());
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
        _ => return None,
    })
}

impl chaind_core::sink::BlockSink for OmniSink {
    fn name(&self) -> &'static str {
        "omni"
    }

    fn open(&self, env: &Env, w: &mut RwTxn) -> R<()> {
        let s = Store::open(env, w)?;
        let _ = self.db.set((env.clone(), s));
        Ok(())
    }

    fn connect(&self, w: &mut RwTxn, block: &Block, height: u32, spent: &[Vec<Coin>]) -> R<()> {
        let (_, store) = self.db()?;
        if height > UNDO_KEEP {
            store.forget_block(w, height - UNDO_KEEP)?;
        }
        let mut b = store.batch(w, height);
        let g = globals_from(b.get(b"g")?);
        let mut c = Ctx { b: &mut b, net: self.net, g, height, time: block.header.time, block_hash: block.id.to_hex() };
        // Blockbeginn: abgelaufene Crowdsales (im Rueckweg dieses Blocks)
        c.expire_crowds()?;
        let mut found = Vec::new();
        if height >= self.net.start {
            for (idx, tx) in block.txs.iter().enumerate() {
                let coins: Vec<(Vec<u8>, u64)> = spent.get(idx).map(|v| v.iter().map(|c| (c.script.clone(), c.value)).collect()).unwrap_or_default();
                let Some(p) = decode::parse(self.net, tx, &coins, height) else { continue };
                let sender = match &p {
                    Parsed::Omni(f) => f.sender.clone(),
                    Parsed::DexPayment { sender, .. } => sender.clone(),
                };
                c.purchase(tx, &sender)?;
                // rc 1 (Class A ohne Paket): DEx-Zahlung, Etappe 3c
                let Parsed::Omni(f) = p else { continue };
                // -9002: nicht lesbar, wird nicht verbucht
                let Some(pk) = interpret(self.net, &f.payload) else { continue };
                let txid = tx.txid.to_hex();
                // 0, 4, 55: ohne Referenz an sich selbst; 70 nimmt die Referenz, wie sie ist
                let receiver = if f.reference.is_empty() { sender.clone() } else { f.reference.clone() };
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
                    (Body::Grant { property, amount, .. }, _) => {
                        rec["receiver"] = json!(receiver);
                        rec["property"] = json!(property);
                        rec["amount"] = json!(amount);
                        c.grant(&t, *property, *amount, &mut rec)?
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
                    _ => None,
                };
                match code {
                    Some(code) => {
                        rec["valid"] = json!(code == 0);
                        rec["code"] = json!(code);
                        if code != 0 {
                            rec["invalidreason"] = json!(reason(code));
                        }
                    }
                    // ein Typ (oder Fall), den es hier noch nicht gibt: verbucht, aber ohne Urteil (der Stand ist ab
                    // hier nicht mehr sicher wie Omni Core)
                    None => rec["unimplemented"] = json!(true),
                }
                c.b.put(&k_id(b't', txid.as_bytes()), rec.to_string().as_bytes())?;
                found.push(txid);
            }
        }
        if self.dev_omni && self.net.dev_omni {
            c.dev_omni()?;
        }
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

    fn disconnect(&self, w: &mut RwTxn, height: u32) -> R<()> {
        let (_, store) = self.db()?;
        store.undo_block(w, height)
    }
}
