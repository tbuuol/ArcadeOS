//! Dauerbetrieb: ein Knoten im Arcade-Mesh.
//!
//! Verhalten wie die Arcades (docs/mesh-protocol.md): Adressbuch mit Rueckzug bei Fehlschlaegen,
//! OUTBOUND_TARGET ausgehende Verbindungen (direkte Adressen vor Tunneln), eine Verbindung pro Knoten,
//! ping alle 15 s, tot nach 45 s Stille, beim Verbindungsaufbau die erreichten Adressen weitergeben.
//!
//! Stand: Blatt-Knoten. Raumverkehr (sub/pub) wird gezaehlt, aber nicht weitergeleitet – andere
//! Knoten bauen ihre Wege nur ueber Knoten, deren Ankuendigungen sie erreicht haben, also laeuft
//! ueber ein Blatt kein fremder Verkehr. Keine Ankuendigung auf der Chain.
//!
//! Eingehend (wie die Arcades, `listen_port`): lauscht auf TCP LISTEN_PORT (IPv6 und IPv4), bis
//! MAX_INBOUND eingehende Verbindungen, die nicht zu den OUTBOUND_TARGET ausgehenden zaehlen. Den Port
//! nennt meshd im AUTH jeder Verbindung (`listen`); eine Arcade, bei der wir waehlen, merkt sich damit
//! unsere Adresse, waehlt sie selbst und gibt sie erst weiter, wenn sie uns dort erreicht hat. Nennt ein
//! eingehender Knoten seinen Port, kommt seine Adresse als Spur ins Adressbuch (weitergegeben erst,
//! wenn wir ihn dort selbst erreicht haben).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ed25519_dalek::SigningKey;
use rand::rngs::OsRng;
use rand::seq::SliceRandom;
use rand::RngCore;
use serde_json::{json, Value};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout};

use crate::dlog::ev;
use crate::link::{self, handshake, Body, Rd, Wr};

pub const OUTBOUND_TARGET: usize = 6;
/// Standardport des Arcade-Mesh (docs/mesh-protocol.md)
pub const LISTEN_PORT: u16 = 8421;
/// Eingehende Verbindungen hoechstens (wie die Arcades), laufende Handshakes mitgezaehlt
pub const MAX_INBOUND: usize = 32;
/// op/me alle 60 s (wie die Arcades: beim Verbindungsaufbau und einmal pro Minute)
const ABOUT_EVERY: Duration = Duration::from_secs(60);
pub const PING_EVERY: Duration = Duration::from_secs(15);
pub const DEAD_AFTER: Duration = Duration::from_secs(45);
const DIAL_EVERY: Duration = Duration::from_secs(1);
const SAVE_EVERY: Duration = Duration::from_secs(300);
const STATUS_EVERY: Duration = Duration::from_secs(5);
const MAX_ADDRS: usize = 1000;
const STATS_EVERY: Duration = Duration::from_secs(60);
/// So oft schaut meshd nach seiner oeffentlichen IPv4 (Config::ip_file)
const IP_CHECK_EVERY: Duration = Duration::from_secs(60);
/// Nach einem IP-Wechsel so lange alle schon einmal erreichten Arcades waehlen statt nur OUTBOUND_TARGET
pub const REDIAL_FOR: Duration = Duration::from_secs(30 * 60);

/// Bekannte Live-Arcades als Startpunkt (ohne Chain-Ankuendigungen)
pub const DEFAULT_SEEDS: &[&str] = &[
    "207.244.232.43:8421",
    "104.153.31.40:8421",
    "156.67.28.112:8421",
    "wss://app.dogecoinarcade.com/mesh",
    "wss://pepecoinarcade.com/mesh",
];

pub struct Config {
    pub net: String,
    pub key_file: PathBuf,
    pub peers_file: PathBuf,
    pub seeds_file: PathBuf,
    pub status_file: PathBuf,
    pub outbound: usize,
    /// TCP-Port fuer eingehende Verbindungen; None = nur ausgehend
    pub listen: Option<u16>,
    pub max_inbound: usize,
    /// Wer diese Arcade betreibt (op/me-Rahmen wie die Arcades, dogecoin-arcade mesh/operators.py):
    /// JSON {tag, name, version, owner}, geschrieben von arcadeos-admin; fehlt sie, sagt meshd nichts
    pub about_file: Option<PathBuf>,
    /// lokale Schnittstelle fuer Erweiterungen der Arcade (ext.rs); None = keine
    pub ext: Option<crate::ext::ExtConfig>,
    /// JSON-Datei mit der oeffentlichen IPv4 im Feld "ip" (DynDNS-Status /run/ddns.json). Aendert sie sich,
    /// meldet meshd die neue Adresse und waehlt REDIAL_FOR lang alle erreichten Arcades neu; None = nie
    pub ip_file: Option<PathBuf>,
}

/// Oeffentliche IPv4 aus der DynDNS-Statusdatei (Feld "ip"); nur eine Adresse, die wir ansagen duerften
fn read_public_ip(text: &str) -> Option<std::net::Ipv4Addr> {
    let v: Value = serde_json::from_str(text).ok()?;
    let ip: std::net::Ipv4Addr = v["ip"].as_str()?.trim().parse().ok()?;
    acceptable(&ip.to_string(), 1).then_some(ip)
}

fn now_unix() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn is_ws(host: &str) -> bool {
    host.starts_with("ws://") || host.starts_with("wss://")
}

/// Adressen, die andere Knoten nennen: oeffentliche IP-Literale oder ws(s)-Adressen, nie Namen,
/// nie private/lokale Bereiche (wie die Arcades bei Ankuendigungen)
fn acceptable(host: &str, port: i64) -> bool {
    if !(1..=65535).contains(&port) || host.len() > 255 {
        return false;
    }
    if is_ws(host) {
        return crate::ws::WsUrl::parse(host).is_some();
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(a)) => !(a.is_private() || a.is_loopback() || a.is_link_local() || a.is_unspecified()
            || a.is_broadcast() || a.is_documentation() || a.octets()[0] == 100 && (a.octets()[1] & 0xc0) == 64),
        Ok(IpAddr::V6(a)) => !(a.is_loopback() || a.is_unspecified() || (a.segments()[0] & 0xfe00) == 0xfc00
            || (a.segments()[0] & 0xffc0) == 0xfe80),
        Err(_) => false,
    }
}

/// IPv4 ueber einen Dual-Stack-Socket kommt als ::ffff:a.b.c.d an: als IPv4 behandeln
fn canonical_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(ip),
        v4 => v4,
    }
}

/// Lauschenden Socket oeffnen: [::]:port (Linux nimmt dort auch IPv4 an), sonst nur 0.0.0.0:port
pub async fn bind_listener(port: u16) -> std::io::Result<TcpListener> {
    match TcpListener::bind((std::net::Ipv6Addr::UNSPECIFIED, port)).await {
        Ok(l) => Ok(l),
        Err(e6) => {
            let l = TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, port)).await?;
            ev("warn", "listen_v4_only", json!({"port": port, "v6_error": e6.to_string()}));
            Ok(l)
        }
    }
}

/// Wie link::connect sie erwartet
fn dial_string(host: &str, port: u16) -> String {
    if is_ws(host) {
        host.to_string()
    } else if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

#[derive(Clone)]
struct Entry {
    host: String,
    port: u16,
    id: Option<String>,
    ok: f64,     // Unix-Zeit des letzten Erfolgs (0 = nie)
    fail: u32,
    next: Instant,
    seed: bool,
}

struct LinkInfo {
    addr: (String, u16),
    inbound: bool, // die Gegenseite hat gewaehlt (zaehlt nicht zu den ausgehenden)
    since: Instant,
    rtt: Option<f64>,
    tx: mpsc::UnboundedSender<(Value, Vec<u8>)>,
    frames: BTreeMap<String, u64>,
    frames_logged: BTreeMap<String, u64>, // Stand bei der letzten Statistik (fuer Differenzen)
}

struct State {
    addrs: HashMap<(String, u16), Entry>,
    links: HashMap<String, LinkInfo>,
    dialing: HashSet<(String, u16)>,
    accepting: usize, // eingehende Handshakes, die gerade laufen
    dialback_asked: HashMap<String, String>, // Nonce -> Knoten, den wir um einen Rueckruf gebeten haben
    dialback: HashMap<String, Value>,        // letzte Antwort je Knoten: erreicht er uns von aussen?
    listening: Option<String>, // wo meshd tatsaechlich lauscht
    public_ip: Option<std::net::Ipv4Addr>, // zuletzt gelesene oeffentliche IPv4 (Config::ip_file)
    redial_until: Option<Instant>,         // nach einem IP-Wechsel: bis dahin alle erreichten Arcades waehlen
}

pub struct Node {
    cfg: Config,
    key: SigningKey,
    id: String,
    started: Instant,
    st: Mutex<State>,
    /// lokale Schnittstelle fuer Erweiterungen (ext.rs); None = keine
    ext: Option<Arc<crate::ext::Ext>>,
    /// Raeume fuer die Spieler dieser Box (rooms.rs)
    rooms: Mutex<crate::rooms::Rooms>,
}

/// Mesh-Key laden oder (beim ersten Start) erzeugen: 32-Byte-Seed als Hex, Datei 0600
pub fn load_or_create_key(path: &PathBuf) -> std::io::Result<SigningKey> {
    if let Ok(s) = std::fs::read_to_string(path) {
        let b = hex::decode(s.trim()).map_err(|_| std::io::Error::other("Mesh-Key unlesbar"))?;
        let seed: [u8; 32] = b.try_into().map_err(|_| std::io::Error::other("Mesh-Key hat falsche Laenge"))?;
        return Ok(SigningKey::from_bytes(&seed));
    }
    let mut seed = [0u8; 32];
    OsRng.fill_bytes(&mut seed);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("new");
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
        f.write_all(hex::encode(seed).as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    ev("info", "key_created", json!({"path": path.display().to_string()}));
    Ok(SigningKey::from_bytes(&seed))
}

impl Node {
    pub fn new(mut cfg: Config) -> std::io::Result<Arc<Node>> {
        let ext = cfg.ext.take().map(crate::ext::Ext::new);
        let key = load_or_create_key(&cfg.key_file)?;
        let id = hex::encode(key.verifying_key().to_bytes());
        let node = Arc::new(Node {
            cfg,
            key,
            id,
            started: Instant::now(),
            ext,
            rooms: Mutex::new(Default::default()),
            st: Mutex::new(State {
                addrs: HashMap::new(),
                links: HashMap::new(),
                dialing: HashSet::new(),
                accepting: 0,
                listening: None,
                dialback_asked: HashMap::new(),
                dialback: HashMap::new(),
                public_ip: None,
                redial_until: None,
            }),
        });
        node.load_addresses();
        Ok(node)
    }

    fn add_address(&self, host: &str, port: u16, id: Option<&str>, seed: bool) {
        let mut st = self.st.lock().unwrap();
        if st.addrs.len() >= MAX_ADDRS && !st.addrs.contains_key(&(host.to_string(), port)) {
            return;
        }
        let e = st.addrs.entry((host.to_string(), port)).or_insert_with(|| Entry {
            host: host.to_string(),
            port,
            id: None,
            ok: 0.0,
            fail: 0,
            next: Instant::now(),
            seed,
        });
        if e.id.is_none() {
            e.id = id.filter(|s| s.len() == 64).map(str::to_string);
        }
        e.seed |= seed;
    }

    fn load_addresses(&self) {
        let seeds: Vec<String> = match std::fs::read_to_string(&self.cfg.seeds_file) {
            Ok(s) => s.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).map(String::from).collect(),
            Err(_) => DEFAULT_SEEDS.iter().map(|s| s.to_string()).collect(),
        };
        for s in seeds {
            if is_ws(&s) {
                if let Some(u) = crate::ws::WsUrl::parse(&s) {
                    self.add_address(&s, u.port, None, true);
                }
            } else if let Ok(sa) = s.parse::<std::net::SocketAddr>() {
                self.add_address(&sa.ip().to_string(), sa.port(), None, true);
            } else {
                ev("warn", "seed_invalid", json!({"seed": s}));
            }
        }
        if let Ok(s) = std::fs::read_to_string(&self.cfg.peers_file) {
            if let Ok(Value::Array(list)) = serde_json::from_str::<Value>(&s) {
                for a in list {
                    let (Some(h), Some(p)) = (a["h"].as_str(), a["p"].as_i64()) else { continue };
                    if acceptable(h, p) {
                        self.add_address(h, p as u16, a["id"].as_str(), false);
                        let mut st = self.st.lock().unwrap();
                        if let Some(e) = st.addrs.get_mut(&(h.to_string(), p as u16)) {
                            e.ok = a["ok"].as_f64().unwrap_or(0.0);
                        }
                    }
                }
            }
        }
    }

    fn save_addresses(&self) {
        let list: Vec<Value> = {
            let st = self.st.lock().unwrap();
            st.addrs.values().filter(|e| e.ok > 0.0).map(|e| json!({"h": e.host, "p": e.port, "id": e.id, "ok": e.ok})).collect()
        };
        let tmp = self.cfg.peers_file.with_extension("new");
        if let Some(dir) = self.cfg.peers_file.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if std::fs::write(&tmp, serde_json::to_vec(&list).unwrap()).is_ok() {
            let _ = std::fs::rename(&tmp, &self.cfg.peers_file);
        }
    }

    fn outbound_count(&self) -> usize {
        let st = self.st.lock().unwrap();
        st.links.values().filter(|l| !l.inbound).count() + st.dialing.len()
    }

    /// Kandidaten zum Waehlen: faellig, nicht wir, nicht schon verbunden; direkte vor Tunneln
    fn pick(&self, want: usize) -> Vec<(String, u16)> {
        let mut st = self.st.lock().unwrap();
        let now = Instant::now();
        let mut choices: Vec<(String, u16)> = st
            .addrs
            .iter()
            .filter(|(a, e)| {
                e.next <= now
                    && e.id.as_deref() != Some(self.id.as_str())
                    && !e.id.as_ref().is_some_and(|id| st.links.contains_key(id))
                    && !st.dialing.contains(*a)
            })
            .map(|(a, _)| a.clone())
            .collect();
        choices.shuffle(&mut OsRng);
        let direct_ok: HashSet<String> = st
            .addrs
            .values()
            .filter(|e| !is_ws(&e.host) && e.fail < 3)
            .filter_map(|e| e.id.clone())
            .collect();
        let mut ordered: Vec<(String, u16)> = choices.iter().filter(|a| !is_ws(&a.0)).cloned().collect();
        ordered.extend(choices.into_iter().filter(|a| {
            is_ws(&a.0) && !st.addrs[a].id.as_ref().is_some_and(|id| direct_ok.contains(id))
        }));
        ordered.truncate(want);
        for a in &ordered {
            st.dialing.insert(a.clone());
            if let Some(e) = st.addrs.get_mut(a) {
                e.next = now + Duration::from_secs(30);
            }
        }
        ordered
    }

    /// Kandidaten nach einem IP-Wechsel: jede schon einmal erreichte Arcade, die nicht verbunden ist und
    /// gerade nicht gewaehlt wird, einmal (direkte Adresse vor Tunnel); faellig wie beim normalen Waehlen
    fn pick_reached(&self) -> Vec<(String, u16)> {
        let mut st = self.st.lock().unwrap();
        let now = Instant::now();
        let busy: HashSet<String> = st.dialing.iter().filter_map(|a| st.addrs.get(a).and_then(|e| e.id.clone())).collect();
        let mut best: HashMap<String, (String, u16)> = HashMap::new();
        for (a, e) in &st.addrs {
            let Some(id) = e.id.as_ref() else { continue };
            if e.ok <= 0.0 || id == &self.id || st.links.contains_key(id) || busy.contains(id) || st.dialing.contains(a) {
                continue;
            }
            match best.get(id) {
                Some(old) if !is_ws(&old.0) => {}
                _ if e.next > now => {}
                _ => {
                    best.insert(id.clone(), a.clone());
                }
            }
        }
        let mut out: Vec<(String, u16)> = best.into_values().collect();
        out.sort();
        for a in &out {
            st.dialing.insert(a.clone());
            if let Some(e) = st.addrs.get_mut(a) {
                e.next = now + Duration::from_secs(30);
            }
        }
        out
    }

    /// Gerade gelesene oeffentliche IPv4. Beim ersten Mal nur merken; bei einem Wechsel: die neue Adresse
    /// allen Verbindungen sagen (addrs mit unserer Kennung, wenn wir lauschen), Wartezeiten im Adressbuch auf
    /// null und REDIAL_FOR lang alle erreichten Arcades waehlen. Gibt zurueck, ob es ein Wechsel war.
    fn note_public_ip(&self, ip: std::net::Ipv4Addr) -> bool {
        let port = self.announced_port();
        let mut st = self.st.lock().unwrap();
        let old = st.public_ip.replace(ip);
        let Some(old) = old.filter(|o| *o != ip) else { return false };
        let now = Instant::now();
        st.redial_until = Some(now + REDIAL_FOR);
        for e in st.addrs.values_mut() {
            e.next = now;
        }
        let mut told = 0;
        if let Some(p) = port {
            let frame = json!({"t": "addrs", "a": [{"h": ip.to_string(), "p": p, "id": self.id}]});
            for l in st.links.values() {
                if l.tx.send((frame.clone(), Vec::new())).is_ok() {
                    told += 1;
                }
            }
        }
        let reached = st.addrs.values().filter(|e| e.ok > 0.0).count();
        drop(st);
        ev("info", "ip_changed", json!({"old": old.to_string(), "new": ip.to_string(), "told_links": told,
            "redial_s": REDIAL_FOR.as_secs(), "addrs_reached": reached}));
        true
    }

    /// Ist gerade die Phase nach einem IP-Wechsel (alle erreichten Arcades waehlen)?
    fn redialing(&self) -> bool {
        let mut st = self.st.lock().unwrap();
        match st.redial_until {
            Some(t) if t > Instant::now() => true,
            Some(_) => {
                st.redial_until = None;
                drop(st);
                ev("info", "redial_done", json!({"outbound": self.outbound_count()}));
                false
            }
            None => false,
        }
    }

    pub async fn run(self: Arc<Self>) {
        {
            let st = self.st.lock().unwrap();
            ev("info", "start", json!({
                "node_id": self.id, "net": self.cfg.net, "outbound_target": self.cfg.outbound,
                "listen": self.cfg.listen, "max_inbound": self.cfg.max_inbound,
                "version": env!("CARGO_PKG_VERSION"), "addrs_loaded": st.addrs.len(),
                "seeds": st.addrs.values().filter(|e| e.seed).count(),
                "reached_before": st.addrs.values().filter(|e| e.ok > 0.0).count(),
            }));
        }
        if let Some(port) = self.cfg.listen {
            // Ein belegter Port legt den Knoten nicht still: dann eben nur ausgehend
            match bind_listener(port).await {
                Ok(l) => {
                    // vor dem ersten Waehlen setzen: schon die ersten AUTHs nennen den Port
                    self.st.lock().unwrap().listening = l.local_addr().ok().map(|a| a.to_string());
                    let n = self.clone();
                    tokio::spawn(async move { n.accept_loop(l).await });
                }
                Err(e) => ev("error", "listen_failed", json!({"port": port, "error": e.to_string()})),
            }
        }
        // Raeume: Anwesenheit und SUB im Takt (rooms.rs)
        let n2 = self.clone();
        tokio::spawn(async move { n2.rooms_loop().await });
        if let Some(x) = self.ext.clone() {
            let n: Arc<dyn crate::ext::Links> = self.clone();
            tokio::spawn(async move { x.run(n).await });
        }
        let n = self.clone();
        tokio::spawn(async move { n.status_loop().await });
        let n = self.clone();
        tokio::spawn(async move { n.stats_loop().await });
        let n = self.clone();
        tokio::spawn(async move {
            loop {
                sleep(SAVE_EVERY).await;
                n.save_addresses();
            }
        });
        if let Some(path) = self.cfg.ip_file.clone() {
            let n = self.clone();
            tokio::spawn(async move {
                loop {
                    if let Some(ip) = std::fs::read_to_string(&path).ok().as_deref().and_then(read_public_ip) {
                        n.note_public_ip(ip);
                    }
                    sleep(IP_CHECK_EVERY).await;
                }
            });
        }
        loop {
            let deficit = self.cfg.outbound.saturating_sub(self.outbound_count());
            if deficit > 0 {
                for addr in self.pick(deficit) {
                    let n = self.clone();
                    tokio::spawn(async move { n.dial(addr).await });
                }
            }
            if self.redialing() {
                for addr in self.pick_reached() {
                    let n = self.clone();
                    tokio::spawn(async move { n.dial(addr).await });
                }
            }
            sleep(DIAL_EVERY).await;
        }
    }

    pub fn shutdown(&self) {
        ev("info", "shutdown", json!({"uptime_s": self.started.elapsed().as_secs(), "links": self.st.lock().unwrap().links.len()}));
        self.save_addresses();
        let _ = std::fs::remove_file(&self.cfg.status_file);
    }

    async fn dial(self: Arc<Self>, addr: (String, u16)) {
        let target = dial_string(&addr.0, addr.1);
        let limit = if is_ws(&addr.0) { 12 } else { 5 };
        let t0 = Instant::now();
        let mut connect_ms = 0.0;
        let res = async {
            let io = timeout(Duration::from_secs(limit), link::connect(&target)).await.map_err(|_| link::LinkError::Timeout)??;
            connect_ms = t0.elapsed().as_secs_f64() * 1000.0;
            handshake(io, &self.key, &self.cfg.net, true, self.announced_port()).await
        }
        .await;
        let total_ms = t0.elapsed().as_secs_f64() * 1000.0;
        let lk = match res {
            Ok(l) => l,
            Err(e) => {
                let mut st = self.st.lock().unwrap();
                st.dialing.remove(&addr);
                let (mut fail, mut wait) = (0, 0);
                if let Some(en) = st.addrs.get_mut(&addr) {
                    en.fail += 1;
                    wait = (5u64 << en.fail.min(7)).min(600);
                    en.next = Instant::now() + Duration::from_secs(wait);
                    fail = en.fail;
                }
                drop(st);
                ev("debug", "dial_failed", json!({"addr": target, "error": e.to_string(), "ms": (total_ms * 10.0).round() / 10.0,
                    "fails_in_row": fail, "retry_in_s": wait}));
                return;
            }
        };
        let peer = lk.peer_id();
        let fresh;
        {
            let mut st = self.st.lock().unwrap();
            st.dialing.remove(&addr);
            let en = st.addrs.get_mut(&addr).expect("Adresse");
            fresh = en.ok == 0.0;
            en.id = Some(peer.clone());
            en.ok = now_unix();
            en.fail = 0;
            en.next = Instant::now() + Duration::from_secs(30);
            if st.links.contains_key(&peer) {
                // eine Verbindung pro Knoten (z.B. TCP und Tunnel zum selben Knoten)
                drop(st);
                ev("debug", "duplicate_link", json!({"addr": target, "peer": peer}));
                return;
            }
        }
        ev("info", "link_up", json!({"peer": peer, "addr": target, "transport": if is_ws(&addr.0) { "websocket" } else { "tcp" },
            "connect_ms": (connect_ms * 10.0).round() / 10.0, "handshake_ms": ((total_ms - connect_ms) * 10.0).round() / 10.0,
            "first_time": fresh}));
        if fresh {
            self.tell_others(&addr, &peer);
        }
        self.run_link(lk, addr, peer, false).await;
    }

    /// op/me-Rahmen aus about.json: nur Felder in der Form, die die Arcades annehmen (said_tag: 2-24 a-z0-9_,
    /// name bis 60 Zeichen, owner {a, x, s}); ohne Datei oder ohne Inhalt nichts.
    fn about_frame(&self) -> Option<Value> {
        let path = self.cfg.about_file.as_ref()?;
        let v: Value = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
        Some(about_to_frame(&v))
    }

    /// Port, den wir im AUTH nennen: nur, wenn wir wirklich lauschen
    fn announced_port(&self) -> Option<u16> {
        let st = self.st.lock().unwrap();
        st.listening.as_ref().and(self.cfg.listen)
    }

    /// Eingehende Verbindungen annehmen, bis MAX_INBOUND (laufende Handshakes mitgezaehlt)
    pub async fn accept_loop(self: Arc<Self>, lst: TcpListener) {
        let local = lst.local_addr().map(|a| a.to_string()).unwrap_or_default();
        self.st.lock().unwrap().listening = Some(local.clone());
        ev("info", "listening", json!({"addr": local, "max_inbound": self.cfg.max_inbound}));
        loop {
            let (sock, from) = match lst.accept().await {
                Ok(x) => x,
                Err(e) => {
                    // z.B. keine Dateideskriptoren mehr: kurz warten statt im Kreis zu laufen
                    ev("warn", "accept_failed", json!({"error": e.to_string()}));
                    sleep(Duration::from_secs(1)).await;
                    continue;
                }
            };
            let admitted = {
                let mut st = self.st.lock().unwrap();
                let busy = st.links.values().filter(|l| l.inbound).count() + st.accepting;
                if busy >= self.cfg.max_inbound {
                    false
                } else {
                    st.accepting += 1;
                    true
                }
            };
            if !admitted {
                ev("debug", "inbound_refused", json!({"from": from.to_string(), "reason": "voll"}));
                drop(sock);
                continue;
            }
            let n = self.clone();
            tokio::spawn(async move { n.accept_one(sock, from).await });
        }
    }

    async fn accept_one(self: Arc<Self>, sock: TcpStream, from: SocketAddr) {
        let host = canonical_ip(from.ip()).to_string();
        let target = dial_string(&host, from.port());
        let _ = sock.set_nodelay(true);
        let (r, w) = sock.into_split();
        let t0 = Instant::now();
        // handshake() begrenzt jeden Schritt auf 10 s: ein stummer Gegenueber haelt keinen Platz
        let res = handshake((Rd::Tcp(r), Wr::Tcp(w)), &self.key, &self.cfg.net, false, self.announced_port()).await;
        {
            let mut st = self.st.lock().unwrap();
            st.accepting = st.accepting.saturating_sub(1);
        }
        let lk = match res {
            Ok(l) => l,
            Err(e) => {
                ev("debug", "inbound_failed", json!({"from": target, "error": e.to_string()}));
                return;
            }
        };
        let peer = lk.peer_id();
        // Wo er sagt, dass er erreichbar ist: eine Spur, weitergegeben erst, wenn wir ihn dort erreicht haben
        if let Some(p) = lk.peer_listen {
            if acceptable(&host, p as i64) {
                self.add_address(&host, p, Some(&peer), false);
            }
        }
        if self.st.lock().unwrap().links.contains_key(&peer) {
            ev("debug", "duplicate_link", json!({"addr": target, "peer": peer, "inbound": true}));
            return;
        }
        ev("info", "link_up", json!({"peer": peer, "addr": target, "transport": "tcp", "inbound": true,
            "handshake_ms": (t0.elapsed().as_secs_f64() * 10000.0).round() / 10.0, "peer_listen": lk.peer_listen}));
        self.run_link(lk, (host, from.port()), peer, true).await;
    }

    /// Neu erreichte Adresse den bestehenden Verbindungen mitteilen
    fn tell_others(&self, addr: &(String, u16), peer: &str) {
        let st = self.st.lock().unwrap();
        for (id, l) in &st.links {
            if id != peer {
                let _ = l.tx.send((json!({"t": "addrs", "a": [{"h": addr.0, "p": addr.1, "id": peer}]}), Vec::new()));
            }
        }
    }

    async fn run_link(self: Arc<Self>, lk: link::Link, addr: (String, u16), peer: String, inbound: bool) {
        let link::Link { mut tx, mut rx, .. } = lk;
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<(Value, Vec<u8>)>();
        {
            let mut st = self.st.lock().unwrap();
            if st.links.contains_key(&peer) {
                return;
            }
            st.links.insert(
                peer.clone(),
                LinkInfo { addr: addr.clone(), inbound, since: Instant::now(), rtt: None, tx: out_tx.clone(),
                    frames: BTreeMap::new(), frames_logged: BTreeMap::new() },
            );
            // unsere erreichten Adressen weitergeben (wie die Arcades beim Verbindungsaufbau)
            let good: Vec<Value> = st
                .addrs
                .values()
                .filter(|e| e.ok > 0.0 && e.id.is_some() && e.id.as_deref() != Some(peer.as_str()))
                .take(50)
                .map(|e| json!({"h": e.host, "p": e.port, "id": e.id}))
                .collect();
            if !good.is_empty() {
                let _ = out_tx.send((json!({"t": "addrs", "a": good}), Vec::new()));
            }
            // Sind wir von aussen erreichbar? Die Gegenseite waehlt die Adresse, von der unsere Verbindung
            // kommt, auf unserem Port und sagt, ob dort wir antworten (dialback). Nur ueber direkte
            // ausgehende TCP-Verbindungen: hinter einem Tunnel kennt sie keine Adresse von uns.
            if let (false, false, Some(_), Some(port)) = (inbound, is_ws(&addr.0), st.listening.as_ref(), self.cfg.listen) {
                let mut b = [0u8; 8];
                OsRng.fill_bytes(&mut b);
                let n = hex::encode(b);
                if st.dialback_asked.len() >= 64 {
                    st.dialback_asked.clear(); // unbeantwortete Fragen nicht ewig sammeln
                }
                st.dialback_asked.insert(n.clone(), peer.clone());
                let _ = out_tx.send((json!({"t": "dialback", "port": port, "n": n}), Vec::new()));
            }
        }

        if let Some(x) = &self.ext {
            x.link_up(&peer, inbound);
        }
        // sind Spieler dieser Box in Raeumen, erfaehrt die neue Verbindung das gleich
        if let Some(sub) = self.rooms.lock().unwrap().current_sub(&self.key, &self.id) {
            let _ = out_tx.send((sub, Vec::new()));
        }
        // Schreiber: alles, was in den Kanal kommt, geht verschluesselt raus
        let writer = tokio::spawn(async move {
            while let Some(v) = out_rx.recv().await {
                if tx.send(&v.0, &v.1).await.is_err() {
                    break;
                }
            }
        });
        // Wer betreibt diese Arcade (op/me): gleich und dann jede Minute, aus about.json (frisch gelesen)
        let (n2, t3) = (self.clone(), out_tx.clone());
        let teller = tokio::spawn(async move {
            loop {
                if let Some(f) = n2.about_frame() {
                    if t3.send((f, Vec::new())).is_err() {
                        break;
                    }
                }
                sleep(ABOUT_EVERY).await;
            }
        });
        // Pinger: nach 1 s, dann alle 15 s
        let pings: Arc<Mutex<HashMap<String, Instant>>> = Arc::new(Mutex::new(HashMap::new()));
        let (p2, t2) = (pings.clone(), out_tx.clone());
        let pinger = tokio::spawn(async move {
            sleep(Duration::from_secs(1)).await;
            loop {
                let mut b = [0u8; 4];
                OsRng.fill_bytes(&mut b);
                let n = hex::encode(b);
                {
                    let mut p = p2.lock().unwrap();
                    p.insert(n.clone(), Instant::now());
                    if p.len() > 8 {
                        let oldest = p.iter().min_by_key(|(_, t)| **t).map(|(k, _)| k.clone());
                        if let Some(k) = oldest {
                            p.remove(&k);
                        }
                    }
                }
                if t2.send((json!({"t": "ping", "n": n}), Vec::new())).is_err() {
                    break;
                }
                sleep(PING_EVERY).await;
            }
        });

        let reason;
        loop {
            let body = match timeout(DEAD_AFTER, rx.recv()).await {
                Ok(Ok(b)) => b,
                Ok(Err(e)) => {
                    reason = e.to_string();
                    break;
                }
                Err(_) => {
                    reason = format!("{} s still", DEAD_AFTER.as_secs());
                    break;
                }
            };
            let (kind, header) = match body {
                Body::Json(h, b) => (h.get("t").and_then(Value::as_str).unwrap_or("?").to_string(), Some((h, b))),
                // binaerer Raum-Rahmen: als dasselbe Dict wie die JSON-Form (rooms.rs)
                Body::BinaryPub(p) => ("pub".to_string(), crate::rooms::unpack_pub(&p)),
            };
            let first = {
                let mut st = self.st.lock().unwrap();
                let l = st.links.get_mut(&peer).expect("Link");
                let c = l.frames.entry(kind.clone()).or_default();
                *c += 1;
                *c == 1
            };
            if first {
                // beim ersten Auftreten einer Nachrichtenart: Kopf (gekuerzt) mitschreiben
                let sample = match &body_preview(&header.as_ref().map(|x| x.0.clone())) {
                    Some(s) => Value::from(s.clone()),
                    None => Value::Null,
                };
                ev("debug", "first_frame", json!({"peer": peer, "kind": kind, "sample": sample}));
            }
            let Some((h, blob)) = header else { continue };
            match kind.as_str() {
                "ping" => {
                    if let Some(n) = h.get("n").and_then(Value::as_str) {
                        let _ = out_tx.send((json!({"t": "pong", "n": n.chars().take(16).collect::<String>()}), Vec::new()));
                    }
                }
                "pong" => {
                    let sent = h.get("n").and_then(Value::as_str).and_then(|n| pings.lock().unwrap().remove(n));
                    if let Some(t) = sent {
                        let rtt = t.elapsed().as_secs_f64();
                        if let Some(l) = self.st.lock().unwrap().links.get_mut(&peer) {
                            l.rtt = Some(l.rtt.map_or(rtt, |r| 0.7 * r + 0.3 * rtt));
                        }
                    }
                }
                "addrs" => {
                    if let Some(list) = h.get("a").and_then(Value::as_array) {
                        let (mut new, mut refused) = (Vec::new(), Vec::new());
                        for a in list.iter().take(50) {
                            let (Some(host), Some(port)) = (a.get("h").and_then(Value::as_str), a.get("p").and_then(Value::as_i64)) else { continue };
                            if acceptable(host, port) {
                                let known = self.st.lock().unwrap().addrs.contains_key(&(host.to_string(), port as u16));
                                self.add_address(host, port as u16, a.get("id").and_then(Value::as_str), false);
                                if !known {
                                    new.push(dial_string(host, port as u16));
                                }
                            } else {
                                refused.push(format!("{host}:{port}"));
                            }
                        }
                        if !new.is_empty() || !refused.is_empty() {
                            ev("debug", "addrs", json!({"peer": peer, "new": new, "refused": refused}));
                        }
                    }
                }
                // Raeume (rooms.rs): SUBs geben Wege, PUBs in unsere Raeume Ereignisse fuer unsere Spieler
                "sub" => {
                    self.rooms.lock().unwrap().on_sub(&peer, &h, &self.id);
                }
                "pub" => {
                    let ev = self.rooms.lock().unwrap().on_pub(&h, &blob, &self.id);
                    self.room_events(ev);
                }
                "dialback-said" => {
                    let n = h.get("n").and_then(Value::as_str).unwrap_or("");
                    let mut st = self.st.lock().unwrap();
                    // nur Antworten auf eigene Fragen an genau diesen Knoten
                    if st.dialback_asked.get(n) == Some(&peer) {
                        st.dialback_asked.remove(n);
                        let ok = h.get("ok").and_then(Value::as_bool) == Some(true);
                        let host: String = h.get("host").and_then(Value::as_str).unwrap_or("").chars().take(64).collect();
                        st.dialback.insert(peer.clone(), json!({"peer": &peer[..16], "ok": ok, "seen_as": host, "at": now_unix().round()}));
                        drop(st);
                        ev("info", "dialback", json!({"peer": peer, "ok": ok, "seen_as": host}));
                    }
                }
                // Erweiterungen, die ein lokaler Dienst bestellt hat (ext.rs, z. B. cr): an ihn; sonst und
                // sub/pub: zaehlen, nicht weiterleiten (Blatt)
                _ => {
                    if let Some(x) = &self.ext {
                        x.frame(&peer, &kind, &h, &blob);
                    }
                }
            }
        }
        pinger.abort();
        teller.abort();
        writer.abort();
        let gone = self.st.lock().unwrap().links.remove(&peer);
        if let (Some(x), true) = (&self.ext, gone.is_some()) {
            x.link_down(&peer);
        }
        if let Some(l) = gone {
            ev("info", "link_down", json!({"peer": peer, "addr": dial_string(&l.addr.0, l.addr.1), "inbound": l.inbound, "reason": reason,
                "up_s": l.since.elapsed().as_secs(), "rtt_ms": l.rtt.map(|r| (r * 10000.0).round() / 10.0), "frames": l.frames}));
        }
    }

    /// Jede Minute: pro Verbindung Antwortzeit und Nachrichten seit der letzten Statistik
    async fn stats_loop(self: Arc<Self>) {
        loop {
            sleep(STATS_EVERY).await;
            let mut st = self.st.lock().unwrap();
            let mut links = Vec::new();
            for (id, l) in st.links.iter_mut() {
                let delta: BTreeMap<String, u64> = l
                    .frames
                    .iter()
                    .map(|(k, v)| (k.clone(), v - l.frames_logged.get(k).copied().unwrap_or(0)))
                    .filter(|(_, d)| *d > 0)
                    .collect();
                l.frames_logged = l.frames.clone();
                links.push(json!({"peer": &id[..16], "addr": dial_string(&l.addr.0, l.addr.1), "inbound": l.inbound,
                    "rtt_ms": l.rtt.map(|r| (r * 10000.0).round() / 10.0), "up_s": l.since.elapsed().as_secs(), "frames_1min": delta}));
            }
            let known = st.addrs.len();
            let reached = st.addrs.values().filter(|e| e.ok > 0.0).count();
            let backing_off = st.addrs.values().filter(|e| e.next > Instant::now() && e.fail > 0).count();
            drop(st);
            ev("debug", "stats", json!({"links": links, "addrs_known": known, "addrs_reached": reached, "backing_off": backing_off}));
        }
    }

    fn status(&self) -> Value {
        let st = self.st.lock().unwrap();
        let links: Vec<Value> = st
            .links
            .iter()
            .map(|(id, l)| {
                json!({
                    "id": id,
                    "addr": dial_string(&l.addr.0, l.addr.1),
                    "transport": if is_ws(&l.addr.0) { "websocket" } else { "tcp" },
                    "inbound": l.inbound,
                    "rtt_ms": l.rtt.map(|r| (r * 10000.0).round() / 10.0),
                    "up_s": l.since.elapsed().as_secs(),
                    "frames": l.frames,
                })
            })
            .collect();
        json!({
            "node_id": self.id,
            "net": self.cfg.net,
            "mode": if st.listening.is_some() { "leaf" } else { "leaf-outbound" },
            "listening": st.listening,
            "uptime_s": self.started.elapsed().as_secs(),
            "links": links,
            "inbound": st.links.values().filter(|l| l.inbound).count(),
            "outbound": st.links.values().filter(|l| !l.inbound).count(),
            "dialing": st.dialing.len(),
            "addrs_known": st.addrs.len(),
            "addrs_reached": st.addrs.values().filter(|e| e.ok > 0.0).count(),
            // Rueckrufe der Gegenseiten: ok = dort, wo sie uns sehen, sind wir von aussen erreichbar
            "dialback": st.dialback.values().cloned().collect::<Vec<Value>>(),
            "reachable": st.dialback.values().any(|d| d["ok"] == true),
            "public_ip": st.public_ip.map(|i| i.to_string()),
            "redial_s_left": st.redial_until.map(|t| t.saturating_duration_since(Instant::now()).as_secs()),
            "rooms": self.rooms.lock().unwrap().status(),
        })
    }

    async fn status_loop(self: Arc<Self>) {
        loop {
            let tmp = self.cfg.status_file.with_extension("new");
            if std::fs::write(&tmp, format!("{}\n", self.status())).is_ok() {
                // lesbar fuer die Gruppe (arcadeos-admin: Knoten-Kennung fuer signierte Einstellungen), nicht fuer alle
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o640));
                }
                let _ = std::fs::rename(&tmp, &self.cfg.status_file);
            }
            sleep(STATUS_EVERY).await;
        }
    }
}

impl Node {
    /// Was die Raumschicht hinausschicken will: an eine Verbindung, oder (None) an alle
    fn send_out(&self, out: crate::rooms::Out) {
        if out.is_empty() {
            return;
        }
        let st = self.st.lock().unwrap();
        for (to, h, blob) in out {
            match to {
                Some(p) => {
                    if let Some(l) = st.links.get(&p) {
                        let _ = l.tx.send((h, blob));
                    }
                }
                None => {
                    for l in st.links.values() {
                        let _ = l.tx.send((h.clone(), blob.clone()));
                    }
                }
            }
        }
    }

    fn room_events(&self, ev: Vec<crate::rooms::Event>) {
        if let (Some(x), false) = (&self.ext, ev.is_empty()) {
            x.room_events(ev);
        }
    }

    /// Der Takt der Raeume: alle HERE_EVERY Anwesenheit, alle SUB_EVERY (und bei Aenderung) die eigene SUB
    pub async fn rooms_loop(self: Arc<Self>) {
        let mut last_sub = Instant::now();
        loop {
            sleep(crate::rooms::HERE_EVERY).await;
            let due = last_sub.elapsed() >= crate::rooms::SUB_EVERY;
            if due {
                last_sub = Instant::now();
            }
            let (ev, out) = self.rooms.lock().unwrap().tick(&self.key, &self.id, due);
            self.room_events(ev);
            self.send_out(out);
        }
    }
}

impl crate::ext::Links for Node {
    /// Raum-Befehle des lokalen Dienstes: join, leave, send (Nutzlast im Anhang), touch, members
    fn room(&self, h: &Value, blob: Vec<u8>) -> Value {
        let room = h["room"].as_str().unwrap_or("");
        let member = h["member"].as_str().unwrap_or("");
        let mut r = self.rooms.lock().unwrap();
        let (ev, out, reply) = match h["do"].as_str() {
            Some("join") => match r.join(&self.key, &self.id, room, member, h.get("cred").filter(|c| c.is_object()).cloned()) {
                Ok((ev, out, members)) => (ev, out, json!({"ok": true, "me": member, "node": self.id, "members": members})),
                Err(e) => (vec![], vec![], json!({"ok": false, "error": e})),
            },
            Some("leave") => {
                let (ev, out) = r.leave(&self.key, &self.id, room, member);
                (ev, out, json!({"ok": true}))
            }
            Some("send") => match r.send(&self.key, &self.id, room, member, &blob) {
                Ok((ev, out)) => (ev, out, json!({"ok": true})),
                Err(e) => (vec![], vec![], json!({"ok": false, "error": e})),
            },
            Some("touch") => {
                let ok = r.touch(room, member);
                (vec![], vec![], json!({"ok": ok, "error": if ok { Value::Null } else { json!("not in that room") }}))
            }
            Some("members") => (vec![], vec![], json!({"ok": true, "members": r.members(room, &self.id)})),
            _ => (vec![], vec![], json!({"ok": false, "error": "room ops are join, leave, send, touch, members"})),
        };
        drop(r);
        self.room_events(ev);
        self.send_out(out);
        reply
    }

    fn send_to(&self, peer: &str, h: Value, blob: Vec<u8>) -> bool {
        self.st.lock().unwrap().links.get(peer).is_some_and(|l| l.tx.send((h, blob)).is_ok())
    }
    fn links(&self) -> Vec<(String, bool, Option<f64>)> {
        self.st.lock().unwrap().links.iter().map(|(id, l)| (id.clone(), l.inbound, l.rtt)).collect()
    }
    fn node_id(&self) -> String {
        self.id.clone()
    }
}

/// op/me-Rahmen aus dem Inhalt von about.json
fn about_to_frame(v: &Value) -> Value {
    let mut f = json!({"t": "op", "op": "me"});
    let tag = v["tag"].as_str().unwrap_or("");
    if (2..=24).contains(&tag.len()) && tag.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_') {
        f["tag"] = json!(tag);
    }
    let name: String = v["name"].as_str().unwrap_or("").chars().filter(|c| !c.is_control()).take(60).collect();
    if !name.is_empty() {
        f["name"] = json!(name);
    }
    let ver: String = v["version"].as_str().unwrap_or("").chars().take(40).collect();
    if !ver.is_empty() {
        f["version"] = json!(ver);
    }
    f["hosts"] = json!([]);
    let o = &v["owner"];
    if o["a"].is_string() && o["x"].is_u64() && o["s"].is_string() {
        f["owner"] = json!({"a": o["a"], "x": o["x"], "s": o["s"]});
    }
    f
}

/// Kopf einer Nachricht fuer das Log, auf 300 Zeichen gekuerzt (Signaturen/Keys bleiben drin: oeffentlich)
fn body_preview(h: &Option<Value>) -> Option<String> {
    h.as_ref().map(|v| v.to_string().chars().take(300).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn address_filter() {
        assert!(acceptable("207.244.232.43", 8421));
        assert!(acceptable("2605:59ca:13cf:2e10:e2e4:ad5b:f18f:fe08", 8421));
        assert!(acceptable("wss://app.dogecoinarcade.com/mesh", 443));
        assert!(!acceptable("192.168.1.5", 8421));
        assert!(!acceptable("10.0.2.15", 8421));
        assert!(!acceptable("127.0.0.1", 8421));
        assert!(!acceptable("100.64.1.1", 8421));
        assert!(!acceptable("fe80::1", 8421));
        assert!(!acceptable("fd00::1", 8421));
        assert!(!acceptable("arcade.example.com", 8421));
        assert!(!acceptable("207.244.232.43", 0));
    }

    #[test]
    fn dial_strings() {
        assert_eq!(dial_string("1.2.3.4", 8421), "1.2.3.4:8421");
        assert_eq!(dial_string("2605::1", 8421), "[2605::1]:8421");
        assert_eq!(dial_string("wss://x.y/mesh", 443), "wss://x.y/mesh");
    }

    #[test]
    fn about_frame_like_the_arcades() {
        let f = about_to_frame(&json!({"tag": "liteworlds", "name": "LiteWorlds Arcade", "version": "ArcadeOS x",
            "owner": {"a": "nZVm", "x": 1800000000u64, "s": "sig"}}));
        assert_eq!(f["t"], "op");
        assert_eq!(f["op"], "me");
        assert_eq!(f["tag"], "liteworlds");
        assert_eq!(f["name"], "LiteWorlds Arcade");
        assert_eq!(f["owner"]["x"], 1800000000u64);
        // falsche Form wird weggelassen, nicht weitergegeben
        let g = about_to_frame(&json!({"tag": "Bad-Tag", "owner": {"a": 1}}));
        assert!(g.get("tag").is_none() && g.get("owner").is_none() && g.get("name").is_none());
    }

    #[test]
    fn mapped_ipv4_is_plain_ipv4() {
        assert_eq!(canonical_ip("::ffff:207.244.232.43".parse().unwrap()).to_string(), "207.244.232.43");
        assert_eq!(canonical_ip("2605::1".parse().unwrap()).to_string(), "2605::1");
        assert_eq!(canonical_ip("1.2.3.4".parse().unwrap()).to_string(), "1.2.3.4");
    }

    #[test]
    fn public_ip_from_the_ddns_file() {
        let ok = r#"{"t":1796130172,"state":"ok","ip":"84.174.251.125","source":"fritzbox"}"#;
        assert_eq!(read_public_ip(ok), Some("84.174.251.125".parse().unwrap()));
        assert_eq!(read_public_ip(r#"{"ip":"192.168.178.24"}"#), None, "private Adresse nie");
        assert_eq!(read_public_ip(r#"{"ip":"100.64.1.2"}"#), None, "Provider-NAT nie");
        assert_eq!(read_public_ip(r#"{"ip":""}"#), None);
        assert_eq!(read_public_ip(r#"{"state":"error"}"#), None);
        assert_eq!(read_public_ip("kaputt"), None);
    }

    #[test]
    fn ip_change_tells_links_and_redials_every_reached_arcade() {
        let (node, dir) = test_node("ipchange", MAX_INBOUND);
        node.st.lock().unwrap().listening = Some("[::]:8421".into());
        let id = |c: char| c.to_string().repeat(64);
        // zwei erreichte Arcades (eine mit Tunnel UND direkter Adresse), eine nie erreichte, eine verbundene
        for (h, p, who, ok, fail) in [
            ("203.0.113.10", 8421u16, id('a'), 1.0, 7u32),
            ("wss://b.example/mesh", 443, id('b'), 1.0, 0),
            ("203.0.113.11", 8421, id('b'), 1.0, 0),
            ("203.0.113.12", 8421, id('c'), 0.0, 0),
            ("203.0.113.13", 8421, id('d'), 1.0, 0),
        ] {
            node.add_address(h, p, Some(&who), false);
            let mut st = node.st.lock().unwrap();
            let e = st.addrs.get_mut(&(h.to_string(), p)).unwrap();
            e.ok = ok;
            e.fail = fail;
            e.next = Instant::now() + Duration::from_secs(600); // Rueckzug wie nach Fehlversuchen
        }
        let (tx, mut rx) = mpsc::unbounded_channel();
        node.st.lock().unwrap().links.insert(id('d'), LinkInfo { addr: ("203.0.113.13".into(), 8421), inbound: true,
            since: Instant::now(), rtt: None, tx, frames: BTreeMap::new(), frames_logged: BTreeMap::new() });

        assert!(!node.note_public_ip("87.147.63.179".parse().unwrap()), "erstes Lesen ist kein Wechsel");
        assert!(!node.note_public_ip("87.147.63.179".parse().unwrap()));
        assert!(rx.try_recv().is_err());
        assert!(!node.redialing());

        assert!(node.note_public_ip("84.174.251.125".parse().unwrap()), "neue IP ist ein Wechsel");
        let (frame, _) = rx.try_recv().expect("Verbindung bekommt die neue Adresse");
        assert_eq!(frame, json!({"t": "addrs", "a": [{"h": "84.174.251.125", "p": 8421, "id": node.id}]}));
        assert!(node.redialing());
        // Wartezeiten auf null, je erreichter, nicht verbundener Arcade genau eine Adresse, direkt vor Tunnel
        let picked = node.pick_reached();
        assert_eq!(picked, vec![("203.0.113.10".to_string(), 8421), ("203.0.113.11".to_string(), 8421)], "{picked:?}");
        assert!(node.pick_reached().is_empty(), "nicht doppelt waehlen, solange gewaehlt wird");
        let st = node.status();
        assert_eq!(st["public_ip"], "84.174.251.125");
        assert!(st["redial_s_left"].as_u64().unwrap() > 1700);

        // Phase vorbei: wieder normal
        node.st.lock().unwrap().redial_until = Some(Instant::now() - Duration::from_secs(1));
        assert!(!node.redialing());
        assert!(node.status()["redial_s_left"].is_null());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn without_listening_the_change_is_not_announced() {
        let (node, dir) = test_node("ipchange-nolisten", MAX_INBOUND);
        let (tx, mut rx) = mpsc::unbounded_channel();
        node.st.lock().unwrap().links.insert("e".repeat(64), LinkInfo { addr: ("203.0.113.14".into(), 8421), inbound: false,
            since: Instant::now(), rtt: None, tx, frames: BTreeMap::new(), frames_logged: BTreeMap::new() });
        node.note_public_ip("87.147.63.179".parse().unwrap());
        assert!(node.note_public_ip("84.174.251.125".parse().unwrap()));
        assert!(rx.try_recv().is_err(), "ohne Lauschen keine Adresse ansagen");
        assert!(node.redialing(), "neu waehlen trotzdem");
        let _ = std::fs::remove_dir_all(dir);
    }

    fn test_node(tag: &str, max_inbound: usize) -> (Arc<Node>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("meshd-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("seeds"), "").unwrap(); // keine Live-Arcades im Test
        let cfg = Config {
            net: "arcade-main".into(),
            key_file: dir.join("key"),
            peers_file: dir.join("peers.json"),
            seeds_file: dir.join("seeds"),
            status_file: dir.join("status.json"),
            outbound: OUTBOUND_TARGET,
            listen: Some(LISTEN_PORT),
            max_inbound,
            about_file: None,
            ext: None,
            ip_file: None,
        };
        (Node::new(cfg).unwrap(), dir)
    }

    async fn dial_in(addr: SocketAddr, listen: Option<u16>) -> Result<link::Link, link::LinkError> {
        let key = SigningKey::generate(&mut OsRng);
        let io = link::connect(&addr.to_string()).await?;
        handshake(io, &key, "arcade-main", true, listen).await
    }

    #[test]
    fn inbound_link_is_accepted_and_kept_apart_from_outbound() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let (node, dir) = test_node("inbound", MAX_INBOUND);
            let lst = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = lst.local_addr().unwrap();
            tokio::spawn(node.clone().accept_loop(lst));
            let mut lk = dial_in(addr, Some(8421)).await.unwrap();
            // wir sind der Knoten, den die Gegenseite gewaehlt hat
            assert_eq!(hex::encode(lk.peer_key), node.id);
            assert_eq!(lk.peer_listen, Some(LISTEN_PORT), "lauschender Knoten nennt seinen Port");
            let mut seen = false;
            for _ in 0..50 {
                if node.status()["inbound"] == 1 {
                    seen = true;
                    break;
                }
                sleep(Duration::from_millis(20)).await;
            }
            assert!(seen, "Verbindung nicht angenommen: {}", node.status());
            assert_eq!(node.outbound_count(), 0, "eingehend zaehlt nicht als ausgehend");
            assert_eq!(node.status()["links"][0]["inbound"], true);
            // die Verbindung lebt: ping wird beantwortet
            lk.tx.send(&json!({"t": "ping", "n": "beef"}), b"").await.unwrap();
            let mut pong = false;
            for _ in 0..5 {
                if let Ok(Ok(Body::Json(h, _))) = timeout(Duration::from_secs(2), lk.rx.recv()).await {
                    if h["t"] == "pong" && h["n"] == "beef" {
                        pong = true;
                        break;
                    }
                }
            }
            assert!(pong, "kein pong ueber die eingehende Verbindung");
            // 127.0.0.1 ist keine oeffentliche Adresse: kommt nicht ins Adressbuch
            assert!(!node.st.lock().unwrap().addrs.keys().any(|(h, _)| h == "127.0.0.1"));
            drop(lk);
            std::fs::remove_dir_all(dir).unwrap();
        });
    }

    #[test]
    fn asks_for_dialback_and_records_the_answer() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let (node, dir) = test_node("dialback", MAX_INBOUND);
            node.st.lock().unwrap().listening = Some("[::]:8421".into()); // tut so, als lausche er
            // eine Arcade: nimmt an, beantwortet die Rueckruf-Frage (und eine fremde Nonce, die nicht zaehlen darf)
            let lst = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = lst.local_addr().unwrap().port();
            let arcade = tokio::spawn(async move {
                let (s, _) = lst.accept().await.unwrap();
                let (r, w) = s.into_split();
                let key = SigningKey::generate(&mut OsRng);
                let mut lk = handshake((Rd::Tcp(r), Wr::Tcp(w)), &key, "arcade-main", false, Some(8421)).await.unwrap();
                assert_eq!(lk.peer_listen, Some(LISTEN_PORT), "meshd nennt seinen Port beim Waehlen");
                loop {
                    let Body::Json(h, _) = lk.rx.recv().await.unwrap() else { continue };
                    if h["t"] == "dialback" {
                        assert_eq!(h["port"], 8421);
                        lk.tx.send(&json!({"t": "dialback-said", "n": "fremd", "ok": true, "host": "198.51.100.1"}), b"").await.unwrap();
                        lk.tx.send(&json!({"t": "dialback-said", "n": h["n"], "ok": true, "host": "203.0.113.7"}), b"").await.unwrap();
                        return lk; // offen halten
                    }
                }
            });
            node.add_address("127.0.0.1", port, None, false);
            tokio::spawn(node.clone().dial(("127.0.0.1".to_string(), port)));
            let _lk = timeout(Duration::from_secs(5), arcade).await.expect("keine Rueckruf-Frage").unwrap();
            let mut st = Value::Null;
            for _ in 0..50 {
                st = node.status();
                if st["reachable"] == true {
                    break;
                }
                sleep(Duration::from_millis(20)).await;
            }
            assert_eq!(st["reachable"], true, "{st}");
            assert_eq!(st["dialback"].as_array().unwrap().len(), 1);
            assert_eq!(st["dialback"][0]["seen_as"], "203.0.113.7", "nur die Antwort auf die eigene Nonce zaehlt");
            std::fs::remove_dir_all(dir).unwrap();
        });
    }

    #[test]
    fn inbound_limit_and_one_link_per_node() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let (node, dir) = test_node("limit", 1);
            let lst = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = lst.local_addr().unwrap();
            tokio::spawn(node.clone().accept_loop(lst));
            let _first = dial_in(addr, None).await.unwrap();
            for _ in 0..50 {
                if node.status()["inbound"] == 1 {
                    break;
                }
                sleep(Duration::from_millis(20)).await;
            }
            // der zweite kommt nicht mehr durch den Handshake: Platz ist belegt
            assert!(dial_in(addr, None).await.is_err(), "Grenze fuer eingehende Verbindungen nicht eingehalten");
            assert_eq!(node.status()["inbound"], 1);
            std::fs::remove_dir_all(dir).unwrap();
        });
    }

    #[test]
    fn key_is_created_once_and_reloaded() {
        let dir = std::env::temp_dir().join(format!("meshd-test-{}", std::process::id()));
        let p = dir.join("key");
        let k1 = load_or_create_key(&p).unwrap();
        let k2 = load_or_create_key(&p).unwrap();
        assert_eq!(k1.to_bytes(), k2.to_bytes());
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
