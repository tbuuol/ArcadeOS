//! Das Mesh (Plan Schritt 3): ueber meshd (/run/meshd/ext.sock, Art "ac") wie ein arcade-v1-Knoten
//! (crates/arcaded/src/arcsvc.rs on_frame/tick; das Protokoll, der Code ist eigener):
//!
//!   tip {id,h,w,new}            unser Kopf, wenn die Arcade ihn noch nicht kennt
//!   get {id,loc} -> a {id,seq,end,more} + Bloecke (je u32 LE Laenge + Bytes, Stuecke zu CHUNK)
//!   inv + Kennungen -> gtx {id} + Kennungen -> bl (Blobs vorweg) + txs {id,seq,end,left} + Transaktionen
//!   txr                         was die Gegenseite mit unseren Transaktionen tat (nur Log)
//!   bl {id,seq,end}             Stueck eines wartenden Blobs
//!   bq {id,b,at} -> a {id,len,kind,gz} | {err}   Blob-Stuecke (blobs.rs)
//! Schreiber-, Zeitwaechter- und Betrugsbeweis-Rahmen (it, lq, la, cand, tp, sp) sind Stufe 2 und werden ignoriert.
//!
//! Jeder Rahmen traegt g (Block 0), pv (Protokoll) und rules (die Regel-Versionen, die die Arcade kennt). Kuendigt
//! eine Arcade eine Regel-Version an, die dieser Knoten nicht kennt, warnt er (Plan Schritt 8): Log + status.
//! Wer in einer Stunde STRIKES Bloecke schickt, die die Regeln brechen, wird eine Stunde nicht gehoert.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use arcade_arc::block::Block;
use arcade_arc::chain::Accepted;
use arcade_arc::params;
use arcade_arc::pool::PoolError;
use arcade_chain::{Hash256, Tx};
use serde_json::{json, Value};

use crate::blobs::short;
use crate::node::{self, ArcChain};
use crate::settings::def;

const ANSWER_BLOCKS: usize = 50;
const ANSWER_BYTES: usize = 16 << 20;
/// Bytes je Rahmen-Anhang (ein Mesh-Rahmen ist hoechstens 64 KiB)
const CHUNK: usize = 60_000;
const LOCATOR: usize = 32;
const ASK_AGAIN: Duration = Duration::from_secs(10);
const SERVE_EVERY: Duration = Duration::from_millis(500);
const INV_IDS: usize = 1_000;
const ASK_TXS: usize = 100;
const WANTED_TXS: usize = 5_000;
const STRIKES: usize = 5;
const TICK: Duration = Duration::from_secs(1);
/// Wie lange eine Arcade als "spricht ARCADE" gilt
const SPEAKS_FOR: Duration = Duration::from_secs(30 * 60);
/// Wie lange eine genannte Hoehe zaehlt
const TOLD_FOR: Duration = Duration::from_secs(600);

#[derive(Default)]
struct Peer {
    said: Option<Hash256>,
    greeted: bool,
    wants: Option<Hash256>,
    heard: bool,
    asked: Option<Instant>,
    answer_at: Option<Instant>,
    ask_id: u64,
    parts: Option<(u64, Vec<u8>)>,
    reached: Option<Hash256>,
    served: Option<Instant>,
    waiting: Option<Value>,
    tx_told: Option<u64>,
    tx_wants: VecDeque<Hash256>,
    tx_asked: Option<(Instant, Vec<Hash256>)>,
    tx_ask_id: u64,
    tx_parts: Option<(u64, Vec<u8>)>,
    tx_served: Option<Instant>,
    tx_waiting: Option<(u64, Vec<u8>)>,
    strikes: VecDeque<Instant>,
    ignored_until: Option<Instant>,
    told_height: Option<(u64, Instant)>,
    /// Wann sie zuletzt einen Block schickte, der die Regeln bricht (z.B. eine Arcade auf alten Regeln): solange
    /// (TOLD_FOR) zaehlen ihr Kopf und ihre Hoehe nicht fuer "synchron"
    off_rules: Option<Instant>,
    /// Wann sie zuletzt einen ac-Rahmen unserer Kette schickte
    spoke: Option<Instant>,
}

#[derive(Default)]
struct Mesh {
    /// verbunden (meshd up/links)
    linked: HashSet<String>,
    peers: HashMap<String, Peer>,
    /// meshd verbunden
    up: bool,
}

static MESH: OnceLock<Mutex<Mesh>> = OnceLock::new();
static WRITER: Mutex<Option<UnixStream>> = Mutex::new(None);
/// Eine Regel-Version, die eine Arcade im Mesh ankuendigt und dieser Knoten nicht kennt: (Version, ab Hoehe)
static UPDATE: Mutex<Option<(u32, u64)>> = Mutex::new(None);
/// Arcades mit einem zu alten Protokoll (ihre Rahmen werden nicht genommen)
static OUTDATED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
/// Die Regel-Folge, die jede Arcade in ihren ac-Rahmen nennt ("rules": [[Version, ab Block], ...]), zuletzt gehoert
static PEER_RULES: Mutex<BTreeMap<String, Vec<(u32, u64)>>> = Mutex::new(BTreeMap::new());

fn mesh() -> MutexGuard<'static, Mesh> {
    MESH.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

// ------------------------------------------------------------------ meshd-Schnittstelle

pub fn encode(h: &Value, blob: &[u8]) -> Vec<u8> {
    let head = serde_json::to_vec(h).unwrap();
    let mut v = Vec::with_capacity(6 + head.len() + blob.len());
    v.extend_from_slice(&((2 + head.len() + blob.len()) as u32).to_be_bytes());
    v.extend_from_slice(&(head.len() as u16).to_be_bytes());
    v.extend_from_slice(&head);
    v.extend_from_slice(blob);
    v
}

fn read_local(r: &mut UnixStream) -> std::io::Result<(Value, Vec<u8>)> {
    let bad = |m: &str| std::io::Error::new(std::io::ErrorKind::InvalidData, m.to_string());
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let n = u32::from_be_bytes(len) as usize;
    if !(2..=80 * 1024).contains(&n) {
        return Err(bad("frame size"));
    }
    let mut b = vec![0u8; n];
    r.read_exact(&mut b)?;
    let hl = u16::from_be_bytes([b[0], b[1]]) as usize;
    if 2 + hl > n {
        return Err(bad("head length"));
    }
    let h: Value = serde_json::from_slice(&b[2..2 + hl]).map_err(|_| bad("head"))?;
    Ok((h, b[2 + hl..].to_vec()))
}

/// Der Kopf eines ac-Rahmens dieser Kette
pub fn ac_head(op: &str, mut head: Value) -> Value {
    let d = def();
    head["t"] = json!("ac");
    head["op"] = json!(op);
    head["g"] = json!(d.zero_hex);
    head["pv"] = json!(params::PROTOCOL);
    head["rules"] = json!(d.net.rules.iter().map(|(v, h)| [*v as u64, *h]).collect::<Vec<_>>());
    head
}

/// Einen ac-Rahmen an eine Arcade
pub fn send(peer: &str, op: &str, head: Value, blob: &[u8]) -> bool {
    let w = WRITER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(s) = w.as_ref() else { return false };
    let mut s: &UnixStream = s;
    s.write_all(&encode(&json!({"op": "send", "peer": peer, "h": ac_head(op, head)}), blob)).is_ok()
}

/// Mit meshd verbunden bleiben (eigener Faden) und den Takt je Arcade geben (noch ein Faden)
pub fn run(sock: String) {
    let (tx, rx) = channel::<(String, Value, Vec<u8>)>();
    // Bloecke und Transaktionen pruefen dauert (Zeitbeweise): eigener Faden, damit Blob-Stuecke und das Lesen von
    // meshd nicht warten
    std::thread::spawn(move || {
        for (peer, h, blob) in rx {
            on_chain_frame(&peer, &h, &blob);
        }
    });
    std::thread::spawn(tick_loop);
    loop {
        if let Ok(mut s) = UnixStream::connect(&sock) {
            let _ = s.write_all(&encode(&json!({"op": "hello", "kinds": ["ac"]}), b""));
            *WRITER.lock().unwrap_or_else(|e| e.into_inner()) = s.try_clone().ok();
            mesh().up = true;
            eprintln!("arcnode: linked to meshd");
            let r = session(&mut s, &tx);
            *WRITER.lock().unwrap_or_else(|e| e.into_inner()) = None;
            {
                let mut m = mesh();
                m.up = false;
                m.linked.clear();
            }
            eprintln!("arcnode: meshd gone ({})", r.err().map(|e| e.to_string()).unwrap_or_default());
        }
        std::thread::sleep(Duration::from_secs(5));
    }
}

fn session(s: &mut UnixStream, chain: &Sender<(String, Value, Vec<u8>)>) -> std::io::Result<()> {
    loop {
        let (h, blob) = read_local(s)?;
        match h["op"].as_str() {
            Some("hello") => {
                if !h["kinds"].as_array().is_some_and(|k| k.iter().any(|x| x == "ac")) {
                    eprintln!("arcnode: meshd doesn't grant kind \"ac\" to this user (MESHD_EXT_UIDS / MESHD_EXT_KINDS)");
                }
            }
            Some("up") => {
                if let Some(p) = h["peer"].as_str() {
                    let mut m = mesh();
                    m.linked.insert(p.to_string());
                    // eine neue Verbindung hoert unseren Kopf und unsere Transaktionen neu
                    let e = m.peers.entry(p.to_string()).or_default();
                    e.said = None;
                    e.tx_told = None;
                }
            }
            Some("down") => {
                if let Some(p) = h["peer"].as_str() {
                    mesh().linked.remove(p);
                    crate::blobs::on_down(p);
                }
            }
            Some("links") => {
                let mut m = mesh();
                for l in h["links"].as_array().into_iter().flatten() {
                    if let Some(p) = l["peer"].as_str() {
                        m.linked.insert(p.to_string());
                    }
                }
            }
            Some("frame") => {
                let (Some(peer), f) = (h["peer"].as_str(), &h["h"]) else { continue };
                if f["t"] != "ac" {
                    continue;
                }
                // Antworten auf eigene Blob-Fragen tragen kein g: zuerst
                if f["op"] == "a" && crate::blobs::on_answer(peer, f, &blob) {
                    continue;
                }
                if f["g"] != def().zero_hex.as_str() || !speaks(peer, f) {
                    continue;
                }
                {
                    let mut m = mesh();
                    m.linked.insert(peer.to_string());
                    let p = m.peers.entry(peer.to_string()).or_default();
                    p.spoke = Some(Instant::now());
                    if p.ignored_until.is_some_and(|t| Instant::now() < t) {
                        continue;
                    }
                }
                match f["op"].as_str().unwrap_or("") {
                    "bq" => {
                        let (head, bytes) = crate::blobs::serve_piece(f);
                        send(peer, "a", head, &bytes);
                    }
                    "bl" => crate::blobs::on_piece(peer, f, &blob),
                    "tip" | "get" | "a" | "inv" | "gtx" | "txs" | "txr" => {
                        let _ = chain.send((peer.to_string(), f.clone(), blob));
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

/// Protokoll und Regel-Folge eines Rahmens: false, wenn der Absender zu alt ist. Eine unbekannte Regel-Version: Warnung.
fn speaks(peer: &str, head: &Value) -> bool {
    let pv = head["pv"].as_u64().unwrap_or(0) as u32;
    if pv < params::MIN_PROTOCOL {
        OUTDATED.lock().unwrap_or_else(|e| e.into_inner()).insert(peer.to_string());
        return false;
    }
    OUTDATED.lock().unwrap_or_else(|e| e.into_inner()).remove(peer);
    let theirs: Vec<(u32, u64)> = head["rules"].as_array().into_iter().flatten().filter_map(|r| Some((r[0].as_u64()? as u32, r[1].as_u64()?))).collect();
    if !theirs.is_empty() {
        let mut pr = PEER_RULES.lock().unwrap_or_else(|e| e.into_inner());
        if pr.get(peer) != Some(&theirs) {
            if lags(&theirs, &def().net.rules, u64::MAX) {
                eprintln!("arcnode: {} follows older ARCADE rules {:?} (ours {:?}): its blocks from the newer rules on are another chain, it does not hold back \"synced\"", short(peer), theirs, def().net.rules);
            }
            pr.insert(peer.to_string(), theirs);
        }
    }
    if let Some(n) = newer_rules(head) {
        let mut u = UPDATE.lock().unwrap_or_else(|e| e.into_inner());
        if u.is_none_or(|c| n.1 < c.1) {
            eprintln!("arcnode: RULES UPDATE: an arcade on the mesh ({}) schedules ARCADE rules version {} from block {}; this node knows up to {}: update before block {}, or it stops there", short(peer), n.0, n.1, params::RULES_KNOWN, n.1);
            *u = Some(n);
        }
    }
    true
}

/// Die Regel-Version einer Folge fuer den Block auf `height` (wie arcade-arc Net::rules_at)
fn version_at(rules: &[(u32, u64)], height: u64) -> u32 {
    rules.iter().filter(|(_, from)| *from <= height).max_by_key(|(_, from)| *from).map_or(1, |(v, _)| *v)
}

/// Folgt eine Arcade mit dieser Regel-Folge bis `height` einer aelteren Regel als wir? Dann sind ihre Bloecke ab dort
/// eine andere Kette (z.B. 2026-12-08: zwei Arcades ohne Version 9 ab Block 13000).
fn lags(theirs: &[(u32, u64)], ours: &[(u32, u64)], height: u64) -> bool {
    ours.iter().filter(|(_, from)| *from <= height).any(|(_, from)| version_at(theirs, *from) < version_at(ours, *from))
}

/// Die frueheste angekuendigte Regel-Version, die dieser Knoten nicht kennt
fn newer_rules(head: &Value) -> Option<(u32, u64)> {
    head["rules"].as_array().into_iter().flatten().filter_map(|r| Some((r[0].as_u64()? as u32, r[1].as_u64()?))).filter(|(v, _)| *v > params::RULES_KNOWN).min_by_key(|(_, h)| *h)
}

pub fn rules_update() -> Option<(u32, u64)> {
    *UPDATE.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn outdated() -> usize {
    OUTDATED.lock().unwrap_or_else(|e| e.into_inner()).len()
}

/// Verbundene Arcades, die diese Kette sprechen (zuletzt gehoert zuerst), dann die uebrigen verbundenen
pub fn speakers() -> Vec<String> {
    let m = mesh();
    let mut v: Vec<(Option<Instant>, String)> = m.linked.iter().map(|p| (m.peers.get(p).and_then(|x| x.spoke).filter(|t| t.elapsed() < SPEAKS_FOR), p.clone())).collect();
    v.sort_by_key(|x| std::cmp::Reverse(x.0));
    v.into_iter().map(|x| x.1).collect()
}

/// Fuer status: (meshd verbunden, verbundene Arcades, davon ARCADE sprechend, hoechste genannte Hoehe)
pub fn summary() -> (bool, usize, usize, Option<u64>) {
    let m = mesh();
    let speaking = m.linked.iter().filter(|p| m.peers.get(*p).and_then(|x| x.spoke).is_some_and(|t| t.elapsed() < SPEAKS_FOR)).count();
    let told = m.peers.values().filter_map(|p| p.told_height).filter(|(_, t)| t.elapsed() < TOLD_FOR).map(|x| x.0).max();
    (m.up, m.linked.len(), speaking, told)
}

/// Ob dieser Knoten so weit ist wie die verbundenen Arcades: keine nannte einen Block, den er nicht hat, keine eine
/// Hoehe deutlich ueber seiner, und eine hat gesprochen.
pub fn caught_up(ours: u64) -> bool {
    let m = mesh();
    let now = Instant::now();
    // Arcades auf aelteren Regeln (ihre genannte Regel-Folge, bis zum naechsten Block) zaehlen nicht: ihr Kopf liegt auf
    // einer anderen Kette, die dieser Knoten nie nimmt (sonst hiesse er nie "synchron")
    let ours_rules = &def().net.rules;
    let pr = PEER_RULES.lock().unwrap_or_else(|e| e.into_inner());
    let other = |k: &str| pr.get(k).is_some_and(|r| lags(r, ours_rules, ours + 1));
    let counts = |p: &Peer| p.ignored_until.is_none_or(|t| now >= t) && p.off_rules.is_none_or(|t| t.elapsed() >= TOLD_FOR);
    let behind = m.peers.iter().filter(|(k, p)| counts(p) && !other(k)).any(|(k, p)| m.linked.contains(k) && p.wants.is_some())
        || m.peers.iter().filter(|(k, p)| counts(p) && !other(k)).filter_map(|(_, p)| p.told_height).any(|(h, t)| t.elapsed() < TOLD_FOR && h > ours + 3);
    !behind && m.peers.values().any(|p| p.heard)
}

// ------------------------------------------------------------------ Bloecke

fn id_of(v: &Value) -> Option<Hash256> {
    Hash256::from_hex(v.as_str()?).ok()
}

fn split_blocks(data: &[u8]) -> Option<Vec<Vec<u8>>> {
    let mut v = Vec::new();
    let mut i = 0usize;
    while i < data.len() {
        let l = u32::from_le_bytes(data.get(i..i + 4)?.try_into().ok()?) as usize;
        v.push(data.get(i + 4..i + 4 + l)?.to_vec());
        i += 4 + l;
    }
    Some(v)
}

fn join_blocks(blocks: &[Vec<u8>]) -> Vec<u8> {
    let mut o = Vec::new();
    for b in blocks {
        o.extend_from_slice(&(b.len() as u32).to_le_bytes());
        o.extend_from_slice(b);
    }
    o
}

/// Wo die zwei Ketten auseinandergehen (wie v1 locator): erst der Seitenzweig, den die letzte Antwort brachte, dann
/// unsere neuesten Bloecke, nach hinten immer duenner; Block 0 schliesst immer ab. Hoechstens LOCATOR Kennungen.
fn locator(chain: &ArcChain, reached: Option<Hash256>) -> Vec<Hash256> {
    let mut loc = Vec::with_capacity(LOCATOR);
    let mut at = reached.and_then(|r| chain.entry(&r));
    let (mut skip, mut step) = (0u64, 1u64);
    while let Some(e) = at {
        if chain.id_at(e.height) == Some(e.id) || loc.len() >= LOCATOR / 2 {
            break;
        }
        if skip == 0 {
            loc.push(e.id);
            if loc.len() >= 3 {
                step *= 2;
            }
            skip = step;
        }
        skip -= 1;
        at = chain.entry(&e.prev);
    }
    let top = chain.tip().height;
    let (mut back, mut step, mut ours) = (0u64, 1u64, 0usize);
    while back <= top && loc.len() < LOCATOR {
        loc.push(chain.id_at(top - back).expect("a height of the branch"));
        ours += 1;
        if ours >= 3 {
            step *= 2;
        }
        back += step;
    }
    let genesis = chain.id_at(0).expect("block 0");
    if loc.last() != Some(&genesis) {
        if loc.len() >= LOCATOR {
            loc.pop();
        }
        loc.push(genesis);
    }
    loc
}

/// Die Bloecke als Antwort auf einen Locator: unser bester Zweig nach dem neuesten Block von `loc`, der auf ihm liegt,
/// hoechstens ANSWER_BLOCKS / ANSWER_BYTES; und ob mehr folgen.
fn answer(chain: &ArcChain, loc: &[Hash256]) -> (Vec<Vec<u8>>, bool) {
    let known = loc.iter().take(LOCATOR).find_map(|l| {
        let h = chain.entry(l)?.height;
        (chain.id_at(h) == Some(*l)).then_some(h)
    });
    let top = chain.tip().height;
    let mut next = known.unwrap_or(0) + 1;
    let (mut blocks, mut bytes) = (Vec::new(), 0usize);
    while next <= top && blocks.len() < ANSWER_BLOCKS {
        let Some(b) = chain.id_at(next).and_then(|id| chain.block(&id)) else { break };
        let b = crate::blobs::attach(b).encode();
        if !blocks.is_empty() && bytes + b.len() > ANSWER_BYTES {
            break;
        }
        bytes += b.len();
        blocks.push(b);
        next += 1;
    }
    (blocks, next <= top)
}

fn ask(peer: &str) {
    let reached = mesh().peers.get(peer).and_then(|p| p.reached);
    let loc: Vec<String> = locator(&node::st().chain, reached).iter().map(|id| id.to_hex()).collect();
    let id = {
        let mut m = mesh();
        let p = m.peers.entry(peer.to_string()).or_default();
        p.ask_id += 1;
        p.asked = Some(Instant::now());
        p.answer_at = None;
        p.parts = Some((0, Vec::new()));
        p.ask_id
    };
    send(peer, "get", json!({"id": id, "loc": loc}), &[]);
}

fn serve(peer: &str, head: &Value) {
    {
        let mut m = mesh();
        let p = m.peers.entry(peer.to_string()).or_default();
        if p.served.is_some_and(|t| t.elapsed() < SERVE_EVERY) {
            p.waiting = Some(head.clone());
            return;
        }
        p.served = Some(Instant::now());
        p.waiting = None;
    }
    let Some(id) = head["id"].as_u64() else { return };
    let (blocks, more) = {
        let st = node::st();
        let loc: Vec<Hash256> = head["loc"].as_array().into_iter().flatten().take(LOCATOR).filter_map(id_of).collect();
        answer(&st.chain, &loc)
    };
    send_chunks(peer, "a", &join_blocks(&blocks), |i, end| json!({"id": id, "seq": i, "end": end, "more": more}));
}

fn send_chunks(peer: &str, op: &str, data: &[u8], head: impl Fn(usize, bool) -> Value) {
    let chunks: Vec<&[u8]> = if data.is_empty() { vec![&[][..]] } else { data.chunks(CHUNK).collect() };
    let n = chunks.len();
    for (i, c) in chunks.into_iter().enumerate() {
        if !send(peer, op, head(i, i + 1 == n), c) {
            return;
        }
    }
}

fn strike(peer: &str) {
    let mut m = mesh();
    let p = m.peers.entry(peer.to_string()).or_default();
    let now = Instant::now();
    p.strikes.push_back(now);
    while p.strikes.front().is_some_and(|t| now.duration_since(*t) > Duration::from_secs(3_600)) {
        p.strikes.pop_front();
    }
    if p.strikes.len() >= STRIKES {
        p.ignored_until = Some(now + Duration::from_secs(3_600));
        p.strikes.clear();
        eprintln!("arcnode: {} sent {STRIKES} blocks that break the rules within an hour: ignored for an hour", short(peer));
    }
}

fn on_answer(peer: &str, f: &Value, blob: &[u8]) {
    let data = {
        let mut m = mesh();
        let Some(p) = m.peers.get_mut(peer) else { return };
        if f["id"].as_u64() != Some(p.ask_id) {
            return;
        }
        let Some((next, bytes)) = p.parts.as_mut() else { return };
        if f["seq"].as_u64() != Some(*next) || bytes.len() + blob.len() > ANSWER_BYTES + ANSWER_BLOCKS * 4 {
            eprintln!("arcnode: an answer from {} dropped: frame {:?} where {} was next", short(peer), f["seq"].as_u64(), *next);
            p.parts = None;
            return;
        }
        *next += 1;
        bytes.extend_from_slice(blob);
        p.answer_at = Some(Instant::now());
        if f["end"] != true {
            return;
        }
        p.parts.take().expect("just used").1
    };
    let (mut gained, mut reached, mut refused, mut broke) = (false, None, false, false);
    for raw in split_blocks(&data).unwrap_or_default() {
        let block = match Block::decode(&raw) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("arcnode: a block from {} doesn't read: {e}", short(peer));
                strike(peer);
                break;
            }
        };
        let (bh, id) = (block.header.height, block.header.id());
        match node::take(block) {
            Ok(Accepted::Known) => reached = Some(id),
            Ok(_) => {
                gained = true;
                reached = Some(id);
            }
            Err(e) => {
                refused = true;
                let tip = node::st().chain.tip().height;
                eprintln!("arcnode: a block from {} wasn't taken: {e} (its height {bh}, our tip {tip})", short(peer));
                if node::broke_rules(&e) {
                    broke = true;
                    strike(peer);
                }
                break;
            }
        }
    }
    let again = {
        let have = |w: &Hash256| node::st().chain.entry(w).is_some();
        let wants = mesh().peers.get(peer).and_then(|p| p.wants);
        let got_want = wants.is_some_and(|w| have(&w));
        let mut m = mesh();
        let p = m.peers.entry(peer.to_string()).or_default();
        // den gewollten Block haben wir, oder sein Zweig wurde abgelehnt (z.B. eine Arcade auf alten Regeln):
        // dann wartet dieser Knoten nicht mehr auf ihn (sonst hiesse er nie "synchron"); nennt sie einen neuen
        // Kopf, wird wieder gefragt
        if got_want || refused {
            p.wants = None;
        }
        if broke {
            p.off_rules = Some(Instant::now());
        } else if gained {
            p.off_rules = None;
        }
        let moved = reached.is_some_and(|r| p.reached != Some(r));
        if reached.is_some() {
            p.reached = reached;
        }
        if gained || moved || p.wants.is_none() {
            p.asked = None;
        }
        (gained || moved) && (f["more"] == true || p.wants.is_some())
    };
    if again {
        ask(peer);
    }
}

// ------------------------------------------------------------------ Transaktionen

fn ids_of(blob: &[u8], most: usize) -> Vec<Hash256> {
    blob.chunks_exact(32).take(most).map(|c| Hash256(c.try_into().expect("32 bytes"))).collect()
}

fn blob_of(ids: &[Hash256]) -> Vec<u8> {
    ids.iter().flat_map(|id| id.0).collect()
}

fn on_inv(peer: &str, blob: &[u8]) {
    let new: Vec<Hash256> = {
        let st = node::st();
        ids_of(blob, INV_IDS).into_iter().filter(|id| !st.pool.contains(id) && !st.refused.contains(id)).collect()
    };
    {
        let mut m = mesh();
        let p = m.peers.entry(peer.to_string()).or_default();
        for id in new {
            if p.tx_wants.len() >= WANTED_TXS {
                break;
            }
            p.tx_wants.push_back(id);
        }
    }
    ask_txs(peer);
}

fn ask_txs(peer: &str) {
    let (have, refused): (HashSet<Hash256>, HashSet<Hash256>) = {
        let st = node::st();
        let m = mesh();
        let Some(p) = m.peers.get(peer) else { return };
        let have = p.tx_wants.iter().filter(|id| st.pool.contains(id)).copied().collect();
        let refused = p.tx_wants.iter().filter(|id| st.refused.contains(id)).copied().collect();
        (have, refused)
    };
    let (id, ids) = {
        let mut m = mesh();
        let p = m.peers.entry(peer.to_string()).or_default();
        if p.tx_asked.as_ref().is_some_and(|(at, _)| at.elapsed() <= ASK_AGAIN) {
            return;
        }
        let mut ids = Vec::new();
        while ids.len() < ASK_TXS {
            let Some(id) = p.tx_wants.pop_front() else { break };
            if !have.contains(&id) && !refused.contains(&id) && !ids.contains(&id) {
                ids.push(id);
            }
        }
        if ids.is_empty() {
            p.tx_asked = None;
            return;
        }
        p.tx_ask_id += 1;
        p.tx_asked = Some((Instant::now(), ids.clone()));
        p.tx_parts = Some((0, Vec::new()));
        (p.tx_ask_id, ids)
    };
    send(peer, "gtx", json!({"id": id}), &blob_of(&ids));
}

fn serve_txs(peer: &str, id: u64, blob: &[u8]) {
    {
        let mut m = mesh();
        let p = m.peers.entry(peer.to_string()).or_default();
        if p.tx_served.is_some_and(|t| t.elapsed() < SERVE_EVERY) {
            p.tx_waiting = Some((id, blob.to_vec()));
            return;
        }
        p.tx_served = Some(Instant::now());
        p.tx_waiting = None;
    }
    let ids = ids_of(blob, ASK_TXS);
    let (txs, left, blob_ids) = {
        let st = node::st();
        let (mut txs, mut bytes, mut reached) = (Vec::new(), 0usize, 0usize);
        for t in &ids {
            if let Some(w) = st.pool.get(t) {
                if !txs.is_empty() && bytes + w.tx.raw.len() > ANSWER_BYTES {
                    break;
                }
                bytes += w.tx.raw.len();
                txs.push(w.tx.raw.clone());
            }
            reached += 1;
        }
        // die Blobs, die sie bringen und die Kette nicht hat, gehen vorweg
        let mut seen = HashSet::new();
        let blob_ids: Vec<arcade_arc::merkle::Hash> =
            ids.iter().filter_map(|t| st.pool.get(t)).flat_map(|w| w.blobs.iter().map(|b| b.0)).filter(|b| !st.chain.holds_blob(b) && seen.insert(*b)).collect();
        (txs, ids.len() - reached, blob_ids)
    };
    for bid in blob_ids {
        let Some(bytes) = crate::blobs::get(&bid) else { continue };
        let pieces: Vec<&[u8]> = bytes.chunks(CHUNK).collect();
        let k = pieces.len();
        for (i, c) in pieces.into_iter().enumerate() {
            send(peer, "bl", json!({"id": hex::encode(bid), "seq": i, "end": i + 1 == k}), c);
        }
    }
    send_chunks(peer, "txs", &join_blocks(&txs), |i, end| json!({"id": id, "seq": i, "end": end, "left": left}));
}

fn on_txs(peer: &str, f: &Value, blob: &[u8]) {
    let data = {
        let mut m = mesh();
        let Some(p) = m.peers.get_mut(peer) else { return };
        if f["id"].as_u64() != Some(p.tx_ask_id) {
            return;
        }
        let Some((next, bytes)) = p.tx_parts.as_mut() else { return };
        if f["seq"].as_u64() != Some(*next) || bytes.len() + blob.len() > ANSWER_BYTES + arcade_arc::coins::MAX_ONE_TX_BYTES + ASK_TXS * 4 {
            p.tx_parts = None;
            return;
        }
        *next += 1;
        bytes.extend_from_slice(blob);
        if f["end"] != true {
            return;
        }
        let data = p.tx_parts.take().expect("just used").1;
        let (_, asked) = p.tx_asked.take().unwrap_or((Instant::now(), Vec::new()));
        let left = (f["left"].as_u64().unwrap_or(0) as usize).min(asked.len());
        for id in asked[asked.len() - left..].iter().rev() {
            p.tx_wants.push_front(*id);
        }
        data
    };
    let (mut took, mut refused) = (Vec::new(), Vec::new());
    for raw in split_blocks(&data).unwrap_or_default().into_iter().take(ASK_TXS) {
        let id = Tx::parse_with(&raw, &arcade_arc::block::TX_FORMAT).ok().map(|t| t.txid);
        match (node::take_tx(&raw), id) {
            (Ok(_), Some(id)) | (Err(PoolError::Known), Some(id)) => took.push(id),
            (Err(e), Some(id)) => refused.push(json!([id.to_hex(), e.code(), e.to_string()])),
            _ => {}
        }
    }
    if !took.is_empty() || !refused.is_empty() {
        send(peer, "txr", json!({"r": refused}), &blob_of(&took));
    }
    ask_txs(peer);
}

/// Die ac-Rahmen, die die Kette betreffen (eigener Faden)
fn on_chain_frame(peer: &str, f: &Value, blob: &[u8]) {
    match f["op"].as_str().unwrap_or("") {
        "tip" => {
            let Some(id) = id_of(&f["id"]) else { return };
            let have = node::st().chain.entry(&id).is_some();
            let ask_now = {
                let mut m = mesh();
                let p = m.peers.entry(peer.to_string()).or_default();
                if f["new"] == true {
                    p.said = None;
                }
                p.heard = true;
                p.wants = (!have).then_some(id);
                if let Some(h) = f["h"].as_u64() {
                    p.told_height = Some((h, Instant::now()));
                }
                let streaming = p.parts.is_some() && p.answer_at.is_some_and(|t| t.elapsed() <= ASK_AGAIN);
                !have && !streaming && p.asked.is_none_or(|t| t.elapsed() > ASK_AGAIN)
            };
            if ask_now {
                ask(peer);
            }
        }
        "get" => serve(peer, f),
        "a" => on_answer(peer, f, blob),
        "inv" => on_inv(peer, blob),
        "gtx" => {
            if let Some(id) = f["id"].as_u64() {
                serve_txs(peer, id, blob);
            }
        }
        "txs" => on_txs(peer, f, blob),
        "txr" => {
            for r in f["r"].as_array().into_iter().flatten().take(ASK_TXS) {
                if let (Some(id), Some(code)) = (r[0].as_str(), r[1].as_str()) {
                    if code != "known" {
                        eprintln!("arcnode: {} refused transaction {id}: {code}", short(peer));
                    }
                }
            }
        }
        _ => {}
    }
}

// ------------------------------------------------------------------ Takt

fn tick_loop() {
    let mut last_retry = Instant::now();
    loop {
        std::thread::sleep(TICK);
        if !node::started() {
            continue;
        }
        let linked: Vec<String> = mesh().linked.iter().cloned().collect();
        for p in linked {
            tick(&p);
        }
        if last_retry.elapsed() > Duration::from_secs(30) {
            last_retry = Instant::now();
            node::retry_waiting();
        }
    }
}

/// Je verbundene Arcade, jede Sekunde: unser Kopf, wenn sie ihn nicht kennt; eine Frage, die ohne Antwort blieb;
/// Antworten, die warten mussten; neue wartende Transaktionen.
fn tick(peer: &str) {
    let (id, height, total) = {
        let st = node::st();
        let t = st.chain.tip();
        (t.id, t.height, t.total_difficulty.to_string())
    };
    let (say, first, ask_again, ignored) = {
        let mut m = mesh();
        let p = m.peers.entry(peer.to_string()).or_default();
        let ignored = p.ignored_until.is_some_and(|t| Instant::now() < t);
        let say = p.said != Some(id);
        p.said = Some(id);
        let first = say && !p.greeted;
        p.greeted |= say;
        let streaming = p.parts.is_some() && p.answer_at.is_some_and(|t| t.elapsed() <= ASK_AGAIN);
        (say, first, p.wants.is_some() && !streaming && p.asked.is_none_or(|t| t.elapsed() > ASK_AGAIN), ignored)
    };
    if ignored {
        return;
    }
    if say {
        send(peer, "tip", json!({"id": id.to_hex(), "h": height, "w": total, "new": first}), &[]);
    }
    if ask_again {
        ask(peer);
    }
    let (due, tx_due) = {
        let mut m = mesh();
        let p = m.peers.entry(peer.to_string()).or_default();
        let turn = |last: Option<Instant>| last.is_none_or(|t| t.elapsed() >= SERVE_EVERY);
        (if turn(p.served) { p.waiting.take() } else { None }, if turn(p.tx_served) { p.tx_waiting.take() } else { None })
    };
    if let Some(head) = due {
        serve(peer, &head);
    }
    if let Some((id, blob)) = tx_due {
        serve_txs(peer, id, &blob);
    }
    let told = mesh().peers.get(peer).and_then(|p| p.tx_told);
    let news = node::st().pool.after(told, INV_IDS);
    if let Some((seq, _)) = news.last() {
        mesh().peers.entry(peer.to_string()).or_default().tx_told = Some(*seq);
        let ids: Vec<Hash256> = news.into_iter().map(|(_, id)| id).collect();
        send(peer, "inv", json!({}), &blob_of(&ids));
    }
    ask_txs(peer);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arcades_on_older_rules_are_another_chain() {
        let ours = [(1, 0), (8, 12000), (9, 13000)];
        let old = [(1, 0), (8, 12000)];
        // vor Block 13000 dieselbe Kette, ab 13000 nicht mehr
        assert!(!lags(&old, &ours, 12999));
        assert!(lags(&old, &ours, 13000));
        assert!(lags(&old, &ours, 13052));
        // gleiche Folge, oder eine mit einer neueren Version obendrauf: dieselbe Kette
        assert!(!lags(&ours, &ours, 13052));
        assert!(!lags(&[(1, 0), (8, 12000), (9, 13000), (10, 20000)], &ours, 13052));
        assert_eq!(version_at(&ours, 12999), 8);
        assert_eq!(version_at(&ours, 13000), 9);
    }

    #[test]
    fn frames_carry_our_chain_and_rules() {
        let h = ac_head("tip", json!({"id": "x"}));
        assert_eq!(h["t"], "ac");
        assert_eq!(h["g"], def().zero_hex.as_str());
        assert_eq!(h["pv"], params::PROTOCOL);
        assert_eq!(h["rules"].as_array().unwrap().last().unwrap()[0], params::RULES_KNOWN);
        let e = encode(&json!({"a": 1}), b"xy");
        assert_eq!(u32::from_be_bytes(e[..4].try_into().unwrap()) as usize, e.len() - 4);
    }

    #[test]
    fn an_unknown_rules_version_is_warned_about_the_earliest_first() {
        let known = json!({"pv": 1, "rules": [[1, 0], [params::RULES_KNOWN, 13000]]});
        assert!(newer_rules(&known).is_none());
        let newer = json!({"pv": 1, "rules": [[1, 0], [params::RULES_KNOWN + 2, 20000], [params::RULES_KNOWN + 1, 15000]]});
        assert_eq!(newer_rules(&newer), Some((params::RULES_KNOWN + 1, 15000)));
        assert!(speaks("peer-a", &newer));
        assert_eq!(rules_update(), Some((params::RULES_KNOWN + 1, 15000)));
        assert!(!speaks("peer-b", &json!({"pv": 0})));
        assert_eq!(outdated(), 1);
    }

    #[test]
    fn blocks_join_and_split_again() {
        let b = vec![vec![1, 2, 3], vec![], vec![9; 70_000]];
        assert_eq!(split_blocks(&join_blocks(&b)).unwrap(), b);
        assert!(split_blocks(&[5, 0, 0, 0, 1]).is_none());
    }
}
