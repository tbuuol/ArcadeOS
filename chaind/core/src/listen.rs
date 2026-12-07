//! Incoming peers (a seed node), for every chain the same (plan stage E, 2026-11-30; taken over from chaind-old's
//! listen.rs, which Kotia needed: other Kotia nodes download the chain from the box). ONLY block data goes out; the
//! only thing that comes in are transactions (since 2026-12-01, user's decision "Ja, mit Prüfung"), when the chain
//! runs a relay:
//!
//! - answered: version/verack, ping/pong, getheaders (headers), getblocks (inv of block ids), getdata for blocks
//!   (the block as stored; anything else: notfound), getaddr (the peers our book knows).
//! - new blocks are announced to them (inv), so they can fetch them.
//! - transactions: an `inv` of txs we do not have is answered with getdata (only while the relay can check them), and
//!   a `tx` is taken ONLY if we asked for it on this connection; it then goes through the very same mempool check as one
//!   from a relay peer (coins there and unspent, signatures, fee, size). Nothing of it is sent on to others from here.
//! - everything else is ignored: `mempool` requests, its blocks and headers are never stored (at most they make our
//!   own outbound peers be asked sooner).
//! - no RPC, no wallet, no keys here: this part of the core does not see them (a module's wallet lives behind the
//!   RPC on 127.0.0.1 with its cookie). Moving coins needs a signature with a key, and no message of this port leads
//!   to one.
//!
//! Served is what is on disk in order (`stored`): headers and blocks above it are not the chain yet.
//! Limits: at most MAX_IN incoming peers and PER_IP per address, a version within HANDSHAKE, messages of at most
//! MAX_PAYLOAD bytes (requests are small), at most MAX_GETDATA items per getdata, write timeout, idle timeout. Any
//! breach closes the connection. Listening only when the chain's conf says `listen=` (e.g. "[::]:46174"; several
//! comma-separated). When the chain stops, the listener ends and every incoming connection is closed.

use crate::log::log;
use crate::sync::Chain;
use arcade_chain::encode::write_varint;
use arcade_chain::hash::sha256d;
use crate::relay::Relay;
use arcade_chain::p2p::{encode_message, parse_version, MSG_BLOCK, MSG_TX};
use arcade_chain::Hash256;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::net::{IpAddr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const MAX_IN: usize = 48;
const PER_IP: usize = 4;
const HANDSHAKE: Duration = Duration::from_secs(30);
const IDLE: Duration = Duration::from_secs(20 * 60);
const WRITE: Duration = Duration::from_secs(60);
const MAX_PAYLOAD: usize = 128 * 1024;
const MAX_GETDATA: usize = 500;
const MAX_HEADERS: u32 = 2000;
const MAX_INV: u32 = 500;
/// transactions asked for and not yet come, per incoming peer
const MAX_ASKED: usize = 5000;
const NODE_NETWORK: u64 = 1;
/// BIP144 (witness data served) and Litecoin's MWEB bit (protocol.h)
const NODE_WITNESS: u64 = 1 << 3;
const NODE_MWEB: u64 = 1 << 24;

/// The services we offer an incoming peer: the chain (NODE_NETWORK) and, where the chain has them, its blocks with
/// witness and MWEB data, as they are stored (2026-12-01: Bitcoin and Litecoin Core connect out only to a peer that says
/// so; without the bits they leave at once, and an announced address of ours would be no use).
pub fn services(p: &arcade_chain::params::ChainParams) -> u64 {
    NODE_NETWORK | if p.format.segwit { NODE_WITNESS } else { 0 } | if p.format.mweb { NODE_MWEB } else { 0 }
}
/// what an incoming peer may ask; larger messages of other kinds are skipped up to SKIP_MAX
const REQUESTS: [&str; 6] = ["version", "ping", "getheaders", "getblocks", "getdata", "getaddr"];
const SKIP_MAX: usize = 4 * 1024 * 1024;

struct In {
    id: u64,
    ip: IpAddr,
    w: Arc<Mutex<TcpStream>>,
}

#[derive(Default)]
pub struct Listen {
    peers: Mutex<Vec<In>>,
    next: AtomicU64,
    /// blocks sent, connections taken / turned away (for the log)
    served: AtomicU64,
    taken: AtomicU64,
    refused: AtomicU64,
    /// transactions from incoming peers taken into the mempool / refused by its check
    txs_in: AtomicU64,
    txs_refused: AtomicU64,
}

/// Start listening on `binds` for `chain`: an accepting thread per address and the announcer. The handles end when
/// the chain stops.
pub fn start(chain: Arc<Chain>, relay: Option<Arc<Relay>>, binds: &str) -> Result<Vec<JoinHandle<()>>, String> {
    let l = Arc::new(Listen::default());
    let mut hs = Vec::new();
    for b in binds.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let a: SocketAddr = b.parse().map_err(|_| format!("listen={b}: not an address with port"))?;
        // "[::]:port" takes IPv4 and IPv6 (Linux dual stack); "0.0.0.0:port" IPv4 only
        let listener = TcpListener::bind(a).map_err(|e| format!("listen {b}: {e}"))?;
        // not blocking: the thread looks at the chain's stop flag between connections
        listener.set_nonblocking(true).map_err(|e| e.to_string())?;
        let takes = if relay.is_some() { "block data out, checked transactions in" } else { "block data only, nothing taken in" };
        log(&chain.name, &format!("listen on {b} (incoming peers: {takes})"));
        let (c, l2, r2) = (chain.clone(), l.clone(), relay.clone());
        hs.push(std::thread::Builder::new().name(format!("{}-listen", chain.name)).spawn(move || accept(c, l2, r2, listener)).map_err(|e| e.to_string())?);
    }
    let (c, l2) = (chain.clone(), l.clone());
    hs.push(std::thread::Builder::new().name(format!("{}-announce", chain.name)).spawn(move || announcer(c, l2)).map_err(|e| e.to_string())?);
    Ok(hs)
}

fn stopping(c: &Chain) -> bool {
    c.progress.stop.load(Ordering::Relaxed)
}

fn accept(c: Arc<Chain>, l: Arc<Listen>, relay: Option<Arc<Relay>>, listener: TcpListener) {
    while !stopping(&c) {
        let (s, addr) = match listener.accept() {
            Ok(x) => x,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
            Err(_) => {
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
        };
        let _ = s.set_nonblocking(false);
        let ip = canonical(addr.ip());
        {
            let ps = l.peers.lock().unwrap();
            if ps.len() >= MAX_IN || ps.iter().filter(|p| p.ip == ip).count() >= PER_IP {
                l.refused.fetch_add(1, Ordering::Relaxed);
                continue; // dropped: closes it
            }
        }
        let (c, l, relay) = (c.clone(), l.clone(), relay.clone());
        std::thread::spawn(move || {
            let id = l.next.fetch_add(1, Ordering::Relaxed);
            let _ = serve(&c, &l, relay.as_deref(), s, addr, ip, id);
            l.peers.lock().unwrap().retain(|p| p.id != id);
        });
    }
}

fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
        v4 => v4,
    }
}

fn read(s: &mut TcpStream, magic: [u8; 4]) -> Result<(String, Vec<u8>), String> {
    let mut head = [0u8; 24];
    s.read_exact(&mut head).map_err(|e| e.to_string())?;
    if head[..4] != magic {
        return Err("bad magic".into());
    }
    let end = head[4..16].iter().position(|&b| b == 0).unwrap_or(12);
    let cmd = String::from_utf8_lossy(&head[4..4 + end]).into_owned();
    let len = u32::from_le_bytes(head[16..20].try_into().unwrap()) as usize;
    if len > MAX_PAYLOAD {
        // requests are small; a big message of a kind we ignore anyway (inv, addr, tx, block) is skipped unread
        if REQUESTS.contains(&cmd.as_str()) || len > SKIP_MAX {
            return Err(format!("{cmd}: {len} bytes, too large"));
        }
        let n = std::io::copy(&mut (&mut *s).take(len as u64), &mut std::io::sink()).map_err(|e| e.to_string())?;
        if n as usize != len {
            return Err("closed".into());
        }
        return Ok((cmd, Vec::new()));
    }
    let mut p = vec![0u8; len];
    s.read_exact(&mut p).map_err(|e| e.to_string())?;
    if sha256d(&p).0[..4] != head[20..24] {
        return Err("bad checksum".into());
    }
    Ok((cmd, p))
}

fn send(w: &Arc<Mutex<TcpStream>>, magic: [u8; 4], cmd: &str, payload: &[u8]) -> Result<(), String> {
    w.lock().unwrap().write_all(&encode_message(magic, cmd, payload)).map_err(|e| e.to_string())
}

fn net_addr(out: &mut Vec<u8>, addr: Option<SocketAddr>, services: u64) {
    out.extend_from_slice(&services.to_le_bytes());
    let (ip, port) = match addr {
        Some(SocketAddr::V4(a)) => (a.ip().to_ipv6_mapped().octets(), a.port()),
        Some(SocketAddr::V6(a)) => (a.ip().octets(), a.port()),
        None => ([0u8; 16], 0),
    };
    out.extend_from_slice(&ip);
    out.extend_from_slice(&port.to_be_bytes());
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Our version for an incoming peer: we serve the chain (NODE_NETWORK); its transactions we want (relay 1) only when
/// the chain runs a relay that checks them.
fn version(c: &Chain, peer: SocketAddr, txs: bool) -> Vec<u8> {
    let p = c.params;
    let mut v = Vec::new();
    v.extend_from_slice(&p.protocol_version.to_le_bytes());
    v.extend_from_slice(&services(p).to_le_bytes());
    v.extend_from_slice(&(now() as i64).to_le_bytes());
    net_addr(&mut v, Some(peer), 0);
    net_addr(&mut v, None, services(p));
    // this node's nonce (the same as in its outgoing versions): if the "peer" is this node itself, it sees it (2026-12-04)
    v.extend_from_slice(&arcade_chain::p2p::node_nonce().to_le_bytes());
    let ua = p.user_agent().as_bytes();
    write_varint(&mut v, ua.len() as u64);
    v.extend_from_slice(ua);
    v.extend_from_slice(&(c.stored() as i32).to_le_bytes());
    v.push(txs as u8);
    v
}

struct Rd<'a> {
    b: &'a [u8],
    i: usize,
}

impl Rd<'_> {
    fn take(&mut self, n: usize) -> Option<&[u8]> {
        let x = self.b.get(self.i..self.i + n)?;
        self.i += n;
        Some(x)
    }
    fn varint(&mut self) -> Option<u64> {
        let f = *self.take(1)?.first()?;
        Some(match f {
            0xfd => u16::from_le_bytes(self.take(2)?.try_into().ok()?) as u64,
            0xfe => u32::from_le_bytes(self.take(4)?.try_into().ok()?) as u64,
            0xff => u64::from_le_bytes(self.take(8)?.try_into().ok()?),
            x => x as u64,
        })
    }
    fn hash(&mut self) -> Option<Hash256> {
        Some(Hash256(self.take(32)?.try_into().ok()?))
    }
}

/// getheaders / getblocks: (locator, stop)
fn parse_locator(p: &[u8]) -> Option<(Vec<Hash256>, Hash256)> {
    let mut r = Rd { b: p, i: 0 };
    r.take(4)?;
    let n = r.varint()?;
    if n > 101 {
        return None;
    }
    let mut v = Vec::with_capacity(n as usize);
    for _ in 0..n {
        v.push(r.hash()?);
    }
    Some((v, r.hash()?))
}

/// The height of a block id on our chain, at most `tip`.
/// A block of an MWEB chain asked for without the MWEB flag (MSG_MWEB_FLAG, 1 << 29) goes out as Litecoin Core sends
/// it then (SERIALIZE_NO_MWEB): the HogEx as a plain transaction, no extension block. A peer without MWEB (OmniLite
/// 0.18, 2026-12-03) can't read the stored form and lets the request run out. Stored as it is; unreadable stays as it is.
fn without_mweb_unless_asked(fmt: &arcade_chain::format::Format, kind: u32, raw: Vec<u8>) -> Vec<u8> {
    if !fmt.mweb || kind & arcade_chain::format::MSG_MWEB_FLAG != 0 {
        return raw;
    }
    match arcade_chain::Block::parse_with(&raw, fmt) {
        Ok(b) if !b.extra.is_empty() || b.txs.iter().any(|t| t.hogex) => b.encode_without_mweb(fmt),
        _ => raw,
    }
}

fn on_chain(c: &Chain, id: &Hash256, tip: u32) -> Option<u32> {
    c.store.height_of(id).filter(|&h| h <= tip && c.store.id_at(h) == Some(*id))
}

/// The height after the first locator entry on our chain (0 = from genesis on).
fn fork_point(c: &Chain, loc: &[Hash256], tip: u32) -> u32 {
    loc.iter().find_map(|h| on_chain(c, h, tip)).map_or(0, |h| h + 1)
}

/// The items of an inv/notfound: (kind, id); at most MAX_GETDATA, a malformed rest is dropped.
fn parse_inv(p: &[u8]) -> Vec<(u32, Hash256)> {
    let mut r = Rd { b: p, i: 0 };
    let n = r.varint().unwrap_or(0).min(MAX_GETDATA as u64);
    let mut v = Vec::new();
    for _ in 0..n {
        let (Some(k), Some(h)) = (r.take(4).map(|k| u32::from_le_bytes(k.try_into().unwrap())), r.hash()) else { break };
        v.push((k, h));
    }
    v
}

fn inv(ids: &[Hash256]) -> Vec<u8> {
    let mut p = Vec::new();
    write_varint(&mut p, ids.len() as u64);
    for id in ids {
        p.extend_from_slice(&MSG_BLOCK.to_le_bytes());
        p.extend_from_slice(&id.0);
    }
    p
}

/// The answer to getheaders: up to MAX_HEADERS headers after the fork point (or just `stop` with no locator, Core's
/// rule), each with a tx count of 0 and, on chains whose blocks carry a signature, an empty one.
fn headers_answer(c: &Chain, loc: &[Hash256], stop: &Hash256, tip: u32) -> Vec<u8> {
    let from = if loc.is_empty() { on_chain(c, stop, tip).unwrap_or(tip + 1) } else { fork_point(c, loc, tip) };
    let mut body = Vec::new();
    let mut n = 0u64;
    let mut h = from;
    while h <= tip && n < MAX_HEADERS as u64 {
        let Some((hid, hd)) = c.store.header(h) else { break };
        body.extend_from_slice(&hd.encode());
        body.push(0); // tx count
        if c.params.format.block_sig {
            body.push(0); // block signature (not in headers)
        }
        n += 1;
        if hid == *stop {
            break;
        }
        h += 1;
    }
    let mut out = Vec::new();
    write_varint(&mut out, n);
    out.extend(body);
    out
}

/// A peer's request for our chain, answered as an incoming peer's (getheaders: headers, getblocks: inv, getdata: the
/// blocks as stored or notfound, getaddr: the peers of our book): the messages to send back. The same for our outbound
/// connections, which announce NODE_NETWORK (`services`) and so must serve as well. `tip`: what is on disk in order.
pub(crate) fn answer(c: &Chain, cmd: &str, p: &[u8], tip: u32) -> Result<Vec<(&'static str, Vec<u8>)>, String> {
    let mut msgs = Vec::new();
    match cmd {
        "getheaders" => {
            let (loc, stop) = parse_locator(p).ok_or("bad getheaders")?;
            msgs.push(("headers", headers_answer(c, &loc, &stop, tip)));
        }
        "getblocks" => {
            let (loc, stop) = parse_locator(p).ok_or("bad getblocks")?;
            let mut ids = Vec::new();
            let mut h = fork_point(c, &loc, tip);
            while h <= tip && (ids.len() as u32) < MAX_INV {
                let Some(bid) = c.store.id_at(h) else { break };
                ids.push(bid);
                if bid == stop {
                    break;
                }
                h += 1;
            }
            if !ids.is_empty() {
                msgs.push(("inv", inv(&ids)));
            }
        }
        "getdata" => {
            let mut r = Rd { b: p, i: 0 };
            let n = r.varint().ok_or("bad getdata")?;
            if n as usize > MAX_GETDATA {
                return Err(format!("getdata of {n} items"));
            }
            let mut missing = Vec::new();
            for _ in 0..n {
                let kind = u32::from_le_bytes(r.take(4).ok_or("bad getdata")?.try_into().unwrap());
                let h = r.hash().ok_or("bad getdata")?;
                // blocks only (MSG_BLOCK; the witness flag bit ignored), and only those of our chain on disk
                let raw = (kind & 0xffff == MSG_BLOCK).then(|| on_chain(c, &h, tip)).flatten().and_then(|height| c.store.block(height));
                match raw.map(|r| without_mweb_unless_asked(&c.params.format, kind, r)) {
                    Some(raw) => msgs.push(("block", raw)),
                    None => missing.push((kind, h)),
                }
            }
            if !missing.is_empty() {
                let mut out = Vec::new();
                write_varint(&mut out, missing.len() as u64);
                for (k, h) in missing {
                    out.extend_from_slice(&k.to_le_bytes());
                    out.extend_from_slice(&h.0);
                }
                msgs.push(("notfound", out));
            }
        }
        "getaddr" => {
            let ps: Vec<SocketAddr> = c.book().addrs().iter().filter_map(|a| a.parse().ok()).collect();
            let mut out = Vec::new();
            write_varint(&mut out, ps.len() as u64);
            for a in ps {
                out.extend_from_slice(&(now() as u32).to_le_bytes());
                net_addr(&mut out, Some(a), NODE_NETWORK);
            }
            msgs.push(("addr", out));
        }
        _ => {}
    }
    Ok(msgs)
}

fn serve(c: &Chain, l: &Listen, relay: Option<&Relay>, mut s: TcpStream, addr: SocketAddr, ip: IpAddr, id: u64) -> Result<(), String> {
    let magic = c.params.magic;
    s.set_read_timeout(Some(HANDSHAKE)).ok();
    s.set_write_timeout(Some(WRITE)).ok();
    s.set_nodelay(true).ok();
    // the peer speaks first: its version
    let (cmd, p) = read(&mut s, magic)?;
    if cmd != "version" {
        return Err("no version".into());
    }
    let pv = parse_version(&p).map_err(|e| e.to_string())?;
    // what it tells of its height counts for the network's height; not from this node itself (2026-12-04)
    if !pv.is_self() {
        c.note_peer_height(pv.start_height);
    }
    let w = Arc::new(Mutex::new(s.try_clone().map_err(|e| e.to_string())?));
    send(&w, magic, "version", &version(c, addr, relay.is_some()))?;
    send(&w, magic, "verack", &[])?;
    s.set_read_timeout(Some(IDLE)).ok();
    l.peers.lock().unwrap().push(In { id, ip, w: w.clone() });
    let n = l.taken.fetch_add(1, Ordering::Relaxed) + 1;
    if n <= 20 || n % 100 == 0 {
        log(&c.name, &format!("incoming peer {addr} ({}, height {}); {} connected, {} so far, {} turned away, {} blocks served",
            pv.user_agent.chars().filter(|ch| !ch.is_control()).take(40).collect::<String>(), pv.start_height,
            l.peers.lock().unwrap().len(), n, l.refused.load(Ordering::Relaxed), l.served.load(Ordering::Relaxed)));
    }
    // the transactions we asked this peer for (a `tx` not asked for is ignored)
    let mut asked: HashSet<Hash256> = HashSet::new();
    loop {
        if stopping(c) {
            return Ok(());
        }
        let (cmd, p) = read(&mut s, magic)?;
        let tip = c.stored();
        match cmd.as_str() {
            "ping" => send(&w, magic, "pong", &p)?,
            "getheaders" | "getblocks" | "getdata" | "getaddr" => {
                for (cmd, out) in answer(c, &cmd, &p, tip)? {
                    send(&w, magic, cmd, &out)?;
                    if cmd == "block" {
                        l.served.fetch_add(1, Ordering::Relaxed);
                    }
                }
            }
            "inv" => {
                let mut want = Vec::new();
                for (kind, h) in parse_inv(&p) {
                    if kind & 0xffff == MSG_BLOCK {
                        c.hint_block();
                    } else if kind & 0xffff == MSG_TX && asked.len() + want.len() < MAX_ASKED && !asked.contains(&h) && relay.is_some_and(|r| r.wants_tx(&h)) {
                        want.push(h);
                    }
                }
                if !want.is_empty() {
                    let mut out = Vec::new();
                    write_varint(&mut out, want.len() as u64);
                    for h in &want {
                        out.extend_from_slice(&MSG_TX.to_le_bytes());
                        out.extend_from_slice(&h.0);
                    }
                    send(&w, magic, "getdata", &out)?;
                    asked.extend(want);
                }
            }
            "tx" => {
                if let (Some(r), false) = (relay, p.is_empty()) {
                    // only one we asked for (its id is computed from the bytes, not taken from the peer)
                    if let Ok(tx) = arcade_chain::Tx::parse_with(&p, &c.params.format) {
                        if asked.remove(&tx.txid) {
                            match r.take_tx(&p) {
                                Ok(_) => l.txs_in.fetch_add(1, Ordering::Relaxed),
                                Err(_) => l.txs_refused.fetch_add(1, Ordering::Relaxed),
                            };
                        }
                    }
                }
            }
            "notfound" => {
                for (_, h) in parse_inv(&p) {
                    asked.remove(&h);
                }
            }
            // a peer telling us of a new block: our own outbound peers are asked sooner; nothing of it is taken
            "headers" | "block" => c.hint_block(),
            // transactions, mempool requests and the rest: ignored
            _ => {}
        }
    }
}

/// When the stored tip moves on, the incoming peers hear of the new blocks (at most the last 10; a peer further behind
/// asks with getheaders/getblocks anyway). A peer that cannot take it is dropped. On stop every connection is closed.
fn announcer(c: Arc<Chain>, l: Arc<Listen>) {
    let mut last = c.stored();
    let mut said = std::time::Instant::now();
    while !stopping(&c) {
        std::thread::sleep(Duration::from_millis(500));
        let tip = c.stored();
        // a synced tip only (no announcements while catching up)
        if tip != last && tip + 6 >= c.htip() {
            let from = if tip > last { (last + 1).max(tip.saturating_sub(9)) } else { tip };
            let ids: Vec<Hash256> = (from..=tip).filter_map(|h| c.store.id_at(h)).collect();
            let ws: Vec<(u64, Arc<Mutex<TcpStream>>)> = l.peers.lock().unwrap().iter().map(|p| (p.id, p.w.clone())).collect();
            let msg = inv(&ids);
            let mut bad = Vec::new();
            for (id, w) in ws {
                if send(&w, c.params.magic, "inv", &msg).is_err() {
                    bad.push(id);
                    let _ = w.lock().unwrap().shutdown(Shutdown::Both);
                }
            }
            l.peers.lock().unwrap().retain(|p| !bad.contains(&p.id));
        }
        last = tip;
        if said.elapsed() > Duration::from_secs(3600) {
            said = std::time::Instant::now();
            let by_ip: HashMap<IpAddr, usize> = l.peers.lock().unwrap().iter().fold(HashMap::new(), |mut m, p| {
                *m.entry(p.ip).or_default() += 1;
                m
            });
            log(&c.name, &format!("incoming: {} peers from {} addresses, {} blocks served, {} turned away, {} txs taken, {} txs refused",
                by_ip.values().sum::<usize>(), by_ip.len(), l.served.load(Ordering::Relaxed), l.refused.load(Ordering::Relaxed),
                l.txs_in.load(Ordering::Relaxed), l.txs_refused.load(Ordering::Relaxed)));
        }
    }
    // the chain stops: every incoming connection is closed now, so their threads end at once
    for p in l.peers.lock().unwrap().iter() {
        let _ = p.w.lock().unwrap().shutdown(Shutdown::Both);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// tLTC 2,215,584 (first MWEB block): without the MWEB flag 1,209 bytes, with it the stored 3,315; a chain
    /// without MWEB and a block without MWEB data as stored.
    #[test]
    fn mweb_only_when_asked() {
        use arcade_chain::format::{Format, MSG_MWEB_FLAG, MSG_WITNESS_FLAG};
        let h = include_str!("../../vendor/arcade-chain/testdata/ltctest-2215584.hex").trim();
        let raw: Vec<u8> = (0..h.len()).step_by(2).map(|i| u8::from_str_radix(&h[i..i + 2], 16).unwrap()).collect();
        let ltc = Format::LITECOIN;
        let plain = without_mweb_unless_asked(&ltc, MSG_BLOCK | MSG_WITNESS_FLAG, raw.clone());
        assert_eq!(plain.len(), 1209);
        assert_eq!(without_mweb_unless_asked(&ltc, MSG_BLOCK, raw.clone()), plain);
        assert_eq!(without_mweb_unless_asked(&ltc, MSG_BLOCK | MSG_WITNESS_FLAG | MSG_MWEB_FLAG, raw.clone()), raw);
        assert_eq!(without_mweb_unless_asked(&Format::BITCOIN, MSG_BLOCK | MSG_WITNESS_FLAG, raw.clone()), raw);
        assert_eq!(without_mweb_unless_asked(&ltc, MSG_BLOCK, plain.clone()), plain, "a block without MWEB data stays");
        assert_eq!(without_mweb_unless_asked(&ltc, MSG_BLOCK, vec![1, 2, 3]), vec![1, 2, 3], "unreadable stays");
    }

    #[test]
    fn locator_parses_and_refuses_too_long() {
        let mut p = 70015u32.to_le_bytes().to_vec();
        p.push(2);
        p.extend([1u8; 32]);
        p.extend([2u8; 32]);
        p.extend([0u8; 32]);
        let (loc, stop) = parse_locator(&p).unwrap();
        assert_eq!(loc, vec![Hash256([1; 32]), Hash256([2; 32])]);
        assert_eq!(stop, Hash256::ZERO);
        let mut long = 70015u32.to_le_bytes().to_vec();
        long.push(102);
        assert!(parse_locator(&long).is_none());
    }


    #[test]
    fn a_peer_shakes_hands_gets_headers_and_the_listener_ends_with_the_chain() {
        use crate::config::ChainConf;
        use crate::module::Progress;
        use crate::ram::Pool;
        use crate::slot::InitSlot;
        let d = std::env::temp_dir().join(format!("chaind-listen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let p = &arcade_chain::params::LITECOIN_TEST;
        let progress = Arc::new(Progress::default());
        let chain = Chain::open("t", p, &d, &ChainConf::default(), Arc::new(Pool::new(16 << 20)), Arc::new(InitSlot::new()), progress.clone()).unwrap();
        let port = 40000 + (std::process::id() % 20000) as u16;
        let hs = start(chain.clone(), None, &format!("127.0.0.1:{port}")).unwrap();
        let mut peer = arcade_chain::p2p::Peer::connect_with(p, &format!("127.0.0.1:{port}"), Duration::from_secs(5), false).unwrap();
        assert_eq!(peer.version.services & NODE_NETWORK, NODE_NETWORK);
        // the listener speaks with this node's nonce: a connection to it from the same process is "this node itself"
        assert!(peer.version.is_self());
        // from genesis on: nothing above it on disk, an empty headers answer (not a hang)
        peer.send_getheaders(&[p.genesis_hash()]).unwrap();
        assert!(peer.recv_headers().unwrap().is_empty());
        // a block that is not ours: notfound, the connection stays
        let mut gd = vec![1u8];
        gd.extend(MSG_BLOCK.to_le_bytes());
        gd.extend([7u8; 32]);
        peer.send("getdata", &gd).unwrap();
        peer.send_getheaders(&[p.genesis_hash()]).unwrap();
        assert!(peer.recv_headers().unwrap().is_empty());
        // the chain stops: the listener and the announcer end, the connection is closed
        progress.stop.store(true, Ordering::SeqCst);
        let t0 = std::time::Instant::now();
        for h in hs {
            h.join().unwrap();
        }
        assert!(t0.elapsed() < Duration::from_secs(3));
        assert!(peer.recv_headers().is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
    #[test]
    fn inv_items_parse_and_stay_bounded() {
        let mut p = vec![2u8];
        p.extend(MSG_TX.to_le_bytes());
        p.extend([3u8; 32]);
        p.extend(MSG_BLOCK.to_le_bytes());
        p.extend([4u8; 32]);
        assert_eq!(parse_inv(&p), vec![(MSG_TX, Hash256([3; 32])), (MSG_BLOCK, Hash256([4; 32]))]);
        // claims 3, carries 1 and a half: the whole one only
        let mut short = vec![3u8];
        short.extend(MSG_TX.to_le_bytes());
        short.extend([5u8; 32]);
        short.extend([0u8; 10]);
        assert_eq!(parse_inv(&short), vec![(MSG_TX, Hash256([5; 32]))]);
        assert!(parse_inv(&[]).is_empty());
    }

    #[test]
    fn version_says_relay_only_with_a_relay() {
        use crate::config::ChainConf;
        use crate::module::Progress;
        use crate::ram::Pool;
        use crate::slot::InitSlot;
        let d = std::env::temp_dir().join(format!("chaind-listen-v-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        let p = &arcade_chain::params::LITECOIN_TEST;
        let chain = Chain::open("t", p, &d, &ChainConf::default(), Arc::new(Pool::new(16 << 20)), Arc::new(InitSlot::new()), Arc::new(Progress::default())).unwrap();
        let a: SocketAddr = "192.0.2.1:19335".parse().unwrap();
        assert_eq!(*version(&chain, a, false).last().unwrap(), 0);
        assert_eq!(*version(&chain, a, true).last().unwrap(), 1);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn mapped_v4_counts_as_v4() {
        let a: IpAddr = "::ffff:192.0.2.1".parse().unwrap();
        assert_eq!(canonical(a), "192.0.2.1".parse::<IpAddr>().unwrap());
    }
}
