//! Etappe 8: den Omni-Stand von chaind (tLTC) gegen omnilited vergleichen. Nur lesend auf beiden Seiten.
//!   cargo run --release --example omnicompare -- <index.lmdb> <omnilited datadir> <rpc port> [--wait]
//! chaind: die LMDB-Umgebung des Index wird READ_ONLY geoeffnet (chaind schreibt weiter, LMDB erlaubt Leser daneben).
//! omnilited: JSON-RPC ueber 127.0.0.1 mit dem Cookie aus <datadir>/testnet4/.cookie.
//! Verglichen wird bei gleicher Blockhoehe: Konsens-Hash, jede Omni-Transaktion (gueltig, Grund, Block, Typ,
//! Absender), alle Properties und alle Guthaben/Reserven. Abweichungen werden nur ausgegeben, nichts wird geaendert.
use chaind_omni::state::{tally_decode, OmniSink};
use heed::types::Bytes;
use heed::{Database, EnvFlags, EnvOpenOptions};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::TcpStream;

type R<T> = Result<T, String>;

struct Rpc {
    port: u16,
    auth: String,
}

fn b64(b: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut o = String::new();
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..4 {
            o.push(if i <= c.len() { A[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    o
}

impl Rpc {
    fn call(&self, m: &str, p: Value) -> R<Value> {
        let body = json!({"jsonrpc": "1.0", "id": 1, "method": m, "params": p}).to_string();
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).map_err(|e| format!("rpc: {e}"))?;
        write!(s, "POST / HTTP/1.0\r\nHost: 127.0.0.1\r\nAuthorization: Basic {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}", self.auth, body.len(), body).map_err(|e| e.to_string())?;
        let mut buf = Vec::new();
        s.read_to_end(&mut buf).map_err(|e| e.to_string())?;
        let t = String::from_utf8_lossy(&buf);
        let i = t.find("\r\n\r\n").ok_or("rpc: keine Antwort")?;
        let v: Value = serde_json::from_str(&t[i + 4..]).map_err(|e| format!("rpc {m}: {e}: {}", &t[..t.len().min(200)]))?;
        if !v["error"].is_null() {
            return Err(format!("rpc {m}: {}", v["error"]));
        }
        Ok(v["result"].clone())
    }
}

/// Betrag aus der RPC-Ausgabe in Einheiten: teilbar "1.00000000", unteilbar "100"
fn units(v: &Value) -> i64 {
    let s = v.as_str().unwrap_or("0");
    s.replace('.', "").parse().unwrap_or(i64::MIN)
}

struct Report {
    diffs: BTreeMap<&'static str, Vec<String>>,
}

impl Report {
    fn add(&mut self, cat: &'static str, line: String) {
        self.diffs.entry(cat).or_default().push(line);
    }
}

fn main() {
    let a: Vec<String> = std::env::args().collect();
    if a.len() < 4 {
        eprintln!("omnicompare <index.lmdb> <omnilited datadir> <rpc port> [--wait]");
        std::process::exit(2);
    }
    if let Err(e) = run(&a[1], &a[2], a[3].parse().expect("port"), a.iter().any(|x| x == "--wait")) {
        eprintln!("FEHLER: {e}");
        std::process::exit(1);
    }
}

fn run(index: &str, datadir: &str, port: u16, wait: bool) -> R<()> {
    let cookie = std::fs::read(format!("{datadir}/testnet4/.cookie")).map_err(|e| format!("cookie: {e}"))?;
    let rpc = Rpc { port, auth: b64(cookie.trim_ascii()) };
    // wie chains/ltc/src/index.rs, aber READ_ONLY
    let env = unsafe { EnvOpenOptions::new().map_size(64 << 30).max_dbs(32).flags(EnvFlags::READ_ONLY).open(index) }.map_err(|e| format!("lmdb: {e}"))?;
    let meta: Database<Bytes, Bytes> = {
        let r = env.read_txn().map_err(|e| e.to_string())?;
        let m = env.open_database(&r, Some("meta")).map_err(|e| e.to_string())?.ok_or("meta fehlt")?;
        r.commit().map_err(|e| e.to_string())?;
        m
    };
    let indexed = || -> R<u32> {
        let r = env.read_txn().map_err(|e| e.to_string())?;
        Ok(meta.get(&r, b"indexed").map_err(|e| e.to_string())?.and_then(|v| v.try_into().ok()).map(u32::from_be_bytes).unwrap_or(0))
    };
    let omni = OmniSink::new(&chaind_omni::params::OMNILITE_LTCTEST);
    omni.attach_ro(&env)?;

    // gleiche Hoehe abwarten (mit --wait bis 30 min)
    let mut tries = 0;
    let (hc, ho, hash_o) = loop {
        let hc = indexed()?;
        let ch = rpc.call("omni_getcurrentconsensushash", json!([]))?;
        let ho = ch["block"].as_u64().unwrap_or(0) as u32;
        if hc == ho {
            break (hc, ho, ch["consensushash"].as_str().unwrap_or_default().to_string());
        }
        if !wait || tries >= 360 {
            return Err(format!("Hoehen verschieden: chaind {hc}, omnilited {ho}"));
        }
        tries += 1;
        std::thread::sleep(std::time::Duration::from_secs(5));
    };
    let hash_c = omni.consensus_hash()?;
    println!("Hoehe {hc}\n  Konsens-Hash chaind    {hash_c}\n  Konsens-Hash omnilited {hash_o}\n  {}", if hash_c == hash_o { "GLEICH" } else { "VERSCHIEDEN" });
    let mut rep = Report { diffs: BTreeMap::new() };

    // --- Transaktionen
    let mut txc: BTreeMap<String, u32> = BTreeMap::new();
    omni.read(|s, r| {
        for (k, v) in s.prefix(r, b"h")? {
            let h = u32::from_be_bytes(k[1..5].try_into().unwrap());
            if h > hc {
                continue;
            }
            for t in serde_json::from_slice::<Vec<String>>(&v).unwrap_or_default() {
                txc.insert(t, h);
            }
        }
        Ok(())
    })?;
    let mut txo: BTreeSet<String> = BTreeSet::new();
    let step = 100_000u32;
    let mut from = 0u32;
    while from <= hc {
        let to = (from + step - 1).min(hc);
        let l = rpc.call("omni_listblockstransactions", json!([from, to])).or_else(|_| rpc.call("omni_listblocktransactions", json!([from, to])))?;
        for t in l.as_array().ok_or("listblockstransactions: keine Liste")? {
            txo.insert(t.as_str().unwrap_or_default().to_string());
        }
        from = to + 1;
    }
    let all: BTreeSet<&String> = txc.keys().chain(txo.iter()).collect();
    let (mut same, mut valid_c, mut valid_o) = (0, 0, 0);
    for t in &all {
        let c = omni.transaction(t)?;
        let o = if txo.contains(*t) { Some(rpc.call("omni_gettransaction", json!([t]))?) } else { None };
        match (&c, &o) {
            (Some(_), None) => rep.add("tx nur chaind", format!("{t} Block {} {}", txc.get(*t).copied().unwrap_or(0), c.as_ref().map(|c| c.to_string()).unwrap_or_default())),
            (None, Some(o)) => rep.add("tx nur omnilited", format!("{t} {o}")),
            (None, None) => rep.add("tx ohne Eintrag", format!("{t}")),
            (Some(c), Some(o)) => {
                let vc = c["valid"].as_bool().unwrap_or(false);
                let vo = o["valid"].as_bool().unwrap_or(false);
                valid_c += vc as u32;
                valid_o += vo as u32;
                let mut d = Vec::new();
                if vc != vo {
                    d.push(format!("gueltig chaind {vc} omnilited {vo}"));
                }
                if !vc && !vo && c["invalidreason"] != o["invalidreason"] {
                    d.push(format!("Grund chaind {} (code {}) omnilited {}", c["invalidreason"], c["code"], o["invalidreason"]));
                }
                if c["block"].as_u64() != o["block"].as_u64() {
                    d.push(format!("Block chaind {} omnilited {}", c["block"], o["block"]));
                }
                if c["type"].is_u64() && o["type_int"].is_u64() && c["type"] != o["type_int"] {
                    d.push(format!("Typ chaind {} omnilited {}", c["type"], o["type_int"]));
                }
                if c["sender"].is_string() && o["sendingaddress"].is_string() && c["sender"] != o["sendingaddress"] {
                    d.push(format!("Absender chaind {} omnilited {}", c["sender"], o["sendingaddress"]));
                }
                if c["idx"].is_u64() && o["positioninblock"].is_u64() && c["idx"] != o["positioninblock"] {
                    d.push(format!("Position chaind {} omnilited {}", c["idx"], o["positioninblock"]));
                }
                if d.is_empty() {
                    same += 1;
                } else {
                    rep.add("tx verschieden", format!("{t} Block {}: {}", c["block"], d.join("; ")));
                }
            }
        }
    }
    println!("Transaktionen: chaind {} (gueltig {valid_c}), omnilited {} (gueltig {valid_o}), gleich {same}", txc.len(), txo.len());

    // --- Properties
    let g = omni.globals()?;
    let mut ids: BTreeSet<u32> = BTreeSet::new();
    for id in (1..g.next_main).chain(chaind_omni::state::TEST_ECO_FIRST..g.next_test) {
        if id <= 2 || omni.property(id)?.is_some() {
            ids.insert(id);
        }
    }
    let lo = rpc.call("omni_listproperties", json!([]))?;
    for p in lo.as_array().ok_or("listproperties: keine Liste")? {
        ids.insert(p["propertyid"].as_u64().unwrap_or(0) as u32);
    }
    let mut psame = 0;
    for &id in &ids {
        let c = omni.property(id)?;
        let o = rpc.call("omni_getproperty", json!([id])).ok();
        match (&c, &o) {
            (Some(_), None) => rep.add("property nur chaind", format!("{id}")),
            (None, Some(o)) if id > 2 => rep.add("property nur omnilited", format!("{id} {}", o["name"])),
            (None, _) => {}
            (Some(c), Some(o)) => {
                let mut d = Vec::new();
                for (kc, ko) in [("issuer", "issuer"), ("name", "name"), ("category", "category"), ("subcategory", "subcategory"), ("url", "url"), ("data", "data"), ("txid", "creationtxid")] {
                    if o.get(ko).is_some() && c[kc] != o[ko] {
                        d.push(format!("{ko} chaind {} omnilited {}", c[kc], o[ko]));
                    }
                }
                if o.get("fixedissuance").is_some() && c["fixed"].as_bool() != o["fixedissuance"].as_bool() {
                    d.push(format!("fixedissuance chaind {} omnilited {}", c["fixed"], o["fixedissuance"]));
                }
                let (uc, uo) = (omni.units(id)?, units(&o["totaltokens"]));
                if uc != uo {
                    d.push(format!("totaltokens chaind {uc} omnilited {} ", o["totaltokens"]));
                }
                if d.is_empty() {
                    psame += 1;
                } else {
                    rep.add("property verschieden", format!("{id}: {}", d.join("; ")));
                }
            }
        }
    }
    println!("Properties: {} geprueft, gleich {psame}", ids.len());

    // --- Guthaben: [Guthaben, Reserve (Verkauf + Annahme)]
    let mut bc: BTreeMap<(String, u32), (i64, i64)> = BTreeMap::new();
    omni.read(|s, r| {
        for (k, v) in s.prefix(r, b"b")? {
            let t = tally_decode(&v);
            if t[0] == 0 && t[1] == 0 && t[2] == 0 {
                continue;
            }
            let z = k.len() - 5;
            let addr = String::from_utf8_lossy(&k[1..z]).to_string();
            let prop = u32::from_be_bytes(k[z + 1..].try_into().unwrap());
            bc.insert((addr, prop), (t[0], t[1] + t[2]));
        }
        Ok(())
    })?;
    let mut bo: BTreeMap<(String, u32), (i64, i64)> = BTreeMap::new();
    for &id in &ids {
        let Ok(l) = rpc.call("omni_getallbalancesforid", json!([id])) else { continue };
        for b in l.as_array().cloned().unwrap_or_default() {
            let (x, y) = (units(&b["balance"]), units(&b["reserved"]));
            if x == 0 && y == 0 {
                continue;
            }
            bo.insert((b["address"].as_str().unwrap_or_default().to_string(), id), (x, y));
        }
    }
    let keys: BTreeSet<&(String, u32)> = bc.keys().chain(bo.keys()).collect();
    let mut bsame = 0;
    for k in &keys {
        let (c, o) = (bc.get(*k), bo.get(*k));
        if c == o {
            bsame += 1;
        } else {
            rep.add("guthaben verschieden", format!("{} prop {}: chaind {:?} omnilited {:?}", k.0, k.1, c, o));
        }
    }
    println!("Guthaben: chaind {} Eintraege, omnilited {}, gleich {bsame}", bc.len(), bo.len());

    // Stand waehrend des Vergleichs bewegt?
    let (hc2, ho2) = (indexed()?, rpc.call("omni_getcurrentconsensushash", json!([]))?["block"].as_u64().unwrap_or(0) as u32);
    if hc2 != hc || ho2 != ho {
        println!("ACHTUNG: Stand hat sich waehrend des Vergleichs bewegt (chaind {hc}->{hc2}, omnilited {ho}->{ho2}); nochmal laufen lassen");
    }
    if rep.diffs.is_empty() {
        println!("Keine Abweichungen.");
    }
    for (cat, l) in &rep.diffs {
        println!("\n== {cat}: {}", l.len());
        for x in l.iter().take(300) {
            println!("  {x}");
        }
        if l.len() > 300 {
            println!("  ... {} weitere", l.len() - 300);
        }
    }
    Ok(())
}
