//! Blobs der Kette (Dateien, Git, Seiten): Bytes je Kennung in data/blobs/, wie arcade-v1 arcblob.rs.
//!
//! - Bloecke bringen ihre Blobs mit Bytes; die Kette prueft sie, hier werden sie gespeichert (keep_block) und beim
//!   Weitergeben wieder angehaengt (attach). Ein alter Block darf ohne Bytes eines Blobs reisen (Regeln ab Version 5).
//! - Wartende Blobs (vor ihrer Transaktion: "bl"-Stuecke von Arcades, putblob des Admins) liegen im Speicher, bis ein
//!   Block sie bringt oder keine wartende Transaktion sie mehr nennt (forget_except).
//! - Blob-Stuecke anderer Arcades beantworten ("bq" -> "a" mit len/kind/gz) und selbst holen (fetch), Stuecke zu
//!   PIECE Bytes, WINDOW zugleich. Geholtes muss genau zur Kennung passen, sonst wird es verworfen.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use arcade_arc::block::Block;
use arcade_arc::merkle::Hash;
use serde_json::{json, Value};

use crate::settings::def;

/// Bytes je Stueck (ein Mesh-Rahmen ist hoechstens 64 KiB, Kopf und Anhang)
pub const PIECE: usize = 48_000;
const WINDOW: usize = 16;
const PIECE_WAIT: Duration = Duration::from_secs(20);
const ALL_WAIT: Duration = Duration::from_secs(60);
const PEERS_ASKED: usize = 8;
/// Bytes wartender Blobs hoechstens (wie v1 MAX_WAITING)
const MAX_WAITING: usize = 64 << 20;

type Answer = (Value, Vec<u8>);

#[derive(Default)]
struct W {
    blobs: HashMap<Hash, Vec<u8>>,
    since: HashMap<Hash, Instant>,
    bytes: usize,
    /// "bl"-Stuecke je (Arcade, Blob): naechste Nummer, Bytes bisher
    parts: HashMap<(String, Hash), (u64, Vec<u8>)>,
    /// eigene "bq"-Fragen: Nummer -> (gefragte Arcade, Antwort)
    asked: HashMap<u64, (String, Sender<Answer>)>,
}

static WAIT: Mutex<Option<W>> = Mutex::new(None);
static DIR: OnceLock<PathBuf> = OnceLock::new();
/// Nummern eigener "bq"-Fragen: weit weg von den Nummern der Block-Fragen ("get"), beide kommen als "a" zurueck
static NEXT: AtomicU64 = AtomicU64::new(1 << 40);

fn with<R>(f: impl FnOnce(&mut W) -> R) -> R {
    f(WAIT.lock().unwrap().get_or_insert_with(W::default))
}

pub fn init(dir: PathBuf) {
    let _ = std::fs::create_dir_all(&dir);
    let _ = DIR.set(dir);
}

fn path(id: &Hash) -> Option<PathBuf> {
    DIR.get().map(|d| d.join(hex::encode(id)))
}

fn meta_path(id: &Hash) -> Option<PathBuf> {
    DIR.get().map(|d| d.join(format!("{}.meta", hex::encode(id))))
}

pub fn id_of(bytes: &[u8]) -> Hash {
    arcade_arc::blob::id_of_bytes(&def().net, bytes)
}

/// Was ueber einen Blob bekannt ist: {kind, encoding, class, height, len}
pub fn meta(id: &Hash) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(meta_path(id)?).ok()?).ok()
}

fn write_atomic(p: &std::path::Path, bytes: &[u8]) -> bool {
    let tmp = p.with_extension("in");
    std::fs::write(&tmp, bytes).and_then(|_| std::fs::rename(&tmp, p)).is_ok()
}

/// Ein wartender Blob (vor seiner Transaktion). Seine Kennung, oder None (leer, zu gross, kein Platz).
pub fn hold(bytes: Vec<u8>) -> Option<Hash> {
    if bytes.is_empty() || bytes.len() > arcade_arc::blob::MAX_BLOB_BYTES {
        return None;
    }
    let id = id_of(&bytes);
    with(|w| {
        if w.blobs.contains_key(&id) {
            return Some(id);
        }
        if w.bytes + bytes.len() > MAX_WAITING {
            return None;
        }
        w.bytes += bytes.len();
        w.blobs.insert(id, bytes);
        w.since.insert(id, Instant::now());
        Some(id)
    })
}

/// Ob die Bytes hier sind (gespeichert oder wartend)
pub fn here(id: &Hash) -> bool {
    path(id).is_some_and(|p| p.exists()) || with(|w| w.blobs.contains_key(id))
}

/// Die Bytes eines Blobs, gespeichert oder wartend
pub fn get(id: &Hash) -> Option<Vec<u8>> {
    if let Some(b) = path(id).and_then(|p| std::fs::read(p).ok()) {
        return Some(b);
    }
    with(|w| w.blobs.get(id).cloned())
}

pub fn waiting_bytes() -> usize {
    with(|w| w.bytes)
}

/// Ein angenommener Block: seine Blobs (von der Kette geprueft) in den Speicher, mit dem, was ihr Eintrag sagt
pub fn keep_block(block: &Block) {
    if block.blob_ids.is_empty() {
        return;
    }
    let net = &def().net;
    let mut recs: HashMap<Hash, arcade_arc::blob::Record> = HashMap::new();
    for tx in block.txs.iter().skip(1) {
        for r in arcade_arc::blob::records(tx) {
            recs.entry(r.id(net)).or_insert(r);
        }
    }
    for (id, r) in &recs {
        if let Some(mp) = meta_path(id).filter(|p| block.blob_ids.contains(id) && !p.exists()) {
            let m = json!({"kind": r.kind, "encoding": r.encoding as u8, "class": r.class as u8, "height": block.header.height, "len": r.len});
            write_atomic(&mp, m.to_string().as_bytes());
        }
    }
    for (id, bytes) in block.blob_ids.iter().zip(&block.blobs) {
        if bytes.is_empty() {
            continue; // ein alter Block, der ohne diese Bytes kam
        }
        if let Some(p) = path(id).filter(|p| !p.exists()) {
            if !write_atomic(&p, bytes) {
                eprintln!("arcnode: couldn't keep blob {}", hex::encode(&id[..8]));
            }
        }
        with(|w| {
            if let Some(b) = w.blobs.remove(id) {
                w.bytes -= b.len();
            }
            w.since.remove(id);
        });
    }
}

/// Ein Block, wie die Kette ihn haelt, mit den Bytes seiner Blobs, soweit sie hier sind (sonst ohne: das duerfen
/// alte Bloecke und ab Regel-Version 5 alle; die Kette des Empfaengers entscheidet).
pub fn attach(block: &Block) -> Block {
    let mut b = block.clone();
    if b.blobs.is_empty() && !b.blob_ids.is_empty() {
        b.blobs = b.blob_ids.iter().map(|id| get(id).unwrap_or_default()).collect();
    }
    b
}


/// Wartende Blobs, die keine wartende Transaktion mehr nennt, gehen (frisch gehaltene bleiben eine Minute)
pub fn forget_except(keep: &HashSet<Hash>) {
    with(|w| {
        let fresh = |k: &Hash| w.since.get(k).is_some_and(|t| t.elapsed() < Duration::from_secs(60));
        let gone: Vec<Hash> = w.blobs.keys().filter(|k| !keep.contains(*k) && !fresh(k)).copied().collect();
        for k in gone {
            if let Some(b) = w.blobs.remove(&k) {
                w.bytes -= b.len();
            }
            w.since.remove(&k);
        }
    });
}

/// Ein "bl"-Rahmen: ein Stueck eines wartenden Blobs von `peer`. Mit dem letzten Stueck wird er gehalten.
pub fn on_piece(peer: &str, head: &Value, blob: &[u8]) {
    let Some(id) = head["id"].as_str().and_then(|s| hex::decode(s).ok()).and_then(|b| <Hash>::try_from(b).ok()) else { return };
    let seq = head["seq"].as_u64().unwrap_or(u64::MAX);
    let done = with(|w| {
        let key = (peer.to_string(), id);
        let e = w.parts.entry(key.clone()).or_insert((0, Vec::new()));
        if e.0 != seq || e.1.len() + blob.len() > arcade_arc::blob::MAX_BLOB_BYTES {
            w.parts.remove(&key);
            return None;
        }
        e.0 += 1;
        e.1.extend_from_slice(blob);
        if head["end"] == true {
            w.parts.remove(&key).map(|(_, b)| b)
        } else {
            None
        }
    });
    if let Some(bytes) = done {
        if hold(bytes) != Some(id) {
            eprintln!("arcnode: a blob from {} wasn't its id's, or there is no room", short(peer));
        }
    }
}

pub fn short(peer: &str) -> &str {
    &peer[..peer.len().min(12)]
}

/// Ein Stueck ab `at` (hoechstens `most` Bytes): (ganze Laenge, Bytes)
fn read_piece(id: &Hash, at: u64, most: usize) -> Option<(u64, Vec<u8>)> {
    let b = get(id)?;
    let len = b.len() as u64;
    if at > len {
        return None;
    }
    let end = (at as usize + most).min(b.len());
    Some((len, b[at as usize..end].to_vec()))
}

/// Antwort auf ein "bq": (Kopf ohne t/op/g, Bytes)
pub fn serve_piece(head: &Value) -> (Value, Vec<u8>) {
    let n = head["id"].as_u64().unwrap_or(0);
    let at = head["at"].as_u64().unwrap_or(0);
    let id = head["b"].as_str().and_then(|s| hex::decode(s).ok()).and_then(|b| <Hash>::try_from(b).ok());
    match id.and_then(|id| Some((id, read_piece(&id, at, PIECE)?))) {
        Some((id, (len, bytes))) => {
            let m = meta(&id).unwrap_or_default();
            let mut h = json!({"id": n, "len": len, "kind": m["kind"].as_str().unwrap_or("")});
            if m["encoding"].as_u64() == Some(1) {
                h["gz"] = json!(true);
            }
            (h, bytes)
        }
        None => (json!({"id": n, "err": "not here"}), Vec::new()),
    }
}

/// Ein "a" auf eine eigene "bq"-Frage? Dann gehoert es hierher (true).
pub fn on_answer(peer: &str, head: &Value, blob: &[u8]) -> bool {
    let Some(n) = head["id"].as_u64() else { return false };
    let tx = with(|w| match w.asked.get(&n) {
        Some((who, _)) if who == peer => w.asked.remove(&n).map(|x| x.1),
        _ => None,
    });
    match tx {
        Some(tx) => {
            let _ = tx.send((head.clone(), blob.to_vec()));
            true
        }
        None => n >= 1 << 40,
    }
}

pub fn on_down(peer: &str) {
    with(|w| {
        w.asked.retain(|_, (who, _)| who != peer);
        w.parts.retain(|k, _| k.0 != peer);
    });
}

fn ask(peer: &str, id: &Hash, at: usize) -> Result<Receiver<Answer>, String> {
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = channel();
    with(|w| w.asked.insert(n, (peer.to_string(), tx)));
    if !crate::mesh::send(peer, "bq", json!({"id": n, "b": hex::encode(id), "at": at}), &[]) {
        with(|w| w.asked.remove(&n));
        return Err("meshd isn't connected".into());
    }
    Ok(rx)
}

fn fetch_from(peer: &str, id: &Hash, until: Instant) -> Result<(Vec<u8>, String, bool), String> {
    let mut out: Vec<u8> = Vec::new();
    let mut asked: VecDeque<(usize, Receiver<Answer>)> = VecDeque::new();
    let (mut next, mut total) = (0usize, None::<usize>);
    let (mut kind, mut gz) = (String::new(), false);
    loop {
        while asked.len() < WINDOW && total.is_none_or(|t| next < t) {
            asked.push_back((next, ask(peer, id, next)?));
            next += PIECE;
            if total.is_none() {
                break; // die erste Antwort sagt, wie gross er ist
            }
        }
        let Some((at, rx)) = asked.pop_front() else { break };
        let wait = PIECE_WAIT.min(until.saturating_duration_since(Instant::now()));
        let (f, piece) = rx.recv_timeout(wait).map_err(|_| "no answer".to_string())?;
        if let Some(e) = f["err"].as_str() {
            return Err(e.chars().take(200).collect());
        }
        let len = f["len"].as_u64().ok_or("no length")? as usize;
        if len == 0 || len > arcade_arc::blob::MAX_BLOB_BYTES {
            return Err("length out of bounds".into());
        }
        if *total.get_or_insert(len) != len {
            return Err("length changes".into());
        }
        if at == 0 {
            kind = f["kind"].as_str().unwrap_or("").chars().filter(|c| !c.is_control()).take(arcade_arc::blob::MAX_TYPE).collect();
            gz = f["gz"] == true;
        }
        if at != out.len() || piece.len() > PIECE || piece.is_empty() {
            return Err("pieces out of order".into());
        }
        out.extend_from_slice(&piece);
        if out.len() >= len {
            out.truncate(len);
            return Ok((out, kind, gz));
        }
    }
    Err("no answer".into())
}

/// Ein Blob, der hier fehlt, von den verbundenen Arcades holen (die, die die Kette sprechen, zuerst), pruefen und
/// speichern. Ok(()) = er liegt jetzt hier.
pub fn fetch(id: &Hash) -> Result<(), String> {
    if here(id) {
        return Ok(());
    }
    let until = Instant::now() + ALL_WAIT;
    let mut peers = crate::mesh::speakers();
    peers.truncate(PEERS_ASKED);
    if peers.is_empty() {
        return Err("no arcade linked".into());
    }
    let mut last = String::from("no arcade has it");
    for p in peers {
        if Instant::now() >= until {
            break;
        }
        match fetch_from(&p, id, until) {
            Ok((bytes, kind, gz)) => {
                if id_of(&bytes) != *id {
                    eprintln!("arcnode: blob {} from {}: the bytes aren't its id's", hex::encode(&id[..8]), short(&p));
                    last = "the bytes aren't its id's".into();
                    continue;
                }
                let (Some(bp), Some(mp)) = (path(id), meta_path(id)) else { return Err("no blob store".into()) };
                if !mp.exists() {
                    // Klasse 255: ueber das Mesh geholt, nicht aus einem Block
                    write_atomic(&mp, json!({"kind": kind, "encoding": gz as u8, "class": 255, "len": bytes.len()}).to_string().as_bytes());
                }
                if !write_atomic(&bp, &bytes) {
                    return Err("couldn't store it".into());
                }
                return Ok(());
            }
            Err(e) => last = e,
        }
    }
    Err(last)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_blobs_come_in_pieces_and_go_when_unnamed() {
        let a = vec![7u8; 70_000];
        let id = id_of(&a);
        let h = |seq: u64, end: bool| json!({"id": hex::encode(id), "seq": seq, "end": end});
        on_piece("p1", &h(0, false), &a[..60_000]);
        assert!(!here(&id));
        // ein Stueck ausser der Reihe verwirft das Ganze
        on_piece("p1", &h(2, true), &a[60_000..]);
        assert!(!here(&id));
        on_piece("p1", &h(0, false), &a[..60_000]);
        on_piece("p1", &h(1, true), &a[60_000..]);
        assert!(here(&id));
        assert_eq!(get(&id).unwrap(), a);
        let (head, bytes) = serve_piece(&json!({"id": 5, "b": hex::encode(id), "at": 48_000}));
        assert_eq!(head["len"], 70_000);
        assert_eq!(bytes, a[48_000..]);
        assert_eq!(serve_piece(&json!({"id": 5, "b": "00"})).0["err"], "not here");
        // Bytes, die nicht zur Kennung passen, werden nicht gehalten
        on_piece("p2", &json!({"id": hex::encode([1u8; 32]), "seq": 0, "end": true}), b"x");
        assert!(!here(&[1u8; 32]));
        // frisch: bleibt, auch ungenannt
        forget_except(&HashSet::new());
        assert!(here(&id));
    }

    #[test]
    fn answers_to_own_asks_go_only_to_the_asker() {
        let (tx, rx) = channel();
        with(|w| w.asked.insert((1 << 40) + 99, ("aa".into(), tx)));
        assert!(on_answer("bb", &json!({"id": (1u64 << 40) + 99, "len": 1}), b"x"));
        assert!(rx.try_recv().is_err());
        assert!(on_answer("aa", &json!({"id": (1u64 << 40) + 99, "len": 1}), b"x"));
        assert_eq!(rx.try_recv().unwrap().1, b"x");
        // eine Block-Antwort (kleine Nummer) gehoert nicht hierher
        assert!(!on_answer("aa", &json!({"id": 3, "seq": 0}), b""));
    }
}
