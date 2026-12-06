//! Die omni_*-Methoden Ende-zu-Ende auf einem privaten Litecoin-Regtest mit OmniLite-Regeln (Omni-UI-Plan 2026-12-06).
//!
//!   cargo run --release --example ltcregtest -- <chaind-Programm> <leeres Arbeitsverzeichnis>
//!
//! Wie examples/regtest.rs ist das Werkzeug selbst die Kette (scrypt-Bloecke mit Regtest-Schwierigkeit, signierte
//! P2PKH-Transaktionen ueber das P2P-Protokoll an ein echtes chaind mit eigener Kettenliste: nur ltcregtest, nur
//! 127.0.0.1, alles im Arbeitsverzeichnis). Jede Omni-Transaktion geht den Weg der Arcade-Seite:
//! omni_createpayload_* -> Class-C-Transaktion (unsigniert) -> omni_dryrun -> signieren -> Block -> omni_gettransaction;
//! der Trockenlauf muss genau das sagen, was der Block dann eintraegt (gueltig, Grund, Typ). Eine Transaktion je Block.
//! Eine DEx-Zahlung gibt es auf diesem Regtest nicht (Exodus ist P2SH, die Klasse-A-Marke zaehlt nur als P2PKH).
//! Am Ende einige Lese-Methoden gegen die erwarteten Werte.

use arcade_chain::hash::{hash160, merkle_root, sha256d};
use arcade_chain::p2p::{encode_message, read_message, version_payload};
use arcade_chain::params::LITECOIN_REGTEST;
use arcade_chain::pow::{meets_target, pow_hash, PowAlgo};
use arcade_chain::{Hash256, Header};
use chaind_omni::params::OMNILITE_LTCREGTEST;
use k256::ecdsa::signature::hazmat::PrehashSigner;
use k256::ecdsa::{Signature, SigningKey};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const P: &arcade_chain::params::ChainParams = &LITECOIN_REGTEST;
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

fn p2sh(h: &[u8; 20]) -> Vec<u8> {
    let mut s = vec![0xa9, 20];
    s.extend(h);
    s.push(0x87);
    s
}

fn addr(h: &[u8; 20]) -> String {
    chaind_omni::base58::encode_check(P.p2pkh_version, h)
}

fn varint(v: &mut Vec<u8>, n: u64) {
    arcade_chain::encode::write_varint(v, n);
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
}

#[derive(Clone)]
struct Coin {
    txid: Hash256,
    vout: u32,
    value: u64,
    /// der Schluessel (Index in den Schluesseln), dem sie gehoert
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

/// Unsigniert: leere scriptSigs (so schickt die Arcade-Seite sie an omni_dryrun)
fn unsigned(ins: &[Coin], outs: &[(u64, Vec<u8>)]) -> Vec<u8> {
    let parts: Vec<(Hash256, u32, Vec<u8>)> = ins.iter().map(|c| (c.txid, c.vout, vec![])).collect();
    serialize(&parts, outs)
}

/// Signiert (P2PKH, SIGHASH_ALL)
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
    if d.len() < 76 {
        s.push(d.len() as u8);
    } else {
        s.extend([0x4c, d.len() as u8]);
    }
    s.extend(d);
    s
}

/// Aktivierung (Typ 65534, Version 65535): Feature, Block, Mindestversion (keine createpayload-Methode dafuer)
fn p_act(feature: u16, block: u32, min_version: u32) -> Vec<u8> {
    let mut p = vec![0xff, 0xff, 0xff, 0xfe];
    p.extend(feature.to_be_bytes());
    p.extend(block.to_be_bytes());
    p.extend(min_version.to_be_bytes());
    p
}

// ------------------------------------------------------------------ Die Kette (das Werkzeug ist der Peer)

struct Node {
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

    /// Ein Block auf die Spitze: Coinbase (Subvention, Halbierung alle 150) an `to`, dann `txs`; scrypt unter dem Ziel
    fn mine(&mut self, time: u32, to: &[u8; 20], txs: &[(Hash256, Vec<u8>)]) -> (Hash256, Coin) {
        let h = self.height() + 1;
        let mut cbs = vec![0x04];
        cbs.extend(h.to_le_bytes());
        let value = (50 * COIN) >> (h / 150);
        let cb = serialize(&[(Hash256::ZERO, 0xffff_ffff, cbs)], &[(value, p2pkh(to))]);
        let cb_id = sha256d(&cb);
        let mut ids = vec![cb_id];
        ids.extend(txs.iter().map(|t| t.0));
        let mut header = Header { version: 0x2000_0000, prev: self.active.last().unwrap().0, merkle_root: merkle_root(&ids), time, bits: 0x207f_ffff, nonce: 0 };
        while !meets_target(&pow_hash(PowAlgo::Scrypt, &header.encode()), header.bits) {
            header.nonce += 1;
        }
        let id = P.block_id(&header);
        let mut raw = header.encode().to_vec();
        varint(&mut raw, ids.len() as u64);
        raw.extend(&cb);
        for (_, t) in txs {
            raw.extend(t);
        }
        self.raw.insert(id, raw);
        self.active.push((id, header));
        (id, Coin { txid: cb_id, vout: 0, value, owner: usize::MAX })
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
                // Litecoin will Peers mit MWEB-Daten (NODE_MWEB); die Bloecke hier haben keine (MWEB nie aktiv)
                let mut v = version_payload(P, None, h, false);
                v[4..12].copy_from_slice(&(1u64 | 8 | 1 << 24).to_le_bytes());
                send(&mut s, "version", &v).and_then(|_| send(&mut s, "verack", &[]))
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
                    res = match (kind & 0x1fff_ffff, raw) {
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
            s.push(if i <= c.len() { A[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    s
}

/// Ein Aufruf: Ok(result) oder Err((code, message)); None, wenn chaind nicht antwortet
fn rpc(port: u16, cookie: &Path, method: &str, params: Value) -> Option<Result<Value, (i64, String)>> {
    let auth = b64(std::fs::read_to_string(cookie).ok()?.trim().as_bytes());
    let body = json!({"method": method, "params": params, "id": 1}).to_string();
    let mut s = TcpStream::connect(("127.0.0.1", port)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(30))).ok()?;
    write!(s, "POST / HTTP/1.1\r\nHost: x\r\nAuthorization: Basic {auth}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    let v: Value = serde_json::from_str(out.split("\r\n\r\n").nth(1)?).ok()?;
    if v["error"].is_object() {
        return Some(Err((v["error"]["code"].as_i64().unwrap_or(0), v["error"]["message"].as_str().unwrap_or_default().to_string())));
    }
    Some(Ok(v["result"].clone()))
}

/// Warten, bis der Index von chaind an `height` ist (und die Spitze `id` hat)
fn wait_index(port: u16, cookie: &Path, probe: &str, height: u32, id: &Hash256) {
    let t = Instant::now();
    loop {
        let at = rpc(port, cookie, "getaddresscoins", json!([probe, false])).and_then(|r| r.ok()).and_then(|v| v["height"].as_u64());
        let tip = rpc(port, cookie, "getbestblockhash", json!([])).and_then(|r| r.ok()).and_then(|v| v.as_str().map(String::from));
        if at == Some(height as u64) && tip.as_deref() == Some(id.to_hex().as_str()) {
            return;
        }
        if t.elapsed() > Duration::from_secs(180) {
            panic!("chaind kam nicht an Block {height} ({}): Index {at:?}, Spitze {tip:?}", id.to_hex());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

// ------------------------------------------------------------------ Der Ablauf

/// Ein Schritt: wer, was (createpayload-Methode und Parameter oder eine fertige Nutzlast), an wen
struct Step {
    what: &'static str,
    from: usize,
    to: Option<usize>,
    method: &'static str,
    params: Value,
    payload: Option<Vec<u8>>,
    /// erwartet gueltig? (None: nur Trockenlauf == Block)
    valid: Option<bool>,
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 3 {
        eprintln!("ltcregtest <chaind-Programm> <leeres Arbeitsverzeichnis>");
        std::process::exit(2);
    }
    let (chaind, work) = (PathBuf::from(&a[1]), PathBuf::from(&a[2]));
    assert!(!work.exists() || std::fs::read_dir(&work).unwrap().next().is_none(), "das Arbeitsverzeichnis muss leer sein");
    let keys: Vec<Key> = (1..=5).map(key).collect();
    let (ka, kb, kc, kd, km) = (0usize, 1usize, 2usize, 3usize, 4usize);
    let ad = |k: usize| addr(&keys[k].hash);
    let exodus: [u8; 20] = chaind_omni::base58::decode_check(OMNILITE_LTCREGTEST.exodus).unwrap()[1..21].try_into().unwrap();
    let node = Arc::new(Mutex::new(Node::new()));
    let (p1, p2) = (listen(node.clone()), listen(node.clone()));
    let rpc_port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as u32;
    // die Blockzeiten enden kurz vor jetzt: der Trockenlauf rechnet mit max(Spitze, jetzt)
    let mut time = now - 200 * 10;
    let mut next_time = || {
        time += 10;
        time
    };

    // 101 Bloecke: 1-4 an A-D, der Rest an den Miner M
    let mut coins: Vec<Coin> = Vec::new();
    {
        let mut n = node.lock().unwrap();
        for h in 1..=101u32 {
            let owner = if h <= 4 { h as usize - 1 } else { km };
            let (_, mut c) = n.mine(next_time(), &keys[owner].hash, &[]);
            if h <= 4 {
                c.owner = owner;
                coins.push(c);
            }
        }
    }

    let data = work.join("data");
    std::fs::create_dir_all(data.join("ltcregtest")).unwrap();
    std::fs::write(work.join("chains.list"), "ltcregtest = ltc\n").unwrap();
    let idx = work.join("idx");
    std::fs::write(
        data.join("ltcregtest/chain.conf"),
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
    let probe = ad(km);
    let fails = Arc::new(Mutex::new(0u32));
    let check = |what: &str, got: Value, want: Value| {
        let ok = got == want;
        println!("{} {what}: {got}{}", if ok { "OK  " } else { "FAIL" }, if ok { String::new() } else { format!(" (erwartet {want})") });
        if !ok {
            *fails.lock().unwrap() += 1;
        }
    };
    let call = |m: &str, p: Value| rpc(rpc_port, &cookie, m, p).unwrap_or_else(|| panic!("{m}: keine Antwort"));
    let ok = |m: &str, p: Value| call(m, p.clone()).unwrap_or_else(|e| panic!("{m} {p}: {e:?}"));

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let tip = node.lock().unwrap().active[101].0;
        wait_index(rpc_port, &cookie, &probe, 101, &tip);
        println!("chaind: Init fertig, Index an 101");
        let mut mine = |txs: &[(Hash256, Vec<u8>)]| {
            let (h, id) = {
                let mut n = node.lock().unwrap();
                let t = next_time();
                let (id, _) = n.mine(t, &keys[km].hash, txs);
                (n.height(), id)
            };
            wait_index(rpc_port, &cookie, &probe, h, &id);
            h
        };
        let mut coins = coins.clone();
        let deadline = now as u64 + 10_000_000;
        // FREEDEX (15) ist auf Regtest aus: jeder darf es aktivieren (5-10 Bloecke voraus); danach jede Property auf dem DEx
        let act_at = 102 + 8;
        let st = |what, from, to, method, params: Value, valid| Step { what, from, to, method, params, payload: None, valid };
        let steps: Vec<Step> = vec![
            Step { what: "65534 Aktivierung FREEDEX", from: ka, to: None, method: "", params: json!([]), payload: Some(p_act(15, act_at, 0)), valid: Some(true) },
            st("50 feste Property #3", ka, None, "issuancefixed", json!([1, 2, 0, "Cat", "Sub", "E2E", "http://x", "d", "1000000"]), Some(true)),
            st("0 Versand 100 #3 an B", ka, Some(kb), "simplesend", json!([3, "100"]), Some(true)),
            st("4 Send All B an C", kb, Some(kc), "sendall", json!([1]), Some(true)),
            st("3 STO (OmniLite: keine OMNI fuer die Gebuehr)", ka, None, "sto", json!([3, "1"]), Some(false)),
            st("54 verwaltete #4", ka, None, "issuancemanaged", json!([1, 1, 0, "Cat", "Sub", "Man", "", ""]), Some(true)),
            st("55 Zuteilung 1000 #4 an B", ka, Some(kb), "grant", json!([4, "1000", "g"]), Some(true)),
            st("56 Ruecknahme 100 #4 durch B", kb, None, "revoke", json!([4, "100"]), Some(true)),
            st("71 Einfrieren erlauben #4", ka, None, "enablefreezing", json!([4]), Some(true)),
            st("51 Crowdsale #5 fuer #3", ka, None, "issuancecrowdsale", json!([1, 2, 0, "Cat", "Sub", "Sale", "", "", 3, "10", deadline, 0, 10]), Some(true)),
            st("0 Teilnahme C an A (10 #3)", kc, Some(ka), "simplesend", json!([3, "10"]), Some(true)),
            st("53 Crowdsale schliessen", ka, None, "closecrowdsale", json!([5]), Some(true)),
            st("20 DEx-Angebot neu (10 #3 fuer 0,5)", ka, None, "dexsell", json!([3, "10", "0.5", 10, "0.0001", 1]), Some(true)),
            st("20 DEx-Angebot aendern (20 #3 fuer 1)", ka, None, "dexsell", json!([3, "20", "1", 10, "0.0001", 2]), Some(true)),
            st("22 Annahme C: 5 #3", kc, Some(ka), "dexaccept", json!([3, "5"]), Some(true)),
            Step { what: "DEx-Zahlung (Klasse A)", from: kc, to: Some(ka), method: "pay", params: json!(25_000_000), payload: None, valid: None },
            st("20 DEx-Angebot zurueckziehen", ka, None, "dexsell", json!([3, "0", "0", 0, "0", 3]), Some(true)),
            st("54 eindeutige #6", ka, None, "issuancemanaged", json!([1, 5, 0, "Cat", "Sub", "Nft", "", ""]), Some(true)),
            st("55 NFT-Zuteilung 10", ka, None, "grant", json!([6, "10", "g"]), Some(true)),
            st("5 NFT 3-5 an B", ka, Some(kb), "sendnonfungible", json!([6, 3, 5]), Some(true)),
            st("201 Halter-Daten B fuer 3", kb, None, "setnonfungibledata", json!([6, 3, 3, false, "h"]), Some(true)),
            st("185 B einfrieren (#4)", ka, None, "freeze", json!([ad(kb), 4, "1"]), Some(true)),
            st("186 B auftauen (#4)", ka, None, "unfreeze", json!([ad(kb), 4, "1"]), Some(true)),
            st("72 Einfrieren verbieten #4", ka, None, "disablefreezing", json!([4]), Some(true)),
            st("200 beliebige Daten", ka, None, "anydata", json!(["646578782032303230"]), Some(true)),
            st("0 ungueltig: B hat zu wenig #3", kb, Some(kd), "simplesend", json!([3, "999999"]), Some(false)),
            st("70 #4 an D", ka, Some(kd), "changeissuer", json!([4]), Some(true)),
        ];
        let mut txids: Vec<(&str, Hash256)> = Vec::new();
        for s in &steps {
            let from = coins[s.from].clone();
            // Nutzlast ueber createpayload (wie die Seite), sonst fertig
            let mut outs: Vec<(u64, Vec<u8>)> = Vec::new();
            if s.method == "pay" {
                // Class A ohne Paket: Exodus-Marke, Zahlung an den Verkaeufer
                outs.push((546, p2sh(&exodus)));
                outs.push((s.params.as_u64().unwrap(), p2pkh(&keys[s.to.unwrap()].hash)));
            } else {
                let payload = match &s.payload {
                    Some(p) => p.clone(),
                    None => unhex(ok(&format!("omni_createpayload_{}", s.method), s.params.clone()).as_str().unwrap()),
                };
                outs.push((0, opreturn_omni(&payload)));
                if let Some(t) = s.to {
                    outs.push((546, p2pkh(&keys[t].hash)));
                }
            }
            let used: u64 = outs.iter().map(|o| o.0).sum();
            let change = from.value - used - FEE;
            outs.push((change, p2pkh(&keys[s.from].hash)));
            // Trockenlauf mit der unsignierten Transaktion
            let dry = call("omni_dryrun", json!([hex(&unsigned(&[from.clone()], &outs))]));
            let (id, raw) = sign(&keys, &[from.clone()], &outs);
            coins[s.from] = Coin { txid: id, vout: outs.len() as u32 - 1, value: change, owner: s.from };
            let h = mine(&[(id, raw)]);
            txids.push((s.what, id));
            if s.method == "pay" {
                // OmniLite-Regtest: Exodus (QMSH3...) ist P2SH, die Klasse-A-Marke zaehlt nur als P2PKH an Exodus
                // (GetEncodingClass): eine DEx-Zahlung gibt es hier nicht; sie ist eine gewoehnliche LTC-Zahlung
                check(&format!("{h} {}: keine Omni-Transaktion (Trockenlauf, Block)", s.what), json!([dry.as_ref().err().map(|e| e.0), call("omni_gettransaction", json!([id.to_hex()])).err().map(|e| e.0)]), json!([-5, -5]));
                continue;
            }
            let real = ok("omni_gettransaction", json!([id.to_hex()]));
            match &dry {
                Ok(d) => {
                    check(&format!("{h} {}: Trockenlauf == Block", s.what), json!([d["valid"], d["invalidreason"], d["type_int"]]), json!([real["valid"], real.get("invalidreason").cloned().unwrap_or(json!("")), real["type_int"]]));
                }
                Err(e) => check(&format!("{h} {}: Trockenlauf", s.what), json!(e), json!(null)),
            }
            if let Some(v) = s.valid {
                check(&format!("{h} {}: gueltig", s.what), real["valid"].clone(), json!(v));
            } else {
                println!("     {h} {}: gueltig {} {}", s.what, real["valid"], real["invalidreason"]);
            }
        }

        // ---- Lesen
        let info = ok("omni_getinfo", json!([]));
        check("getinfo Block", info["block"].clone(), json!(node.lock().unwrap().height()));
        let omni_steps = steps.iter().filter(|s| s.method != "pay").count();
        check("getinfo Transaktionen", info["totaltransactions"].clone(), json!(omni_steps));
        check("getbalance C #3 (100 - 10 Teilnahme; die Annahme lief ab)", ok("omni_getbalance", json!([ad(kc), 3]))["balance"].clone(), json!("90.00000000"));
        check("getbalance C #5 (Crowdsale 10 je Einheit)", ok("omni_getbalance", json!([ad(kc), 5]))["balance"].clone(), json!("100.00000000"));
        check("getproperty #4 Herausgeber", ok("omni_getproperty", json!([4]))["issuer"].clone(), json!(ad(kd)));
        check("getproperty #4 Einheiten", ok("omni_getproperty", json!([4]))["totaltokens"].clone(), json!("900"));
        let cr = ok("omni_getcrowdsale", json!([5, true]));
        check("getcrowdsale #5", json!([cr["active"], cr["closedearly"], cr["participanttransactions"].as_array().map(|a| a.len())]), json!([false, true, 1]));
        check("getactivecrowdsales", ok("omni_getactivecrowdsales", json!([])), json!([]));
        check("getactivedexsells", ok("omni_getactivedexsells", json!([])), json!([]));
        check("getgrants #4", json!(ok("omni_getgrants", json!([4]))["issuances"].as_array().map(|a| a.len())), json!(2));
        check("getnonfungibletokenranges #6", ok("omni_getnonfungibletokenranges", json!([6])), json!([
            {"address": ad(ka), "tokenstart": 1, "tokenend": 2, "amount": 2},
            {"address": ad(kb), "tokenstart": 3, "tokenend": 5, "amount": 3},
            {"address": ad(ka), "tokenstart": 6, "tokenend": 10, "amount": 5}
        ]));
        check("getnonfungibletokendata #6/3", ok("omni_getnonfungibletokendata", json!([6, 3]))[0]["holderdata"].clone(), json!("h"));
        let acts = ok("omni_getactivations", json!([]));
        check("FREEDEX aktiv", json!(acts["completedactivations"].as_array().map(|c| c.iter().any(|x| x["featureid"] == 15))), json!(true));
        let la = ok("omni_listtransactions", json!([ad(ka), 1000]));
        let na = steps.iter().filter(|s| s.method != "pay" && (s.from == ka || s.to == Some(ka))).count();
        check("listtransactions A (alle seine)", json!(la.as_array().map(|a| a.len())), json!(na));
        let lb = ok("omni_listtransactions", json!([ad(kb), 2, 1]));
        check("listtransactions B count 2 skip 1", json!(lb.as_array().map(|a| a.len())), json!(2));
        let blocks: Vec<Value> = ok("omni_listblockstransactions", json!([102, 1000])).as_array().cloned().unwrap_or_default();
        check("listblockstransactions", json!(blocks.len()), json!(omni_steps));
        let ch = ok("omni_getcurrentconsensushash", json!([]));
        println!("Konsens-Hash an {}: {}", ch["block"], ch["consensushash"]);
        check("getpayload 200", ok("omni_getpayload", json!([txids.iter().find(|(w, _)| w.starts_with("200")).unwrap().1.to_hex()])), json!({"payload": "000000c8646578782032303230", "payloadsize": 13}));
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
    let fails = *fails.lock().unwrap();
    if result.is_err() || fails > 0 {
        eprintln!("{fails} FEHLER{}, chaind.log: {}", if result.is_err() { " (abgebrochen)" } else { "" }, work.join("chaind.log").display());
        std::process::exit(1);
    }
    println!("alles gut");
}
