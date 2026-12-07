//! Bitcoin-family P2P wire protocol, as Pepecoin Core speaks it.
//!
//! Message = magic(4) | command(12, NUL-padded) | length u32 LE | checksum(4 = sha256d[..4]) | payload.
//! Blocking std I/O: one connection per thread is plenty for one chain's sync.

use crate::auxpow::AuxPow;
use crate::encode::{write_varint, DecodeError, Reader};
use crate::format::Format;
use crate::hash::{sha256d, Hash256};
use crate::header::Header;
use crate::params::ChainParams;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const MAX_MESSAGE: usize = 32 * 1024 * 1024;
pub const MSG_TX: u32 = 1;
pub const MSG_BLOCK: u32 = 2;

#[derive(Debug, thiserror::Error)]
pub enum P2pError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("decode: {0}")]
    Decode(#[from] DecodeError),
    #[error("wrong network magic")]
    BadMagic,
    #[error("bad checksum on `{0}`")]
    BadChecksum(String),
    #[error("message too large: {0}")]
    TooLarge(usize),
    #[error("peer: {0}")]
    Protocol(String),
}

pub type Result<T> = std::result::Result<T, P2pError>;

#[derive(Debug, Clone)]
pub struct Message {
    pub command: String,
    pub payload: Vec<u8>,
}

pub fn encode_message(magic: [u8; 4], command: &str, payload: &[u8]) -> Vec<u8> {
    assert!(command.len() <= 12);
    let mut o = Vec::with_capacity(24 + payload.len());
    o.extend_from_slice(&magic);
    let mut cmd = [0u8; 12];
    cmd[..command.len()].copy_from_slice(command.as_bytes());
    o.extend_from_slice(&cmd);
    o.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    o.extend_from_slice(&sha256d(payload).0[..4]);
    o.extend_from_slice(payload);
    o
}

pub fn read_message(r: &mut impl Read, magic: [u8; 4]) -> Result<Message> {
    let mut head = [0u8; 24];
    r.read_exact(&mut head)?;
    if head[..4] != magic {
        return Err(P2pError::BadMagic);
    }
    let end = head[4..16].iter().position(|&b| b == 0).unwrap_or(12);
    let command = String::from_utf8_lossy(&head[4..4 + end]).into_owned();
    let len = u32::from_le_bytes(head[16..20].try_into().unwrap()) as usize;
    if len > MAX_MESSAGE {
        return Err(P2pError::TooLarge(len));
    }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    if sha256d(&payload).0[..4] != head[20..24] {
        return Err(P2pError::BadChecksum(command));
    }
    Ok(Message { command, payload })
}

fn net_addr(out: &mut Vec<u8>, addr: Option<SocketAddr>) {
    out.extend_from_slice(&0u64.to_le_bytes()); // services
    let (ip, port) = match addr {
        Some(SocketAddr::V4(a)) => (a.ip().to_ipv6_mapped().octets(), a.port()),
        Some(SocketAddr::V6(a)) => (a.ip().octets(), a.port()),
        None => ([0u8; 16], 0),
    };
    out.extend_from_slice(&ip);
    out.extend_from_slice(&port.to_be_bytes());
}

/// An addr message: (address, last seen) for each public IPv4/IPv6 entry.
pub fn parse_addr(payload: &[u8]) -> Vec<(SocketAddr, u32)> {
    let mut r = Reader::new(payload);
    let Ok(n) = r.varint() else { return Vec::new() };
    let mut out = Vec::new();
    for _ in 0..n.min(1000) {
        let (Ok(time), Ok(_services), Ok(ip), Ok(port)) = (r.u32(), r.u64(), r.bytes(16), r.bytes(2)) else { break };
        let ip: [u8; 16] = ip.try_into().unwrap();
        let port = u16::from_be_bytes([port[0], port[1]]);
        let v6 = std::net::Ipv6Addr::from(ip);
        let ip: std::net::IpAddr = match v6.to_ipv4_mapped() {
            Some(v4) => v4.into(),
            None => v6.into(),
        };
        if port == 0 || !public_ip(&ip) {
            continue;
        }
        out.push((SocketAddr::new(ip, port), time));
    }
    out
}

/// A routable address (not private, loopback, link-local, multicast or documentation).
pub fn public_ip(ip: &std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(a) => !(a.is_private() || a.is_loopback() || a.is_link_local() || a.is_unspecified() || a.is_broadcast() || a.is_multicast() || a.is_documentation() || a.octets()[0] == 100 && (a.octets()[1] & 0xc0) == 64 || a.octets()[0] == 0),
        std::net::IpAddr::V6(a) => {
            let s = a.segments();
            !(a.is_loopback() || a.is_unspecified() || a.is_multicast() || (s[0] & 0xfe00) == 0xfc00 || (s[0] & 0xffc0) == 0xfe80 || s[0] == 0x2001 && s[1] == 0x0db8 || s[0] == 0xfd87)
        }
    }
}

/// This node's nonce, the same in every version message it sends (outgoing and, through chaind's listener, incoming):
/// random once per process. A version that comes back with it is from this node itself, reached through its own
/// public address (Core does the same with its nonces). Never 0 (0 is "no nonce").
pub fn node_nonce() -> u64 {
    static NONCE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *NONCE.get_or_init(|| {
        let mut b = [0u8; 8];
        let ok = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut b)).is_ok();
        let n = if ok {
            u64::from_le_bytes(b)
        } else {
            let t = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
            t ^ 0x5eed_a5ca_de00_0001 ^ (std::process::id() as u64) << 32
        };
        n.max(1)
    })
}

pub fn version_payload(params: &ChainParams, peer: Option<SocketAddr>, start_height: i32, relay: bool) -> Vec<u8> {
    version_payload_with(params, peer, start_height, relay, 0)
}

fn resolve(addr: &str) -> Result<SocketAddr> {
    addr.to_socket_addrs()?.next().ok_or_else(|| P2pError::Protocol(format!("cannot resolve {addr}")))
}

fn version_payload_with_addr(params: &ChainParams, addr: &str, height: i32, relay: bool, services: u64) -> Result<Vec<u8>> {
    Ok(version_payload_with(params, Some(resolve(addr)?), height, relay, services))
}

/// The version message with the services this side offers: a connection that announces NODE_NETWORK must answer
/// getheaders/getdata (see `Peer::connect_serving`); a plain client (probes, tools) says 0.
pub fn version_payload_with(params: &ChainParams, peer: Option<SocketAddr>, start_height: i32, relay: bool, services: u64) -> Vec<u8> {
    let mut p = Vec::new();
    p.extend_from_slice(&params.protocol_version.to_le_bytes());
    p.extend_from_slice(&services.to_le_bytes());
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    p.extend_from_slice(&now.to_le_bytes());
    net_addr(&mut p, peer);
    net_addr(&mut p, None);
    p.extend_from_slice(&node_nonce().to_le_bytes());
    let ua = params.user_agent().as_bytes();
    write_varint(&mut p, ua.len() as u64);
    p.extend_from_slice(ua);
    p.extend_from_slice(&start_height.to_le_bytes());
    p.push(relay as u8); // relay: whether peers should announce unconfirmed transactions
    p
}

#[derive(Debug, Clone)]
pub struct PeerVersion {
    pub version: i32,
    pub services: u64,
    pub user_agent: String,
    pub start_height: i32,
    /// the sender's nonce: equal to node_nonce() when the "peer" is this node itself
    pub nonce: u64,
}

impl PeerVersion {
    /// Whether this version came from this very node (a connection to its own address).
    pub fn is_self(&self) -> bool {
        self.nonce != 0 && self.nonce == node_nonce()
    }
}

pub fn parse_version(payload: &[u8]) -> Result<PeerVersion> {
    let mut r = Reader::new(payload);
    let version = r.i32()?;
    let services = r.u64()?;
    r.i64()?;
    r.bytes(26)?;
    r.bytes(26)?;
    let nonce = r.u64()?;
    let user_agent = String::from_utf8_lossy(r.var_bytes()?).into_owned();
    let start_height = r.i32()?;
    Ok(PeerVersion { version, services, user_agent, start_height, nonce })
}

pub fn getheaders_payload(version: i32, locator: &[Hash256], stop: Hash256) -> Vec<u8> {
    let mut p = Vec::new();
    p.extend_from_slice(&version.to_le_bytes());
    write_varint(&mut p, locator.len() as u64);
    for h in locator {
        p.extend_from_slice(&h.0);
    }
    p.extend_from_slice(&stop.0);
    p
}

/// One entry of a `headers` message: the header, its AuxPoW if any, and its raw bytes.
#[derive(Debug, Clone)]
pub struct HeaderEntry {
    pub header: Header,
    pub auxpow: Option<AuxPow>,
}

/// Entries are header [+ AuxPoW] + tx count (0) [+ block-sig length (0) on PoS chains].
pub fn parse_headers(payload: &[u8], fmt: &Format) -> Result<Vec<HeaderEntry>> {
    let mut r = Reader::new(payload);
    let n = r.len()?;
    let mut v = Vec::with_capacity(n.min(2000));
    for _ in 0..n {
        let header = Header::decode(&mut r)?;
        let auxpow = if fmt.has_auxpow(&header) { Some(AuxPow::decode(&mut r)?) } else { None };
        let _tx_count = r.varint()?;
        if fmt.block_sig {
            let _sig = r.var_bytes()?;
        }
        v.push(HeaderEntry { header, auxpow });
    }
    Ok(v)
}

pub fn getdata_payload(kind: u32, hashes: &[Hash256]) -> Vec<u8> {
    let mut p = Vec::new();
    write_varint(&mut p, hashes.len() as u64);
    for h in hashes {
        p.extend_from_slice(&kind.to_le_bytes());
        p.extend_from_slice(&h.0);
    }
    p
}

/// How a serving connection answers the peer's own requests (getheaders, getblocks, getdata, getaddr): the messages to
/// send back, (command, payload); an Err ends the connection.
pub type Answer = std::sync::Arc<dyn Fn(&str, &[u8]) -> std::result::Result<Vec<(&'static str, Vec<u8>)>, String> + Send + Sync>;

/// The requests a serving connection answers on the way (`Peer::recv`)
pub const SERVED_REQUESTS: [&str; 4] = ["getheaders", "getblocks", "getdata", "getaddr"];

/// A connected, handshaken peer.
pub struct Peer {
    stream: TcpStream,
    magic: [u8; 4],
    pub addr: SocketAddr,
    pub version: PeerVersion,
    protocol_version: i32,
    pub format: Format,
    /// addresses the peer told on the way (addr messages read while waiting for something else): collected, not lost
    addrs_seen: Vec<(SocketAddr, u32)>,
    /// set for a connection that announced services: answers the peer's requests in `recv`
    answer: Option<Answer>,
}

impl Peer {
    /// Connect as a node that serves its chain: announce `services` and our height, and answer the peer's requests
    /// (getheaders, getblocks, getdata, getaddr) with `answer` while the connection lives. Core gives an inbound peer that
    /// says NODE_NETWORK more trust than a bare client, and asks it for headers right after the handshake.
    pub fn connect_serving(params: &ChainParams, addr: &str, timeout: Duration, relay: bool, services: u64, height: i32, answer: Answer) -> Result<Peer> {
        let mut p = Self::open(params, addr, timeout, &version_payload_with_addr(params, addr, height, relay, services)?)?;
        p.answer = Some(answer);
        Ok(p)
    }

    pub fn connect(params: &ChainParams, addr: &str, timeout: Duration) -> Result<Peer> {
        Self::connect_with(params, addr, timeout, false)
    }

    /// Connect; with `relay` the peer announces unconfirmed transactions (mempool).
    pub fn connect_with(params: &ChainParams, addr: &str, timeout: Duration, relay: bool) -> Result<Peer> {
        Self::open(params, addr, timeout, &version_payload_with_addr(params, addr, 0, relay, 0)?)
    }

    fn open(params: &ChainParams, addr: &str, timeout: Duration, version: &[u8]) -> Result<Peer> {
        let sa = resolve(addr)?;
        let mut stream = TcpStream::connect_timeout(&sa, timeout)?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        stream.set_nodelay(true)?;
        let magic = params.magic;
        stream.write_all(&encode_message(magic, "version", version))?;

        let mut version = None;
        let mut got_verack = false;
        while version.is_none() || !got_verack {
            let m = read_message(&mut stream, magic)?;
            match m.command.as_str() {
                "version" => {
                    version = Some(parse_version(&m.payload)?);
                    stream.write_all(&encode_message(magic, "verack", &[]))?;
                }
                "verack" => got_verack = true,
                _ => {} // sendheaders, sendcmpct, feefilter, ping... before verack: ignore
            }
        }
        let version = version.unwrap();
        let protocol_version = version.version.min(params.protocol_version);
        Ok(Peer { stream, magic, addr: sa, version, protocol_version, format: params.format, addrs_seen: Vec::new(), answer: None })
    }

    pub fn send(&mut self, command: &str, payload: &[u8]) -> Result<()> {
        if std::env::var_os("ARCADE_P2P_DEBUG").is_some() {
            eprintln!("-> {} ({} bytes)", command, payload.len());
        }
        self.stream.write_all(&encode_message(self.magic, command, payload))?;
        Ok(())
    }

    /// Next message, answering pings transparently.
    pub fn recv(&mut self) -> Result<Message> {
        loop {
            let m = read_message(&mut self.stream, self.magic)?;
            if std::env::var_os("ARCADE_P2P_DEBUG").is_some() {
                eprintln!("<- {} ({} bytes) {}", m.command, m.payload.len(),
                    if m.command == "reject" { String::from_utf8_lossy(&m.payload).into_owned() } else { String::new() });
            }
            if m.command == "addr" && self.addrs_seen.len() < 1000 {
                self.addrs_seen.extend(parse_addr(&m.payload));
            }
            if m.command == "ping" {
                self.send("pong", &m.payload)?;
                continue;
            }
            if let Some(answer) = self.answer.clone() {
                if SERVED_REQUESTS.contains(&m.command.as_str()) {
                    for (cmd, payload) in answer(&m.command, &m.payload).map_err(P2pError::Protocol)? {
                        self.send(cmd, &payload)?;
                    }
                    continue;
                }
            }
            return Ok(m);
        }
    }

    /// Wait for a message with this command, skipping others (inv, addr, ...).
    pub fn recv_cmd(&mut self, command: &str) -> Result<Message> {
        // Bounded as a whole (other messages keep arriving, so the read timeout alone isn't).
        let deadline = std::time::Instant::now() + Duration::from_secs(90);
        loop {
            if std::time::Instant::now() > deadline {
                return Err(P2pError::Protocol(format!("no {command} from the peer in time")));
            }
            let m = self.recv()?;
            if m.command == command {
                return Ok(m);
            }
        }
    }

    /// Ask for headers without waiting for them (a node pipelines: the next request goes out while it works on the last
    /// answer); `recv_headers` reads the answer.
    pub fn send_getheaders(&mut self, locator: &[Hash256]) -> Result<()> {
        self.send("getheaders", &getheaders_payload(self.protocol_version, locator, Hash256::ZERO))
    }

    /// The answer to a getheaders sent before.
    pub fn recv_headers(&mut self) -> Result<Vec<HeaderEntry>> {
        let m = self.recv_cmd("headers")?;
        parse_headers(&m.payload, &self.format)
    }

    pub fn get_headers(&mut self, locator: &[Hash256]) -> Result<Vec<HeaderEntry>> {
        self.send("getheaders", &getheaders_payload(self.protocol_version, locator, Hash256::ZERO))?;
        let m = self.recv_cmd("headers")?;
        parse_headers(&m.payload, &self.format)
    }

    /// Request blocks; returns raw block bytes in the order received.
    pub fn get_blocks(&mut self, hashes: &[Hash256]) -> Result<Vec<Vec<u8>>> {
        let mut out = Vec::with_capacity(hashes.len());
        self.get_blocks_into(hashes, &mut out)?;
        Ok(out)
    }

    /// As `get_blocks`, but every block that arrives goes into `out` at once: when the connection breaks half-way (a peer
    /// evicting us), what came before is not lost and only the rest has to be asked for again.
    pub fn get_blocks_into(&mut self, hashes: &[Hash256], out: &mut Vec<Vec<u8>>) -> Result<()> {
        self.send("getdata", &getdata_payload(self.format.block_inv(), hashes))?;
        let want = out.len() + hashes.len();
        // A whole-request limit: a peer that keeps talking (pings, inv, addr) but never sends
        // the blocks would otherwise keep this waiting forever (the read timeout never fires).
        let deadline = std::time::Instant::now() + Duration::from_secs(60 + 2 * hashes.len() as u64);
        while out.len() < want {
            if std::time::Instant::now() > deadline {
                return Err(P2pError::Protocol(format!("peer sent {} of {} blocks in time", out.len() + hashes.len() - want, hashes.len())));
            }
            let m = self.recv()?;
            match m.command.as_str() {
                "block" => out.push(m.payload),
                "notfound" => return Err(P2pError::Protocol("peer does not have a requested block".into())),
                _ => {}
            }
        }
        Ok(())
    }
    /// Ask for the nodes the peer knows, without waiting: Core answers once per connection and on its own schedule (addr
    /// is sent in batches, on average every 30 s); whatever comes is collected by recv, see `take_addrs`.
    pub fn ask_addrs(&mut self) -> Result<()> {
        self.send("getaddr", &[])
    }

    /// The addresses the peer has told so far (and forget them here).
    pub fn take_addrs(&mut self) -> Vec<(SocketAddr, u32)> {
        std::mem::take(&mut self.addrs_seen)
    }


    /// Ask the peer which other nodes it knows (getaddr) and collect the addresses it sends
    /// within `wait` (Core answers with up to 1,000, in one or more addr messages).
    pub fn get_addrs(&mut self, wait: Duration) -> Result<Vec<(SocketAddr, u32)>> {
        self.send("getaddr", &[])?;
        let deadline = std::time::Instant::now() + wait;
        let mut out = Vec::new();
        let old = self.stream.read_timeout().ok().flatten();
        while std::time::Instant::now() < deadline {
            let left = deadline.saturating_duration_since(std::time::Instant::now()).max(Duration::from_millis(50));
            self.stream.set_read_timeout(Some(left))?;
            match self.recv() {
                Ok(m) if m.command == "addr" => {
                    out.extend(parse_addr(&m.payload));
                    // A big answer is the reply to getaddr; small ones are gossip.
                    if out.len() >= 100 {
                        break;
                    }
                }
                Ok(_) => {}
                Err(P2pError::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => break,
                Err(e) => {
                    let _ = self.stream.set_read_timeout(old);
                    return if out.is_empty() { Err(e) } else { Ok(out) };
                }
            }
        }
        let _ = self.stream.set_read_timeout(old);
        Ok(out)
    }

    pub fn set_read_timeout(&self, d: Duration) -> Result<()> {
        self.stream.set_read_timeout(Some(d))?;
        Ok(())
    }

    /// Inventory type for asking a transaction exactly as relayed (witness included).
    pub fn tx_inv(&self) -> u32 {
        if self.format.segwit { MSG_TX | crate::format::MSG_WITNESS_FLAG } else { MSG_TX }
    }

    pub fn send_tx(&mut self, raw: &[u8]) -> Result<()> {
        self.send("tx", raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::params::PEPECOIN_TEST;

    #[test]
    fn own_version_is_recognised_as_self_another_is_not() {
        let own = version_payload(&PEPECOIN_TEST, None, 5, false);
        let v = parse_version(&own).unwrap();
        assert_eq!(v.nonce, node_nonce());
        assert!(v.is_self());
        assert_eq!(v.start_height, 5);
        // the same message from another node: only the nonce differs (bytes 72..80)
        let mut other = own.clone();
        other[72..80].copy_from_slice(&(node_nonce() ^ 1).to_le_bytes());
        assert!(!parse_version(&other).unwrap().is_self());
        // nonce 0 (a node that sends none) is never "self"
        other[72..80].copy_from_slice(&0u64.to_le_bytes());
        assert!(!parse_version(&other).unwrap().is_self());
        assert_ne!(node_nonce(), 0);
    }

    #[test]
    fn addr_parses_public_only() {
        let mut p = vec![3u8];
        for (ip, port) in [([0u8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 8, 8, 4, 4], 22556u16), ([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 192, 168, 1, 2], 22556), ([0x26, 0x05, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1], 32552)] {
            p.extend_from_slice(&1_700_000_000u32.to_le_bytes());
            p.extend_from_slice(&1u64.to_le_bytes());
            p.extend_from_slice(&ip);
            p.extend_from_slice(&port.to_be_bytes());
        }
        let v: Vec<String> = parse_addr(&p).into_iter().map(|(a, _)| a.to_string()).collect();
        assert_eq!(v, vec!["8.8.4.4:22556".to_string(), "[2605:1::1]:32552".to_string()]);
    }

    #[test]
    fn message_roundtrip() {
        let bytes = encode_message(PEPECOIN_TEST.magic, "ping", &[1, 2, 3, 4, 5, 6, 7, 8]);
        let m = read_message(&mut &bytes[..], PEPECOIN_TEST.magic).unwrap();
        assert_eq!(m.command, "ping");
        assert_eq!(m.payload, vec![1, 2, 3, 4, 5, 6, 7, 8]);
        assert!(matches!(read_message(&mut &bytes[..], [0; 4]), Err(P2pError::BadMagic)));
    }

    #[test]
    fn version_parses_back() {
        let p = version_payload(&PEPECOIN_TEST, None, 7, false);
        let v = parse_version(&p).unwrap();
        assert_eq!(v.version, 70016);
        assert_eq!(v.user_agent, "/arcade:1.0.0/");
        assert_eq!(v.start_height, 7);
    }

    #[test]
    fn a_serving_connection_announces_its_services_and_answers_the_peers_requests() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap().to_string();
        let magic = PEPECOIN_TEST.magic;
        // the "Core node": reads our version, handshakes, asks getheaders, then tells an inv
        let node = std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let v = read_message(&mut s, magic).unwrap();
            let ours = parse_version(&v.payload).unwrap();
            s.write_all(&encode_message(magic, "version", &version_payload(&PEPECOIN_TEST, None, 9, false))).unwrap();
            s.write_all(&encode_message(magic, "verack", &[])).unwrap();
            assert_eq!(read_message(&mut s, magic).unwrap().command, "verack");
            s.write_all(&encode_message(magic, "getheaders", &[1, 2, 3])).unwrap();
            let answer = read_message(&mut s, magic).unwrap();
            s.write_all(&encode_message(magic, "inv", &[0])).unwrap();
            (ours, answer)
        });
        let answer: Answer = std::sync::Arc::new(|cmd: &str, p: &[u8]| {
            assert_eq!((cmd, p), ("getheaders", &[1u8, 2, 3][..]));
            Ok(vec![("headers", vec![0])])
        });
        let mut peer = Peer::connect_serving(&PEPECOIN_TEST, &addr, Duration::from_secs(5), false, 0x1000009, 77, answer).unwrap();
        // the getheaders was answered on the way; recv hands on the next message
        assert_eq!(peer.recv().unwrap().command, "inv");
        let (ours, answer) = node.join().unwrap();
        assert_eq!((ours.services, ours.start_height), (0x1000009, 77));
        assert_eq!((answer.command.as_str(), answer.payload.as_slice()), ("headers", &[0u8][..]));
        // a plain client still says 0
        assert_eq!(parse_version(&version_payload(&PEPECOIN_TEST, None, 0, false)).unwrap().services, 0);
    }

    #[test]
    fn kotia_litecoin_and_bitcoin_name_their_core_version() {
        use crate::params::{BITCOIN_MAIN, BITCOIN_TEST4, KOTIA_MAIN, LITECOIN_MAIN, LITECOIN_TEST};
        assert_eq!(KOTIA_MAIN.user_agent(), "/arcade:1.0.0(Kotia:1.1.0 compatible)/");
        assert_eq!(LITECOIN_MAIN.user_agent(), "/arcade:1.0.0(LitecoinCore:0.21.5 compatible)/");
        assert_eq!(LITECOIN_TEST.user_agent(), "/arcade:1.0.0(LitecoinCore:0.21.5 compatible)/");
        assert_eq!(BITCOIN_MAIN.user_agent(), "/arcade:1.0.0(Satoshi:28.0.0 compatible)/");
        assert_eq!(BITCOIN_TEST4.user_agent(), "/arcade:1.0.0(Satoshi:28.0.0 compatible)/");
    }
}
