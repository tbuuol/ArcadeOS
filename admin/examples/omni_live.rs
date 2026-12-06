//! omni_live – Live-Testclient fuer /api/omni/* (OmniLite auf Litecoin-Testnet, tLTC).
//!
//! Verhaelt sich wie der Browser: meldet sich mit einem eigenen TEST-Konto an der oeffentlichen Seite an
//! (127.0.0.1:8091, wie hinter Caddy), holt Angebote von /api/omni/offer, signiert sie HIER mit dem eigenen
//! Test-Schluessel und schickt sie ueber /api/chainsend. Der Schluessel lebt nur in der Schluesseldatei dieses
//! Werkzeugs (Standard ./omni-live-keys.json, sonst $OMNI_LIVE_KEYS) – nie ein Wallet-Schluessel der Box.
//!
//! Bauen (Chroot):  cargo build --release --example omni_live
//! Aufruf:          target/release/examples/omni_live <befehl> ...
//!
//!   init <tag>              neue Test-Schluessel (ed25519-Login + secp256k1-Muenzschluessel) in die Schluesseldatei
//!   addresses               tLTC-Adressen (legacy P2PKH, nested P2SH-P2WPKH) und Konto-Adresse (Pepecoin-Testnet)
//!   signup                  Konto @tag auf der Box anlegen (Wallet-Blob nur im Format, nicht entschluesselbar)
//!   status | wallet         /api/omni/status, /api/omni/wallet fuer beide Adressen
//!   q <method> [json]       Lese-Methode, z. B.  q omni_getproperty '[2147483651]'
//!   offer '<json>' [--send] [--rate N]
//!                           ein Angebot bauen (fn, fromaddress, ... wie die Seite), signieren, Zeilen zeigen;
//!                           gesendet wird nur mit --send
//!   all [--send]            alle Funktionen der Reihe nach (siehe scenario()); wartet zwischen den Schritten auf Bloecke
//!
//! Braucht (siehe Bericht): ein Test-Konto auf der Box (signup, 5/h je IP), auf der nested Adresse ~0.05 tLTC,
//! auf der legacy Adresse ~0.02 tLTC (beide aus demselben Schluessel), chaind ltctest mit Omni-RPC.

use ed25519_dalek::{Signer, SigningKey as EdKey};
use k256::ecdsa::{signature::hazmat::PrehashSigner, Signature, SigningKey};
use ripemd::Ripemd160;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

const HOST: &str = "127.0.0.1:8091";
const PEPE_PKH: u8 = 113; // Konto-Adresse (Signup)
const TLTC_PKH: u8 = 111;
const TLTC_P2SH: u8 = 58;
const DEFAULT_RATE: f64 = 2.0; // sat/vByte; mindestens min_rate des Angebots

// ------------------------------------------------------------------ Hilfen

fn sha256(b: &[u8]) -> [u8; 32] {
    Sha256::digest(b).into()
}
fn dsha(b: &[u8]) -> [u8; 32] {
    sha256(&sha256(b))
}
fn hash160(b: &[u8]) -> [u8; 20] {
    Ripemd160::digest(sha256(b)).into()
}
fn b58check(ver: u8, h: &[u8]) -> String {
    let mut v = vec![ver];
    v.extend_from_slice(h);
    let c = dsha(&v);
    v.extend_from_slice(&c[..4]);
    bs58::encode(v).into_string()
}
fn varint(n: usize) -> Vec<u8> {
    match n {
        0..=0xfc => vec![n as u8],
        0xfd..=0xffff => vec![0xfd, n as u8, (n >> 8) as u8],
        _ => [vec![0xfe], (n as u32).to_le_bytes().to_vec()].concat(),
    }
}
fn push(b: &[u8]) -> Vec<u8> {
    [varint(b.len()), b.to_vec()].concat()
}
fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::getrandom(&mut b).expect("Zufall");
    b
}
fn die(msg: impl std::fmt::Display) -> ! {
    eprintln!("omni_live: {msg}");
    std::process::exit(1)
}

// ------------------------------------------------------------------ Schluessel

struct Keys {
    tag: String,
    ed: EdKey,
    coin: SigningKey,
}

impl Keys {
    fn path() -> String {
        std::env::var("OMNI_LIVE_KEYS").unwrap_or_else(|_| "omni-live-keys.json".into())
    }
    fn load() -> Keys {
        let p = Self::path();
        let v: Value = serde_json::from_str(&std::fs::read_to_string(&p).unwrap_or_else(|e| die(format!("{p}: {e} (erst: init <tag>)")))).unwrap_or_else(|e| die(e));
        let b = |k: &str| -> [u8; 32] { hex::decode(v[k].as_str().unwrap_or("")).ok().and_then(|x| x.try_into().ok()).unwrap_or_else(|| die(format!("{p}: {k}"))) };
        Keys { tag: v["tag"].as_str().unwrap_or("").into(), ed: EdKey::from_bytes(&b("ed25519")), coin: SigningKey::from_bytes((&b("secp256k1")).into()).unwrap_or_else(|e| die(e)) }
    }
    fn init(tag: &str) {
        let p = Self::path();
        if std::path::Path::new(&p).exists() {
            die(format!("{p} gibt es schon – nicht ueberschrieben"));
        }
        let coin = loop {
            if let Ok(k) = SigningKey::from_bytes((&random::<32>()).into()) {
                break k;
            }
        };
        let v = json!({"tag": tag, "ed25519": hex::encode(random::<32>()), "secp256k1": hex::encode(coin.to_bytes()),
            "note": "TEST keys of omni_live only (Litecoin testnet). Never put real funds here."});
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&p).unwrap_or_else(|e| die(e));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
        }
        f.write_all(serde_json::to_string_pretty(&v).unwrap().as_bytes()).unwrap_or_else(|e| die(e));
        println!("{p} angelegt.");
    }
    fn pubkey(&self) -> Vec<u8> {
        self.coin.verifying_key().to_encoded_point(true).as_bytes().to_vec()
    }
    fn h160(&self) -> [u8; 20] {
        hash160(&self.pubkey())
    }
    fn legacy(&self) -> String {
        b58check(TLTC_PKH, &self.h160())
    }
    fn redeem(&self) -> Vec<u8> {
        [vec![0x00, 0x14], self.h160().to_vec()].concat()
    }
    fn nested(&self) -> String {
        b58check(TLTC_P2SH, &hash160(&self.redeem()))
    }
    fn account(&self) -> String {
        b58check(PEPE_PKH, &self.h160())
    }
    fn ed_pub(&self) -> String {
        hex::encode(self.ed.verifying_key().to_bytes())
    }
}

// ------------------------------------------------------------------ Signieren (wie wallet.js signInputs)

fn der_sig(key: &SigningKey, hash: &[u8; 32]) -> Vec<u8> {
    let s: Signature = key.sign_prehash(hash).unwrap_or_else(|e| die(e));
    let s = s.normalize_s().unwrap_or(s);
    [s.to_der().as_bytes().to_vec(), vec![1]].concat()
}

struct In {
    txid_le: Vec<u8>,
    vout: u32,
    script: Vec<u8>,
    amount: u64,
    kind: String,
}

fn outpoint(i: &In) -> Vec<u8> {
    [i.txid_le.clone(), i.vout.to_le_bytes().to_vec()].concat()
}

/// BIP143-Signatur-Hash fuer P2WPKH (auch in P2SH verpackt); Sequenz immer 0xffffffff
fn bip143(version: u32, ins: &[In], outs: &[u8], locktime: u32, idx: usize, h160: &[u8; 20], amount: u64, seq: u32) -> [u8; 32] {
    let prevouts: Vec<u8> = ins.iter().flat_map(outpoint).collect();
    let seqs: Vec<u8> = ins.iter().flat_map(|_| seq.to_le_bytes()).collect();
    let code = [vec![0x19, 0x76, 0xa9, 0x14], h160.to_vec(), vec![0x88, 0xac]].concat();
    dsha(&[version.to_le_bytes().to_vec(), dsha(&prevouts).to_vec(), dsha(&seqs).to_vec(), outpoint(&ins[idx]), code,
        amount.to_le_bytes().to_vec(), seq.to_le_bytes().to_vec(), dsha(outs).to_vec(), locktime.to_le_bytes().to_vec(), 1u32.to_le_bytes().to_vec()].concat())
}

/// Signiert ein Angebot (tx wie /api/omni/offer); Rueckgabe (hex, vsize)
fn sign(tx: &Value, keys: &Keys) -> (String, usize) {
    let version = tx["version"].as_u64().unwrap_or(2) as u32;
    let locktime = tx["locktime"].as_u64().unwrap_or(0) as u32;
    let seq = 0xffff_ffffu32;
    let ins: Vec<In> = tx["inputs"].as_array().unwrap_or_else(|| die("tx ohne inputs")).iter().map(|i| {
        let mut t = hex::decode(i["txid"].as_str().unwrap_or("")).unwrap_or_else(|_| die("txid"));
        t.reverse();
        In { txid_le: t, vout: i["vout"].as_u64().unwrap_or(0) as u32, script: hex::decode(i["script"].as_str().unwrap_or("")).unwrap_or_default(),
            amount: i["amount"].as_u64().unwrap_or(0), kind: i["kind"].as_str().unwrap_or("").into() }
    }).collect();
    let outs_list = tx["outputs"].as_array().unwrap_or_else(|| die("tx ohne outputs"));
    let mut outs = varint(outs_list.len());
    for o in outs_list {
        let s = hex::decode(o["script"].as_str().unwrap_or("")).unwrap_or_default();
        outs.extend(o["value"].as_u64().unwrap_or(0).to_le_bytes());
        outs.extend(push(&s));
    }
    let h = keys.h160();
    let pk = keys.pubkey();
    let p2pkh = [vec![0x76, 0xa9, 0x14], h.to_vec(), vec![0x88, 0xac]].concat();
    let p2sh = [vec![0xa9, 0x14], hash160(&keys.redeem()).to_vec(), vec![0x87]].concat();
    let segwit = ins.iter().any(|i| i.kind != "legacy");
    let (mut scripts, mut wits) = (Vec::new(), Vec::new());
    for (n, i) in ins.iter().enumerate() {
        match i.kind.as_str() {
            "legacy" if i.script == p2pkh => {
                let mut pre = version.to_le_bytes().to_vec();
                pre.extend(varint(ins.len()));
                for (j, x) in ins.iter().enumerate() {
                    pre.extend(outpoint(x));
                    pre.extend(if j == n { push(&x.script) } else { vec![0] });
                    pre.extend(seq.to_le_bytes());
                }
                pre.extend(&outs);
                pre.extend(locktime.to_le_bytes());
                pre.extend(1u32.to_le_bytes());
                scripts.push([push(&der_sig(&keys.coin, &dsha(&pre))), push(&pk)].concat());
                wits.push(vec![0]);
            }
            "nested" if i.script == p2sh => {
                let sig = der_sig(&keys.coin, &bip143(version, &ins, &outs[varint(outs_list.len()).len()..], locktime, n, &h, i.amount, seq));
                scripts.push(push(&keys.redeem()));
                wits.push([varint(2), push(&sig), push(&pk)].concat());
            }
            _ => die(format!("Eingabe {n} ({}) gehoert nicht zu diesem Test-Schluessel – nichts signiert", i.kind)),
        }
    }
    let mut body = varint(ins.len());
    for (i, s) in ins.iter().zip(&scripts) {
        body.extend(outpoint(i));
        body.extend(push(s));
        body.extend(seq.to_le_bytes());
    }
    body.extend(&outs);
    let base = [version.to_le_bytes().to_vec(), body.clone(), locktime.to_le_bytes().to_vec()].concat();
    if !segwit {
        return (hex::encode(&base), base.len());
    }
    let full = [version.to_le_bytes().to_vec(), vec![0, 1], body, wits.concat(), locktime.to_le_bytes().to_vec()].concat();
    (hex::encode(&full), (base.len() * 3 + full.len()).div_ceil(4))
}

// ------------------------------------------------------------------ HTTP (wie Caddy -> 8091)

struct Client {
    cookie: String,
}

impl Client {
    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> (u16, Value, Option<String>) {
        let mut s = TcpStream::connect(HOST).unwrap_or_else(|e| die(format!("{HOST}: {e}")));
        let _ = s.set_read_timeout(Some(Duration::from_secs(120)));
        let b = body.map(|v| v.to_string()).unwrap_or_default();
        let req = format!("{method} {path} HTTP/1.1\r\nHost: {HOST}\r\nX-Forwarded-For: 127.0.0.1\r\nContent-Type: application/json\r\nCookie: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", self.cookie, b.len());
        s.write_all(req.as_bytes()).unwrap_or_else(|e| die(e));
        let mut raw = Vec::new();
        let _ = s.read_to_end(&mut raw);
        let text = String::from_utf8_lossy(&raw);
        let (head, rest) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
        let code = head.split(' ').nth(1).and_then(|c| c.parse().ok()).unwrap_or(0);
        let chunked = head.to_ascii_lowercase().contains("transfer-encoding: chunked");
        let body = if chunked { dechunk(rest) } else { rest.to_string() };
        let set = head.lines().find_map(|l| l.strip_prefix("Set-Cookie: arcade=").map(|c| c.split(';').next().unwrap_or("").to_string()));
        (code, serde_json::from_str(&body).unwrap_or(json!({"raw": body})), set)
    }
    fn api(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
        let (c, v, _) = self.call(method, path, body);
        if c == 200 { Ok(v) } else { Err(format!("{path}: HTTP {c}: {}", v["error"].as_str().map(String::from).unwrap_or_else(|| v.to_string()))) }
    }
    fn signed_nonce(&self, k: &Keys) -> (String, String) {
        let ch = self.api("GET", "/api/challenge", None).unwrap_or_else(|e| die(e));
        let nonce = ch["nonce"].as_str().unwrap_or_else(|| die("keine nonce")).to_string();
        let msg = ch["message"].as_str().unwrap_or_else(|| die("keine message")).to_string();
        (nonce, hex::encode(k.ed.sign(msg.as_bytes()).to_bytes()))
    }
    fn login(k: &Keys) -> Client {
        let mut c = Client { cookie: String::new() };
        let (nonce, sig) = c.signed_nonce(k);
        let (code, v, set) = c.call("POST", "/api/login", Some(&json!({"pubkey": k.ed_pub(), "nonce": nonce, "sig": sig})));
        match (code, set) {
            (200, Some(tok)) if !tok.is_empty() => c.cookie = format!("arcade={tok}"),
            _ => die(format!("Login: HTTP {code}: {v} (erst: signup)")),
        }
        c
    }
}

fn dechunk(s: &str) -> String {
    let (mut out, mut rest) = (String::new(), s);
    while let Some((len, tail)) = rest.split_once("\r\n") {
        let n = usize::from_str_radix(len.trim(), 16).unwrap_or(0);
        if n == 0 || tail.len() < n {
            break;
        }
        out.push_str(&tail[..n]);
        rest = tail[n..].trim_start_matches("\r\n");
    }
    out
}

// ------------------------------------------------------------------ Befehle

fn signup(k: &Keys) {
    let c = Client { cookie: String::new() };
    let (nonce, sig) = c.signed_nonce(k);
    // Wallet-Blob nur im Format der Seite (blob_ok); ein Test-Konto meldet sich nie im Browser an
    let blob = json!({"kdf": "PBKDF2-SHA512", "iterations": 600000, "salt": hex::encode(random::<16>()), "nonce": hex::encode(random::<12>()), "sealed": hex::encode(random::<64>())});
    let body = json!({"tag": k.tag, "pubkey": k.ed_pub(), "address": k.account(), "coinpub": hex::encode(k.pubkey()), "nonce": nonce, "sig": sig, "blob": blob});
    match c.call("POST", "/api/signup", Some(&body)) {
        (200, _, _) => println!("@{} angelegt ({})", k.tag, k.account()),
        (code, v, _) => die(format!("signup: HTTP {code}: {v}")),
    }
}

fn print_lines(o: &Value) {
    for l in o["lines"].as_array().into_iter().flatten() {
        println!("  {:<28} {}", l[0].as_str().unwrap_or(""), l[1].as_str().unwrap_or(""));
    }
}

/// Angebot bauen und signieren wie die Seite (Gebuehr: mit 0 bauen, vByte messen, mit vByte x Satz + 1 neu bauen)
fn offer(c: &Client, k: &Keys, req: &Value, rate: f64, send: bool) -> Result<Option<String>, String> {
    let mut fee = 0u64;
    let (mut o, mut signed) = (Value::Null, (String::new(), 0usize));
    for _ in 0..5 {
        let mut r = req.clone();
        r["fee"] = json!(fee);
        // {"chain": ...} = gewoehnliche tLTC-Zahlung ueber /api/chainpay (Test: Muenzen zwischen den Adressen verteilen)
        let path = if r.get("chain").is_some() { "/api/chainpay" } else { "/api/omni/offer" };
        o = c.api("POST", path, Some(&r))?;
        // /api/chainpay nennt die Adressart nur einmal fuer das ganze Angebot, nicht je Eingang
        if let (Some(kind), Some(ins)) = (o["kind"].as_str().map(String::from), o["tx"]["inputs"].as_array_mut()) {
            for i in ins.iter_mut().filter(|i| i.get("kind").is_none()) {
                i["kind"] = json!(kind);
            }
        }
        let min_rate = o["min_rate"].as_f64().unwrap_or(1.0);
        signed = sign(&o["tx"], k);
        let want = (signed.1 as f64 * rate.max(min_rate)).ceil() as u64 + 1;
        if o["tx"]["fee"].as_u64().unwrap_or(0) >= want {
            break;
        }
        fee = want;
    }
    let d = &o["decoded"];
    println!("{} von {} ({}): dry run valid={} type={} type_int={}", o["fn"], o["from"], o["kind"], d["valid"], d["type"], d["type_int"]);
    print_lines(&o);
    println!("  outputs: {}", o["tx"]["outputs"]);
    println!("  inputs : {}  fee {} sat, {} vByte, payload {}", o["tx"]["inputs"].as_array().map(|a| a.len()).unwrap_or(0), o["tx"]["fee"], signed.1, o["payload"]);
    if !send {
        println!("  (nicht gesendet – mit --send senden)");
        return Ok(None);
    }
    let r = c.api("POST", "/api/chainsend", Some(&json!({"offer": o["offer"], "hex": signed.0})))?;
    let txid = r["txid"].as_str().unwrap_or("").to_string();
    println!("  gesendet: {txid}");
    Ok(Some(txid))
}

/// wartet, bis OmniLite die Transaktion in einem Block sieht (omni_gettransaction confirmations >= 1)
fn wait_block(c: &Client, txid: &str) -> Value {
    for n in 0..240 {
        if let Ok(t) = c.api("POST", "/api/omni/q", Some(&json!({"method": "omni_gettransaction", "params": [txid]}))) {
            if t["confirmations"].as_u64().unwrap_or(0) >= 1 {
                println!("  im Block: valid={} {}", t["valid"], t["invalidreason"].as_str().unwrap_or(""));
                return t;
            }
        }
        if n % 10 == 0 {
            println!("  warte auf Block …");
        }
        std::thread::sleep(Duration::from_secs(15));
    }
    die(format!("{txid}: nach 60 min nicht im Block"))
}

/// Der Ablauf von `all`: jede Sende-Funktion einmal, mit den eigenen beiden Adressen.
/// Property-IDs neuer Token liest der Ablauf aus der Transaktion (omni_gettransaction "propertyid").
fn scenario(c: &Client, k: &Keys, send: bool) {
    let (n, l) = (k.nested(), k.legacy());
    let rate = DEFAULT_RATE;
    let mut ok = 0;
    let mut fails: Vec<String> = Vec::new();
    // Schritt ausfuehren; liefert die bestaetigte Transaktion (oder Null ohne --send / bei Fehler)
    let mut step = |name: &str, req: Value| -> Value {
        println!("\n== {name}");
        match offer(c, k, &req, rate, send) {
            Ok(Some(txid)) => {
                ok += 1;
                wait_block(c, &txid)
            }
            Ok(None) => {
                ok += 1;
                Value::Null
            }
            Err(e) => {
                println!("  FEHLER: {e}");
                fails.push(format!("{name}: {e}"));
                Value::Null
            }
        }
    };
    let pid = |t: &Value, fallback: u64| t["propertyid"].as_u64().unwrap_or(fallback);
    let text = |s: &str| json!({"category": "Test", "subcategory": "omni_live", "name": s, "url": "", "data": "omni_live test"});
    let merge = |mut a: Value, b: Value| {
        for (key, v) in b.as_object().unwrap() {
            a[key] = v.clone();
        }
        a
    };
    // 1 fester Token (Test-Oekosystem 2, teilbar)
    let t = step("issuancefixed", merge(json!({"fn": "issuancefixed", "fromaddress": n, "ecosystem": 2, "type": 2, "previousid": 0, "amount": "1000"}), text("LiveFixed")));
    let fixed = pid(&t, 0);
    // 2 verwalteter Token, grant / revoke / Einfrieren / changeissuer
    let t = step("issuancemanaged", merge(json!({"fn": "issuancemanaged", "fromaddress": n, "ecosystem": 2, "type": 2, "previousid": 0}), text("LiveManaged")));
    let managed = pid(&t, 0);
    step("grant", json!({"fn": "grant", "fromaddress": n, "toaddress": "", "propertyid": managed, "amount": "500", "grantdata": "omni_live"}));
    step("revoke", json!({"fn": "revoke", "fromaddress": n, "propertyid": managed, "amount": "100", "memo": "omni_live"}));
    step("send (nested -> legacy)", json!({"fn": "send", "fromaddress": n, "toaddress": l, "propertyid": managed, "amount": "50"}));
    step("enablefreezing", json!({"fn": "enablefreezing", "fromaddress": n, "propertyid": managed}));
    step("freeze", json!({"fn": "freeze", "fromaddress": n, "toaddress": l, "propertyid": managed, "amount": "1"}));
    step("unfreeze", json!({"fn": "unfreeze", "fromaddress": n, "toaddress": l, "propertyid": managed, "amount": "1"}));
    step("disablefreezing", json!({"fn": "disablefreezing", "fromaddress": n, "propertyid": managed}));
    // 3 Senden mit Gebuehren-Adresse, send to owners, sendall
    step("funded_send (legacy, fee by nested)", json!({"fn": "funded_send", "fromaddress": l, "toaddress": n, "propertyid": managed, "amount": "10", "feeaddress": n}));
    step("sto", json!({"fn": "sto", "fromaddress": n, "propertyid": fixed, "amount": "1", "distributionproperty": managed}));
    step("send fixed (nested -> legacy)", json!({"fn": "send", "fromaddress": n, "toaddress": l, "propertyid": fixed, "amount": "5"}));
    step("sendall (legacy -> nested)", json!({"fn": "sendall", "fromaddress": l, "toaddress": n, "ecosystem": 2}));
    step("send fixed again (nested -> legacy)", json!({"fn": "send", "fromaddress": n, "toaddress": l, "propertyid": fixed, "amount": "5"}));
    step("funded_sendall (legacy, fee by nested)", json!({"fn": "funded_sendall", "fromaddress": l, "toaddress": n, "ecosystem": 2, "feeaddress": n}));
    step("changeissuer (managed -> legacy)", json!({"fn": "changeissuer", "fromaddress": n, "toaddress": l, "propertyid": managed}));
    // 4 nicht-fungible Token
    let t = step("issuancemanaged (NFT)", merge(json!({"fn": "issuancemanaged", "fromaddress": n, "ecosystem": 2, "type": 5, "previousid": 0}), text("LiveNFT")));
    let nft = pid(&t, 0);
    step("grant NFT 1-3", json!({"fn": "grant", "fromaddress": n, "toaddress": "", "propertyid": nft, "amount": "3", "grantdata": "nft"}));
    step("sendnonfungible 1-1", json!({"fn": "sendnonfungible", "fromaddress": n, "toaddress": l, "propertyid": nft, "tokenstart": 1, "tokenend": 1}));
    step("setnonfungibledata (issuer)", json!({"fn": "setnonfungibledata", "fromaddress": n, "propertyid": nft, "tokenstart": 2, "tokenend": 3, "issuer": true, "data": "issuer data"}));
    step("setnonfungibledata (holder)", json!({"fn": "setnonfungibledata", "fromaddress": l, "propertyid": nft, "tokenstart": 1, "tokenend": 1, "issuer": false, "data": "holder data"}));
    // 5 Crowdsale (kauft mit dem festen Token; Frist in einer Stunde)
    let deadline = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() + 3600;
    let t = step("issuancecrowdsale", merge(json!({"fn": "issuancecrowdsale", "fromaddress": n, "ecosystem": 2, "type": 2, "previousid": 0,
        "propertyiddesired": fixed, "tokensperunit": "10", "deadline": deadline, "earlybonus": 0, "issuerpercentage": 0}), text("LiveCrowd")));
    let crowd = pid(&t, 0);
    step("closecrowdsale", json!({"fn": "closecrowdsale", "fromaddress": n, "propertyid": crowd}));
    // 6 Daten
    step("anydata", json!({"fn": "anydata", "fromaddress": n, "data": "6f6d6e695f6c697665"}));
    // 7 DEx (Token gegen tLTC): Angebot, aendern, Annahme durch legacy, Angebot zurueckziehen; dexpay wird auf tLTC verweigert
    step("dexsell (new)", json!({"fn": "dexsell", "fromaddress": n, "propertyidforsale": fixed, "amountforsale": "2", "amountdesired": "0.001", "paymentwindow": 10, "minacceptfee": "0.0001", "action": 1}));
    step("updatedexorder", json!({"fn": "updatedexorder", "fromaddress": n, "propertyidforsale": fixed, "amountforsale": "2", "amountdesired": "0.002", "paymentwindow": 10, "minacceptfee": "0.0001"}));
    step("dexaccept (legacy)", json!({"fn": "dexaccept", "fromaddress": l, "toaddress": n, "propertyid": fixed, "amount": "1", "override": false}));
    step("dexpay (expected: refused on tLTC)", json!({"fn": "dexpay", "fromaddress": l, "toaddress": n, "propertyid": fixed, "amount": "0.001"}));
    step("canceldexorder", json!({"fn": "canceldexorder", "fromaddress": n, "propertyidforsale": fixed}));
    step("newdexorder (again, then cancel via dexsell action 3)", json!({"fn": "newdexorder", "fromaddress": n, "propertyidforsale": fixed, "amountforsale": "1", "amountdesired": "0.001", "paymentwindow": 10, "minacceptfee": "0.0001"}));
    step("dexsell (cancel)", json!({"fn": "dexsell", "fromaddress": n, "propertyidforsale": fixed, "amountforsale": "0", "amountdesired": "0", "paymentwindow": 0, "minacceptfee": "0", "action": 3}));
    println!("\n{ok} Schritte ok, {} Fehler", fails.len());
    for f in &fails {
        println!("  - {f}");
    }
    if !send {
        println!("Ohne --send bauen die Schritte nach dem ersten Token gegen Property 0 und schlagen erwartbar fehl.");
    }
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let cmd = a.first().map(String::as_str).unwrap_or("");
    let send = a.iter().any(|x| x == "--send");
    let rate = a.iter().position(|x| x == "--rate").and_then(|i| a.get(i + 1)).and_then(|r| r.parse().ok()).unwrap_or(DEFAULT_RATE);
    match cmd {
        "init" => Keys::init(a.get(1).map(String::as_str).unwrap_or_else(|| die("init <tag>"))),
        "addresses" => {
            let k = Keys::load();
            println!("tLTC nested (P2SH-P2WPKH): {}\ntLTC legacy (P2PKH):       {}\nKonto (Pepecoin-Testnet):  {}\nLogin-Schluessel:          {}", k.nested(), k.legacy(), k.account(), k.ed_pub());
        }
        "signup" => signup(&Keys::load()),
        "status" | "wallet" | "q" | "offer" | "all" => {
            let k = Keys::load();
            let c = Client::login(&k);
            let r = match cmd {
                "status" => c.api("GET", "/api/omni/status", None),
                "wallet" => c.api("POST", "/api/omni/wallet", Some(&json!({"addresses": [k.nested(), k.legacy()]}))),
                "q" => {
                    let params: Value = a.get(2).map(|p| serde_json::from_str(p).unwrap_or_else(|e| die(e))).unwrap_or(json!([]));
                    c.api("POST", "/api/omni/q", Some(&json!({"method": a.get(1).unwrap_or_else(|| die("q <method> [json]")), "params": params})))
                }
                "offer" => {
                    let req: Value = serde_json::from_str(a.get(1).unwrap_or_else(|| die("offer '<json>'"))).unwrap_or_else(|e| die(e));
                    offer(&c, &k, &req, rate, send).map(|t| json!({"txid": t}))
                }
                _ => {
                    scenario(&c, &k, send);
                    return;
                }
            };
            match r {
                Ok(v) => println!("{}", serde_json::to_string_pretty(&v).unwrap()),
                Err(e) => die(e),
            }
        }
        _ => die("Befehle: init <tag> | addresses | signup | status | wallet | q <method> [json] | offer '<json>' [--send] [--rate N] | all [--send]"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// BIP143, Beispiel "P2SH-P2WPKH": Signatur-Hash und (RFC6979) Signatur
    #[test]
    fn bip143_vector() {
        let raw = hex::decode("0100000001db6b1b20aa0fd7b23880be2ecbd4a98130974cf4748fb66092ac4d3ceb1a54770100000000feffffff02b8b4eb0b000000001976a914a457b684d7f0d539a46a45bbc043f35b59d0d96388ac0008af2f000000001976a914fd270b1ee6abcaea97fea7ad0402e8bd8ad6d77c88ac92040000").unwrap();
        let key = SigningKey::from_bytes((&<[u8; 32]>::try_from(hex::decode("eb696a065ef48a2192da5b28b694f87544b30fae8327c4510137a922f32c6dcf").unwrap()).unwrap()).into()).unwrap();
        let pk = key.verifying_key().to_encoded_point(true).as_bytes().to_vec();
        let ins = vec![In { txid_le: raw[5..37].to_vec(), vout: 1, script: vec![], amount: 1_000_000_000, kind: "nested".into() }];
        let outs = &raw[47..raw.len() - 4];
        let h = bip143(1, &ins, outs, 0x492, 0, &hash160(&pk), 1_000_000_000, 0xfffffffe);
        assert_eq!(hex::encode(h), "64f3b0f4dd2bb3aa1ce8566d220cc74dda9df97d8490cc81d89d735c92e59fb6");
        assert_eq!(hex::encode(der_sig(&key, &h)), "3044022047ac8e878352d3ebbde1c94ce3a10d057c24175747116f8288e5d794d12d482f0220217f36a485cae903c713331d877c1f64677e3622ad4010726870540656fe9dcb01");
    }

    #[test]
    fn sign_mixed_inputs() {
        let k = Keys { tag: "t".into(), ed: EdKey::from_bytes(&[7; 32]), coin: SigningKey::from_bytes((&[9u8; 32]).into()).unwrap() };
        let p2pkh = hex::encode([vec![0x76, 0xa9, 0x14], k.h160().to_vec(), vec![0x88, 0xac]].concat());
        let p2sh = hex::encode([vec![0xa9, 0x14], hash160(&k.redeem()).to_vec(), vec![0x87]].concat());
        let tx = json!({"version": 2, "locktime": 0, "inputs": [
            {"txid": "11".repeat(32), "vout": 0, "script": p2pkh, "amount": 10000, "kind": "legacy"},
            {"txid": "22".repeat(32), "vout": 1, "script": p2sh, "amount": 20000, "kind": "nested"}],
            "outputs": [{"value": 0, "script": "6a0a6f6d6e69000000000000"}, {"value": 5460, "script": p2pkh}]});
        let (hexs, vsize) = sign(&tx, &k);
        println!("mixed {hexs} {vsize}");
        assert!(hexs.starts_with("020000000001"));
        assert!(vsize > 200 && vsize < 400);
        // nur legacy: ohne Witness
        let mut t2 = tx.clone();
        t2["inputs"] = json!([tx["inputs"][0]]);
        let (h2, v2) = sign(&t2, &k);
        assert_eq!(h2.len() / 2, v2);
        assert!(!h2.starts_with("020000000001"));
        assert!(k.nested().starts_with('Q') && k.legacy().starts_with(['m', 'n']));
    }
}
