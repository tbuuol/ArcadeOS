//! Blobs der ARCADE-Chain von anderen Arcades holen (Arcade Git: Manifeste, Git-Packs, Texte). Die Bloecke, die
//! diese Arcade leiht, bringen nur die Kennung eines Blobs mit (Laenge 0, §15 Schritt 3); die Bytes halten die
//! Arcades, die ihn gespeichert oder angesehen haben.
//!
//! Frage und Antwort wie bei den Arcades (arcade-v1 arcblob.rs fetch_from / serve_piece), ueber meshd (Art "ac"):
//!   Frage:   {t:"ac", op:"bq", g, pv, rules, id:<n>, b:<Blob-Kennung hex>, at:<Versatz>}
//!   Antwort: {t:"ac", op:"a", id:<n>, len, kind, gz?} + bis zu 48 000 Bytes, oder {err}
//! Stuecke zu 48 000 Bytes, bis zu 16 zugleich gefragt. Was ankommt, muss genau zur Kennung passen (Kennung aus den
//! Bytes, wie die Kette sie bildet), sonst wird es verworfen: nichts Ungeprueftes wird gespeichert oder ausgeliefert.
//!
//! Diese Arcade fragt nur; Blobs an andere ausliefern (bq beantworten) ist ein eigener Schritt.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

/// Bytes je Stueck (ein Mesh-Rahmen ist hoechstens 64 KiB, Kopf und Anhang)
const PIECE: usize = 48_000;
/// Stuecke, die zugleich gefragt werden
const WINDOW: usize = 16;
/// Wartezeit je Stueck
const PIECE_WAIT: Duration = Duration::from_secs(20);
/// Wartezeit fuer einen ganzen Blob (alle Arcades zusammen)
const ALL_WAIT: Duration = Duration::from_secs(60);
/// Arcades, die je Blob gefragt werden
const PEERS_ASKED: usize = 8;
/// Blobs, die zugleich geholt werden
const AT_ONCE: usize = 4;
/// Wie lange eine Arcade als "spricht ARCADE" gilt, nachdem sie einen ac-Rahmen geschickt hat
const SPEAKS_FOR: Duration = Duration::from_secs(30 * 60);

type Answer = (Value, Vec<u8>);

#[derive(Default)]
struct St {
    /// Frage-Nummer -> (gefragte Arcade, wohin die Antwort geht)
    waiting: HashMap<u64, (String, Sender<Answer>)>,
    /// Arcades, die ac-Rahmen dieser Kette schicken (zuletzt gesehen)
    speakers: HashMap<String, Instant>,
    /// Blobs, die gerade geholt werden
    busy: HashSet<[u8; 32]>,
}

static ST: Mutex<Option<St>> = Mutex::new(None);
static NEXT: AtomicU64 = AtomicU64::new(1);

fn with<R>(f: impl FnOnce(&mut St) -> R) -> R {
    let mut g = ST.lock().unwrap();
    f(g.get_or_insert_with(St::default))
}

/// Ein ac-Rahmen von einer Arcade (share.rs): Antworten auf eigene Fragen zuordnen, sonst nur merken, dass sie
/// diese Kette spricht. Alles andere wird nicht gelesen.
pub fn on_frame(peer: &str, f: &Value, blob: Vec<u8>) {
    if f["op"] == "a" {
        let Some(n) = f["id"].as_u64() else { return };
        let tx = with(|s| match s.waiting.get(&n) {
            Some((who, _)) if who == peer => s.waiting.remove(&n).map(|x| x.1), // nur der Gefragte darf antworten
            _ => None,
        });
        if let Some(tx) = tx {
            let _ = tx.send((f.clone(), blob));
        }
        return;
    }
    if f["g"].as_str() == Some(crate::arc::block0_hex().as_str()) {
        with(|s| {
            s.speakers.insert(peer.to_string(), Instant::now());
        });
    }
}

/// Eine Arcade ist weg: ihre offenen Fragen enden (der Abruf fragt die naechste)
pub fn on_down(peer: &str) {
    with(|s| {
        s.waiting.retain(|_, (who, _)| who != peer);
        s.speakers.remove(peer);
    });
}

/// Welche Arcades gefragt werden: zuerst die, die diese Kette sprechen (zuletzt gesehen zuerst), dann die uebrigen
fn order(linked: Vec<String>) -> Vec<String> {
    let now = Instant::now();
    let sp = with(|s| {
        s.speakers.retain(|_, t| now.duration_since(*t) < SPEAKS_FOR);
        s.speakers.clone()
    });
    let mut v: Vec<String> = linked;
    v.sort_by_key(|p| std::cmp::Reverse(sp.get(p).copied()));
    v.truncate(PEERS_ASKED);
    v
}

fn ask(peer: &str, id: &[u8; 32], at: usize) -> Result<Receiver<Answer>, String> {
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = channel();
    with(|s| s.waiting.insert(n, (peer.to_string(), tx)));
    let h = crate::arc::ac_head("bq", json!({"id": n, "b": hex::encode(id), "at": at}));
    if !crate::share::send(peer, h, b"") {
        with(|s| s.waiting.remove(&n));
        return Err("meshd nicht verbunden".into());
    }
    Ok(rx)
}

/// Ein Blob von einer Arcade, Stueck fuer Stueck: (Bytes, Typ, gzip)
fn fetch_from(peer: &str, id: &[u8; 32], until: Instant) -> Result<(Vec<u8>, String, bool), String> {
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
        let (f, piece) = rx.recv_timeout(wait).map_err(|_| "keine Antwort".to_string())?;
        if let Some(e) = f["err"].as_str() {
            return Err(e.chars().take(200).collect());
        }
        let len = f["len"].as_u64().ok_or("ohne Laenge")? as usize;
        if len == 0 || len > arcade_arc::blob::MAX_BLOB_BYTES {
            return Err("Laenge ausserhalb der Grenzen".into());
        }
        if *total.get_or_insert(len) != len {
            return Err("Laenge wechselt".into());
        }
        if at == 0 {
            kind = f["kind"].as_str().unwrap_or("").chars().filter(|c| !c.is_control()).take(arcade_arc::blob::MAX_TYPE).collect();
            gz = f["gz"] == true;
        }
        if at != out.len() || piece.len() > PIECE || piece.is_empty() {
            return Err("Stuecke nicht in Ordnung".into());
        }
        out.extend_from_slice(&piece);
        if out.len() >= len {
            out.truncate(len);
            return Ok((out, kind, gz));
        }
    }
    Err("keine Antwort".into())
}

/// Ein Blob, der hier fehlt, von den verbundenen Arcades holen, pruefen und speichern. Ok(()) = er liegt jetzt hier.
pub fn fetch(id_hex: &str) -> Result<(), String> {
    if crate::appnets::blob(id_hex).is_some() {
        return Ok(());
    }
    let id: [u8; 32] = hex::decode(id_hex).ok().and_then(|b| b.try_into().ok()).ok_or("keine Blob-Kennung")?;
    let until = Instant::now() + ALL_WAIT;
    // derselbe Blob wird nur einmal zugleich geholt; hoechstens AT_ONCE verschiedene
    loop {
        let go = with(|s| {
            if s.busy.contains(&id) || s.busy.len() >= AT_ONCE {
                false
            } else {
                s.busy.insert(id);
                true
            }
        });
        if go {
            break;
        }
        if crate::appnets::blob(id_hex).is_some() {
            return Ok(());
        }
        if Instant::now() >= until {
            return Err("zu viele Abrufe zugleich".into());
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    let r = fetch_any(&id, until);
    with(|s| s.busy.remove(&id));
    r
}

fn fetch_any(id: &[u8; 32], until: Instant) -> Result<(), String> {
    let peers = order(crate::share::peers());
    if peers.is_empty() {
        return Err("keine Arcade verbunden".into());
    }
    let mut last = String::from("keine Arcade hat ihn");
    for p in peers {
        if Instant::now() >= until {
            break;
        }
        match fetch_from(&p, id, until) {
            Ok((bytes, kind, gz)) => {
                if crate::arc::blob_id(&bytes) != *id {
                    crate::log(&format!("arcblob: {} von {}: Bytes passen nicht zur Kennung", hex::encode(id), &p[..p.len().min(16)]));
                    last = "Bytes passen nicht zur Kennung".into();
                    continue;
                }
                // Klasse 255: unbekannt (ueber das Mesh geholt, nicht aus einem Block)
                let x = crate::arc::BlobOut { id: *id, bytes, kind, encoding: gz as u8, class: 255 };
                return crate::appnets::save_blob(&x);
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
    fn answers_go_only_to_the_asker_and_others_mark_speakers() {
        let (tx, rx) = channel();
        with(|s| s.waiting.insert(4242, ("aa".into(), tx)));
        on_frame("bb", &json!({"t": "ac", "op": "a", "id": 4242, "len": 3}), b"xyz".to_vec());
        assert!(rx.try_recv().is_err());
        on_frame("aa", &json!({"t": "ac", "op": "a", "id": 4242, "len": 3}), b"xyz".to_vec());
        assert_eq!(rx.try_recv().unwrap().1, b"xyz");
        on_frame("cc", &json!({"t": "ac", "op": "tip", "g": crate::arc::block0_hex()}), vec![]);
        on_frame("dd", &json!({"t": "ac", "op": "tip", "g": "00"}), vec![]);
        let o = order(vec!["dd".into(), "cc".into()]);
        assert_eq!(o[0], "cc");
        on_down("cc");
        assert!(!with(|s| s.speakers.contains_key("cc")));
    }

    #[test]
    fn a_blob_id_is_from_its_bytes() {
        // ARCADE_TEST_BLOB=<Datei> pruefen, dass ihre Kennung ihr Dateiname ist (ein von einer Arcade geholter Blob)
        if let Ok(p) = std::env::var("ARCADE_TEST_BLOB") {
            let b = std::fs::read(&p).unwrap();
            let name = std::path::Path::new(&p).file_name().unwrap().to_string_lossy().trim_start_matches("b-").to_string();
            assert_eq!(hex::encode(crate::arc::blob_id(&b)), name);
        }
        assert_ne!(crate::arc::blob_id(b"a"), crate::arc::blob_id(b"b"));
    }
}
