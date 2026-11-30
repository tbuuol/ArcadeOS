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
use arcade_chain::p2p::{encode_message, parse_addr, parse_version, read_message, version_payload, MSG_BLOCK, MSG_TX};
use arcade_chain::Hash256;
use std::io::Write;
use std::net::{Shutdown, TcpStream, ToSocketAddrs};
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
        Arc::new(Relay { chain, mempool, coins, writers: Mutex::new(Vec::new()) })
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

    /// A transaction from us (RPC): checked, taken, announced to the relay peers. Ok(txid) or why not.
    pub fn submit(&self, raw: &[u8]) -> Result<Hash256, String> {
        self.ready()?;
        let id = self.mempool.lock().unwrap().accept(self.chain.params, raw, &*self.coins)?;
        let ws: Vec<Writer> = self.writers.lock().unwrap().clone();
        for w in ws {
            send(&w, self.chain.params.magic, "inv", &inv_payload(MSG_TX, &[id]));
        }
        log(&self.chain.name, &format!("tx {} taken and announced to {} peers", id.to_hex(), self.writers.lock().unwrap().len()));
        Ok(id)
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
            let (raw, name) = (raw.to_vec(), self.chain.name.clone());
            n += 1;
            std::thread::spawn(move || match arcade_chain::p2p::Peer::connect_with(params, lease.addr(), Duration::from_secs(8), false) {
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
            .collect()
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
        s.write_all(&encode_message(magic, "version", &version_payload(params, Some(sa), self.chain.stored() as i32, true))).map_err(|e| e.to_string())?;
        let (mut got_v, mut got_ack, mut services) = (false, false, 0u64);
        while !got_v || !got_ack {
            let m = read_message(&mut s, magic).map_err(|e| e.to_string())?;
            match m.command.as_str() {
                "version" => {
                    services = parse_version(&m.payload).map_err(|e| e.to_string())?.services;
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
                        for (kind, id) in parse_inv(&m.payload) {
                            if kind == MSG_TX {
                                let raw = self.mempool.lock().unwrap().txs.get(&id).map(|t| t.tx.raw.clone());
                                if let Some(raw) = raw {
                                    send(&w, magic, "tx", &raw);
                                }
                            }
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
    fn inv_round_trip() {
        let ids = [Hash256([1; 32]), Hash256([2; 32])];
        let p = inv_payload(MSG_TX, &ids);
        assert_eq!(parse_inv(&p), vec![(MSG_TX, ids[0]), (MSG_TX, ids[1])]);
        assert!(parse_inv(&[]).is_empty());
        assert_eq!(parse_inv(&[5, 1, 2]).len(), 0); // claims 5, has nothing whole
    }
}
