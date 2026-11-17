//! App index rules (from arcadeos-admin appindex.rs): inscriptions in pieces, app cards, transfers, swaps, bundles.
use crate::tx::{internal, shown, Txid};
use crate::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

/// Stuecke unfertiger Inschriften, die gehalten werden (Bytes); darueber faellt die aelteste unfertige weg
pub const PENDING_MOST: usize = 64 * 1024 * 1024;

/// Eine fertige Inschrift: Inhaltstyp, Groesse, sha256, Ersteller, Hoehe, Stuecke (txids, Manifest-Stueck zuerst)
#[derive(Clone)]
pub struct Insc {
    pub ctype: String,
    pub total: u32,
    pub sha: [u8; 32],
    pub creator: String,
    pub h: u32,
    pub pieces: Vec<String>,
    /// laufende Nummer (Reihenfolge, in der Inschriften fertig wurden, wie die Arcades)
    pub number: u64,
    /// wem sie gehoert (Uebertragungen KIND_TRANSFER; Tausch/Buendel noch nicht)
    pub owner: String,
    pub json: String,
    pub pos: u32,
    /// Hoehe jedes Stuecks (wie `pieces`): /content liest sie aus ihrem Block (ein chaind ohne Transaktions-Index)
    pub piece_h: Vec<u32>,
}

/// Eine fertige App-Karte
#[derive(Clone)]
pub struct Card {
    pub txid: String,
    pub creator: String,
    pub h: u32,
    pub pos: u32,
    pub game: Value,
}

#[derive(Default, Clone)]
pub struct Pending {
    /// countdown -> (Inhalt des Stuecks, txid, Hoehe, Position)
    pub pieces: BTreeMap<u16, (Vec<u8>, String, u32, u32)>,
    pub bytes: usize,
    pub first_h: u32,
}

#[derive(Default)]
pub struct Idx {
    pub height: u32,
    pub hash: Txid,
    /// (Absender, id) -> Stuecke
    pub pending: HashMap<(String, [u8; 8]), Pending>,
    pub pending_bytes: usize,
    /// alle App-Karten, auch ersetzte (die neueste je Ersteller+Name zeigt cards())
    pub cards: Vec<Card>,
    pub inscriptions: u64,
    /// jede fertige Inschrift: txid -> wo ihre Stuecke liegen (fuer /content, content.rs)
    pub insc: HashMap<String, Insc>,
    /// chaind: what this block changed (old values first), for writing the rows and for undo; None in arcadeos-admin
    pub journal: Option<Journal>,
}

/// The rows a block changed, each with its value before the block (None: it did not exist)
#[derive(Default, Clone)]
pub struct Journal {
    pub insc: BTreeMap<String, Option<Insc>>,
    pub pend: BTreeMap<(String, [u8; 8]), Option<Pending>>,
    /// cards / inscriptions count before the block, when it added some
    pub cards: Option<usize>,
    pub inscriptions: Option<u64>,
}

impl Idx {
    fn j_insc(&mut self, t: &str) {
        if let Some(j) = self.journal.as_mut() {
            if !j.insc.contains_key(t) {
                j.insc.insert(t.to_string(), self.insc.get(t).cloned());
            }
        }
    }
    fn j_pend(&mut self, k: &(String, [u8; 8])) {
        if let Some(j) = self.journal.as_mut() {
            if !j.pend.contains_key(k) {
                j.pend.insert(k.clone(), self.pending.get(k).cloned());
            }
        }
    }
    /// Take a block back: every row it changed gets its old value again
    pub fn undo(&mut self, j: &Journal) {
        for (t, old) in &j.insc {
            match old {
                Some(i) => {
                    self.insc.insert(t.clone(), i.clone());
                }
                None => {
                    self.insc.remove(t);
                }
            }
        }
        for (k, old) in &j.pend {
            match old {
                Some(p) => {
                    self.pending.insert(k.clone(), p.clone());
                }
                None => {
                    self.pending.remove(k);
                }
            }
        }
        self.pending_bytes = self.pending.values().map(|p| p.bytes).sum();
        if let Some(n) = j.cards {
            self.cards.truncate(n);
        }
        if let Some(n) = j.inscriptions {
            self.inscriptions = n;
        }
    }
}

pub fn text(v: &Value, limit: usize) -> String {
    let s = match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return String::new(),
    };
    s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(limit).collect()
}

pub fn txid_field(v: &Value) -> String {
    let s = v.as_str().unwrap_or("").to_ascii_lowercase();
    if s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit()) { s } else { String::new() }
}

/// Die Karte, die ein JSON-Feld beschreibt ("app" oder "game" mit Namen), gesaeubert; None wenn keine
pub fn parse_card(json_text: &str) -> Option<Value> {
    let said: Value = serde_json::from_str(json_text).ok()?;
    let g = ["game", "app"].iter().find_map(|k| said.get(*k).filter(|x| x.is_object()))?;
    let name = text(&g["name"], 60);
    if name.is_empty() {
        return None;
    }
    let flag = |k: &str| g.get(k) == Some(&Value::Bool(true));
    Some(json!({
        "name": name, "description": text(&g["description"], 280), "version": text(&g["version"], 20),
        "players": text(&g["players"], 20), "genre": text(&g["genre"], 24),
        "multiplayer": flag("multiplayer"), "wallet": flag("wallet"), "media": flag("media"), "pictures": flag("pictures"),
        "notify": flag("notify"), "contacts": flag("contacts"), "groups": flag("groups"),
        "cover": txid_field(&g["cover"]), "play": txid_field(&g["play"]),
    }))
}

/// Schluessel einer App fuer die Schalter: Ersteller und Name als Link-Teil (games.py app_key / slug)
pub fn app_key(creator: &str, name: &str) -> String {
    let mut slug = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            slug.push(c);
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug = slug.trim_matches('-');
    format!("app:{creator}:{}", if slug.is_empty() { "app" } else { &slug[..slug.len().min(80)] })
}

/// Ein Stueck: ("INSC" 01 01) id(8) countdown(2) clen(2) body
pub fn chunk(data: &[u8]) -> Option<([u8; 8], u16, &[u8])> {
    let p = data.strip_prefix(b"INSC\x01\x01")?;
    let id: [u8; 8] = p.get(..8)?.try_into().ok()?;
    let countdown = u16::from_be_bytes(p.get(8..10)?.try_into().ok()?);
    let clen = u16::from_be_bytes(p.get(10..12)?.try_into().ok()?) as usize;
    let body = p.get(12..12 + clen)?;
    Some((id, countdown, body))
}

/// Manifest: total(4) sha256(32) ctype_len(1) ctype json_len(2) json, danach Inhalt
pub fn manifest(raw: &[u8]) -> Option<(u32, [u8; 32], String, String, &[u8])> {
    let total = u32::from_be_bytes(raw.get(..4)?.try_into().ok()?);
    let sha: [u8; 32] = raw.get(4..36)?.try_into().ok()?;
    let cl = *raw.get(36)? as usize;
    let ctype = String::from_utf8_lossy(raw.get(37..37 + cl)?).into_owned();
    let at = 37 + cl;
    let jl = u16::from_be_bytes(raw.get(at..at + 2)?.try_into().ok()?) as usize;
    let js = String::from_utf8_lossy(raw.get(at + 2..at + 2 + jl)?).into_owned();
    Some((total, sha, ctype, js, &raw[at + 2 + jl..]))
}

impl Idx {
    pub fn piece(&mut self, from: &str, id: [u8; 8], countdown: u16, body: &[u8], txid: String, h: u32, pos: u32) {
        let key = (from.to_string(), id);
        self.j_pend(&key);
        let p = self.pending.entry(key.clone()).or_insert_with(|| Pending { first_h: h, ..Default::default() });
        if p.pieces.contains_key(&countdown) {
            return; // dasselbe Stueck noch einmal: zaehlt nicht
        }
        p.bytes += body.len();
        self.pending_bytes += body.len();
        p.pieces.insert(countdown, (body.to_vec(), txid, h, pos));
        // fertig, wenn 0..=hoechster countdown alle da sind
        let top = *p.pieces.keys().next_back().unwrap();
        if p.pieces.len() != top as usize + 1 {
            self.trim();
            return;
        }
        // Wie die Arcades (Assembly.join): alle Stuecke vom hoechsten countdown abwaerts aneinander, daraus das
        // Manifest (es kann ueber mehrere Stuecke reichen) und der Inhalt, gekuerzt auf seine Groesse; stimmt der
        // sha256 nicht, bleiben die Stuecke liegen (ein spaeteres Stueck kann den Satz noch richtig machen).
        let p = self.pending.get(&key).unwrap();
        let stream: Vec<u8> = (0..=top).rev().flat_map(|c| p.pieces[&c].0.iter().copied()).collect();
        let first_txid = p.pieces[&top].1.clone();
        let Some((total, sha, ctype, js, rest)) = manifest(&stream) else { return self.trim() };
        let total = total as usize;
        if rest.len() < total || <[u8; 32]>::from(Sha256::digest(&rest[..total])) != sha {
            return self.trim();
        }
        let p = self.pending.remove(&key).unwrap();
        self.pending_bytes -= p.bytes;
        if let Some(j) = self.journal.as_mut() {
            j.inscriptions.get_or_insert(self.inscriptions);
        }
        self.j_insc(&first_txid);
        self.inscriptions += 1;
        let number = self.inscriptions - 1;
        self.insc.insert(first_txid.clone(), Insc { ctype: ctype.clone(), total: total as u32, sha, creator: from.to_string(), h,
            number, owner: from.to_string(), json: js.clone(), pos,
            pieces: (0..=top).rev().map(|c| p.pieces[&c].1.clone()).collect(),
            piece_h: (0..=top).rev().map(|c| p.pieces[&c].2).collect() });
        if !ctype.to_ascii_lowercase().starts_with("text/html") {
            return;
        }
        if let Some(game) = parse_card(&js) {
            if let Some(j) = self.journal.as_mut() {
                j.cards.get_or_insert(self.cards.len());
            }
            self.cards.push(Card { txid: first_txid, creator: from.to_string(), h, pos, game });
        }
    }

    /// Zu viele unfertige Stuecke: die aelteste unfertige Inschrift geht
    pub fn trim(&mut self) {
        while self.pending_bytes > PENDING_MOST {
            let Some(old) = self.pending.iter().min_by_key(|(_, p)| p.first_h).map(|(k, _)| k.clone()) else { break };
            self.j_pend(&old);
            if let Some(p) = self.pending.remove(&old) {
                self.pending_bytes -= p.bytes;
            }
        }
    }

    /// Alles nach Block `to` vergessen (Reorg); `hash`: der Block `to`
    pub fn rewind(&mut self, to: u32, hash: Txid) -> Result<(), String> {
        self.cards.retain(|c| c.h <= to);
        self.insc.retain(|_, i| i.h <= to);
        for p in self.pending.values_mut() {
            let gone: Vec<u16> = p.pieces.iter().filter(|(_, x)| x.2 > to).map(|(k, _)| *k).collect();
            for k in gone {
                if let Some(x) = p.pieces.remove(&k) {
                    p.bytes -= x.0.len();
                    self.pending_bytes -= x.0.len();
                }
            }
        }
        self.pending.retain(|_, p| !p.pieces.is_empty());
        self.height = to;
        self.hash = hash;
        Ok(())
    }

    pub fn to_value(&self) -> Value {
        let cards: Vec<Value> = self.cards.iter().map(|c| json!({"txid": c.txid, "creator": c.creator, "h": c.h, "pos": c.pos, "game": c.game})).collect();
        let pending: Vec<Value> = self.pending.iter().map(|((from, id), p)| json!({"from": from, "id": hex::encode(id), "first_h": p.first_h,
            "pieces": p.pieces.iter().map(|(c, (b, t, h, pos))| json!([c, hex::encode(b), t, h, pos])).collect::<Vec<_>>()})).collect();
        let insc: serde_json::Map<String, Value> = self.insc.iter().map(|(t, i)| (t.clone(), json!([i.ctype, i.total, hex::encode(i.sha), i.creator, i.h, i.pieces, i.number, i.owner, i.json, i.pos, i.piece_h])))
            .collect();
        json!({"version": VERSION, "height": self.height, "hash": shown(&self.hash), "inscriptions": self.inscriptions, "cards": cards, "pending": pending, "insc": insc})
    }

    pub fn save(&self, path: &PathBuf) {
        let v = self.to_value();
        let tmp = path.with_extension("new");
        if std::fs::write(&tmp, v.to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }

    pub fn load(path: &PathBuf) -> (Idx, u64) {
        match std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
            Some(v) => Idx::from_value(&v),
            None => (Idx { height: ACTIVATION as u32 - 1, ..Default::default() }, VERSION),
        }
    }

    pub fn from_value(v: &Value) -> (Idx, u64) {
        let mut i = Idx { height: ACTIVATION as u32 - 1, ..Default::default() };
        // aeltere Fassung ohne die Stuecke jeder Inschrift: von vorn lesen. Fassung 3 (ohne Tausch/Buendel, txid der
        // Uebertragung verdreht) wird geladen und gezeigt, bis Fassung 4 neu gelesen ist (run)
        let version = v["version"].as_u64().unwrap_or(0);
        if !(3..=VERSION).contains(&version) {
            return (i, VERSION);
        }
        for (t, x) in v["insc"].as_object().into_iter().flatten() {
            let Some(sha) = x[2].as_str().and_then(|s| hex::decode(s).ok()).and_then(|b| <[u8; 32]>::try_from(b).ok()) else { continue };
            i.insc.insert(t.clone(), Insc { ctype: x[0].as_str().unwrap_or("").into(), total: x[1].as_u64().unwrap_or(0) as u32, sha,
                creator: x[3].as_str().unwrap_or("").into(), h: x[4].as_u64().unwrap_or(0) as u32,
                pieces: x[5].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(String::from)).collect(),
                number: x[6].as_u64().unwrap_or(0), owner: x[7].as_str().unwrap_or("").into(), json: x[8].as_str().unwrap_or("").into(),
                pos: x[9].as_u64().unwrap_or(0) as u32,
                piece_h: x[10].as_array().into_iter().flatten().filter_map(|h| h.as_u64().map(|h| h as u32)).collect() });
        }
        i.height = v["height"].as_u64().unwrap_or(i.height as u64) as u32;
        i.hash = internal(v["hash"].as_str().unwrap_or("")).unwrap_or([0; 32]);
        i.inscriptions = v["inscriptions"].as_u64().unwrap_or(0);
        for c in v["cards"].as_array().into_iter().flatten() {
            i.cards.push(Card { txid: c["txid"].as_str().unwrap_or("").into(), creator: c["creator"].as_str().unwrap_or("").into(),
                h: c["h"].as_u64().unwrap_or(0) as u32, pos: c["pos"].as_u64().unwrap_or(0) as u32, game: c["game"].clone() });
        }
        for p in v["pending"].as_array().into_iter().flatten() {
            let Some(id) = p["id"].as_str().and_then(|s| hex::decode(s).ok()).and_then(|b| <[u8; 8]>::try_from(b).ok()) else { continue };
            let mut pe = Pending { first_h: p["first_h"].as_u64().unwrap_or(0) as u32, ..Default::default() };
            for x in p["pieces"].as_array().into_iter().flatten() {
                let body = hex::decode(x[1].as_str().unwrap_or("")).unwrap_or_default();
                pe.bytes += body.len();
                pe.pieces.insert(x[0].as_u64().unwrap_or(0) as u16, (body, x[2].as_str().unwrap_or("").into(), x[3].as_u64().unwrap_or(0) as u32, x[4].as_u64().unwrap_or(0) as u32));
            }
            i.pending_bytes += pe.bytes;
            i.pending.insert((p["from"].as_str().unwrap_or("").into(), id), pe);
        }
        (i, version)
    }
}

/// Fassung der Datei: 4 = mit Tausch und Buendel, txid der Uebertragung wie angezeigt
pub const VERSION: u64 = 5;

/// Die Adresse einer Ausgabe (P2PKH, P2SH; Pepecoin-Testnet), sonst None
pub fn out_addr(spk: &[u8]) -> Option<String> {
    if spk.len() == 25 && spk[..3] == [0x76, 0xa9, 20] && spk[23..] == [0x88, 0xac] {
        return Some(crate::b58check(crate::PKH, &spk[3..23]));
    }
    if spk.len() == 23 && spk[..2] == [0xa9, 20] && spk[22] == 0x87 {
        return Some(crate::b58check(crate::P2SH, &spk[2..22]));
    }
    None
}

/// Die Referenzadresse wie die Arcades (tx.py determine_reference): die Ausgaben mit Adresse ausser dem Marker;
/// eine einzige ist es; sonst die erste an den Absender als Wechselgeld uebersprungen und die letzte der anderen
pub fn reference(tx: &crate::tx::Tx, sender: &str, marker: &[u8]) -> Option<String> {
    let c: Vec<String> = tx.outs.iter().filter(|(_, s)| *s != marker).filter_map(|(_, s)| out_addr(s)).collect();
    match c.len() {
        0 => None,
        1 => c.into_iter().next(),
        _ => {
            let (mut r, mut change) = (None, false);
            for a in c {
                if a == sender && !change {
                    change = true;
                    continue;
                }
                r = Some(a);
            }
            r
        }
    }
}

impl Idx {
    /// Eine Transaktion eines Blocks: Uebertragung oder Stueck einer Inschrift
    /// `look`: was ein Input ausgibt (Adresse, Betrag), fuer Tausch und Buendel (nur dort gefragt)
    pub fn apply(&mut self, tx: &crate::tx::Tx, marker: &[u8], h: u32, pos: u32, look: &mut dyn FnMut(&Txid, u32) -> Option<(Option<String>, u64)>) {
        let mut found = crate::msgs::anydata(tx, marker);
        // Class B, deren Absender (groesste Summe) nicht der erste Input ist: mit den anderen Inputs versuchen
        if found.is_none() && !crate::msgs::is_class_c(tx) {
            let mut tried = std::collections::HashSet::new();
            for i in tx.ins.iter().skip(1) {
                let Some(a) = crate::msgs::input_addr(i) else { continue };
                if tried.insert(a.clone()) {
                    if let Some(d) = crate::msgs::class_b_from(tx, marker, &a) {
                        found = Some((a, d));
                        break;
                    }
                }
            }
        }
        let Some((from, data)) = found else { return };
        if let Some(target) = data.strip_prefix(b"INSC\x01\x02").and_then(|t| t.get(..32)) {
            // Uebertragung: an die Referenzadresse, nur durch den Besitzer (state.py _inscription_transfer). Die txid
            // steht so in der Nutzlast, wie sie angezeigt wird (bytes.fromhex der Arcades), nicht umgedreht.
            if let Some(to) = reference(tx, &from, marker) {
                self.transfer(&hex::encode(target), &from, &to);
            }
        } else if let Some((give, take)) = data.strip_prefix(b"INSC\x01\x05").and_then(parse_swap) {
            if crate::msgs::is_class_c(tx) {
                let ins = inputs(tx, look);
                self.swap(tx, &ins, &from, &give, &take);
            }
        } else if let Some(b) = data.strip_prefix(b"INSC\x01\x08").and_then(parse_bundle) {
            if h >= BUNDLES_FROM {
                let ins = inputs(tx, look);
                self.bundle(tx, &ins, &b);
            }
        } else if let Some((id, countdown, body)) = chunk(&data) {
            self.piece(&from, id, countdown, body, shown(&tx.txid), h, pos);
        }
    }

    /// Tausch (state.py _swap): der Verkaeufer ist der erste Input und gibt `give`, der Kaeufer ist der erste Input,
    /// der nicht seiner ist, und gibt `take`. Beide Seiten werden geprueft, bevor eine sich bewegt.
    pub fn swap(&mut self, tx: &crate::tx::Tx, ins: &[(Option<String>, u64)], from: &str, give: &Leg, take: &Leg) -> bool {
        let seller = ins.first().and_then(|x| x.0.clone()).unwrap_or_else(|| from.to_string());
        let Some(buyer) = ins.iter().filter_map(|x| x.0.clone()).find(|a| *a != seller) else { return false };
        if !(self.leg_ok(tx, ins, give, &seller, &buyer) && self.leg_ok(tx, ins, take, &buyer, &seller)) {
            return false;
        }
        self.leg_move(give, &buyer);
        self.leg_move(take, &seller);
        true
    }

    /// Buendel (state.py _bundle): a gibt `give` an b, b gibt `take` an a; beide haben Inputs signiert, sonst niemand.
    pub fn bundle(&mut self, tx: &crate::tx::Tx, ins: &[(Option<String>, u64)], b: &Bundle) -> bool {
        if b.a == b.b {
            return false;
        }
        let signed = |x: &str| ins.iter().any(|i| i.0.as_deref() == Some(x));
        if !signed(&b.a) || !signed(&b.b) || ins.iter().any(|i| i.0.as_deref() != Some(&b.a) && i.0.as_deref() != Some(&b.b)) {
            return false;
        }
        let mut seen = std::collections::HashSet::new();
        let (mut to_a, mut to_b) = (0u64, 0u64);
        for (legs, giver, taker) in [(&b.give, &b.a, &b.b), (&b.take, &b.b, &b.a)] {
            for leg in legs {
                match leg {
                    Leg::Insc(t) => {
                        if !seen.insert(t.clone()) || !self.leg_ok(tx, ins, leg, giver, taker) {
                            return false;
                        }
                    }
                    Leg::Coins(n) => {
                        let owed = if taker == &b.a { &mut to_a } else { &mut to_b };
                        *owed = owed.saturating_add(*n);
                    }
                    Leg::Token(..) => {} // ohne Token-Ledger nicht pruefbar (siehe leg_ok)
                }
            }
        }
        if to_a > 0 && to_b > 0 {
            return false; // Coins nur in eine Richtung
        }
        if (to_a > 0 && paid_to(tx, ins, &b.a) < to_a as i128) || (to_b > 0 && paid_to(tx, ins, &b.b) < to_b as i128) {
            return false;
        }
        for (legs, taker) in [(&b.give, &b.b), (&b.take, &b.a)] {
            for leg in legs {
                self.leg_move(leg, taker);
            }
        }
        true
    }

    /// Kann `giver` diesen Teil an `taker` geben? (state.py _check_leg). Token-Teile kann diese Box nicht pruefen
    /// (kein Token-Ledger): sie gelten als gedeckt, damit ein Tausch Inschrift gegen Token den Besitz bewegt.
    pub fn leg_ok(&self, tx: &crate::tx::Tx, ins: &[(Option<String>, u64)], leg: &Leg, giver: &str, taker: &str) -> bool {
        match leg {
            Leg::Insc(t) => self.insc.get(t).is_some_and(|i| i.owner == giver),
            Leg::Coins(n) => *n > 0 && paid_to(tx, ins, taker) >= *n as i128,
            Leg::Token(p, n) => *p > 0 && *n > 0,
        }
    }

    pub fn leg_move(&mut self, leg: &Leg, taker: &str) {
        if let Leg::Insc(t) = leg {
            self.j_insc(t);
            if let Some(i) = self.insc.get_mut(t) {
                i.owner = taker.to_string();
            }
        }
    }

    pub fn transfer(&mut self, txid: &str, from: &str, to: &str) {
        self.j_insc(txid);
        if let Some(i) = self.insc.get_mut(txid) {
            if i.owner == from && to != i.owner {
                i.owner = to.to_string();
            }
        }
    }
}

/// Buendel werden ab diesem Block gelesen (config.py TESTNET bundles_from); Tausch ab ACTIVATION (swaps_from)
pub const BUNDLES_FROM: u32 = 1_527_064;

pub const BUNDLE_MOST: usize = 64;

pub const LEG_INSCRIPTION: u8 = 1;

pub const LEG_TOKEN: u8 = 2;

pub const LEG_COINS: u8 = 3;

/// Ein Teil eines Tauschs: was eine Seite der anderen gibt
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Leg {
    /// Inschrift (txid wie angezeigt)
    Insc(String),
    /// Token: Eigenschaft, Einheiten
    Token(u32, u64),
    /// Coins in Satoshi, in derselben Transaktion bezahlt
    Coins(u64),
}

impl Leg {
    pub fn encode(&self) -> Option<Vec<u8>> {
        Some(match self {
            Leg::Insc(t) => {
                let b = hex::decode(t).ok().filter(|b| b.len() == 32)?;
                [vec![LEG_INSCRIPTION], b].concat()
            }
            Leg::Token(p, n) if *p > 0 && *n > 0 => [vec![LEG_TOKEN], p.to_be_bytes().to_vec(), n.to_be_bytes().to_vec()].concat(),
            Leg::Coins(n) if *n > 0 => [vec![LEG_COINS], n.to_be_bytes().to_vec()].concat(),
            _ => return None,
        })
    }
    pub fn decode(d: &[u8], at: usize) -> Option<(Leg, usize)> {
        match *d.get(at)? {
            LEG_INSCRIPTION => Some((Leg::Insc(hex::encode(d.get(at + 1..at + 33)?)), at + 33)),
            LEG_TOKEN => {
                let b = d.get(at + 1..at + 13)?;
                Some((Leg::Token(u32::from_be_bytes(b[..4].try_into().ok()?), u64::from_be_bytes(b[4..].try_into().ok()?)), at + 13))
            }
            LEG_COINS => Some((Leg::Coins(u64::from_be_bytes(d.get(at + 1..at + 9)?.try_into().ok()?)), at + 9)),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bundle {
    pub a: String,
    pub b: String,
    pub give: Vec<Leg>,
    pub take: Vec<Leg>,
}

/// Nach "INSC" 01 05: zwei Teile, danach nichts oder die 32 Bytes eines Auftrags
pub fn parse_swap(d: &[u8]) -> Option<(Leg, Leg)> {
    let (give, at) = Leg::decode(d, 0)?;
    let (take, at) = Leg::decode(d, at)?;
    match d.len() - at {
        0 | 32 => Some((give, take)),
        _ => None,
    }
}

pub fn addr21(b: &[u8]) -> String {
    crate::b58check(b[0], &b[1..21])
}

/// Nach "INSC" 01 08: a(21) b(21), je Seite n(1..64) Teile; danach nur Nullen (Polster von Class B)
pub fn parse_bundle(d: &[u8]) -> Option<Bundle> {
    if d.len() < 42 + 2 {
        return None;
    }
    let (a, b) = (addr21(&d[..21]), addr21(&d[21..42]));
    let mut at = 42;
    let mut sides = Vec::new();
    for _ in 0..2 {
        let n = *d.get(at)? as usize;
        at += 1;
        if !(1..=BUNDLE_MOST).contains(&n) {
            return None;
        }
        let mut legs = Vec::new();
        for _ in 0..n {
            let (l, next) = Leg::decode(d, at)?;
            legs.push(l);
            at = next;
        }
        sides.push(legs);
    }
    if d[at..].iter().any(|x| *x != 0) {
        return None;
    }
    let take = sides.pop()?;
    let give = sides.pop()?;
    Some(Bundle { a, b, give, take })
}

/// Die Nutzlast eines Tauschs (ohne "arcd" und AnyData-Kopf): "INSC" 01 05 give take
pub fn swap_data(give: &Leg, take: &Leg) -> Option<Vec<u8>> {
    Some([b"INSC\x01\x05".to_vec(), give.encode()?, take.encode()?].concat())
}

/// Die Nutzlast eines Buendels: "INSC" 01 08 a(21) b(21) n give.. n take..
pub fn bundle_data(a: &str, b: &str, give: &[Leg], take: &[Leg]) -> Option<Vec<u8>> {
    let raw = |x: &str| -> Option<Vec<u8>> {
        let v = bs58::decode(x).into_vec().ok()?;
        (v.len() == 25).then(|| v[..21].to_vec())
    };
    if !(1..=BUNDLE_MOST).contains(&give.len()) || !(1..=BUNDLE_MOST).contains(&take.len()) {
        return None;
    }
    let mut out = [b"INSC\x01\x08".to_vec(), raw(a)?, raw(b)?].concat();
    for side in [give, take] {
        out.push(side.len() as u8);
        for l in side {
            out.extend(l.encode()?);
        }
    }
    Some(out)
}

/// Wer jeden Input ausgibt und wie viel (fuer Tausch und Buendel nachgeschlagen)
pub fn inputs(tx: &crate::tx::Tx, look: &mut dyn FnMut(&Txid, u32) -> Option<(Option<String>, u64)>) -> Vec<(Option<String>, u64)> {
    tx.ins.iter().map(|i| look(&i.prev.0, i.prev.1).unwrap_or_else(|| (crate::msgs::input_addr(i), 0))).collect()
}

/// Was die Transaktion bei `addr` laesst, abzueglich dessen, was sie von dort nimmt (tx.py paid_to)
pub fn paid_to(tx: &crate::tx::Tx, ins: &[(Option<String>, u64)], addr: &str) -> i128 {
    let got: i128 = tx.outs.iter().filter(|(_, s)| out_addr(s).as_deref() == Some(addr)).map(|(v, _)| *v as i128).sum();
    let gave: i128 = ins.iter().filter(|i| i.0.as_deref() == Some(addr)).map(|i| i.1 as i128).sum();
    got - gave
}

/// Was der Index mit dieser Transaktion taete: Inschriften mit ihren jetzigen Besitzern (`owners`), `prev` = Adresse
/// und Betrag jedes Inputs in Reihenfolge, `h` = Blockhoehe. Antwort: Besitzer danach (gleiche Reihenfolge)
pub fn simulate(owners: &[(String, String)], raw: &[u8], prev: &[(Option<String>, u64)], h: u32) -> Option<Vec<(String, String)>> {
    let tx = crate::tx::parse_tx(raw).ok()?;
    let mut ix = Idx::default();
    for (t, o) in owners {
        ix.insc.insert(t.clone(), Insc { ctype: String::new(), total: 0, sha: [0; 32], creator: o.clone(), h: 0, pieces: vec![], piece_h: vec![], number: 0, owner: o.clone(), json: String::new(), pos: 0 });
    }
    let at: Vec<(Txid, u32)> = tx.ins.iter().map(|i| i.prev).collect();
    let mut look = |t: &Txid, n: u32| at.iter().position(|p| p.0 == *t && p.1 == n).and_then(|i| prev.get(i).cloned());
    ix.apply(&tx, &crate::msgs::marker(), h, 0, &mut look);
    Some(owners.iter().map(|(t, _)| (t.clone(), ix.insc[t].owner.clone())).collect())
}

/// The content of an inscription from its pieces (the raw transactions, in the order of `ins.pieces`): each piece's
/// AnyData payload by its creator, the chunks joined, the manifest read, the content cut to its size and checked
/// against its sha256. Err: (HTTP status, reason).
pub fn assemble(ins: &Insc, pieces: &[Vec<u8>], marker: &[u8]) -> Result<Vec<u8>, (u16, String)> {
    assemble_with_json(ins, pieces, marker).map(|x| x.0)
}

/// [`assemble`], with the manifest's JSON metadata (read from the pieces, not stored anywhere)
pub fn assemble_with_json(ins: &Insc, pieces: &[Vec<u8>], marker: &[u8]) -> Result<(Vec<u8>, String), (u16, String)> {
    let mut stream = Vec::new();
    for raw in pieces {
        let tx = crate::tx::parse_tx(raw).map_err(|e| (502, e))?;
        let (from, data) = crate::msgs::anydata(&tx, marker).ok_or((502, "piece carries no data".to_string()))?;
        if from != ins.creator {
            return Err((502, "piece by somebody else".into()));
        }
        let (_, _, body) = chunk(&data).ok_or((502, "piece is not a chunk".to_string()))?;
        stream.extend_from_slice(body);
    }
    let (total, sha, _, js, rest) = manifest(&stream).ok_or((502, "no manifest".to_string()))?;
    let total = total as usize;
    if rest.len() < total || <[u8; 32]>::from(Sha256::digest(&rest[..total])) != sha {
        return Err((502, "content does not match its hash".into()));
    }
    Ok((rest[..total].to_vec(), js))
}
