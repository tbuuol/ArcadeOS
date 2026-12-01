//! Der Omni-Stand, Etappe 3a (Spezifikation /state/log/omni-state-3a-spec.md, aus Omni Core master):
//! Guthaben (tally), Properties, der Exodus-Kauf (moneyman auf Regtest), Dev-OMNI, Typ 0 (Simple Send), 4 (Send All)
//! und 50 (feste Property). Andere Typen werden als "noch nicht umgesetzt" verbucht, ohne den Stand zu aendern.
//!
//! Laeuft als BlockSink im Durchlauf des Index (selbe LMDB-Transaktion); jede Aenderung geht ueber den Rueckweg
//! (store.rs), eine Reorg nimmt also alles genau zurueck.
//!
//! Schluessel in der Tabelle `omni`:
//!   b + Adresse + 0 + Property u32 BE  -> [Guthaben, Verkaufs-Reserve, Annahme-Reserve, MetaDEx-Reserve] je i64 BE
//!   p + Property u32 BE                -> Property (JSON)
//!   i + txid                           -> Property u32 BE, die diese Transaktion angelegt hat
//!   t + txid                           -> Omni-Transaktion (JSON)
//!   h + Hoehe u32 BE                   -> die Omni-Transaktionen des Blocks (JSON-Liste der txids)
//!   f + Adresse + 0 + Property u32 BE  -> eingefroren (leer; erst Etappe 3d schreibt es)
//!   g                                  -> naechste Property-Nummern und Dev-OMNI bisher (JSON)

use crate::decode::{self, Kind, Parsed};
use crate::params::OmniNet;
use crate::payload::{interpret, Body};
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

/// Ab welchem Block ein Typ (Version 0) erlaubt ist (rules.cpp, Tabelle GetRestrictions, MSC_*_BLOCK).
/// Regtest und unser testnet4: alles ab 0. Litecoin (OmniLite): erst mit dem Diff in Etappe 4.
fn activation(net: &OmniNet, tx_type: u16) -> u32 {
    if net.test {
        return 0;
    }
    match (net.chain, tx_type) {
        ("btc", 0) => 249_498,
        ("btc", 4) => 395_000,
        ("btc", 50) => 297_110,
        _ => u32::MAX,
    }
}

/// IsTransactionTypeAllowed (rules.cpp 716-740) fuer die Typen 0, 4, 50: nur Version 0, nie Property 0, das
/// Test-Oekosystem immer
fn type_allowed(net: &OmniNet, height: u32, property: u32, tx_type: u16, version: u16) -> bool {
    if version != 0 || property == 0 {
        return false;
    }
    is_test_eco(property) || height >= activation(net, tx_type)
}

/// Ein Block in Arbeit: Aenderungen mit Rueckweg
struct Ctx<'a, 'b, 't> {
    b: &'b mut Batch<'a, 't>,
    net: &'static OmniNet,
    g: Globals,
}

impl Ctx<'_, '_, '_> {
    fn tally(&self, addr: &str, prop: u32) -> Result<[i64; 4], String> {
        Ok(self.b.get(&k_addr(b'b', addr, prop))?.map(|v| tally_decode(&v)).unwrap_or([0; 4]))
    }

    fn balance(&self, addr: &str, prop: u32) -> Result<i64, String> {
        Ok(self.tally(addr, prop)?[BALANCE])
    }

    fn frozen(&self, addr: &str, prop: u32) -> Result<bool, String> {
        Ok(self.b.get(&k_addr(b'f', addr, prop))?.is_some())
    }

    /// update_tally_map(BALANCE): 0 und Ueberlauf und ein negatives Guthaben sind Fehler im Ablauf (im C++ assert),
    /// sie halten den Index an
    fn add(&mut self, addr: &str, prop: u32, amount: i64) -> Result<(), String> {
        if amount == 0 {
            return Err(format!("omni: Betrag 0 fuer {addr} #{prop}"));
        }
        if amount < 0 && self.frozen(addr, prop)? {
            return Err(format!("omni: Abbuchung von eingefrorenem {addr} #{prop}"));
        }
        let mut t = self.tally(addr, prop)?;
        let now = t[BALANCE].checked_add(amount).filter(|n| *n >= 0).ok_or_else(|| format!("omni: Guthaben {addr} #{prop} wuerde {} + {amount}", t[BALANCE]))?;
        t[BALANCE] = now;
        self.b.put(&k_addr(b'b', addr, prop), &tally_encode(&t))
    }

    /// Alle Properties einer Adresse mit Eintrag (auch 0), aufsteigend
    fn props_of(&self, addr: &str) -> Result<Vec<(u32, [i64; 4])>, String> {
        let pre = k_addr_all(addr);
        Ok(self
            .b
            .prefix(&pre)?
            .into_iter()
            .filter_map(|(k, v)| Some((u32::from_be_bytes(k.get(pre.len()..pre.len() + 4)?.try_into().ok()?), tally_decode(&v))))
            .collect())
    }

    fn property(&self, id: u32) -> Result<Option<Value>, String> {
        Ok(self.b.get(&k_id(b'p', &id.to_be_bytes()))?.and_then(|v| serde_json::from_slice(&v).ok()))
    }

    /// isPropertyNonFungible: es gibt sie und sie ist "unique" (eine fehlende gilt als nicht-NFT)
    fn is_nft(&self, id: u32) -> Result<bool, String> {
        Ok(self.property(id)?.is_some_and(|p| p["unique"].as_bool() == Some(true)))
    }

    /// IsPropertyIdValid: nicht 0 und kleiner als die naechste Nummer ihres Oekosystems
    fn id_valid(&self, id: u32) -> bool {
        id != 0 && if id < TEST_ECO_FIRST { id < self.g.next_main } else { id < self.g.next_test }
    }

    /// HandleExodusPurchase + TXExodusFundraiser
    fn purchase(&mut self, tx: &Tx, sender: &str, height: u32, time: u32) -> Result<(), String> {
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
    fn dev_omni(&mut self, time: u32) -> Result<(), String> {
        const START: u32 = 1_377_993_874;
        const ALL: i64 = 5_631_623_576_222;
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

    /// Typ 0 (logicMath_SimpleSend)
    fn simple_send(&mut self, height: u32, version: u16, sender: &str, receiver: &str, property: u32, amount: u64) -> Result<i32, String> {
        if !type_allowed(self.net, height, property, 0, version) {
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
        if self.balance(sender, property)? < amount as i64 {
            return Ok(-60025);
        }
        self.add(sender, property, -(amount as i64))?;
        self.add(receiver, property, amount as i64)?;
        Ok(0)
    }

    /// Typ 4 (logicMath_SendAll); gibt den Code und die gesendeten (Property, Betrag)
    fn send_all(&mut self, height: u32, version: u16, sender: &str, receiver: &str, ecosystem: u8) -> Result<(i32, Vec<(u32, i64)>), String> {
        let property = ecosystem as u32;
        if !type_allowed(self.net, height, property, 4, version) {
            return Ok((-83022, vec![]));
        }
        if self.is_nft(property)? {
            return Ok((-82027, vec![]));
        }
        let props = self.props_of(sender)?;
        if props.is_empty() {
            return Ok((-83054, vec![]));
        }
        let mut sent = Vec::new();
        for (id, t) in props {
            if (ecosystem == 1 && is_test_eco(id)) || (ecosystem == 2 && is_main_eco(id)) || self.frozen(sender, id)? {
                continue;
            }
            // der Stand jetzt (bei Absender == Empfaenger hat sich nichts verschoben)
            let amount = self.balance(sender, id)?;
            let _ = t;
            if amount > 0 {
                self.add(sender, id, -amount)?;
                self.add(receiver, id, amount)?;
                sent.push((id, amount));
            }
        }
        if sent.is_empty() {
            return Ok((-83055, sent));
        }
        Ok((0, sent))
    }
}

/// Typ 50 (logicMath_CreatePropertyFixed): Code und neue Property
#[allow(clippy::too_many_arguments)]
fn create_fixed(c: &mut Ctx, height: u32, block_hash: &str, txid: &str, version: u16, sender: &str, sp: &crate::payload::Sp, amount: u64) -> Result<(i32, Option<u32>), String> {
    if sp.ecosystem != 1 && sp.ecosystem != 2 {
        return Ok((-40021, None));
    }
    if !type_allowed(c.net, height, sp.ecosystem as u32, 50, version) {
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
    let id = if sp.ecosystem == 1 {
        c.g.next_main += 1;
        c.g.next_main - 1
    } else {
        c.g.next_test += 1;
        c.g.next_test - 1
    };
    let entry = json!({
        "id": id, "issuer": sender, "txid": txid, "ecosystem": sp.ecosystem, "prop_type": sp.prop_type,
        "num_tokens": amount, "category": text(&sp.category), "subcategory": text(&sp.subcategory), "name": text(&sp.name),
        "url": text(&sp.url), "data": text(&sp.data), "fixed": true, "manual": false, "unique": false,
        "creation_height": height, "creation_block": block_hash,
    });
    c.b.put(&k_id(b'p', &id.to_be_bytes()), entry.to_string().as_bytes())?;
    c.b.put(&k_id(b'i', txid.as_bytes()), &id.to_be_bytes())?;
    c.add(sender, id, amount as i64)?;
    Ok((0, Some(id)))
}

/// Die Fehlertexte (errors.h), wie omni_gettransaction sie zeigt
pub fn reason(code: i32) -> &'static str {
    match code {
        0 => "",
        -9003 => "Sender is frozen for the property",
        -60022 | -83022 | -40022 => "Transaction type or version not permitted",
        -60023 | -40023 => "Value out of range or zero",
        -60024 => "Property does not exist",
        -60025 => "Sender has insufficient balance",
        -83054 | -83055 => "Sender has no tokens to send",
        -40020 => "Block is not in the active chain",
        -40021 => "Ecosystem is invalid",
        -40036 => "Invalid property type",
        -40037 => "Property name is empty",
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

    fn db(&self) -> Result<&(Env, Store), String> {
        self.db.get().ok_or_else(|| "omni: nicht geoeffnet".to_string())
    }

    /// Lesen im aktuellen Stand
    pub fn read<T>(&self, f: impl FnOnce(&Store, &RoTxn) -> Result<T, String>) -> Result<T, String> {
        let (env, s) = self.db()?;
        let r = env.read_txn().map_err(|e| e.to_string())?;
        f(s, &r)
    }

    pub fn balance(&self, addr: &str, prop: u32) -> Result<i64, String> {
        self.tally(addr, prop).map(|t| t[BALANCE])
    }

    /// [Guthaben, Verkaufs-Reserve, Annahme-Reserve, MetaDEx-Reserve]
    pub fn tally(&self, addr: &str, prop: u32) -> Result<[i64; 4], String> {
        self.read(|s, r| Ok(s.get(r, &k_addr(b'b', addr, prop))?.map(|v| tally_decode(&v)).unwrap_or([0; 4])))
    }

    pub fn transaction(&self, txid: &str) -> Result<Option<Value>, String> {
        self.read(|s, r| Ok(s.get(r, &k_id(b't', txid.as_bytes()))?.and_then(|v| serde_json::from_slice(&v).ok())))
    }

    pub fn property(&self, id: u32) -> Result<Option<Value>, String> {
        self.read(|s, r| Ok(s.get(r, &k_id(b'p', &id.to_be_bytes()))?.and_then(|v| serde_json::from_slice(&v).ok())))
    }

    pub fn globals(&self) -> Result<Globals, String> {
        self.read(|s, r| Ok(globals_from(s.get(r, b"g")?)))
    }

    /// Nur im Test: (Adresse, Property) einfrieren oder auftauen (das tun erst die Typen 185/186 in Etappe 3d)
    #[cfg(test)]
    pub(crate) fn set_frozen(&self, addr: &str, prop: u32, on: bool) -> Result<(), String> {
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
    pub fn block_txs(&self, height: u32) -> Result<Vec<String>, String> {
        self.read(|s, r| Ok(s.get(r, &k_id(b'h', &height.to_be_bytes()))?.and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_default()))
    }

    /// GetConsensusHash (consensushash.cpp), 3a-Teil: Guthaben (ohne Nullen), dann die Properties mit Herausgeber;
    /// ausgegeben wie uint256::GetHex (Bytes rueckwaerts)
    pub fn consensus_hash(&self) -> Result<String, String> {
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
            let g = globals_from(s.get(r, b"g")?);
            let issuer = |id: u32| -> Result<Option<String>, String> {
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

impl chaind_core::sink::BlockSink for OmniSink {
    fn name(&self) -> &'static str {
        "omni"
    }

    fn open(&self, env: &Env, w: &mut RwTxn) -> Result<(), String> {
        let s = Store::open(env, w)?;
        let _ = self.db.set((env.clone(), s));
        Ok(())
    }

    fn connect(&self, w: &mut RwTxn, block: &Block, height: u32, spent: &[Vec<Coin>]) -> Result<(), String> {
        let (_, store) = self.db()?;
        if height > UNDO_KEEP {
            store.forget_block(w, height - UNDO_KEEP)?;
        }
        let mut b = store.batch(w, height);
        let g = globals_from(b.get(b"g")?);
        let mut c = Ctx { b: &mut b, net: self.net, g };
        let time = block.header.time;
        let block_hash = block.id.to_hex();
        let mut found = Vec::new();
        if height >= self.net.start {
            for (idx, tx) in block.txs.iter().enumerate() {
                let coins: Vec<(Vec<u8>, u64)> = spent.get(idx).map(|v| v.iter().map(|c| (c.script.clone(), c.value)).collect()).unwrap_or_default();
                let Some(p) = decode::parse(self.net, tx, &coins, height) else { continue };
                let sender = match &p {
                    Parsed::Omni(f) => f.sender.clone(),
                    Parsed::DexPayment { sender, .. } => sender.clone(),
                };
                c.purchase(tx, &sender, height, time)?;
                // rc 1 (Class A ohne Paket): DEx-Zahlung, Etappe 3c
                let Parsed::Omni(f) = p else { continue };
                // -9002: nicht lesbar, wird nicht verbucht
                let Some(pk) = interpret(self.net, &f.payload) else { continue };
                let txid = tx.txid.to_hex();
                let receiver = if f.reference.is_empty() { sender.clone() } else { f.reference.clone() };
                let mut rec = json!({
                    "txid": txid, "block": height, "idx": idx, "type": pk.tx_type, "version": pk.version,
                    "sender": sender, "reference": f.reference, "class": format!("{:?}", f.class), "fee": f.fee,
                });
                // der Frost-Pruefung (interpretPacket) geht die Property voraus, die der Leser setzt
                let frozen_prop = match &pk.body {
                    Body::SimpleSend { property, .. } => Some(*property),
                    Body::SendAll { ecosystem } => Some(*ecosystem as u32),
                    Body::CreateFixed { .. } => Some(0),
                    _ => None,
                };
                let code: Option<i32> = match (&pk.body, frozen_prop) {
                    (_, Some(fp)) if c.frozen(&sender, fp)? => Some(-9003),
                    (Body::SimpleSend { property, amount }, _) => {
                        rec["receiver"] = json!(receiver);
                        rec["property"] = json!(property);
                        rec["amount"] = json!(amount);
                        Some(c.simple_send(height, pk.version, &sender, &receiver, *property, *amount)?)
                    }
                    (Body::SendAll { ecosystem }, _) => {
                        rec["receiver"] = json!(receiver);
                        rec["ecosystem"] = json!(ecosystem);
                        let (code, sent) = c.send_all(height, pk.version, &sender, &receiver, *ecosystem)?;
                        rec["subsends"] = json!(sent.iter().map(|(p, a)| json!({"property": p, "amount": a})).collect::<Vec<_>>());
                        rec["amount"] = json!(sent.len());
                        Some(code)
                    }
                    (Body::CreateFixed { sp, amount }, _) => {
                        rec["amount"] = json!(amount);
                        rec["ecosystem"] = json!(sp.ecosystem);
                        let (code, id) = create_fixed(&mut c, height, &block_hash, &txid, pk.version, &sender, sp, *amount)?;
                        if let Some(id) = id {
                            rec["property"] = json!(id);
                        }
                        Some(code)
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
                    // ein Typ, den Etappe 3a noch nicht kennt: verbucht, aber ohne Urteil (der Stand ist ab hier
                    // nicht mehr sicher wie Omni Core)
                    None => rec["unimplemented"] = json!(true),
                }
                c.b.put(&k_id(b't', txid.as_bytes()), rec.to_string().as_bytes())?;
                found.push(txid);
            }
        }
        if self.dev_omni && self.net.dev_omni {
            c.dev_omni(time)?;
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

    fn disconnect(&self, w: &mut RwTxn, height: u32) -> Result<(), String> {
        let (_, store) = self.db()?;
        store.undo_block(w, height)
    }
}
