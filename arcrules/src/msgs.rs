//! Messenger rules (arcm, from arcadeos-admin msgs.rs): payloads from Class C and Class B, X25519 key directory.
use crate::tx::{internal, shown, Tx, Txid};
use crate::*;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

pub const MARKER_SEED: &[u8] = b"DogecoinArcade Class B marker v1"; // config.py MARKER_SEED
pub const ANYDATA_HEAD: [u8; 4] = [0, 0, 0, 0xc8];

pub const ARCM: &[u8] = b"arcm";

pub const PACKET: usize = 31; // 1 Folgenummer + 30 Daten
pub const MAX_PACKETS: usize = 255;

#[derive(Default, Clone)]
pub struct Item {
    pub h: u32,
    pub txid: String,
    pub from: String,
    pub p: Vec<u8>, // "arcm" ... (Class-B-Polster haengt noch dran)
}

#[derive(Default)]
pub struct Msgs {
    pub height: u32,
    pub hash: Txid,
    pub items: Vec<Item>,
    /// Adresse -> (pubkey, Hoehe, txid, Name, selbst angekuendigt?)
    pub keys: HashMap<String, (String, u32, String, String, bool)>,
    /// chaind: what this block changed (old values first); None in arcadeos-admin
    pub journal: Option<Journal>,
}

pub type KeyRec = (String, u32, String, String, bool);

#[derive(Default, Clone)]
pub struct Journal {
    pub keys: BTreeMap<String, Option<KeyRec>>,
    /// items before the block, when it added some
    pub items: Option<usize>,
}

impl Msgs {
    pub fn undo(&mut self, j: &Journal) {
        for (a, old) in &j.keys {
            match old {
                Some(k) => {
                    self.keys.insert(a.clone(), k.clone());
                }
                None => {
                    self.keys.remove(a);
                }
            }
        }
        if let Some(n) = j.items {
            self.items.truncate(n);
        }
    }
}

pub fn marker_script() -> Vec<u8> {
    let mut s = vec![0x76, 0xa9, 0x14];
    s.extend_from_slice(&hash160(MARKER_SEED));
    s.extend_from_slice(&[0x88, 0xac]);
    s
}

/// Letzter Push eines scriptSig (bei P2PKH der Pubkey, bei P2SH das Redeem-Script)
pub fn last_push(sig: &[u8]) -> Option<&[u8]> {
    let (mut p, mut last) = (0usize, None);
    while p < sig.len() {
        let op = sig[p];
        p += 1;
        let n = match op {
            1..=75 => op as usize,
            0x4c => { let n = *sig.get(p)? as usize; p += 1; n }
            0x4d => { let n = u16::from_le_bytes(sig.get(p..p + 2)?.try_into().ok()?) as usize; p += 2; n }
            0 | 0x4f | 0x51..=0x60 => { last = Some(&sig[p..p]); continue; }
            _ => return None,
        };
        last = Some(sig.get(p..p + n)?);
        p += n;
    }
    last
}

/// Absender wie die Arcades: Adresse des ersten Inputs
pub fn sender(tx: &Tx) -> Option<String> {
    let i = tx.ins.first()?;
    if i.prev.0 == [0; 32] {
        return None;
    }
    let push = last_push(i.sig)?;
    Some(if push.len() == 33 || push.len() == 65 { b58check(PKH, &hash160(push)) } else { b58check(P2SH, &hash160(push)) })
}

/// Pubkeys eines Multisig-Outputs (OP_m <pk>... OP_n OP_CHECKMULTISIG)
pub fn multisig_keys(spk: &[u8]) -> Option<Vec<&[u8]>> {
    if spk.len() < 37 || !(0x51..=0x53).contains(&spk[0]) || *spk.last()? != 0xae {
        return None;
    }
    let (mut p, mut keys) = (1usize, Vec::new());
    while p < spk.len() - 2 {
        let n = spk[p] as usize;
        if n != 33 && n != 65 {
            return None;
        }
        keys.push(spk.get(p + 1..p + 1 + n)?);
        p += 1 + n;
    }
    Some(keys)
}

/// encoding.py prepare_obfuscated_hashes: SHA256(Adresse), dann SHA256(HEX GROSS des vorigen)
pub fn obfuscation(seed: &str, count: usize) -> Vec<[u8; 32]> {
    let mut out = Vec::with_capacity(count);
    let mut input = seed.as_bytes().to_vec();
    for _ in 0..count {
        let d = sha256(&input);
        out.push(d);
        input = hex::encode_upper(d).into_bytes();
    }
    out
}

pub fn decode_class_b(from: &str, outs: &[(u64, &[u8])]) -> Option<Vec<u8>> {
    let mut packets: Vec<&[u8]> = Vec::new();
    for (_, spk) in outs {
        if let Some(keys) = multisig_keys(spk) {
            packets.extend(keys.into_iter().skip(1));
        }
    }
    if packets.is_empty() || packets.len() > MAX_PACKETS {
        return None;
    }
    let hashes = obfuscation(from, packets.len());
    let mut data = Vec::with_capacity(packets.len() * 30);
    for (i, k) in packets.iter().enumerate() {
        let x: Vec<u8> = k.get(1..1 + PACKET)?.iter().zip(&hashes[i][..PACKET]).map(|(a, b)| a ^ b).collect();
        if x[0] as usize != i + 1 {
            return None;
        }
        data.extend_from_slice(&x[1..]);
    }
    Some(data)
}

/// arcm-Nutzlast einer Transaktion (Class C oder B), mit Absender
pub fn extract(tx: &Tx, marker: &[u8]) -> Option<(String, Vec<u8>)> {
    anydata(tx, marker).filter(|(_, d)| d.starts_with(ARCM))
}

/// Der Class-B-Marker der Arcades (fuer andere Leser der AnyData-Nutzlasten, appindex.rs)
pub fn marker() -> Vec<u8> {
    marker_script()
}

/// Die AnyData-Nutzlast einer Transaktion (Class C "arcd" oder Class B mit Marker), mit Absender, was immer sie
/// traegt (arcm, INSC ...); bei Class B mit dem Polster am Ende
pub fn anydata(tx: &Tx, marker: &[u8]) -> Option<(String, Vec<u8>)> {
    let mut payload = None;
    for (_, spk) in &tx.outs {
        if let Some(d) = op_return_data(spk) {
            if let Some(rest) = d.strip_prefix(MARKER) {
                payload = Some(rest.to_vec());
                break;
            }
        }
    }
    let from = sender(tx)?;
    if payload.is_none() && tx.outs.iter().any(|(_, s)| *s == marker) {
        payload = decode_class_b(&from, &tx.outs);
    }
    let data = payload?.strip_prefix(&ANYDATA_HEAD)?.to_vec();
    Some((from, data))
}

/// Schluessel-Ankuendigung: (pubkey, behauptete Adresse, Name)
pub fn announcement(p: &[u8]) -> Option<(String, Option<String>, String)> {
    let key = p.get(6..38)?;
    if p.get(38) != Some(&1) {
        return Some((hex::encode(key), None, String::new()));
    }
    let h = p.get(39..59)?;
    let n = *p.get(59)? as usize;
    let name = p.get(60..60 + n).map(|s| String::from_utf8_lossy(s).chars().filter(|c| !c.is_control()).take(64).collect()).unwrap_or_default();
    Some((hex::encode(key), Some(b58check(PKH, h)), name))
}

impl Msgs {
    pub fn add(&mut self, h: u32, txid: String, from: String, p: Vec<u8>) {
        if p.get(4) == Some(&1) && p.get(5) == Some(&3) {
            if let Some((key, claimed, name)) = announcement(&p) {
                // Selbst angekuendigt (Absender = Adresse) gewinnt immer; nur behauptet gilt, solange nichts Eigenes da ist
                let own = claimed.as_deref().map(|c| c == from).unwrap_or(true);
                let who = claimed.unwrap_or_else(|| from.clone());
                let keep = self.keys.get(&who).map(|k| k.4 && !own).unwrap_or(false);
                if !keep {
                    if let Some(j) = self.journal.as_mut() {
                        if !j.keys.contains_key(&who) {
                            j.keys.insert(who.clone(), self.keys.get(&who).cloned());
                        }
                    }
                    self.keys.insert(who, (key, h, txid.clone(), name, own));
                }
            }
        }
        if let Some(j) = self.journal.as_mut() {
            j.items.get_or_insert(self.items.len());
        }
        self.items.push(Item { h, txid, from, p });
    }

    pub fn to_value(&self) -> Value {
        let items: Vec<Value> = self.items.iter().map(|i| json!([i.h, i.txid, i.from, hex::encode(&i.p)])).collect();
        json!({"height": self.height, "hash": hex::encode(self.hash), "items": items})
    }

    pub fn save(&self, path: &PathBuf) {
        let v = self.to_value();
        let tmp = path.with_extension("new");
        if std::fs::write(&tmp, v.to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }

    pub fn load(path: &PathBuf) -> Msgs {
        match std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
            Some(v) => Msgs::from_value(&v),
            None => Msgs { height: ACTIVATION as u32 - 1, ..Default::default() },
        }
    }

    pub fn from_value(v: &Value) -> Msgs {
        let mut m = Msgs { height: ACTIVATION as u32 - 1, ..Default::default() };
        let (Some(h), Some(hash)) = (v["height"].as_u64(), v["hash"].as_str().and_then(|s| hex::decode(s).ok()).and_then(|b| b.try_into().ok())) else { return m };
        m.height = h as u32;
        m.hash = hash;
        for i in v["items"].as_array().cloned().unwrap_or_default() {
            let p = hex::decode(i[3].as_str().unwrap_or("")).unwrap_or_default();
            m.add(i[0].as_u64().unwrap_or(0) as u32, i[1].as_str().unwrap_or("").into(), i[2].as_str().unwrap_or("").into(), p);
        }
        m
    }

    /// Alles ab Hoehe `h` vergessen (Reorg) und dort neu lesen; `hash`: der Block h - 1
    pub fn rewind(&mut self, h: u32, hash: Txid) -> Result<(), String> {
        let items = std::mem::take(&mut self.items);
        self.keys.clear();
        for i in items.into_iter().filter(|i| i.h < h) {
            self.add(i.h, i.txid, i.from, i.p);
        }
        self.height = h - 1;
        self.hash = hash;
        Ok(())
    }
}

/// Die Adresse, die ein Input (laut scriptSig) ausgibt: P2PKH aus dem Pubkey, sonst P2SH aus dem letzten Push
pub fn input_addr(i: &crate::tx::TxIn) -> Option<String> {
    if i.prev.0 == [0; 32] {
        return None;
    }
    let push = last_push(i.sig)?;
    Some(if push.len() == 33 || push.len() == 65 { b58check(PKH, &hash160(push)) } else { b58check(P2SH, &hash160(push)) })
}

/// Hat die Transaktion eine Class-C-Nutzlast ("arcd" im OP_RETURN)?
pub fn is_class_c(tx: &Tx) -> bool {
    tx.outs.iter().any(|(_, s)| op_return_data(s).is_some_and(|d| d.starts_with(MARKER)))
}

/// Class B mit einem anderen Absender als dem ersten Input entschluesseln (bei Class B ist der Absender der mit der
/// groessten Summe; der Schluessel der Verschleierung ist seine Adresse): AnyData-Nutzlast oder None
pub fn class_b_from(tx: &Tx, marker: &[u8], from: &str) -> Option<Vec<u8>> {
    if !tx.outs.iter().any(|(_, s)| *s == marker) {
        return None;
    }
    Some(decode_class_b(from, &tx.outs)?.strip_prefix(&ANYDATA_HEAD)?.to_vec())
}
