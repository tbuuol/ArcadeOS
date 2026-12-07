//! Staying in the conversation of the coin's network, the same for every chain: a couple of lasting peer connections
//! that hear about new transactions and blocks (inv), fetch the transactions into the mempool (checked there), answer
//! requests for what is in it, and carry ours out. A block announcement only nudges the header thread.
//!
//! Taken over from chaind 0.1 (src/relay.rs). New: a stop closes the connections at once (they are shut down), so a
//! chain that is removed does not wait for a peer's silence.

use crate::log::log;
use crate::mempool::{CoinSource, Mempool};
use crate::module::Stage;
use crate::sync::Chain;
use arcade_chain::p2p::{encode_message, parse_addr, parse_version, read_message, version_payload_with, MSG_BLOCK, MSG_TX};
use arcade_chain::Hash256;
use std::io::Write;
use std::collections::HashMap;
use std::net::{Ipv4Addr, Shutdown, TcpStream, ToSocketAddrs};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

type Writer = Arc<Mutex<TcpStream>>;

/// Blocks the index may be behind the headers and the mempool still takes transactions (checked against a set that
/// is that old at most).
const MAX_LAG: u32 = 6;

pub struct Relay {
    chain: Arc<Chain>,
    pub mempool: Arc<Mutex<Mempool>>,
    coins: Arc<dyn CoinSource>,
    writers: Mutex<Vec<Writer>>,
    /// connections closed to make room for the block download (blocks_starved): their session ends without blame
    yielded: Mutex<Vec<Writer>>,
    /// Our own address for others (2026-12-01, user: "Lass chaind seine eigene Adresse mitteilen"): the port we listen
    /// on (None: no listen=, nothing is announced) and, per public IPv4 address, how many peers saw us there (their
    /// version message names the address our connection came from, as Core's own discovery uses it).
    advertise: Mutex<Option<u16>>,
    seen_as: Mutex<HashMap<Ipv4Addr, u32>>,
    /// the address last announced (for the log: said once per change)
    said: Mutex<Option<(Ipv4Addr, u16)>>,
}

/// Peers that must have seen us at the same address before we announce it (one alone could be wrong or lie).
const SEEN_MIN: u32 = 2;

/// The address the peer saw our connection come from: addr_recv of its version (version 4, services 8, time 8, then
/// services 8, an IPv6 or IPv4-mapped address 16, port 2). Only a public IPv4 address counts: the Fritzbox forwards the
/// listen ports on IPv4; a private, local or IPv6 one is never announced.
fn seen_ipv4(version: &[u8]) -> Option<Ipv4Addr> {
    let b: [u8; 16] = version.get(28..44)?.try_into().ok()?;
    let v4 = std::net::Ipv6Addr::from(b).to_ipv4_mapped()?;
    let public = !(v4.is_private() || v4.is_loopback() || v4.is_link_local() || v4.is_unspecified() || v4.is_broadcast()
        || v4.is_documentation() || v4.octets()[0] == 100 && (64..128).contains(&v4.octets()[1]) || v4.octets()[0] >= 224);
    public.then_some(v4)
}

/// An `addr` message with one entry: now, the services we offer to incoming peers, the address and port.
fn addr_payload(ip: Ipv4Addr, port: u16, services: u64) -> Vec<u8> {
    let mut p = vec![1u8];
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) as u32;
    p.extend_from_slice(&now.to_le_bytes());
    p.extend_from_slice(&services.to_le_bytes());
    p.extend_from_slice(&ip.to_ipv6_mapped().octets());
    p.extend_from_slice(&port.to_be_bytes());
    p
}

fn send(w: &Writer, magic: [u8; 4], cmd: &str, payload: &[u8]) -> bool {
    w.lock().unwrap().write_all(&encode_message(magic, cmd, payload)).is_ok()
}

fn inv_payload(kind: u32, ids: &[Hash256]) -> Vec<u8> {
    let mut p = Vec::new();
    arcade_chain::encode::write_varint(&mut p, ids.len() as u64);
    for id in ids {
        p.extend_from_slice(&kind.to_le_bytes());
        p.extend_from_slice(&id.0);
    }
    p
}

fn parse_inv(b: &[u8]) -> Vec<(u32, Hash256)> {
    let (n, mut i) = match b.first() {
        Some(&x) if x < 0xfd => (x as usize, 1),
        Some(&0xfd) if b.len() >= 3 => (u16::from_le_bytes([b[1], b[2]]) as usize, 3),
        _ => return vec![],
    };
    let mut v = Vec::with_capacity(n.min(50_000));
    for _ in 0..n {
        let Some(e) = b.get(i..i + 36) else { break };
        v.push((u32::from_le_bytes(e[..4].try_into().unwrap()), Hash256(e[4..].try_into().unwrap())));
        i += 36;
    }
    v
}
/// NODE_BLOOM: the peer serves bloom filters, and with them the `mempool` request (BIP111).
const NODE_BLOOM: u64 = 1 << 2;

/// May we ask this peer for its mempool? Only if it offers bloom filters: Core disconnects a peer that asks without.
fn may_ask_mempool(services: u64) -> bool {
    services & NODE_BLOOM != 0
}


impl Relay {
    pub fn new(chain: Arc<Chain>, mempool: Arc<Mutex<Mempool>>, coins: Arc<dyn CoinSource>) -> Arc<Relay> {
        Arc::new(Relay { chain, mempool, coins, writers: Mutex::new(Vec::new()), yielded: Mutex::new(Vec::new()), advertise: Mutex::new(None),
            seen_as: Mutex::new(HashMap::new()), said: Mutex::new(None) })
    }

    /// The chain listens on `port` (listen=): from now on our address goes to every relay peer after the handshake.
    pub fn advertise_port(&self, port: u16) {
        *self.advertise.lock().unwrap() = Some(port);
    }

    /// Note where a peer saw us; Some(address) once at least SEEN_MIN peers saw us at the most seen one.
    fn our_address(&self, version: &[u8]) -> Option<(Ipv4Addr, u16)> {
        let port = (*self.advertise.lock().unwrap())?;
        let mut seen = self.seen_as.lock().unwrap();
        if let Some(ip) = seen_ipv4(version) {
            let n = seen.entry(ip).or_insert(0);
            *n = n.saturating_add(1);
            if seen.len() > 16 {
                // a new address (the provider changed it): the old ones fade
                let low = seen.values().copied().min().unwrap_or(0);
                seen.retain(|_, n| *n > low);
            }
        }
        let (ip, n) = seen.iter().max_by_key(|(_, n)| **n).map(|(ip, n)| (*ip, *n))?;
        (n >= SEEN_MIN).then_some((ip, port))
    }

    /// Whether unconfirmed transactions can be checked now: the chain is Live and its index (the coins) at most a few
    /// blocks behind the headers.
    pub fn ready(&self) -> Result<(), String> {
        if self.chain.stage() == Stage::Init {
            return Err("the chain is still in its first sync (stage init)".into());
        }
        let (at, htip) = (self.coins.height(), self.chain.htip());
        if at + MAX_LAG < htip {
            return Err(format!("the index is at block {at}, the headers at {htip}: still catching up"));
        }
        Ok(())
    }

    /// A transaction from us (RPC): checked, taken, announced to the relay peers AND sent as `tx` to up to
    /// SEND_TX_PEERS more from the peer book, each over a connection of its own (as send_block does). Without the direct
    /// sends a transaction stayed here whenever no relay connection was up (Litecoin testnet 2026-12-01: full nodes evict
    /// newcomers within seconds, "announced to 0 peers", never mined). One already waiting here goes out again (a second
    /// try after the first reached nobody). Ok(txid) or why not.
    pub fn submit(&self, raw: &[u8]) -> Result<Hash256, String> {
        self.ready()?;
        let params = self.chain.params;
        let id = match self.mempool.lock().unwrap().accept(params, raw, &*self.coins) {
            Ok(id) => id,
            Err(e) if e == "txn-already-in-mempool" => arcade_chain::Tx::parse_with(raw, &params.format).map_err(|_| "TX decode failed".to_string())?.txid,
            Err(e) => return Err(e),
        };
        let ws: Vec<Writer> = self.writers.lock().unwrap().clone();
        for w in &ws {
            send(w, params.magic, "inv", &inv_payload(MSG_TX, &[id]));
        }
        let direct = self.push_tx(raw, id);
        log(&self.chain.name, &format!("tx {} taken, announced to {} relay peers, sent directly to {direct}", id.to_hex(), ws.len()));
        Ok(id)
    }

    /// For an incoming peer (listen.rs): do we want this announced transaction? Only while transactions can be checked
    /// (ready) and only one not waiting here already.
    pub fn wants_tx(&self, id: &Hash256) -> bool {
        self.ready().is_ok() && !self.mempool.lock().unwrap().txs.contains_key(id)
    }

    /// A transaction an incoming peer sent on our getdata: the same check as one from a relay peer (coins there and
    /// unspent, signatures, fee, size), nothing else. Ok(txid) or why not.
    pub fn take_tx(&self, raw: &[u8]) -> Result<Hash256, String> {
        self.ready()?;
        self.mempool.lock().unwrap().accept(self.chain.params, raw, &*self.coins)
    }

    /// The transaction as `tx` to up to SEND_TX_PEERS peers of the book, each over a short connection of its own (Core
    /// takes an unasked `tx`); the number of peers it went to.
    fn push_tx(&self, raw: &[u8], id: Hash256) -> usize {
        const SEND_TX_PEERS: usize = 8;
        let mut n = 0;
        for i in 0..SEND_TX_PEERS {
            let Some(mut lease) = self.chain.book().take(3000 + i) else { break };
            let (raw, name, book, chain) = (raw.to_vec(), self.chain.name.clone(), self.chain.book().clone(), self.chain.clone());
            n += 1;
            std::thread::spawn(move || match chain.connect_peer(lease.addr(), Duration::from_secs(8), false) {
                // this node itself (its own address, 2026-12-04): nothing to send, the address is forgotten
                Ok(p) if p.version.is_self() => book.forget(lease.addr()),
                Ok(mut p) => {
                    lease.connected();
                    let _ = p.send("tx", &raw);
                    // give it the time to take it (and ask back) before the connection goes
                    std::thread::sleep(Duration::from_secs(3));
                }
                Err(e) => {
                    lease.failed();
                    log(&name, &format!("tx {}: sending to {}: {e}", id.to_hex(), lease.addr()));
                }
            });
        }
        n
    }

    /// A block made here (a staker's), out to the network: checked first (it parses and matches its header: id, merkle
    /// root, shape), then sent as `block` to the relay's peers and, each over a connection of its own, to up to
    /// SEND_BLOCK_PEERS more from the peer book (as chaind-old's send_block). Ok(peers it went to).
    pub fn send_block(&self, raw: &[u8]) -> Result<usize, String> {
        const SEND_BLOCK_PEERS: usize = 8;
        let params = self.chain.params;
        let header = arcade_chain::Header::parse(raw.get(..80).ok_or("too short for a block")?.try_into().unwrap());
        let id = params.block_id(&header);
        crate::sync::check_raw(params, id, raw)?;
        let ws: Vec<Writer> = self.writers.lock().unwrap().clone();
        let mut n = ws.iter().filter(|w| send(w, params.magic, "block", raw)).count();
        for i in 0..SEND_BLOCK_PEERS {
            let Some(mut lease) = self.chain.book().take(2000 + i) else { break };
            let (raw, name, book, chain) = (raw.to_vec(), self.chain.name.clone(), self.chain.book().clone(), self.chain.clone());
            n += 1;
            std::thread::spawn(move || match chain.connect_peer(lease.addr(), Duration::from_secs(8), false) {
                // this node itself (its own address, 2026-12-04): nothing to send, the address is forgotten
                Ok(p) if p.version.is_self() => book.forget(lease.addr()),
                Ok(mut p) => {
                    lease.connected();
                    let _ = p.send("block", &raw);
                    // give it the time to ask back (getdata, headers) before the connection goes
                    std::thread::sleep(Duration::from_secs(3));
                }
                Err(e) => {
                    lease.failed();
                    log(&name, &format!("block {}: sending to {}: {e}", id.to_hex(), lease.addr()));
                }
            });
        }
        log(&self.chain.name, &format!("block {} sent to {n} peers", id.to_hex()));
        Ok(n)
    }

    /// The chain stops: every connection is closed now, so the threads end at once.
    pub fn shutdown(&self) {
        for w in self.writers.lock().unwrap().iter() {
            let _ = w.lock().unwrap().shutdown(Shutdown::Both);
        }
    }

    pub fn peers_connected(&self) -> usize {
        self.writers.lock().unwrap().len()
    }

    pub fn spawn(self: &Arc<Self>, n: usize) -> Vec<JoinHandle<()>> {
        (0..n)
            .map(|no| {
                let r = self.clone();
                std::thread::Builder::new().name(format!("{}-relay{no}", self.chain.name)).spawn(move || r.thread(no)).expect("thread")
            })
            .chain(std::iter::once({
                let r = self.clone();
                std::thread::Builder::new().name(format!("{}-relayyield", self.chain.name)).spawn(move || r.yield_thread()).expect("thread")
            }))
            .collect()
    }

    /// The block download comes first: while blocks are missing and a downloader finds no free peer, one relay
    /// connection after another is closed (one every 5 s), and none is opened again meanwhile (thread()). Unconfirmed
    /// transactions only count once the blocks are there anyway (ready()).
    fn yield_thread(&self) {
        while !self.stopping() {
            self.pause(Duration::from_secs(5));
            if !self.chain.blocks_starved() {
                continue;
            }
            // chosen and marked under the writers lock: a session that ends meanwhile either is not chosen or finds its mark
            let w = {
                let ws = self.writers.lock().unwrap();
                let mut y = self.yielded.lock().unwrap();
                let w = ws.iter().find(|w| !y.iter().any(|x| Arc::ptr_eq(x, w))).cloned();
                if let Some(w) = &w {
                    y.push(w.clone());
                }
                w
            };
            if let Some(w) = w {
                let _ = w.lock().unwrap().shutdown(Shutdown::Both);
                log(&self.chain.name, "relay: connection given up for the block download (no free peer for blocks)");
            }
        }
    }

    fn stopping(&self) -> bool {
        self.chain.progress.stop.load(Ordering::Relaxed)
    }

    fn thread(&self, no: usize) {
        // a different start than the downloaders (they begin at 0..n): the relay connections go to other peers first
        let mut start = 1000 + no;
        while !self.stopping() {
            // the relay is for unconfirmed transactions, which count only from stage Live on: in Init it holds no
            // connection at all (the header thread follows the blocks)
            if self.chain.stage() == Stage::Init {
                self.pause(Duration::from_secs(5));
                continue;
            }
            // the block download first: no new relay connection while it finds no free peer (yield_thread)
            if self.chain.blocks_starved() {
                self.pause(Duration::from_secs(5));
                continue;
            }
            // only a peer with room (per_peer) that is not resting
            let Some(mut lease) = self.chain.book().take(start) else {
                self.pause(Duration::from_secs(10));
                continue;
            };
            start += 1;
            let addr = lease.addr().to_string();
            if let Err(e) = self.session(&addr, &lease) {
                lease.failed();
                if !self.stopping() {
                    log(&self.chain.name, &format!("relay {addr}: {e}"));
                }
            }
            drop(lease);
            self.pause(Duration::from_secs(10));
        }
    }

    fn pause(&self, d: Duration) {
        let end = std::time::Instant::now() + d;
        while std::time::Instant::now() < end && !self.stopping() {
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    fn session(&self, addr: &str, lease: &crate::peers::Lease) -> Result<(), String> {
        let params = self.chain.params;
        let magic = params.magic;
        let sa = addr.to_socket_addrs().map_err(|e| e.to_string())?.next().ok_or("no address")?;
        let mut s = TcpStream::connect_timeout(&sa, Duration::from_secs(5)).map_err(|e| e.to_string())?;
        s.set_read_timeout(Some(Duration::from_secs(600))).ok();
        // as a node that serves its chain (the listener's services; the requests are answered below, listen::answer)
        let v = version_payload_with(params, Some(sa), self.chain.stored() as i32, true, crate::listen::services(params));
        s.write_all(&encode_message(magic, "version", &v)).map_err(|e| e.to_string())?;
        let (mut got_v, mut got_ack, mut services) = (false, false, 0u64);
        let mut us = None;
        while !got_v || !got_ack {
            let m = read_message(&mut s, magic).map_err(|e| e.to_string())?;
            match m.command.as_str() {
                "version" => {
                    let pv = parse_version(&m.payload).map_err(|e| e.to_string())?;
                    if pv.is_self() {
                        // this node itself, reached through its own public address (2026-12-04): never again
                        self.chain.book().forget(addr);
                        let _ = s.shutdown(Shutdown::Both);
                        return Err("this node itself (its own address): forgotten".into());
                    }
                    services = pv.services;
                    self.chain.note_peer_height(pv.start_height);
                    us = self.our_address(&m.payload);
                    got_v = true;
                    s.write_all(&encode_message(magic, "verack", &[])).map_err(|e| e.to_string())?;
                }
                "verack" => got_ack = true,
                _ => {}
            }
        }
        lease.connected();
        let w: Writer = Arc::new(Mutex::new(s.try_clone().map_err(|e| e.to_string())?));
        self.writers.lock().unwrap().push(w.clone());
        if self.stopping() {
            let _ = s.shutdown(Shutdown::Both);
        }
        // our own address, so that nodes can connect to us (only with listen=, and once peers agree on it)
        if let Some((ip, port)) = us {
            // our own address never becomes a peer (2026-12-04): peers pass it on, and it would come back by addr
            self.chain.book().forget(&format!("{ip}:{port}"));
            send(&w, magic, "addr", &addr_payload(ip, port, crate::listen::services(params)));
            let mut said = self.said.lock().unwrap();
            if *said != Some((ip, port)) {
                *said = Some((ip, port));
                log(&self.chain.name, &format!("own address {ip}:{port} (seen so by the peers) goes to every relay peer from now on"));
            }
        }
        // more peers: ask which nodes it knows (answered on Core's schedule; collected below as addr comes). (Until
        // 2026-11-30 this stood inside the `if` above by mistake and was never sent.)
        if self.chain.book().want_discovery() {
            send(&w, magic, "getaddr", &[]);
        }
        // what is in its mempool, once, to start with the same unconfirmed transactions: ONLY from a peer that offers
        // bloom filters (NODE_BLOOM). Core disconnects at once anyone who asks without (measured 2026-11-30: 3 of 3 times
        // in 0.1 s); new transactions still come as inv.
        if self.ready().is_ok() && may_ask_mempool(services) {
            send(&w, magic, "mempool", &[]);
        }
        let r = (|| -> Result<(), String> {
            loop {
                if self.stopping() {
                    return Ok(());
                }
                let m = read_message(&mut s, magic).map_err(|e| e.to_string())?;
                match m.command.as_str() {
                    "ping" => {
                        send(&w, magic, "pong", &m.payload);
                    }
                    "inv" => {
                        let mut want = Vec::new();
                        for (kind, id) in parse_inv(&m.payload) {
                            if kind == MSG_TX && !self.mempool.lock().unwrap().txs.contains_key(&id) {
                                want.push(id);
                            } else if kind == MSG_BLOCK {
                                self.chain.hint_block();
                            }
                        }
                        if !want.is_empty() && self.ready().is_ok() {
                            send(&w, magic, "getdata", &inv_payload(MSG_TX, &want));
                        }
                    }
                    "tx" => {
                        if self.ready().is_ok() {
                            let _ = self.mempool.lock().unwrap().accept(params, &m.payload, &*self.coins);
                        }
                    }
                    "getdata" => {
                        // transactions from our mempool; everything else (blocks) as an incoming peer's getdata
                        let mut rest = Vec::new();
                        for (kind, id) in parse_inv(&m.payload) {
                            if kind == MSG_TX {
                                let raw = self.mempool.lock().unwrap().txs.get(&id).map(|t| t.tx.raw.clone());
                                if let Some(raw) = raw {
                                    send(&w, magic, "tx", &raw);
                                }
                            } else {
                                rest.push((kind, id));
                            }
                        }
                        if !rest.is_empty() {
                            let mut p = Vec::new();
                            arcade_chain::encode::write_varint(&mut p, rest.len() as u64);
                            for (k, h) in rest {
                                p.extend_from_slice(&k.to_le_bytes());
                                p.extend_from_slice(&h.0);
                            }
                            for (cmd, out) in crate::listen::answer(&self.chain, "getdata", &p, self.chain.stored())? {
                                send(&w, magic, cmd, &out);
                            }
                        }
                    }
                    "getheaders" | "getblocks" | "getaddr" => {
                        for (cmd, out) in crate::listen::answer(&self.chain, &m.command, &m.payload, self.chain.stored())? {
                            send(&w, magic, cmd, &out);
                        }
                    }
                    "headers" | "block" => self.chain.hint_block(),
                    "addr" => {
                        let added = self.chain.book().add(crate::peers::usable(&parse_addr(&m.payload), params.p2p_port));
                        if added > 0 {
                            log(&self.chain.name, &format!("peers: {added} new from {addr} ({} known)", self.chain.book().stats().known));
                        }
                    }
                    _ => {}
                }
            }
        })();
        self.writers.lock().unwrap().retain(|x| !Arc::ptr_eq(x, &w));
        // closed by yield_thread: the peer did nothing wrong (no pause for it, the downloader takes the place)
        let mut y = self.yielded.lock().unwrap();
        if let Some(i) = y.iter().position(|x| Arc::ptr_eq(x, &w)) {
            y.remove(i);
            return Ok(());
        }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mempool_only_from_peers_with_bloom_filters() {
        // services of the Litecoin testnet peers seen 2026-11-30: NETWORK, WITNESS, NETWORK_LIMITED, MWEB, no BLOOM
        assert!(!may_ask_mempool(0x1800449));
        assert!(may_ask_mempool(0x1800449 | NODE_BLOOM));
        assert!(!may_ask_mempool(0));
    }

    #[test]
    fn our_address_needs_two_peers_and_a_public_ipv4() {
        let ver = |ip: [u8; 4]| {
            let mut v = vec![0u8; 28];
            v.extend(Ipv4Addr::from(ip).to_ipv6_mapped().octets());
            v.extend(19335u16.to_be_bytes());
            v
        };
        assert_eq!(seen_ipv4(&ver([203, 0, 114, 9])), Some(Ipv4Addr::new(203, 0, 114, 9)));
        assert_eq!(seen_ipv4(&ver([192, 168, 178, 24])), None);
        assert_eq!(seen_ipv4(&ver([100, 64, 1, 1])), None); // carrier-grade NAT
        assert_eq!(seen_ipv4(&[0u8; 30]), None);
        let p = addr_payload(Ipv4Addr::new(203, 0, 114, 9), 19335, 9);
        assert_eq!(p.len(), 1 + 4 + 8 + 16 + 2);
        assert_eq!(&p[5..13], &9u64.to_le_bytes());
        assert_eq!(&p[29..31], &19335u16.to_be_bytes());
    }

    #[test]
    fn inv_round_trip() {
        let ids = [Hash256([1; 32]), Hash256([2; 32])];
        let p = inv_payload(MSG_TX, &ids);
        assert_eq!(parse_inv(&p), vec![(MSG_TX, ids[0]), (MSG_TX, ids[1])]);
        assert!(parse_inv(&[]).is_empty());
        assert_eq!(parse_inv(&[5, 1, 2]).len(), 0); // claims 5, has nothing whole
    }
}
