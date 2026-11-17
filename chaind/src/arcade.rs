//! The arcade's index (Pepecoin testnet; the chain's `index` setting): inscriptions, app cards, transfers, swaps,
//! bundles, @names and messages (arcm), by the rules of arcrules (the same code arcadeos-admin builds transactions
//! with). It runs inside the chain's pass (node.rs connect): each block's data transactions with the coins their
//! inputs spend, straight from the coin set. Its tables are written in the SAME LMDB transaction as the coins
//! (node.rs flush), so a crash leaves both at the same block; each block's old rows go into its undo record (the
//! last stage::UNDO_KEEP blocks) for reorgs.
//!
//! Tables (only what an answer needs; addresses in 21 bytes, txids in 32):
//!   insc   txid -> number, height, position, owner, creator, content type, size, sha256, pieces (txid, height)
//!          (the JSON metadata and the content are read from the pieces' raw blocks when asked)
//!   insc_n number -> txid                        insc_o owner + number -> ()
//!   card   creator + name -> txid, creator, height, position, card fields (json)
//!   pend   creator + id -> first height, pieces (countdown, body, txid, height, position)   (unfinished inscriptions)
//!   tag    name -> address, txid, height         tag_a  address -> name
//!   msg    height + txid -> sender, payload      key    address -> pubkey, height, txid, name, announced by itself
//! The rules work on these rows held in memory (they are small: the whole arcade is a few MB); the tables are what
//! is on disk and what the RPC answers from.

use crate::node::Shared;
use arcrules::apps::{Card, Idx, Insc, Pending};
use arcrules::msgs::{Item, Msgs};
use arcrules::names::Index;
use heed::RwTxn;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::ops::Bound;

// ------------------------------------------------------------------ rows

struct Enc(Vec<u8>);
impl Enc {
    fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.u32(b.len() as u32);
        self.0.extend_from_slice(b);
        self
    }
    fn addr(&mut self, a: &str) -> &mut Self {
        match arcrules::addr21(a) {
            Some(k) => {
                self.0.push(21);
                self.0.extend_from_slice(&k);
            }
            None => {
                // not an address of this chain (never seen from the rules, but kept exactly)
                self.0.push(0xff);
                self.bytes(a.as_bytes());
            }
        }
        self
    }
    fn txid(&mut self, shown: &str) -> &mut Self {
        let mut t = [0u8; 32];
        let ok = hex::decode_to_slice(shown, &mut t).is_ok();
        if ok {
            self.0.push(32);
            self.0.extend_from_slice(&t);
        } else {
            self.0.push(0xff);
            self.bytes(shown.as_bytes());
        }
        self
    }
}

struct Dec<'a>(&'a [u8], usize);
impl<'a> Dec<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.0.get(self.1..self.1 + n)?;
        self.1 += n;
        Some(s)
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }
    fn bytes(&mut self) -> Option<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }
    fn string(&mut self) -> Option<String> {
        Some(String::from_utf8_lossy(self.bytes()?).into_owned())
    }
    fn addr(&mut self) -> Option<String> {
        match self.take(1)?[0] {
            21 => Some(arcrules::addr_of21(self.take(21)?)),
            _ => self.string(),
        }
    }
    fn txid(&mut self) -> Option<String> {
        match self.take(1)?[0] {
            32 => Some(hex::encode(self.take(32)?)),
            _ => self.string(),
        }
    }
}

fn akey(a: &str) -> Vec<u8> {
    Enc(Vec::new()).addr(a).0.clone()
}

fn enc_insc(i: &Insc) -> Vec<u8> {
    let mut e = Enc(Vec::new());
    e.u32(i.number as u32).u32(i.h).u32(i.pos).addr(&i.owner).addr(&i.creator).bytes(i.ctype.as_bytes()).u32(i.total).bytes(&i.sha);
    e.u32(i.pieces.len() as u32);
    for (t, h) in i.pieces.iter().zip(&i.piece_h) {
        e.txid(t).u32(*h);
    }
    e.0
}

fn dec_insc(b: &[u8]) -> Option<Insc> {
    let mut d = Dec(b, 0);
    let (number, h, pos) = (d.u32()? as u64, d.u32()?, d.u32()?);
    let (owner, creator) = (d.addr()?, d.addr()?);
    let ctype = d.string()?;
    let total = d.u32()?;
    let sha: [u8; 32] = d.bytes()?.try_into().ok()?;
    // the JSON metadata is not stored: it is read from the pieces when asked (meta)
    let json = String::new();
    let n = d.u32()?;
    let (mut pieces, mut piece_h) = (Vec::new(), Vec::new());
    for _ in 0..n {
        pieces.push(d.txid()?);
        piece_h.push(d.u32()?);
    }
    Some(Insc { ctype, total, sha, creator, h, pieces, piece_h, number, owner, json, pos })
}

fn enc_pend(p: &Pending) -> Vec<u8> {
    let mut e = Enc(Vec::new());
    e.u32(p.first_h).u32(p.pieces.len() as u32);
    for (c, (body, t, h, pos)) in &p.pieces {
        e.u32(*c as u32).bytes(body).txid(t).u32(*h).u32(*pos);
    }
    e.0
}

fn dec_pend(b: &[u8]) -> Option<Pending> {
    let mut d = Dec(b, 0);
    let mut p = Pending { first_h: d.u32()?, ..Default::default() };
    for _ in 0..d.u32()? {
        let c = d.u32()? as u16;
        let body = d.bytes()?.to_vec();
        let (t, h, pos) = (d.txid()?, d.u32()?, d.u32()?);
        p.bytes += body.len();
        p.pieces.insert(c, (body, t, h, pos));
    }
    Some(p)
}

fn pend_key(k: &(String, [u8; 8])) -> Vec<u8> {
    let mut v = akey(&k.0);
    v.extend_from_slice(&k.1);
    v
}

fn dec_pend_key(b: &[u8]) -> Option<(String, [u8; 8])> {
    let mut d = Dec(b, 0);
    let a = d.addr()?;
    Some((a, d.take(8)?.try_into().ok()?))
}

fn enc_card(c: &Card) -> Vec<u8> {
    Enc(Vec::new()).txid(&c.txid).addr(&c.creator).u32(c.h).u32(c.pos).bytes(c.game.to_string().as_bytes()).0.clone()
}

fn dec_card(b: &[u8]) -> Option<Card> {
    let mut d = Dec(b, 0);
    Some(Card { txid: d.txid()?, creator: d.addr()?, h: d.u32()?, pos: d.u32()?, game: serde_json::from_str(&d.string()?).ok()? })
}

fn card_key(c: &Card) -> Vec<u8> {
    arcrules::apps::app_key(&c.creator, c.game["name"].as_str().unwrap_or("")).into_bytes()
}

fn enc_tag(v: &(String, String, u64)) -> Vec<u8> {
    Enc(Vec::new()).addr(&v.0).txid(&v.1).u32(v.2 as u32).0.clone()
}

fn dec_tag(b: &[u8]) -> Option<(String, String, u64)> {
    let mut d = Dec(b, 0);
    Some((d.addr()?, d.txid()?, d.u32()? as u64))
}

fn enc_key(k: &arcrules::msgs::KeyRec) -> Vec<u8> {
    Enc(Vec::new()).bytes(&hex::decode(&k.0).unwrap_or_default()).u32(k.1).txid(&k.2).bytes(k.3.as_bytes()).u32(k.4 as u32).0.clone()
}

fn dec_key(b: &[u8]) -> Option<arcrules::msgs::KeyRec> {
    let mut d = Dec(b, 0);
    Some((hex::encode(d.bytes()?), d.u32()?, d.txid()?, d.string()?, d.u32()? == 1))
}

/// height + the message's place in its block (the order the rules read them)
fn msg_key(h: u32, n: u32) -> Vec<u8> {
    let mut v = h.to_be_bytes().to_vec();
    v.extend_from_slice(&n.to_be_bytes());
    v
}

fn enc_msg(i: &Item) -> Vec<u8> {
    Enc(Vec::new()).txid(&i.txid).addr(&i.from).bytes(&i.p).0.clone()
}

fn dec_msg(k: &[u8], v: &[u8]) -> Option<Item> {
    let h = u32::from_be_bytes(k.get(..4)?.try_into().ok()?);
    let mut d = Dec(v, 0);
    Some(Item { h, txid: d.txid()?, from: d.addr()?, p: d.bytes()?.to_vec() })
}

fn insc_o_key(owner: &str, number: u64) -> Vec<u8> {
    let mut v = akey(owner);
    v.extend_from_slice(&(number as u32).to_be_bytes());
    v
}

// ------------------------------------------------------------------ the state in the pass

/// What one block changed: the rules' journals (old values) plus the cards and messages it added
#[derive(Default, Clone)]
pub struct BlockJournal {
    apps: arcrules::apps::Journal,
    msgs: arcrules::msgs::Journal,
    names: arcrules::names::Journal,
    /// card key -> the card it replaced (None: new)
    cards: BTreeMap<Vec<u8>, Option<Card>>,
    /// the messages it added
    items: Vec<Item>,
}

pub struct Arcade {
    apps: Idx,
    msgs: Msgs,
    names: Index,
    cards: HashMap<Vec<u8>, Card>,
    marker: Vec<u8>,
    /// blocks connected since the last write: (height, what they changed)
    pub unwritten: Vec<(u32, BlockJournal)>,
}

impl Arcade {
    /// From the tables (at start)
    pub fn load(sh: &Shared) -> Arcade {
        let st = sh.store;
        let r = st.env.read_txn().unwrap();
        let mut apps = Idx::default();
        for (k, v) in st.insc.iter(&r).unwrap().flatten() {
            if let Some(i) = dec_insc(v) {
                apps.insc.insert(hex::encode(k), i);
            }
        }
        for (k, v) in st.pend.iter(&r).unwrap().flatten() {
            if let (Some(key), Some(p)) = (dec_pend_key(k), dec_pend(v)) {
                apps.pending_bytes += p.bytes;
                apps.pending.insert(key, p);
            }
        }
        apps.inscriptions = st.meta.get(&r, b"inscriptions").ok().flatten().and_then(|v| v.try_into().ok()).map(u32::from_le_bytes).unwrap_or(0) as u64;
        let mut names = Index::default();
        for (k, v) in st.tag.iter(&r).unwrap().flatten() {
            if let Some(t) = dec_tag(v) {
                names.by_addr.insert(t.0.clone(), String::from_utf8_lossy(k).into_owned());
                names.tags.insert(String::from_utf8_lossy(k).into_owned(), t);
            }
        }
        let mut msgs = Msgs::default();
        for (k, v) in st.key.iter(&r).unwrap().flatten() {
            if let (Some(a), Some(x)) = (Dec(k, 0).addr(), dec_key(v)) {
                msgs.keys.insert(a, x);
            }
        }
        let mut cards = HashMap::new();
        for (k, v) in st.card.iter(&r).unwrap().flatten() {
            if let Some(c) = dec_card(v) {
                cards.insert(k.to_vec(), c);
            }
        }
        Arcade { apps, msgs, names, cards, marker: arcrules::msgs::marker(), unwritten: Vec::new() }
    }

    /// One connected block: its data transactions (position, raw tx, the address and value of each input's coin)
    pub fn block(&mut self, h: u32, txs: &[(u32, &[u8], Vec<(Option<String>, u64)>)]) {
        if h < arcrules::ACTIVATION as u32 {
            return;
        }
        self.apps.journal = Some(Default::default());
        self.msgs.journal = Some(Default::default());
        self.names.journal = Some(Default::default());
        for (pos, raw, ins) in txs {
            let Ok(tx) = arcrules::tx::parse_tx(raw) else { continue };
            let mut look = |t: &[u8; 32], n: u32| tx.ins.iter().position(|i| i.prev == (*t, n)).and_then(|i| ins.get(i).cloned());
            self.apps.apply(&tx, &self.marker, h, *pos, &mut look);
            if let Some((from, p)) = arcrules::msgs::extract(&tx, &self.marker) {
                self.msgs.add(h, arcrules::tx::shown(&tx.txid), from, p);
            }
            // @names: claim or transfer in the OP_RETURN; the sender is the owner of the FIRST input (tx.py)
            let tag = tx.outs.iter().find_map(|(_, s)| arcrules::op_return_data(s).filter(|d| d.starts_with(arcrules::MARKER))).and_then(|d| arcrules::parse_tag_data(&d));
            if let (Some((kind, tag)), Some(sender)) = (tag, ins.first().and_then(|i| i.0.clone())) {
                let addrs: Vec<String> = tx.outs.iter().filter_map(|(_, s)| arcrules::script_address(s)).collect();
                let reference = arcrules::names::reference_of(&addrs, &sender);
                self.names.apply(kind, &tag, &sender, reference.as_deref(), &arcrules::tx::shown(&tx.txid), h as u64);
            }
        }
        let mut j = BlockJournal {
            apps: self.apps.journal.take().unwrap(),
            msgs: self.msgs.journal.take().unwrap(),
            names: self.names.journal.take().unwrap(),
            ..Default::default()
        };
        for c in self.apps.cards.drain(..) {
            let k = card_key(&c);
            let old = self.cards.insert(k.clone(), c);
            j.cards.entry(k).or_insert(old);
        }
        j.items = std::mem::take(&mut self.msgs.items);
        let empty = j.apps.insc.is_empty() && j.apps.pend.is_empty() && j.apps.inscriptions.is_none() && j.msgs.keys.is_empty()
            && j.names.tags.is_empty() && j.names.by_addr.is_empty() && j.cards.is_empty() && j.items.is_empty();
        if !empty {
            self.unwritten.push((h, j));
        }
    }

    /// Take a block back in memory (its journal, newest first)
    fn undo_block(&mut self, j: &BlockJournal) {
        self.apps.undo(&j.apps);
        self.msgs.undo(&j.msgs);
        self.names.undo(&j.names);
        for (k, old) in &j.cards {
            match old {
                Some(c) => {
                    self.cards.insert(k.clone(), c.clone());
                }
                None => {
                    self.cards.remove(k);
                }
            }
        }
    }

    /// Stopping: the blocks above `to` were taken back from the coin cache; take them back here too
    pub fn take_back(&mut self, to: u32) {
        while self.unwritten.last().is_some_and(|(h, _)| *h > to) {
            let (_, j) = self.unwritten.pop().unwrap();
            self.undo_block(&j);
        }
    }

    /// Write what the unwritten blocks changed (in the coins' transaction), and each one's undo record when it is
    /// among the last UNDO_KEEP blocks
    pub fn write(&mut self, sh: &Shared, w: &mut RwTxn, keep_from: u32) {
        let st = sh.store;
        // per row: its value on disk (the first journal that has it) -> now in memory
        let mut insc_old: BTreeMap<String, Option<Insc>> = BTreeMap::new();
        let mut pend: BTreeMap<(String, [u8; 8]), ()> = BTreeMap::new();
        let mut tags: BTreeMap<String, ()> = BTreeMap::new();
        let mut addrs: BTreeMap<String, Option<String>> = BTreeMap::new();
        let mut keys: BTreeMap<String, ()> = BTreeMap::new();
        let mut cards: BTreeMap<Vec<u8>, ()> = BTreeMap::new();
        for (h, j) in &self.unwritten {
            for (k, v) in &j.apps.insc {
                insc_old.entry(k.clone()).or_insert_with(|| v.clone());
            }
            pend.extend(j.apps.pend.keys().map(|k| (k.clone(), ())));
            tags.extend(j.names.tags.keys().map(|k| (k.clone(), ())));
            for (a, v) in &j.names.by_addr {
                addrs.entry(a.clone()).or_insert_with(|| v.clone());
            }
            keys.extend(j.msgs.keys.keys().map(|k| (k.clone(), ())));
            cards.extend(j.cards.keys().map(|k| (k.clone(), ())));
            for (n, i) in j.items.iter().enumerate() {
                st.msg.put(w, &msg_key(i.h, n as u32), &enc_msg(i)).unwrap();
            }
            if *h >= keep_from {
                st.undo_db.put(w, &undo_key(*h), &enc_undo(j)).unwrap();
            }
        }
        for t in insc_old.keys() {
            let Ok(k) = hex::decode(t) else { continue };
            // the row as it is on disk (before these blocks, or after them when a reorg takes them back)
            let old = st.insc.get(w, &k).ok().flatten().and_then(dec_insc);
            let old = &old;
            if let Some(o) = old {
                let _ = st.insc_o.delete(w, &insc_o_key(&o.owner, o.number));
            }
            match self.apps.insc.get(t) {
                Some(i) => {
                    st.insc.put(w, &k, &enc_insc(i)).unwrap();
                    st.insc_n.put(w, &(i.number as u32).to_be_bytes(), &k).unwrap();
                    st.insc_o.put(w, &insc_o_key(&i.owner, i.number), &[]).unwrap();
                }
                None => {
                    let _ = st.insc.delete(w, &k);
                    if let Some(o) = old {
                        let _ = st.insc_n.delete(w, &(o.number as u32).to_be_bytes());
                    }
                }
            }
        }
        for k in pend.keys() {
            match self.apps.pending.get(k) {
                Some(p) => st.pend.put(w, &pend_key(k), &enc_pend(p)).unwrap(),
                None => {
                    let _ = st.pend.delete(w, &pend_key(k));
                }
            }
        }
        for t in tags.keys() {
            match self.names.tags.get(t) {
                Some(v) => st.tag.put(w, t.as_bytes(), &enc_tag(v)).unwrap(),
                None => {
                    let _ = st.tag.delete(w, t.as_bytes());
                }
            }
        }
        for a in addrs.keys() {
            match self.names.by_addr.get(a) {
                Some(t) => st.tag_a.put(w, &akey(a), t.as_bytes()).unwrap(),
                None => {
                    let _ = st.tag_a.delete(w, &akey(a));
                }
            }
        }
        for a in keys.keys() {
            match self.msgs.keys.get(a) {
                Some(k) => st.key.put(w, &akey(a), &enc_key(k)).unwrap(),
                None => {
                    let _ = st.key.delete(w, &akey(a));
                }
            }
        }
        for k in cards.keys() {
            match self.cards.get(k) {
                Some(c) => st.card.put(w, k, &enc_card(c)).unwrap(),
                None => {
                    let _ = st.card.delete(w, k);
                }
            }
        }
        st.meta.put(w, b"inscriptions", &(self.apps.inscriptions as u32).to_le_bytes()).unwrap();
        self.unwritten.clear();
    }

    /// A reorg: take block `h` back from the tables (its undo record) and in memory
    pub fn disconnect(&mut self, sh: &Shared, w: &mut RwTxn, h: u32) -> Result<(), String> {
        let st = sh.store;
        let Some(raw) = st.undo_db.get(w, &undo_key(h)).map_err(|e| e.to_string())? else { return Ok(()) };
        let j = dec_undo(raw).ok_or(format!("arcade undo {h} unreadable"))?;
        self.undo_block(&j);
        for (n, i) in j.items.iter().enumerate() {
            let _ = st.msg.delete(w, &msg_key(i.h, n as u32));
        }
        // the rows it changed get their old values: written as the current state of those rows
        self.unwritten.push((0, BlockJournal { items: Vec::new(), ..j }));
        self.write(sh, w, u32::MAX);
        let _ = st.undo_db.delete(w, &undo_key(h));
        Ok(())
    }
}

fn undo_key(h: u32) -> Vec<u8> {
    let mut k = h.to_be_bytes().to_vec();
    k.push(b'a');
    k
}

fn enc_undo(j: &BlockJournal) -> Vec<u8> {
    let mut e = Enc(Vec::new());
    let opt = |e: &mut Enc, v: Option<Vec<u8>>| match v {
        Some(b) => {
            e.u32(1).bytes(&b);
        }
        None => {
            e.u32(0);
        }
    };
    e.u32(j.apps.insc.len() as u32);
    for (t, v) in &j.apps.insc {
        e.bytes(t.as_bytes());
        opt(&mut e, v.as_ref().map(enc_insc));
    }
    e.u32(j.apps.pend.len() as u32);
    for (k, v) in &j.apps.pend {
        e.bytes(&pend_key(k));
        opt(&mut e, v.as_ref().map(enc_pend));
    }
    e.u32(j.apps.inscriptions.map_or(u32::MAX, |n| n as u32));
    e.u32(j.msgs.keys.len() as u32);
    for (a, v) in &j.msgs.keys {
        e.bytes(a.as_bytes());
        opt(&mut e, v.as_ref().map(enc_key));
    }
    e.u32(j.names.tags.len() as u32);
    for (t, v) in &j.names.tags {
        e.bytes(t.as_bytes());
        opt(&mut e, v.as_ref().map(enc_tag));
    }
    e.u32(j.names.by_addr.len() as u32);
    for (a, v) in &j.names.by_addr {
        e.bytes(a.as_bytes());
        opt(&mut e, v.as_ref().map(|t| t.as_bytes().to_vec()));
    }
    e.u32(j.cards.len() as u32);
    for (k, v) in &j.cards {
        e.bytes(k);
        opt(&mut e, v.as_ref().map(enc_card));
    }
    e.u32(j.items.len() as u32);
    for i in &j.items {
        e.bytes(&msg_key(i.h, 0));
    }
    e.0
}

fn dec_undo(b: &[u8]) -> Option<BlockJournal> {
    let mut d = Dec(b, 0);
    let mut j = BlockJournal::default();
    fn opt<'a>(d: &mut Dec<'a>) -> Option<Option<&'a [u8]>> {
        Some(if d.u32()? == 1 { Some(d.bytes()?) } else { None })
    }
    for _ in 0..d.u32()? {
        let t = d.string()?;
        let v = opt(&mut d)?.map(dec_insc);
        j.apps.insc.insert(t, if let Some(v) = v { Some(v?) } else { None });
    }
    for _ in 0..d.u32()? {
        let k = dec_pend_key(d.bytes()?)?;
        let v = opt(&mut d)?.map(dec_pend);
        j.apps.pend.insert(k, if let Some(v) = v { Some(v?) } else { None });
    }
    let n = d.u32()?;
    j.apps.inscriptions = (n != u32::MAX).then_some(n as u64);
    for _ in 0..d.u32()? {
        let a = d.string()?;
        let v = opt(&mut d)?.map(dec_key);
        j.msgs.keys.insert(a, if let Some(v) = v { Some(v?) } else { None });
    }
    for _ in 0..d.u32()? {
        let t = d.string()?;
        let v = opt(&mut d)?.map(dec_tag);
        j.names.tags.insert(t, if let Some(v) = v { Some(v?) } else { None });
    }
    for _ in 0..d.u32()? {
        let a = d.string()?;
        let v = opt(&mut d)?.map(|b| String::from_utf8_lossy(b).into_owned());
        j.names.by_addr.insert(a, v);
    }
    for _ in 0..d.u32()? {
        let k = d.bytes()?.to_vec();
        let v = opt(&mut d)?.map(dec_card);
        j.cards.insert(k, if let Some(v) = v { Some(v?) } else { None });
    }
    for _ in 0..d.u32()? {
        let k = d.bytes()?;
        j.items.push(Item { h: u32::from_be_bytes(k.get(..4)?.try_into().ok()?), txid: String::new(), from: String::new(), p: Vec::new() });
    }
    Some(j)
}

// ------------------------------------------------------------------ answers (from the tables, what is written)

/// An inscription for an answer; its JSON metadata read from its pieces' raw blocks (not stored)
fn insc_json(sh: &Shared, txid: &str, i: &Insc) -> Value {
    let js = pieces(sh, i).ok().and_then(|raws| arcrules::apps::assemble_with_json(i, &raws, &arcrules::msgs::marker()).ok()).map(|x| x.1).unwrap_or_default();
    json!({"txid": txid, "number": i.number, "h": i.h, "pos": i.pos, "owner": i.owner, "creator": i.creator, "ctype": i.ctype,
        "total": i.total, "sha": hex::encode(i.sha), "json": js, "pieces": i.pieces, "piece_h": i.piece_h})
}

/// The raw transactions of an inscription's pieces, from their blocks
fn pieces(sh: &Shared, ins: &Insc) -> Result<Vec<Vec<u8>>, (u16, String)> {
    let mut raws = Vec::new();
    for (t, h) in ins.pieces.iter().zip(&ins.piece_h) {
        let id = arcade_chain::Hash256::from_hex(t).map_err(|_| (502, "piece id".to_string()))?;
        let raw = sh.store.block(*h).ok_or((503, format!("block {h} not on disk")))?;
        let b = arcade_chain::Block::parse_with(&raw, &sh.params.format).map_err(|e| (502, e.to_string()))?;
        let tx = b.txs.into_iter().find(|x| x.txid == id).ok_or((502, format!("piece {t} not in block {h}")))?;
        raws.push(tx.raw);
    }
    Ok(raws)
}

pub fn rpc(sh: &Shared, m: &str, p: &[Value]) -> Option<Result<Value, (i64, String)>> {
    let st = sh.store;
    let arg = |i: usize| p.get(i).and_then(|v| v.as_str()).unwrap_or("").to_string();
    let num = |i: usize, d: u64| p.get(i).and_then(|v| v.as_u64()).unwrap_or(d);
    let r = match st.env.read_txn() {
        Ok(r) => r,
        Err(e) => return Some(Err((-1, e.to_string()))),
    };
    let e = |x: heed::Error| (-1i64, x.to_string());
    Some((|| -> Result<Value, (i64, String)> {
        Ok(match m {
            "arcadeinfo" => json!({"height": sh.flushed.load(std::sync::atomic::Ordering::SeqCst),
                "inscriptions": st.meta.get(&r, b"inscriptions").map_err(e)?.and_then(|v| v.try_into().ok()).map(u32::from_le_bytes).unwrap_or(0),
                "cards": st.card.len(&r).map_err(e)?, "tags": st.tag.len(&r).map_err(e)?, "messages": st.msg.len(&r).map_err(e)?,
                "keys": st.key.len(&r).map_err(e)?, "pending": st.pend.len(&r).map_err(e)?}),
            "getinscription" => {
                let t = arg(0);
                let k = hex::decode(&t).map_err(|_| (-8, "txid".to_string()))?;
                match st.insc.get(&r, &k).map_err(e)?.and_then(dec_insc) {
                    Some(i) => insc_json(sh, &t, &i),
                    None => Value::Null,
                }
            }
            "getinscriptionbynumber" => {
                let n = num(0, u64::MAX) as u32;
                match st.insc_n.get(&r, &n.to_be_bytes()).map_err(e)? {
                    Some(k) => {
                        let t = hex::encode(k);
                        st.insc.get(&r, k).map_err(e)?.and_then(dec_insc).map(|i| insc_json(sh, &t, &i)).unwrap_or(Value::Null)
                    }
                    None => Value::Null,
                }
            }
            // newest first: [count, before number (exclusive), owner]
            "listinscriptions" => {
                let count = num(0, 100).min(5000) as usize;
                let before = num(1, u32::MAX as u64) as u32;
                let owner = arg(2);
                let mut out = Vec::new();
                if owner.is_empty() {
                    let hi = before.to_be_bytes();
                    let range: (Bound<&[u8]>, Bound<&[u8]>) = (Bound::Unbounded, Bound::Excluded(&hi[..]));
                    for x in st.insc_n.rev_range(&r, &range).map_err(e)? {
                        let (_, k) = x.map_err(e)?;
                        if let Some(i) = st.insc.get(&r, k).map_err(e)?.and_then(dec_insc) {
                            out.push(insc_json(sh, &hex::encode(k), &i));
                        }
                        if out.len() >= count {
                            break;
                        }
                    }
                } else {
                    let pre = akey(&owner);
                    let mut nums: Vec<u32> = Vec::new();
                    for x in st.insc_o.prefix_iter(&r, &pre).map_err(e)? {
                        let (k, _) = x.map_err(e)?;
                        nums.push(u32::from_be_bytes(k[pre.len()..].try_into().unwrap()));
                    }
                    for n in nums.into_iter().rev().filter(|n| *n < before).take(count) {
                        if let Some(k) = st.insc_n.get(&r, &n.to_be_bytes()).map_err(e)? {
                            if let Some(i) = st.insc.get(&r, k).map_err(e)?.and_then(dec_insc) {
                                out.push(insc_json(sh, &hex::encode(k), &i));
                            }
                        }
                    }
                }
                Value::Array(out)
            }
            "listcards" => {
                let mut out = Vec::new();
                for x in st.card.iter(&r).map_err(e)? {
                    let (_, v) = x.map_err(e)?;
                    if let Some(c) = dec_card(v) {
                        out.push(json!({"txid": c.txid, "creator": c.creator, "h": c.h, "pos": c.pos, "game": c.game}));
                    }
                }
                Value::Array(out)
            }
            "gettag" => match st.tag.get(&r, arg(0).as_bytes()).map_err(e)?.and_then(dec_tag) {
                Some((a, t, h)) => json!({"tag": arg(0), "address": a, "txid": t, "height": h}),
                None => Value::Null,
            },
            "gettagof" => match st.tag_a.get(&r, &akey(&arg(0))).map_err(e)? {
                Some(t) => json!(String::from_utf8_lossy(t)),
                None => Value::Null,
            },
            "listtags" => {
                let mut o = serde_json::Map::new();
                for x in st.tag.iter(&r).map_err(e)? {
                    let (k, v) = x.map_err(e)?;
                    if let Some((a, t, h)) = dec_tag(v) {
                        o.insert(String::from_utf8_lossy(k).into_owned(), json!([a, t, h]));
                    }
                }
                Value::Object(o)
            }
            "getmsgkey" => match st.key.get(&r, &akey(&arg(0))).map_err(e)?.and_then(dec_key) {
                Some(k) => json!({"pubkey": k.0, "height": k.1, "txid": k.2, "name": k.3, "own": k.4}),
                None => Value::Null,
            },
            "listmsgkeys" => {
                let mut o = serde_json::Map::new();
                for x in st.key.iter(&r).map_err(e)? {
                    let (k, v) = x.map_err(e)?;
                    if let (Some(a), Some(x)) = (Dec(k, 0).addr(), dec_key(v)) {
                        o.insert(a, json!({"pubkey": x.0, "height": x.1, "txid": x.2, "name": x.3, "own": x.4}));
                    }
                }
                Value::Object(o)
            }
            // messages in chain order: [from (their place in the list), count, kind (payload byte 5; 0: all)]
            "listmsgs" => {
                let from = num(0, 0) as usize;
                let count = num(1, 1000).min(20_000) as usize;
                let kind = num(2, 0) as u8;
                let mut out = Vec::new();
                let total = st.msg.len(&r).map_err(e)? as usize;
                for (n, x) in st.msg.iter(&r).map_err(e)?.enumerate().skip(from) {
                    let (k, v) = x.map_err(e)?;
                    if let Some(i) = dec_msg(k, v) {
                        if kind == 0 || i.p.get(5) == Some(&kind) {
                            out.push(json!({"i": n, "h": i.h, "txid": i.txid, "from": i.from, "p": hex::encode(&i.p)}));
                        }
                    }
                    if out.len() >= count {
                        break;
                    }
                }
                json!({"total": total, "items": out})
            }
            // inscriptions newest first, with filters: {owner, creator, after (number), offset, limit, count_only}
            "queryinscriptions" => {
                let f = p.first().cloned().unwrap_or(Value::Null);
                let (owner, creator) = (f["owner"].as_str().filter(|s| !s.is_empty()), f["creator"].as_str().filter(|s| !s.is_empty()));
                let after = f["after"].as_i64().unwrap_or(-1);
                let (offset, limit) = (f["offset"].as_u64().unwrap_or(0) as usize, f["limit"].as_u64().unwrap_or(100).min(5000) as usize);
                let count_only = f["count_only"].as_bool().unwrap_or(false);
                let mut nums: Vec<u32> = Vec::new();
                match owner {
                    Some(o) => {
                        let pre = akey(o);
                        for x in st.insc_o.prefix_iter(&r, &pre).map_err(e)? {
                            let (k, _) = x.map_err(e)?;
                            nums.push(u32::from_be_bytes(k[pre.len()..].try_into().unwrap()));
                        }
                        nums.reverse();
                    }
                    None => {
                        for x in st.insc_n.rev_iter(&r).map_err(e)? {
                            let (k, _) = x.map_err(e)?;
                            nums.push(u32::from_be_bytes(k.try_into().unwrap()));
                        }
                    }
                }
                let (mut n, mut rows) = (0usize, Vec::new());
                for num_ in nums.into_iter().filter(|x| (*x as i64) > after) {
                    let Some(k) = st.insc_n.get(&r, &num_.to_be_bytes()).map_err(e)? else { continue };
                    let Some(i) = st.insc.get(&r, k).map_err(e)?.and_then(dec_insc) else { continue };
                    if creator.is_some_and(|c| i.creator != c) {
                        continue;
                    }
                    if !count_only && n >= offset && rows.len() < limit {
                        rows.push(insc_json(sh, &hex::encode(k), &i));
                    }
                    n += 1;
                    if !count_only && rows.len() >= limit {
                        break;
                    }
                }
                json!({"count": n, "rows": rows})
            }
            // the swap preview: what the index would do with this transaction (raw hex) at the next block. Its inputs'
            // coins come from the coin set or the mempool, the owners from the insc table (options: prev [[address,
            // sats]...], owners {txid: address}, height - for checking against what happened). Answer: each input's
            // address and amount, the inscriptions its trade names with their owner before and after, the changes.
            "arcadesimulate" => {
                let raw = hex::decode(arg(0)).map_err(|_| (-22, "TX decode failed".to_string()))?;
                let opts = p.get(1).cloned().unwrap_or(Value::Null);
                let tx = arcrules::tx::parse_tx(&raw).map_err(|e| (-22, e))?;
                let prev: Vec<(Option<String>, u64)> = match opts["prev"].as_array() {
                    Some(a) => a.iter().map(|x| (x[0].as_str().map(String::from), x[1].as_u64().unwrap_or(0))).collect(),
                    None => {
                        let mp = sh.mempool.lock().unwrap();
                        tx.ins.iter().map(|i| {
                            let txid = arcade_chain::Hash256(i.prev.0);
                            let k = crate::store::outkey(&txid, i.prev.1);
                            mp.coin(&k).or_else(|| st.coins.get(&r, &k).ok().flatten().and_then(crate::store::Coin::decode))
                                .map(|c| (arcrules::script_address(&c.script), c.value))
                                .unwrap_or_else(|| (arcrules::msgs::input_addr(i), 0))
                        }).collect()
                    }
                };
                let mut owners: Vec<(String, String)> = Vec::new();
                for x in st.insc.iter(&r).map_err(e)? {
                    let (k, v) = x.map_err(e)?;
                    if let Some(i) = dec_insc(v) {
                        owners.push((hex::encode(k), i.owner));
                    }
                }
                if let Some(o) = opts["owners"].as_object() {
                    for (t, a) in o {
                        let a = a.as_str().unwrap_or("").to_string();
                        match owners.iter_mut().find(|x| x.0 == *t) {
                            Some(x) => x.1 = a,
                            None => owners.push((t.clone(), a)),
                        }
                    }
                }
                let h = opts["height"].as_u64().map(|h| h as u32).unwrap_or(sh.flushed.load(std::sync::atomic::Ordering::SeqCst) + 1);
                let after = arcrules::apps::simulate(&owners, &raw, &prev, h).ok_or((-22, "the index cannot read it".to_string()))?;
                // the inscriptions the trade names (swap, bundle, transfer)
                let mut named: Vec<String> = Vec::new();
                if let Some((_, d)) = arcrules::msgs::anydata(&tx, &arcrules::msgs::marker()) {
                    let mut legs: Vec<arcrules::apps::Leg> = Vec::new();
                    if let Some((g, t)) = d.strip_prefix(b"INSC\x01\x05").and_then(arcrules::apps::parse_swap) {
                        legs.extend([g, t]);
                    } else if let Some(b) = d.strip_prefix(b"INSC\x01\x08").and_then(arcrules::apps::parse_bundle) {
                        legs.extend(b.give.into_iter().chain(b.take));
                    } else if let Some(t) = d.strip_prefix(b"INSC\x01\x02").and_then(|t| t.get(..32)) {
                        named.push(hex::encode(t));
                    }
                    named.extend(legs.into_iter().filter_map(|l| match l { arcrules::apps::Leg::Insc(t) => Some(t), _ => None }));
                }
                let mut changes = Vec::new();
                let mut ins = serde_json::Map::new();
                for ((t, before), (_, now)) in owners.iter().zip(&after) {
                    if before != now {
                        changes.push(json!({"txid": t, "from": before, "to": now}));
                    }
                    if before != now || named.contains(t) {
                        ins.insert(t.clone(), json!({"before": before, "after": now}));
                    }
                }
                for t in &named {
                    ins.entry(t.clone()).or_insert(Value::Null); // named but not an inscription here
                }
                json!({"height": h, "inputs": prev.iter().map(|(a, v)| json!({"address": a, "sats": v})).collect::<Vec<_>>(),
                    "inscriptions": ins, "changes": changes})
            }
            "getinscriptioncontent" => {
                let (ctype, body) = content(sh, &r, &arg(0)).map_err(|(c, m)| (-(c as i64), m))?;
                json!({"type": ctype, "hex": hex::encode(body)})
            }
            _ => return Err((-32601, "not an arcade call".to_string())),
        })
    })())
    .filter(|r| !matches!(r, Err((-32601, _))))
}

/// The content of an inscription, from the raw blocks of its pieces
pub fn content(sh: &Shared, r: &heed::RoTxn, txid: &str) -> Result<(String, Vec<u8>), (u16, String)> {
    let st = sh.store;
    let ins = {
        let k = hex::decode(txid).map_err(|_| (400, "not an inscription id".to_string()))?;
        st.insc.get(r, &k).map_err(|e| (503, e.to_string()))?.and_then(dec_insc).ok_or((404, "no such inscription".to_string()))?
    };
    let raws = pieces(sh, &ins)?;
    let body = arcrules::apps::assemble(&ins, &raws, &arcrules::msgs::marker())?;
    Ok((ins.ctype, body))
}
