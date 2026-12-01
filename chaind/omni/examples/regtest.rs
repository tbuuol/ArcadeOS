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
        let (x_id, x, _) = omni_tx(&mut a_coin, &p_send(OMNI, COIN), Some(kd));
        let (h, id) = mine(&[(x_id, x)], 106, next_time());
        wait_index(rpc_port, &cookie, h, &id);
        node.lock().unwrap().fork_at(105);
        mine(&[], 1106, next_time());
        let (h, id) = mine(&[], 1107, next_time());
        wait_index(rpc_port, &cookie, h, &id);
        println!("chaind: Reorg auf die Abzweigung, Index an {h}");
        (create_id, s1_id, s2_id, all_id, x_id, buy_id)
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
    let (create_id, s1_id, s2_id, all_id, x_id, buy_id) = match result {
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
    check("A OMNI", bal(ka, OMNI), json!(100_000_000_000i64 - 250_000_000));
    check("A TOMNI", bal(ka, TOMNI), json!(100_000_000_000i64));
    check("A #3", bal(ka, 3), json!(100_000_000_000_000i64 - 10_000_000_000));
    check("B OMNI", bal(kb, OMNI), json!(0));
    check("B #3", bal(kb, 3), json!(0));
    check("C OMNI", bal(kc, OMNI), json!(250_000_000));
    check("C #3", bal(kc, 3), json!(10_000_000_000i64));
    check("D OMNI", bal(kd, OMNI), json!(0));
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
