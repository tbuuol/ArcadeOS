//! Etappe 3a, Schritt 2: Omni Ende-zu-Ende auf einem privaten Bitcoin-Regtest (Plan 2026-12-01).
//!
//!   cargo run --release --example regtest -- <chaind-Programm> <leeres Arbeitsverzeichnis>
//!
//! Das Werkzeug ist selbst die Kette: es baut Bloecke (Regtest-Schwierigkeit, Millisekunden), signiert echte P2PKH-
//! Transaktionen (Omni Class A/C) und gibt beides ueber das Bitcoin-P2P-Protokoll an ein echtes chaind, das es mit einer
//! eigenen Kettenliste startet: nur btcregtest, nur 127.0.0.1, kein Lausch-Port, keine fremden Peers, alles im
//! Arbeitsverzeichnis. Zwei Ports, weil chaind in Init zwei Peers fragt, ob sie nichts Neueres haben.
//!
//! Ablauf: 101 Bloecke, Kauf bei moneyman, neue Property, Versand, Send All, ein Versand, der durch eine Reorg wieder
//! verschwindet. Dann chaind stoppen, den Omni-Stand aus seinem Index lesen und mit den erwarteten Werten vergleichen.

use arcade_chain::hash::{hash160, merkle_root, sha256d};
use arcade_chain::p2p::{encode_message, read_message, version_payload};
use arcade_chain::params::BITCOIN_REGTEST;
use arcade_chain::{Hash256, Header};
use chaind_omni::params::OMNI_BTCREGTEST;
use chaind_omni::state::{OmniSink, OMNI, TOMNI};
use k256::ecdsa::signature::hazmat::PrehashSigner;
use k256::ecdsa::{Signature, SigningKey};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const P: &arcade_chain::params::ChainParams = &BITCOIN_REGTEST;
const COIN: u64 = 100_000_000;
const FEE: u64 = 10_000;

// ------------------------------------------------------------------ Schluessel und Transaktionen

struct Key {
    sk: SigningKey,
    pubkey: Vec<u8>,
    hash: [u8; 20],
}

fn key(n: u8) -> Key {
    let sk = SigningKey::from_bytes(&[n; 32].into()).unwrap();
    let pubkey = sk.verifying_key().to_encoded_point(true).as_bytes().to_vec();
    let hash = hash160(&pubkey);
    Key { sk, pubkey, hash }
}

fn p2pkh(h: &[u8; 20]) -> Vec<u8> {
    let mut s = vec![0x76, 0xa9, 20];
    s.extend(h);
    s.extend([0x88, 0xac]);
    s
}

fn addr(h: &[u8; 20]) -> String {
    chaind_omni::base58::encode_check(P.p2pkh_version, h)
}

fn hash_of(a: &str) -> [u8; 20] {
    chaind_omni::base58::decode_check(a).unwrap()[1..21].try_into().unwrap()
}

fn varint(v: &mut Vec<u8>, n: u64) {
    arcade_chain::encode::write_varint(v, n);
}

#[derive(Clone)]
struct Coin {
    txid: Hash256,
    vout: u32,
    value: u64,
    /// der Schluessel (Index in KEYS), dem sie gehoert
    owner: usize,
}

fn serialize(ins: &[(Hash256, u32, Vec<u8>)], outs: &[(u64, Vec<u8>)]) -> Vec<u8> {
    let mut v = 1i32.to_le_bytes().to_vec();
    varint(&mut v, ins.len() as u64);
    for (txid, vout, script) in ins {
        v.extend(txid.0);
        v.extend(vout.to_le_bytes());
        varint(&mut v, script.len() as u64);
        v.extend(script);
        v.extend(0xffff_ffffu32.to_le_bytes());
    }
    varint(&mut v, outs.len() as u64);
    for (val, s) in outs {
        v.extend(val.to_le_bytes());
        varint(&mut v, s.len() as u64);
        v.extend(s);
    }
    v.extend(0u32.to_le_bytes());
    v
}

fn push(s: &mut Vec<u8>, d: &[u8]) {
    assert!(d.len() < 76);
    s.push(d.len() as u8);
    s.extend(d);
}

/// Eine Transaktion, die diese Muenzen (alle P2PKH) mit SIGHASH_ALL signiert ausgibt
fn sign(keys: &[Key], ins: &[Coin], outs: &[(u64, Vec<u8>)]) -> (Hash256, Vec<u8>) {
    let mut sigs = Vec::new();
    for i in 0..ins.len() {
        let parts: Vec<(Hash256, u32, Vec<u8>)> = ins.iter().enumerate().map(|(j, c)| (c.txid, c.vout, if i == j { p2pkh(&keys[c.owner].hash) } else { vec![] })).collect();
        let mut m = serialize(&parts, outs);
        m.extend(1u32.to_le_bytes());
        let digest = sha256d(&m);
        let k = &keys[ins[i].owner];
        let sig: Signature = k.sk.sign_prehash(&digest.0).unwrap();
        let sig = sig.normalize_s().unwrap_or(sig);
        let mut der = sig.to_der().as_bytes().to_vec();
        der.push(1);
        let mut script = Vec::new();
        push(&mut script, &der);
        push(&mut script, &k.pubkey);
        sigs.push(script);
    }
    let parts: Vec<(Hash256, u32, Vec<u8>)> = ins.iter().zip(sigs).map(|(c, s)| (c.txid, c.vout, s)).collect();
    let raw = serialize(&parts, outs);
    (sha256d(&raw), raw)
}

fn opreturn_omni(payload: &[u8]) -> Vec<u8> {
    let mut d = b"omni".to_vec();
    d.extend(payload);
    let mut s = vec![0x6a];
    push(&mut s, &d);
    s
}

fn p_send(prop: u32, amount: u64) -> Vec<u8> {
    let mut p = vec![0, 0, 0, 0];
    p.extend(prop.to_be_bytes());
    p.extend(amount.to_be_bytes());
    p
}

fn p_send_all(eco: u8) -> Vec<u8> {
    vec![0, 0, 0, 4, eco]
}

fn p_prop(tx_type: u16, prop: u32) -> Vec<u8> {
    let mut p = vec![0, 0];
    p.extend(tx_type.to_be_bytes());
    p.extend(prop.to_be_bytes());
    p
}

fn p_amount(tx_type: u16, prop: u32, amount: u64) -> Vec<u8> {
    let mut p = p_prop(tx_type, prop);
    p.extend(amount.to_be_bytes());
    p
}

fn p_sp(tx_type: u16, eco: u8, prop_type: u16, name: &str) -> Vec<u8> {
    let mut p = vec![0, 0];
    p.extend(tx_type.to_be_bytes());
    p.push(eco);
    p.extend(prop_type.to_be_bytes());
    p.extend(0u32.to_be_bytes());
    for s in ["Test", "E2E", name, "", ""] {
        p.extend(s.as_bytes());
        p.push(0);
    }
    p
}

fn p_crowd(desired: u32, per_unit: u64, deadline: u64, eb: u8, pct: u8) -> Vec<u8> {
    let mut p = p_sp(51, 1, 2, "Crowd");
    p.extend(desired.to_be_bytes());
    p.extend(per_unit.to_be_bytes());
    p.extend(deadline.to_be_bytes());
    p.push(eb);
    p.push(pct);
    p
}

fn p_fixed(eco: u8, prop_type: u16, name: &str, amount: u64) -> Vec<u8> {
    let mut p = vec![0, 0, 0, 50, eco];
    p.extend(prop_type.to_be_bytes());
    p.extend(0u32.to_be_bytes());
    for s in ["Test", "E2E", name, "", ""] {
        p.extend(s.as_bytes());
        p.push(0);
    }
    p.extend(amount.to_be_bytes());
    p
}

// ------------------------------------------------------------------ Die Kette (das Werkzeug ist der Peer)

struct Node {
    /// die gueltige Kette: Hoehe -> (id, Kopf)
    active: Vec<(Hash256, Header)>,
    raw: HashMap<Hash256, Vec<u8>>,
}

impl Node {
    fn new() -> Node {
        let g = P.genesis_header().unwrap();
        Node { active: vec![(P.genesis_hash(), g)], raw: HashMap::new() }
    }

    fn height(&self) -> u32 {
        self.active.len() as u32 - 1
    }

    /// Einen Block auf die Spitze setzen: Coinbase an `to`, dann `txs` (rohe Bytes)
    fn mine(&mut self, time: u32, to: &[u8; 20], txs: &[(Hash256, Vec<u8>)], tag: u32) -> (Hash256, Coin) {
        let h = self.height() + 1;
        let mut cbs = vec![0x04];
        cbs.extend(h.to_le_bytes());
        cbs.push(0x04);
        cbs.extend(tag.to_le_bytes());
        let cb = serialize(&[(Hash256::ZERO, 0xffff_ffff, cbs)], &[(50 * COIN, p2pkh(to))]);
        let cb_id = sha256d(&cb);
        let mut ids = vec![cb_id];
        ids.extend(txs.iter().map(|t| t.0));
        let mut header = Header { version: 0x2000_0000, prev: self.active.last().unwrap().0, merkle_root: merkle_root(&ids), time, bits: 0x207f_ffff, nonce: 0 };
        let id = loop {
            let id = P.block_id(&header);
            if id.0[31] < 0x7f {
                break id;
            }
            header.nonce += 1;
        };
        let mut raw = header.encode().to_vec();
        varint(&mut raw, ids.len() as u64);
        raw.extend(&cb);
        for (_, t) in txs {
            raw.extend(t);
        }
        self.raw.insert(id, raw);
        self.active.push((id, header));
        (id, Coin { txid: cb_id, vout: 0, value: 50 * COIN, owner: usize::MAX })
    }

    /// Die Kette ab `height` (ausschliesslich) vergessen: der naechste Block ist eine Abzweigung
    fn fork_at(&mut self, height: u32) {
        self.active.truncate(height as usize + 1);
    }
}

/// Ein Peer fuer chaind: version/verack, getheaders, getdata (Bloecke), ping
fn serve(node: Arc<Mutex<Node>>, mut s: TcpStream) {
    let magic = P.magic;
    let send = |s: &mut TcpStream, cmd: &str, p: &[u8]| s.write_all(&encode_message(magic, cmd, p));
    loop {
        let Ok(m) = read_message(&mut s, magic) else { return };
        let r = match m.command.as_str() {
            "version" => {
                let h = node.lock().unwrap().height() as i32;
                send(&mut s, "version", &version_payload(P, None, h, false)).and_then(|_| send(&mut s, "verack", &[]))
            }
            "ping" => send(&mut s, "pong", &m.payload),
            "getheaders" => {
                let b = &m.payload;
                let mut r = arcade_chain::encode::Reader::new(&b[4..]);
                let n = r.varint().unwrap_or(0) as usize;
                let loc: Vec<Hash256> = (0..n).filter_map(|_| r.hash().ok()).collect();
                let node = node.lock().unwrap();
                let from = loc.iter().find_map(|l| node.active.iter().position(|(id, _)| id == l)).unwrap_or(0) + 1;
                let to = (from + 2000).min(node.active.len());
                let mut out = Vec::new();
                varint(&mut out, (to.saturating_sub(from)) as u64);
                for (_, h) in &node.active[from.min(to)..to] {
                    out.extend(h.encode());
                    out.push(0);
                }
                drop(node);
                send(&mut s, "headers", &out)
            }
            "getdata" => {
                let mut r = arcade_chain::encode::Reader::new(&m.payload);
                let n = r.varint().unwrap_or(0) as usize;
                let mut res = Ok(());
                for _ in 0..n {
                    let (Ok(kind), Ok(id)) = (r.u32(), r.hash()) else { break };
                    let raw = node.lock().unwrap().raw.get(&id).cloned();
                    res = match (kind & 0x3fff_ffff, raw) {
                        (2, Some(raw)) => send(&mut s, "block", &raw),
                        _ => {
                            let mut nf = vec![1u8];
                            nf.extend(kind.to_le_bytes());
                            nf.extend(id.0);
                            send(&mut s, "notfound", &nf)
                        }
                    };
                }
                res
            }
            _ => Ok(()),
        };
        if r.is_err() {
            return;
        }
    }
}

fn listen(node: Arc<Mutex<Node>>) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = l.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for s in l.incoming().flatten() {
            let n = node.clone();
            std::thread::spawn(move || serve(n, s));
        }
    });
    port
}

// ------------------------------------------------------------------ chaind fragen

fn b64(b: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            if i <= c.len() {
                s.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                s.push('=');
            }
        }
    }
    s
}

fn rpc(port: u16, cookie: &Path, method: &str, params: Value) -> Option<Value> {
    let auth = b64(std::fs::read_to_string(cookie).ok()?.trim().as_bytes());
    let body = json!({"method": method, "params": params, "id": 1}).to_string();
    let mut s = TcpStream::connect(("127.0.0.1", port)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
    write!(s, "POST / HTTP/1.1\r\nHost: x\r\nAuthorization: Basic {auth}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    let v: Value = serde_json::from_str(out.split("\r\n\r\n").nth(1)?).ok()?;
    Some(v)
}

/// Warten, bis der Index von chaind an `height` ist (und die Spitze `id` hat)
fn wait_index(port: u16, cookie: &Path, height: u32, id: &Hash256) {
    let t = Instant::now();
    loop {
        let at = rpc(port, cookie, "getaddresscoins", json!(["moneyqMan7uh8FqdCA2BV5yZ8qVrc9ikLP", false])).and_then(|v| v["result"]["height"].as_u64());
        let tip = rpc(port, cookie, "getbestblockhash", json!([])).and_then(|v| v["result"].as_str().map(String::from));
        if at == Some(height as u64) && tip.as_deref() == Some(id.to_hex().as_str()) {
            return;
        }
        if t.elapsed() > Duration::from_secs(180) {
            panic!("chaind kam nicht an Block {height} ({}): Index {at:?}, Spitze {tip:?}", id.to_hex());
        }
        std::thread::sleep(Duration::from_millis(300));
    }
}

// ------------------------------------------------------------------ Der Ablauf

fn p_offer(prop: u32, amount: u64, desired: u64, window: u8, min_fee: u64) -> Vec<u8> {
    let mut p = 1u16.to_be_bytes().to_vec();
    p.extend(20u16.to_be_bytes());
    p.extend(prop.to_be_bytes());
    p.extend(amount.to_be_bytes());
    p.extend(desired.to_be_bytes());
    p.push(window);
    p.extend(min_fee.to_be_bytes());
    p.push(1);
    p
}

fn p_trade(tx_type: u16, prop: u32, amount: u64, dprop: u32, damount: u64) -> Vec<u8> {
    let mut p = p_amount(tx_type, prop, amount);
    p.extend(dprop.to_be_bytes());
    p.extend(damount.to_be_bytes());
    p
}

fn p_pair(prop: u32, dprop: u32) -> Vec<u8> {
    let mut p = p_prop(27, prop);
    p.extend(dprop.to_be_bytes());
    p
}

fn p_grant(prop: u32, amount: u64, data: &str) -> Vec<u8> {
    let mut p = p_amount(55, prop, amount);
    p.extend(data.as_bytes());
    p.push(0);
    p
}

fn p_nsend(prop: u32, s: u64, e: u64) -> Vec<u8> {
    let mut p = p_prop(5, prop);
    p.extend(s.to_be_bytes());
    p.extend(e.to_be_bytes());
    p
}

fn p_ndata(prop: u32, s: u64, e: u64, issuer: u8, data: &str) -> Vec<u8> {
    let mut p = p_prop(201, prop);
    p.extend(s.to_be_bytes());
    p.extend(e.to_be_bytes());
    p.push(issuer);
    p.extend(data.as_bytes());
    p.push(0);
    p
}

/// 185 (Einfrieren): Property, Betrag (unbenutzt), Adresse (Versions-Byte 111 + Hash160)
fn p_freeze(prop: u32, h: &[u8; 20]) -> Vec<u8> {
    let mut p = p_amount(185, prop, 0);
    p.push(111);
    p.extend(h);
    p
}

fn p_act(feature: u16, block: u32, min_version: u32) -> Vec<u8> {
    let mut p = vec![0xff, 0xff, 0xff, 0xfe];
    p.extend(feature.to_be_bytes());
    p.extend(block.to_be_bytes());
    p.extend(min_version.to_be_bytes());
    p
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (chaind, work) = (PathBuf::from(&a[1]), PathBuf::from(&a[2]));
    assert!(!work.exists() || std::fs::read_dir(&work).unwrap().next().is_none(), "das Arbeitsverzeichnis muss leer sein");
    let keys: Vec<Key> = (1..=5).map(key).collect();
    let (ka, kb, kc, kd, km) = (0usize, 1usize, 2usize, 3usize, 4usize);
    let moneyman = hash_of(OMNI_BTCREGTEST.moneyman.unwrap().0);
    let node = Arc::new(Mutex::new(Node::new()));
    let (p1, p2) = (listen(node.clone()), listen(node.clone()));
    let rpc_port = {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as u32;
    let mut time = now - 4 * 3600;
    let mut next_time = || {
        time += 60;
        time
    };

    // 101 Bloecke: Block 1 an A, der Rest an den Miner M
    let mut cb_a = None;
    {
        let mut n = node.lock().unwrap();
        for h in 1..=101u32 {
            let to = if h == 1 { keys[ka].hash } else { keys[km].hash };
            let (_, mut c) = n.mine(next_time(), &to, &[], h);
            if h == 1 {
                c.owner = ka;
                cb_a = Some(c);
            }
        }
    }

    // chaind mit eigener Liste, nur dieser Kette, nur diesen beiden Peers
    let data = work.join("data");
    std::fs::create_dir_all(data.join("btcregtest")).unwrap();
    std::fs::write(work.join("chains.list"), "btcregtest = btc\n").unwrap();
    let idx = work.join("idx");
    std::fs::write(
        data.join("btcregtest/chain.conf"),
        format!(
            "peers=127.0.0.1:{p1},127.0.0.1:{p2}\nrpc=127.0.0.1:{rpc_port}\ndir={}\nblocks_dir={}\nper_peer=2\nmax_peers=2\ndownloaders=1\nbatch=16\nrelay=0\n",
            idx.display(),
            work.join("blocks").display()
        ),
    )
    .unwrap();
    let log = std::fs::File::create(work.join("chaind.log")).unwrap();
    let mut child = std::process::Command::new(&chaind)
        .args(["--list", work.join("chains.list").to_str().unwrap(), "--data", data.to_str().unwrap(), "--ram-mb", "128"])
        .stdout(log.try_clone().unwrap())
        .stderr(log)
        .spawn()
        .unwrap();
    let cookie = idx.join(".cookie");
    let mine = |txs: &[(Hash256, Vec<u8>)], tag: u32, t: u32| -> (u32, Hash256) {
        let mut n = node.lock().unwrap();
        let (id, _) = n.mine(t, &keys[km].hash, txs, tag);
        (n.height(), id)
    };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let tip = node.lock().unwrap().active[101].0;
        wait_index(rpc_port, &cookie, 101, &tip);
        println!("chaind: Init fertig, Index an 101");

        // 102: A kauft fuer 10 BTC (Class A an moneyman): 1000 OMNI + 1000 TOMNI
        let a0 = cb_a.clone().unwrap();
        let (buy_id, buy) = sign(&keys, &[a0.clone()], &[(10 * COIN, p2pkh(&moneyman)), (a0.value - 10 * COIN - FEE, p2pkh(&keys[ka].hash))]);
        let mut a_coin = Coin { txid: buy_id, vout: 1, value: a0.value - 10 * COIN - FEE, owner: ka };
        let (h, id) = mine(&[(buy_id, buy)], 102, next_time());
        wait_index(rpc_port, &cookie, h, &id);

        // Omni Class C von A: OP_RETURN, (Empfaenger 546), Wechselgeld an A
        let omni_tx = |from: &mut Coin, payload: &[u8], to: Option<usize>| -> (Hash256, Vec<u8>, Option<Coin>) {
            let mut outs = vec![(0, opreturn_omni(payload))];
            if let Some(t) = to {
                outs.push((546, p2pkh(&keys[t].hash)));
            }
            let change = from.value - FEE - if to.is_some() { 546 } else { 0 };
            outs.push((change, p2pkh(&keys[from.owner].hash)));
            let (id, raw) = sign(&keys, &[from.clone()], &outs);
            let dust = to.map(|t| Coin { txid: id, vout: 1, value: 546, owner: t });
            *from = Coin { txid: id, vout: outs.len() as u32 - 1, value: change, owner: from.owner };
            (id, raw, dust)
        };

        // 103: A legt Property 3 an (teilbar, 1.000.000)
        let (create_id, create, _) = omni_tx(&mut a_coin, &p_fixed(1, 2, "E2E", 1_000_000 * COIN), None);
        let (h, id) = mine(&[(create_id, create)], 103, next_time());
        wait_index(rpc_port, &cookie, h, &id);

        // 104: A schickt B 2,5 OMNI und 100 von #3 (zwei Transaktionen, die zweite gibt das Wechselgeld der ersten aus)
        let (s1_id, s1, d1) = omni_tx(&mut a_coin, &p_send(OMNI, 250_000_000), Some(kb));
        let (s2_id, s2, d2) = omni_tx(&mut a_coin, &p_send(3, 100 * COIN), Some(kb));
        let (h, id) = mine(&[(s1_id, s1), (s2_id, s2)], 104, next_time());
        wait_index(rpc_port, &cookie, h, &id);

        // 105: B schickt alles aus Oekosystem 1 an C (bezahlt mit den beiden Staub-Ausgaengen)
        let (d1, d2) = (d1.unwrap(), d2.unwrap());
        let (all_id, all) = sign(&keys, &[d1, d2], &[(0, opreturn_omni(&p_send_all(1))), (546, p2pkh(&keys[kc].hash))]);
        let (h, id) = mine(&[(all_id, all)], 105, next_time());
        wait_index(rpc_port, &cookie, h, &id);

        // 106: A schickt D 1 OMNI ... und eine laengere Abzweigung ab 105 nimmt das zurueck
        let a_before_x = a_coin.clone();
        let (x_id, x, _) = omni_tx(&mut a_coin, &p_send(OMNI, COIN), Some(kd));
        let (h, id) = mine(&[(x_id, x)], 106, next_time());
        wait_index(rpc_port, &cookie, h, &id);
        node.lock().unwrap().fork_at(105);
        mine(&[], 1106, next_time());
        let (h, id) = mine(&[], 1107, next_time());
        wait_index(rpc_port, &cookie, h, &id);
        println!("chaind: Reorg auf die Abzweigung, Index an {h}");
        a_coin = a_before_x;

        // ---- Etappe 3b: Crowdsale, Send To Owners, verwaltete Property, Herausgeberwechsel
        let mut ids: Vec<(&'static str, Hash256)> = Vec::new();
        // 108: A gibt B, C, D je 1 BTC (gewoehnliche Zahlung)
        let fund_outs = vec![(COIN, p2pkh(&keys[kb].hash)), (COIN, p2pkh(&keys[kc].hash)), (COIN, p2pkh(&keys[kd].hash)), (a_coin.value - 3 * COIN - FEE, p2pkh(&keys[ka].hash))];
        let (fid, fraw) = sign(&keys, &[a_coin.clone()], &fund_outs);
        a_coin = Coin { txid: fid, vout: 3, value: a_coin.value - 3 * COIN - FEE, owner: ka };
        let (mut b_coin, mut c_coin, mut d_coin) = (Coin { txid: fid, vout: 0, value: COIN, owner: kb }, Coin { txid: fid, vout: 1, value: COIN, owner: kc }, Coin { txid: fid, vout: 2, value: COIN, owner: kd });
        let (h, id) = mine(&[(fid, fraw)], 108, next_time());
        wait_index(rpc_port, &cookie, h, &id);
        // 109: A legt die verwaltete #4 an und schickt D 10 OMNI; C startet Crowdsale #5 (100 je OMNI, 10 % Herausgeber)
        let deadline = now as u64 + 1_000_000;
        let (m_id, m, _) = omni_tx(&mut a_coin, &p_sp(54, 1, 1, "Managed"), None);
        let (o_id, o, _) = omni_tx(&mut a_coin, &p_send(OMNI, 10 * COIN), Some(kd));
        let (cr_id, cr, _) = omni_tx(&mut c_coin, &p_crowd(OMNI, 100 * COIN, deadline, 0, 10), None);
        let (h, id) = mine(&[(m_id, m), (o_id, o), (cr_id, cr)], 109, next_time());
        wait_index(rpc_port, &cookie, h, &id);
        ids.extend([("54 verwaltete #4", m_id), ("0 an D", o_id), ("51 Crowdsale #5", cr_id)]);
        // 110: D kauft fuer 1 OMNI beim Crowdsale; A teilt D 50 von #4 zu
        let (p_id, p, _) = omni_tx(&mut d_coin, &p_send(OMNI, COIN), Some(kc));
        let (g_id, g, _) = omni_tx(&mut a_coin, &p_amount(55, 4, 50), Some(kd));
        let (h, id) = mine(&[(p_id, p), (g_id, g)], 110, next_time());
        wait_index(rpc_port, &cookie, h, &id);
        ids.extend([("0 Teilnahme", p_id), ("55 Zuteilung", g_id)]);
        // 111: C schliesst den Crowdsale; A verteilt 10 von #3 an die Eigentuemer (nur C hat welche)
        let (cl_id, cl, _) = omni_tx(&mut c_coin, &p_prop(53, 5), None);
        let (st_id, st, _) = omni_tx(&mut a_coin, &p_amount(3, 3, 10 * COIN), None);
        let (h, id) = mine(&[(cl_id, cl), (st_id, st)], 111, next_time());
        wait_index(rpc_port, &cookie, h, &id);
        ids.extend([("53 Schluss", cl_id), ("3 STO", st_id)]);
        // 112: D verbrennt 20 von #4; A gibt #4 an B ab
        let (r_id, r, _) = omni_tx(&mut d_coin, &p_amount(56, 4, 20), None);
        let (ci_id, ci, _) = omni_tx(&mut a_coin, &p_prop(70, 4), Some(kb));
        let (h, id) = mine(&[(r_id, r), (ci_id, ci)], 112, next_time());
        wait_index(rpc_port, &cookie, h, &id);
        ids.extend([("56 Entzug", r_id), ("70 Herausgeber", ci_id)]);
        // 113: B (neuer Herausgeber) teilt D 7 zu ... und eine laengere Abzweigung ab 112 nimmt das zurueck
        let (g2_id, g2, _) = omni_tx(&mut b_coin, &p_amount(55, 4, 7), Some(kd));
        let (h, id) = mine(&[(g2_id, g2)], 113, next_time());
        wait_index(rpc_port, &cookie, h, &id);
        node.lock().unwrap().fork_at(112);
        mine(&[], 1113, next_time());
        let (h, id) = mine(&[], 1114, next_time());
        wait_index(rpc_port, &cookie, h, &id);
        println!("chaind: zweite Reorg (ueber eine Zuteilung), Index an {h}");

        // ---- Etappe 3c: DEx (Angebot, Annahme, BTC-Zahlung, Ablauf), MetaDEx (Treffer, Storno)
        let exodus = hash_of(OMNI_BTCREGTEST.exodus);
        let mut ids3: Vec<(&'static str, Hash256)> = Vec::new();
        // 115: A bietet 10 OMNI fuer 0,1 BTC (Frist 5 Bloecke, Mindestgebuehr FEE); C stellt 10 #3 fuer 1 OMNI ins Buch
        let (of_id, of, _) = omni_tx(&mut a_coin, &p_offer(OMNI, 1_000_000_000, 10_000_000, 5, FEE), None);
        let (mc_id, mc, _) = omni_tx(&mut c_coin, &p_trade(25, 3, 10 * COIN, OMNI, COIN), None);
        let (h, id) = mine(&[(of_id, of), (mc_id, mc)], 115, next_time());
        wait_index(rpc_port, &cookie, h, &id);
        ids3.extend([("20 Angebot", of_id), ("25 C ins Buch", mc_id)]);
        // 116: D nimmt 6 OMNI an (Referenz A, Gebuehr FEE); D kauft 5 #3 fuer 0,5 OMNI aus C's Order
        let (ac_id, ac, _) = omni_tx(&mut d_coin, &p_amount(22, OMNI, 600_000_000), Some(ka));
        let (md_id, md, _) = omni_tx(&mut d_coin, &p_trade(25, OMNI, 50_000_000, 3, 500_000_000), None);
        let (h, id) = mine(&[(ac_id, ac), (md_id, md)], 116, next_time());
        wait_index(rpc_port, &cookie, h, &id);
        ids3.extend([("22 Annahme", ac_id), ("25 D trifft C", md_id)]);
        // Class A ohne Paket von D: Exodus-Marke, Zahlung, Wechselgeld
        let pay = |from: &mut Coin, to: usize, sat: u64| -> (Hash256, Vec<u8>) {
            let change = from.value - 546 - sat - FEE;
            let outs = vec![(546, p2pkh(&exodus)), (sat, p2pkh(&keys[to].hash)), (change, p2pkh(&keys[from.owner].hash))];
            let (id, raw) = sign(&keys, &[from.clone()], &outs);
            *from = Coin { txid: id, vout: 2, value: change, owner: from.owner };
            (id, raw)
        };
        // 117: D zahlt 0,03 BTC an A: 3 OMNI
        let (p1_id, p1) = pay(&mut d_coin, ka, 3_000_000);
        let (h, id) = mine(&[(p1_id, p1)], 117, next_time());
        wait_index(rpc_port, &cookie, h, &id);
        // 118: D zahlt den Rest ... und eine laengere Abzweigung ab 117 nimmt das zurueck
        let (p2_id, p2) = pay(&mut d_coin, ka, 3_000_000);
        let (h, id) = mine(&[(p2_id, p2)], 118, next_time());
        wait_index(rpc_port, &cookie, h, &id);
        node.lock().unwrap().fork_at(117);
        mine(&[], 1118, next_time());
        let (h, id) = mine(&[], 1119, next_time());
        wait_index(rpc_port, &cookie, h, &id);
        println!("chaind: dritte Reorg (ueber eine DEx-Zahlung), Index an {h}");
        // bis 121: am Ende von 121 (Annahme in 116 + Frist 5) laeuft D's Annahme ab, der Rest geht ins Angebot zurueck
        mine(&[], 1120, next_time());
        let (h, id) = mine(&[], 1121, next_time());
        wait_index(rpc_port, &cookie, h, &id);
        // 122: C nimmt den Rest seiner Order zurueck (27)
        let (cp_id, cp, _) = omni_tx(&mut c_coin, &p_pair(3, OMNI), None);
        let (h, id) = mine(&[(cp_id, cp)], 122, next_time());
        wait_index(rpc_port, &cookie, h, &id);
        ids3.push(("27 Storno", cp_id));

        // ---- Etappe 3d: eindeutige Tokens, Delegierter, Einfrieren (mit Reorg darueber), Aktivierung
        let mut ids4: Vec<(&'static str, Hash256)> = Vec::new();
        // 123: A legt die verwaltete eindeutige #6 an, aktiviert Feature 8 fuer Block 130 und gibt D 1 BTC (D's letzte
        // Muenze lag auf der weggenommenen Abzweigung)
        let (u_id, u, _) = omni_tx(&mut a_coin, &p_sp(54, 1, 5, "Unique"), None);
        let (ak_id, ak, _) = omni_tx(&mut a_coin, &p_act(8, 130, 0), None);
        let d_outs = vec![(COIN, p2pkh(&keys[kd].hash)), (a_coin.value - COIN - FEE, p2pkh(&keys[ka].hash))];
        let (df_id, df) = sign(&keys, &[a_coin.clone()], &d_outs);
        a_coin = Coin { txid: df_id, vout: 1, value: a_coin.value - COIN - FEE, owner: ka };
        let mut d_coin = Coin { txid: df_id, vout: 0, value: COIN, owner: kd };
        let (h, id) = mine(&[(u_id, u), (ak_id, ak), (df_id, df)], 123, next_time());
        wait_index(rpc_port, &cookie, h, &id);
        ids4.extend([("54 eindeutige #6", u_id), ("65534 Aktivierung 8", ak_id)]);
        // 124: A teilt sich 10 Tokens zu (Zuteilungsdaten "E2E") und erlaubt das Einfrieren von #6
        let (ng_id, ng, _) = omni_tx(&mut a_coin, &p_grant(6, 10, "E2E"), None);
        let (ef_id, ef, _) = omni_tx(&mut a_coin, &p_prop(71, 6), None);
        let (h, id) = mine(&[(ng_id, ng), (ef_id, ef)], 124, next_time());
        wait_index(rpc_port, &cookie, h, &id);
        ids4.extend([("55 NFT-Zuteilung", ng_id), ("71 Einfrieren an", ef_id)]);
        // 125: A schickt C die Tokens 3-5, setzt Herausgeber-Daten fuer 1-10 und macht D zum Delegierten
        let (ns_id, ns, _) = omni_tx(&mut a_coin, &p_nsend(6, 3, 5), Some(kc));
        let (nd_id, nd, _) = omni_tx(&mut a_coin, &p_ndata(6, 1, 10, 1, "iss"), None);
        let (dl_id, dl, _) = omni_tx(&mut a_coin, &p_prop(73, 6), Some(kd));
        let (h, id) = mine(&[(ns_id, ns), (nd_id, nd), (dl_id, dl)], 125, next_time());
        wait_index(rpc_port, &cookie, h, &id);
        ids4.extend([("5 NFT an C", ns_id), ("201 Herausgeber-Daten", nd_id), ("73 Delegierter D", dl_id)]);
        // 126: D friert C ein ... und eine laengere Abzweigung ab 125 nimmt das zurueck (in Omni Core volles Neu-Einlesen)
        let d_before_fz = d_coin.clone();
        let (fz1_id, fz1, _) = omni_tx(&mut d_coin, &p_freeze(6, &keys[kc].hash), None);
        let (h, id) = mine(&[(fz1_id, fz1)], 126, next_time());
        wait_index(rpc_port, &cookie, h, &id);
        node.lock().unwrap().fork_at(125);
        mine(&[], 1126, next_time());
        let (h, id) = mine(&[], 1127, next_time());
        wait_index(rpc_port, &cookie, h, &id);
        println!("chaind: vierte Reorg (ueber ein Einfrieren), Index an {h}");
        d_coin = d_before_fz;
        // 128: D friert C noch einmal ein (dieselbe Transaktion); bis 130 (die Aktivierung von Feature 8)
        let (fz2_id, fz2, _) = omni_tx(&mut d_coin, &p_freeze(6, &keys[kc].hash), None);
        let (h, id) = mine(&[(fz2_id, fz2)], 128, next_time());
        wait_index(rpc_port, &cookie, h, &id);
        ids4.push(("185 Einfrieren", fz2_id));
        mine(&[], 129, next_time());
        let (h, id) = mine(&[], 130, next_time());
        wait_index(rpc_port, &cookie, h, &id);
        (create_id, s1_id, s2_id, all_id, x_id, buy_id, ids, g2_id, ids3, md_id, p1_id, p2_id, ids4, fz1_id)
    }));
    // chaind beenden (wie die Box: TERM, dann warten)
    let _ = std::process::Command::new("kill").arg(child.id().to_string()).status();
    let t = Instant::now();
    while child.try_wait().ok().flatten().is_none() {
        if t.elapsed() > Duration::from_secs(60) {
            let _ = child.kill();
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    let (create_id, s1_id, s2_id, all_id, x_id, buy_id, ids, g2_id, ids3, md_id, p1_id, p2_id, ids4, fz1_id) = match result {
        Ok(r) => r,
        Err(_) => {
            eprintln!("FEHLER, chaind.log: {}", work.join("chaind.log").display());
            std::process::exit(1);
        }
    };

    // Den Omni-Stand aus dem Index von chaind lesen
    let omni = Arc::new(OmniSink::new(&OMNI_BTCREGTEST));
    let _i = chaind_ltc::Index::open_with(&idx, vec![omni.clone() as Arc<dyn chaind_core::sink::BlockSink>]).unwrap();
    let ad = |k: usize| addr(&keys[k].hash);
    let mut fails = 0;
    let mut check = |what: &str, got: Value, want: Value| {
        let ok = got == want;
        println!("{} {what}: {got}{}", if ok { "OK  " } else { "FAIL" }, if ok { String::new() } else { format!(" (erwartet {want})") });
        if !ok {
            fails += 1;
        }
    };
    let bal = |k: usize, p: u32| json!(omni.balance(&ad(k), p).unwrap());
    let code = |id: &Hash256| omni.transaction(&id.to_hex()).unwrap().map(|r| r["code"].clone()).unwrap_or(Value::Null);
    check("Kauf ist keine Omni-Transaktion", json!(omni.transaction(&buy_id.to_hex()).unwrap().is_some()), json!(false));
    check("Property 3 angelegt", code(&create_id), json!(0));
    check("Property 3 Herausgeber", omni.property(3).unwrap().map(|p| p["issuer"].clone()).unwrap_or(Value::Null), json!(ad(ka)));
    check("Versand 2,5 OMNI", code(&s1_id), json!(0));
    check("Versand 100 #3", code(&s2_id), json!(0));
    check("Send All", code(&all_id), json!(0));
    check("Send All, Anzahl", omni.transaction(&all_id.to_hex()).unwrap().map(|r| r["amount"].clone()).unwrap_or(Value::Null), json!(2));
    check("Versand an D nach der Reorg weg", json!(omni.transaction(&x_id.to_hex()).unwrap().is_some()), json!(false));
    // 3a, mit dem, was 3b danach bewegt hat (A: 10 OMNI an D, 1 Einheit STO-Gebuehr, 10 #3 per STO an C) und 3c (A: 10 OMNI
    // im Angebot; C: 0,5 OMNI aus dem Treffer; D: -0,5 OMNI im Treffer, +3 OMNI gekauft)
    check("A OMNI", bal(ka, OMNI), json!(100_000_000_000i64 - 250_000_000 - 1_000_000_000 - 1 - 1_000_000_000));
    check("A TOMNI", bal(ka, TOMNI), json!(100_000_000_000i64));
    check("A #3", bal(ka, 3), json!(100_000_000_000_000i64 - 10_000_000_000 - 1_000_000_000));
    check("B OMNI", bal(kb, OMNI), json!(0));
    check("B #3", bal(kb, 3), json!(0));
    check("C OMNI", bal(kc, OMNI), json!(250_000_000 + 100_000_000 + 50_000_000));
    check("C #3", bal(kc, 3), json!(11_000_000_000i64 - 500_000_000));
    check("D OMNI", bal(kd, OMNI), json!(900_000_000 - 50_000_000 + 300_000_000));
    // 3b
    for (what, id) in &ids {
        check(what, code(id), json!(0));
    }
    check("Zuteilung von B nach der Reorg weg", json!(omni.transaction(&g2_id.to_hex()).unwrap().is_some()), json!(false));
    check("D #5 (Crowdsale-Kauf)", bal(kd, 5), json!(10_000_000_000i64));
    check("C #5 (Herausgeber 10 %)", bal(kc, 5), json!(1_000_000_000));
    check("#5 geschlossen", omni.property(5).unwrap().map(|p| p["close_early"].clone()).unwrap_or(Value::Null), json!(true));
    check("C ohne Crowdsale", json!(omni.crowdsale(&ad(kc)).unwrap().is_some()), json!(false));
    check("D #4", bal(kd, 4), json!(30));
    check("#4 Einheiten", json!(omni.units(4).unwrap()), json!(30));
    check("#4 Herausgeber", omni.property(4).unwrap().map(|p| p["issuer"].clone()).unwrap_or(Value::Null), json!(ad(kb)));
    check("STO: C bekam alles", omni.transaction(&ids[6].1.to_hex()).unwrap().map(|r| r["sto"]["receivers"].clone()).unwrap_or(Value::Null), json!([json!([ad(kc), 1_000_000_000])]));
    // 3c
    for (what, id) in &ids3 {
        check(what, code(id), json!(0));
    }
    let tal = |k: usize, p: u32| json!(omni.tally(&ad(k), p).unwrap());
    let md = omni.transaction(&md_id.to_hex()).unwrap().unwrap_or(Value::Null);
    check("MetaDEx-Treffer D: bezahlt, bekommen", json!([md["matches"][0]["paid"], md["matches"][0]["received"]]), json!([50_000_000, 500_000_000]));
    let p1 = omni.transaction(&p1_id.to_hex()).unwrap().unwrap_or(Value::Null);
    check("DEx-Zahlung 0,03 BTC kauft", json!([p1["type"], p1["purchases"][0]["amount"]]), json!(["dex_payment", 300_000_000]));
    check("DEx-Zahlung nach der Reorg weg", json!(omni.transaction(&p2_id.to_hex()).unwrap().is_some()), json!(false));
    check("A OMNI Plaetze (Rest der Annahme zurueck im Angebot)", tal(ka, OMNI), json!([98_749_999_999i64 - 1_000_000_000, 700_000_000, 0, 0]));
    check("A Angebot steht", omni.offer(&ad(ka), OMNI).unwrap().map(|o| o["amount"].clone()).unwrap_or(Value::Null), json!(1_000_000_000));
    check("D Annahme abgelaufen", json!(omni.accept(&ad(ka), OMNI, &ad(kd)).unwrap().is_some()), json!(false));
    check("D #3", bal(kd, 3), json!(500_000_000));
    check("C #3 Plaetze (Order storniert)", tal(kc, 3), json!([10_500_000_000i64, 0, 0, 0]));
    check("MetaDEx-Buch leer", json!(omni.orders().unwrap().len()), json!(0));
    // 3d
    for (what, id) in &ids4 {
        check(what, code(id), json!(0));
    }
    let ranges = |p: u32, ty: u8| json!(omni.nft_ranges(p, ty).unwrap());
    check("#6 Eigentuemer-Bereiche", ranges(6, b'R'), json!([[1, 2, ad(ka)], [3, 5, ad(kc)], [6, 10, ad(ka)]]));
    check("#6 Zuteilungsdaten", ranges(6, b'G'), json!([[1, 10, "E2E"]]));
    check("#6 Herausgeber-Daten", ranges(6, b'I'), json!([[1, 10, "iss"]]));
    check("A #6, C #6", json!([bal(ka, 6), bal(kc, 6)]), json!([7, 3]));
    check("#6 Delegierter", omni.property(6).unwrap().map(|p| p["delegate"].clone()).unwrap_or(Value::Null), json!(ad(kd)));
    // dieselbe Transaktion (D's Muenze von vor der Reorg) steht jetzt in 128; der Eintrag aus 126 ist weg
    check("Einfrieren nach der Reorg in 128", omni.transaction(&fz1_id.to_hex()).unwrap().map(|r| r["block"].clone()).unwrap_or(Value::Null), json!(128));
    check("C #6 eingefroren", json!(omni.frozen(&ad(kc), 6).unwrap()), json!(true));
    check("#6 Einfrieren erlaubt ab", json!(omni.freezing(6).unwrap()), json!([124]));
    let acts = omni.activations().unwrap();
    check("Feature 8 aktiv ab 130", json!([acts["params"]["8"].clone(), acts["completed"].as_array().map(|c| c.iter().any(|x| x["feature"] == 8))]), json!([130, true]));
    // Dev-OMNI: an Exodus, so viel wie die spaeteste Blockzeit hergibt (calculate_and_update_devmsc)
    let latest = node.lock().unwrap().active.iter().map(|(_, h)| h.time).max().unwrap();
    let years = (latest - 1_377_993_874) as f64 / 31_556_926.0;
    let dev = (5_631_623_576_222f64 * (1.0 - 0.5f64.powf(years))).abs().round() as i64;
    check("Exodus Dev-OMNI", json!(omni.balance(OMNI_BTCREGTEST.exodus, OMNI).unwrap()), json!(dev));
    println!("Konsens-Hash an {}: {}", node.lock().unwrap().height(), omni.consensus_hash().unwrap());
    if fails > 0 {
        eprintln!("{fails} FEHLER, chaind.log: {}", work.join("chaind.log").display());
        std::process::exit(1);
    }
    println!("alles gut");
}
