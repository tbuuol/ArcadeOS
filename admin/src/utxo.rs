//! Eigener UTXO-Index, so schlank wie moeglich: Adresse -> unverbrauchte Coins (nur P2PKH/P2SH), im Speicher,
//! ab Block 1 aus den rohen Bloecken des Knotens gebaut. Damit hat jede Adresse sofort ihr Guthaben – ohne
//! importaddress und ohne Rescan im Knoten-Wallet.
//!
//! Verbrauchte Coins: der letzte Push des scriptSig ist bei P2PKH der Pubkey, bei P2SH das Redeem-Script; sein
//! hash160 ist also die Adresse des ausgegebenen Coins. So braucht der Index keine Tabelle Outpoint -> Adresse.
//! (Nur fuer ein scriptSig mit Nicht-Push-Befehlen fragt er den Knoten nach der Vor-Transaktion.)
//! Reorgs: Rueckgaengig-Daten fuer die letzten Bloecke. Mempool: wird bei jeder Runde nachgezogen.
//! Schnappschuss: <state>/utxo.idx (alle 60 Bloecke); passt er nicht mehr zur Kette, baut er neu.
use super::*;
use std::collections::{HashSet, VecDeque};
use std::io::{BufReader, BufWriter};

type Key = [u8; 21]; // 0 = P2PKH / 1 = P2SH, dann hash160
pub type Txid = [u8; 32]; // interne Reihenfolge (wie im Block)

#[derive(Clone, Copy)]
struct Coin {
    txid: Txid,
    vout: u32,
    value: u64,
    height: u32,
}

struct Undo {
    prev: Txid,
    added: Vec<(Key, Txid, u32)>,
    removed: Vec<(Key, Coin)>,
}

struct MemTx {
    spends: Vec<(Txid, u32)>,
    pays: Vec<(Key, u32, u64)>,
}

#[derive(Default)]
pub struct Utxo {
    height: u32,
    hash: Txid,
    tip: u32,
    saved: u32,
    coins: HashMap<Key, Vec<Coin>>,
    undo: VecDeque<Undo>,
    mempool: HashMap<Txid, MemTx>,
    mem_spent: HashSet<(Txid, u32)>,
}

const KEEP_UNDO: u32 = 100;
const BATCH: u32 = 100;
const MAGIC: &[u8; 8] = b"PEPUTXO1";

// ------------------------------------------------------------------ Lesen roher Daten
pub struct Rd<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Rd<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let s = self.b.get(self.p..self.p + n).ok_or("Block zu kurz")?;
        self.p += n;
        Ok(s)
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn var(&mut self) -> Result<usize, String> {
        Ok(match self.take(1)?[0] {
            0xfd => u16::from_le_bytes(self.take(2)?.try_into().unwrap()) as usize,
            0xfe => self.u32()? as usize,
            0xff => self.u64()? as usize,
            n => n as usize,
        })
    }
    fn bytes(&mut self) -> Result<&'a [u8], String> {
        let n = self.var()?;
        self.take(n)
    }
}

pub struct TxIn<'a> {
    pub prev: (Txid, u32),
    pub sig: &'a [u8],
}

pub struct Tx<'a> {
    pub txid: Txid,
    pub ins: Vec<TxIn<'a>>,
    pub outs: Vec<(u64, &'a [u8])>,
}

/// Wie eine Kette Bloecke und Transaktionen schreibt (chaind arcade-chain format.rs)
#[derive(Clone, Copy)]
pub struct Fmt {
    /// Merged Mining: AuxPoW nach dem Kopf, wenn Version-Bit 0x100 (Pepecoin, Dogecoin)
    pub auxpow: bool,
    /// nTime nach der Version (Kotia, Blackcoin-artiges Proof of Stake); die Block-Signatur folgt den Transaktionen
    pub tx_time: bool,
    /// SegWit-/MWEB-Serialisierung (Litecoin): Marker 00 + Flags, Witness, bei MWEB ein Byte 00 (HogEx)
    pub segwit: bool,
}

pub const PEPE_FMT: Fmt = Fmt { auxpow: true, tx_time: false, segwit: false };

fn read_tx<'a>(r: &mut Rd<'a>) -> Result<Tx<'a>, String> {
    read_tx_with(r, &PEPE_FMT)
}

fn read_tx_with<'a>(r: &mut Rd<'a>, f: &Fmt) -> Result<Tx<'a>, String> {
    let start = r.p;
    r.take(if f.tx_time { 8 } else { 4 })?;
    let flags = if f.segwit && r.b.get(r.p) == Some(&0) && r.b.get(r.p + 1).is_some_and(|x| *x != 0) {
        let fl = r.take(2)?[1];
        if fl & !(0x01 | 0x08) != 0 {
            return Err("unbekannte Transaktions-Flags".into());
        }
        fl
    } else {
        0
    };
    let mut ins = Vec::new();
    for _ in 0..r.var()? {
        let prev: Txid = r.take(32)?.try_into().unwrap();
        let n = r.u32()?;
        let sig = r.bytes()?;
        r.take(4)?;
        ins.push(TxIn { prev: (prev, n), sig });
    }
    let mut outs = Vec::new();
    for _ in 0..r.var()? {
        let v = r.u64()?;
        outs.push((v, r.bytes()?));
    }
    let after_outs = r.p;
    if flags & 0x01 != 0 {
        for _ in 0..ins.len() {
            for _ in 0..r.var()? {
                r.bytes()?;
            }
        }
    }
    if flags & 0x08 != 0 && r.take(1)?[0] != 0 {
        return Err("Transaktion mit MWEB-Teil".into()); // wie chaind: nur die HogEx (00) steht so im Block
    }
    let wit_end = r.p;
    r.take(4)?;
    let txid = if flags != 0 {
        // ohne Marker, Flags, Witness und MWEB-Byte (nTime gehoert dazu, wo es eins gibt)
        let ver = if f.tx_time { 8 } else { 4 };
        let mut s = Vec::with_capacity(r.p - start);
        s.extend_from_slice(&r.b[start..start + ver]);
        s.extend_from_slice(&r.b[start + ver + 2..after_outs]);
        s.extend_from_slice(&r.b[wit_end..r.p]);
        dsha(&s)
    } else {
        dsha(&r.b[start..r.p])
    };
    Ok(Tx { txid, ins, outs })
}

/// Kopf (80 Byte, bei Merged Mining + AuxPoW) und Transaktionen
pub fn read_block(b: &[u8]) -> Result<(Txid, Txid, Vec<Tx<'_>>), String> {
    read_block_with(b, &PEPE_FMT)
}

pub fn read_block_with<'a>(b: &'a [u8], f: &Fmt) -> Result<(Txid, Txid, Vec<Tx<'a>>), String> {
    let mut r = Rd { b, p: 0 };
    let head = r.take(80)?;
    let prev: Txid = head[4..36].try_into().unwrap();
    if f.auxpow && u32::from_le_bytes(head[0..4].try_into().unwrap()) & 0x100 != 0 {
        read_tx(&mut r)?; // Coinbase des Elternblocks
        r.take(32)?;
        for _ in 0..2 {
            let n = r.var()?;
            r.take(n * 32 + 4)?;
        }
        r.take(80)?;
    }
    let mut txs = Vec::new();
    for _ in 0..r.var()? {
        txs.push(read_tx_with(&mut r, f)?);
    }
    // danach: Block-Signatur (Kotia) oder MWEB-Erweiterungsblock (Litecoin) - fuer Coins egal
    Ok((dsha(head), prev, txs))
}

fn out_key(spk: &[u8]) -> Option<Key> {
    let mut k = [0u8; 21];
    if spk.len() == 25 && spk[..3] == [0x76, 0xa9, 0x14] && spk[23..] == [0x88, 0xac] {
        k[1..].copy_from_slice(&spk[3..23]);
    } else if spk.len() == 23 && spk[..2] == [0xa9, 0x14] && spk[22] == 0x87 {
        k[0] = 1;
        k[1..].copy_from_slice(&spk[2..22]);
    } else {
        return None;
    }
    Some(k)
}

/// hash160 des letzten Pushs; None, wenn das scriptSig nicht nur aus Pushs besteht
fn last_push(sig: &[u8]) -> Option<[u8; 20]> {
    let mut r = Rd { b: sig, p: 0 };
    let mut last: &[u8] = &[];
    while r.p < sig.len() {
        let op = r.take(1).ok()?[0];
        last = match op {
            1..=75 => r.take(op as usize).ok()?,
            0x4c => { let n = r.take(1).ok()?[0] as usize; r.take(n).ok()? }
            0x4d => { let n = u16::from_le_bytes(r.take(2).ok()?.try_into().ok()?) as usize; r.take(n).ok()? }
            0x4e => { let n = r.u32().ok()? as usize; r.take(n).ok()? }
            0 | 0x4f | 0x51..=0x60 => &[],
            _ => return None,
        };
    }
    Some(hash160(last))
}

pub fn key_of(addr: &str) -> Option<Key> {
    let a = bs58::decode(addr).into_vec().ok()?;
    if a.len() != 25 || dsha(&a[..21])[..4] != a[21..] {
        return None;
    }
    let mut k = [0u8; 21];
    k[0] = match a[0] {
        PKH => 0,
        P2SH => 1,
        _ => return None,
    };
    k[1..].copy_from_slice(&a[1..21]);
    Some(k)
}

pub fn script_of(k: &Key) -> String {
    if k[0] == 0 {
        format!("76a914{}88ac", hex::encode(&k[1..]))
    } else {
        format!("a914{}87", hex::encode(&k[1..]))
    }
}

pub fn shown(t: &Txid) -> String {
    let mut x = *t;
    x.reverse();
    hex::encode(x)
}

pub fn internal(s: &str) -> Result<Txid, String> {
    let mut t: Txid = hex::decode(s).ok().and_then(|v| v.try_into().ok()).ok_or("Hash unlesbar")?;
    t.reverse();
    Ok(t)
}

// ------------------------------------------------------------------ Ketten
/// Eine Kette mit eigenem Index: Adress-Versionen, Format, Schnappschuss. Pepecoin-Testnet ist die alte, unveraenderte
/// (Datei utxo.idx, Kennung PEPUTXO1); die anderen fragt der Index ohne Cookie ueber den Share-Port ihres chaind
/// (nur lesende RPCs, rpc.rs SHARED), angezeigt werden sie nur (Senden nur tPEP).
pub struct Chain {
    pub id: &'static str,
    pub name: &'static str,
    pub unit: &'static str,
    pub pkh: u8,
    /// P2SH-Versionen (die erste gilt beim Schreiben; Litecoin liest auch das alte 196)
    pub p2sh: &'static [u8],
    pub fmt: Fmt,
    pub file: &'static str,
    pub magic: &'static [u8; 8],
    /// Share-Port des Knotens (Vorgabe; in <state>/config: UTXO_<ID>_RPC=, UTXO_CHAINS=kot,ltctest)
    pub rpc: &'static str,
    /// Prozessname des Knotens (Monitor-Seite: index-progress.json)
    pub proc: &'static str,
}

pub const PEPE: Chain = Chain { id: "test", name: "Pepecoin-Testnet", unit: "tPEP", pkh: PKH, p2sh: &[P2SH], fmt: PEPE_FMT,
    file: "utxo.idx", magic: MAGIC, rpc: "", proc: "pepecoind" };
pub const OTHER_CHAINS: &[Chain] = &[
    Chain { id: "kot", name: "Kotia", unit: "KOT", pkh: 46, p2sh: &[45], fmt: Fmt { auxpow: false, tx_time: true, segwit: false },
        file: "utxo-kot.idx", magic: b"KOTUTXO1", rpc: "127.0.0.1:44884", proc: "kotiad" },
    Chain { id: "ltctest", name: "Litecoin-Testnet", unit: "tLTC", pkh: 111, p2sh: &[58, 196], fmt: Fmt { auxpow: false, tx_time: false, segwit: true },
        file: "utxo-ltctest.idx", magic: b"LTTUTXO1", rpc: "127.0.0.1:19334", proc: "litecoind-test" },
];

/// Ein laufender Index: Kette, Weg zum Knoten, Zustand
pub struct Ix {
    pub chain: &'static Chain,
    cfg: Cfg,
    pub u: Mutex<Utxo>,
}

static OTHERS: std::sync::OnceLock<Vec<Arc<Ix>>> = std::sync::OnceLock::new();

/// Die weiteren Indizes (Kotia, Litecoin-Testnet), soweit eingeschaltet
pub fn others() -> &'static [Arc<Ix>] {
    OTHERS.get().map(|v| v.as_slice()).unwrap_or(&[])
}

fn lg(c: &Chain, msg: &str) {
    if c.id == PEPE.id {
        log(&format!("UTXO-Index: {msg}"));
    } else {
        log(&format!("UTXO-Index {}: {msg}", c.name));
    }
}

/// Adresse auf einer Kette -> Schluessel
pub fn key_on(c: &Chain, addr: &str) -> Option<Key> {
    let a = bs58::decode(addr).into_vec().ok()?;
    if a.len() != 25 || dsha(&a[..21])[..4] != a[21..] {
        return None;
    }
    let mut k = [0u8; 21];
    k[0] = if a[0] == c.pkh { 0 } else if c.p2sh.contains(&a[0]) { 1 } else { return None };
    k[1..].copy_from_slice(&a[1..21]);
    Some(k)
}

/// Dieselbe Adresse (gleicher hash160) auf einer anderen Kette
pub fn address_on(c: &Chain, k: &Key) -> String {
    b58check(if k[0] == 0 { c.pkh } else { c.p2sh[0] }, &k[1..])
}

// ------------------------------------------------------------------ Index
impl Utxo {
    fn take_coin(&mut self, k: &Key, prev: &(Txid, u32)) -> Option<Coin> {
        let v = self.coins.get_mut(k)?;
        let i = v.iter().position(|c| c.txid == prev.0 && c.vout == prev.1)?;
        let c = v.swap_remove(i);
        if v.is_empty() {
            self.coins.remove(k);
        } else if v.capacity() > 2 * v.len() + 4 {
            v.shrink_to_fit();
        }
        Some(c)
    }

    /// Ein Block; `hash` ist seine Kennung laut Knoten (bei Kotia teils scrypt, nicht sha256d des Kopfes)
    fn apply(&mut self, cfg: &Cfg, f: &Fmt, raw: &[u8], height: u32, hash: Txid) -> Result<bool, String> {
        let (_, prev, txs) = read_block_with(raw, f)?;
        if prev != self.hash {
            return Ok(false);
        }
        let mut u = Undo { prev, added: Vec::new(), removed: Vec::new() };
        for tx in &txs {
            for i in &tx.ins {
                if i.prev.0 == [0; 32] {
                    continue; // Coinbase
                }
                let keys: Vec<Key> = match last_push(i.sig) {
                    Some(h) => [0u8, 1].iter().map(|t| { let mut k = [*t; 21]; k[1..].copy_from_slice(&h); k }).collect(),
                    None => prev_key(cfg, f, &i.prev).into_iter().collect(),
                };
                for k in keys {
                    if let Some(c) = self.take_coin(&k, &i.prev) {
                        u.removed.push((k, c));
                        break;
                    }
                }
            }
            for (n, (value, spk)) in tx.outs.iter().enumerate() {
                if let Some(k) = out_key(spk) {
                    self.coins.entry(k).or_default().push(Coin { txid: tx.txid, vout: n as u32, value: *value, height });
                    u.added.push((k, tx.txid, n as u32));
                }
            }
        }
        self.height = height;
        self.hash = hash;
        if height + KEEP_UNDO > self.tip {
            self.undo.push_back(u);
            if self.undo.len() > KEEP_UNDO as usize {
                self.undo.pop_front();
            }
        }
        Ok(true)
    }

    /// Letzten Block zuruecknehmen; false, wenn keine Rueckgaengig-Daten mehr da sind
    fn unapply(&mut self) -> bool {
        let Some(u) = self.undo.pop_back() else { return false };
        for (k, t, n) in u.added.iter().rev() {
            self.take_coin(k, &(*t, *n));
        }
        for (k, c) in u.removed {
            self.coins.entry(k).or_default().push(c);
        }
        self.height -= 1;
        self.hash = u.prev;
        true
    }

    pub fn ready(&self) -> bool {
        self.tip > 0 && self.height >= self.tip
    }

    pub fn progress(&self) -> (u32, u32) {
        (self.height, self.tip)
    }

    /// Der eine Durchlauf (pass.rs): wie weit chaind geschrieben hat und wie weit die Header sind
    pub fn set_progress(&mut self, height: u32, tip: u32) {
        self.height = height;
        self.tip = tip;
    }

    /// Adressen und Coins im Index (fuer die Speicher-Schaetzung)
    pub fn size(&self) -> (usize, usize) {
        (self.coins.len(), self.coins.values().map(|v| v.len()).sum())
    }

    /// Unverbrauchte Coins einer Adresse, Mempool eingerechnet (Bestaetigungen 0)
    fn list(&self, k: &Key) -> Vec<Value> {
        let script = script_of(k);
        let row = |t: &Txid, n: u32, v: u64, conf: u32| json!({"txid": shown(t), "vout": n, "sats": v, "confirmations": conf, "scriptPubKey": script});
        let mine = self.coins.get(k).map(|v| v.as_slice()).unwrap_or(&[]);
        let mut out: Vec<Value> = mine.iter().filter(|c| !self.mem_spent.contains(&(c.txid, c.vout)))
            .map(|c| row(&c.txid, c.vout, c.value, self.height + 1 - c.height)).collect();
        for (t, m) in &self.mempool {
            for (pk, n, v) in &m.pays {
                if pk == k && !self.mem_spent.contains(&(*t, *n)) && !mine.iter().any(|c| c.txid == *t && c.vout == *n) {
                    out.push(row(t, *n, *v, 0));
                }
            }
        }
        out
    }

    fn save(&mut self, path: &PathBuf, magic: &[u8; 8]) -> std::io::Result<()> {
        let tmp = path.with_extension("new");
        let mut w = BufWriter::with_capacity(1 << 20, std::fs::File::create(&tmp)?);
        w.write_all(magic)?;
        w.write_all(&self.height.to_le_bytes())?;
        w.write_all(&self.hash)?;
        w.write_all(&(self.coins.len() as u32).to_le_bytes())?;
        for (k, v) in &self.coins {
            w.write_all(k)?;
            w.write_all(&(v.len() as u32).to_le_bytes())?;
            for c in v {
                w.write_all(&c.txid)?;
                w.write_all(&c.vout.to_le_bytes())?;
                w.write_all(&c.value.to_le_bytes())?;
                w.write_all(&c.height.to_le_bytes())?;
            }
        }
        w.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        std::fs::rename(&tmp, path)?;
        self.saved = self.height;
        Ok(())
    }

    fn load(path: &PathBuf, magic: &[u8; 8]) -> std::io::Result<Utxo> {
        let mut r = BufReader::with_capacity(1 << 20, std::fs::File::open(path)?);
        let mut b4 = [0u8; 4];
        let mut b8 = [0u8; 8];
        let mut u = Utxo::default();
        r.read_exact(&mut b8)?;
        if &b8 != magic {
            return Err(std::io::Error::other("falsches Format"));
        }
        r.read_exact(&mut b4)?;
        u.height = u32::from_le_bytes(b4);
        r.read_exact(&mut u.hash)?;
        r.read_exact(&mut b4)?;
        let keys = u32::from_le_bytes(b4);
        u.coins.reserve(keys as usize);
        for _ in 0..keys {
            let mut k = [0u8; 21];
            r.read_exact(&mut k)?;
            r.read_exact(&mut b4)?;
            let n = u32::from_le_bytes(b4) as usize;
            let mut v = Vec::with_capacity(n);
            for _ in 0..n {
                let mut c = Coin { txid: [0; 32], vout: 0, value: 0, height: 0 };
                r.read_exact(&mut c.txid)?;
                r.read_exact(&mut b4)?;
                c.vout = u32::from_le_bytes(b4);
                r.read_exact(&mut b8)?;
                c.value = u64::from_le_bytes(b8);
                r.read_exact(&mut b4)?;
                c.height = u32::from_le_bytes(b4);
                v.push(c);
            }
            u.coins.insert(k, v);
        }
        u.saved = u.height;
        Ok(u)
    }
}

/// Fuer ein scriptSig mit Nicht-Push-Befehlen (selten): Adresse aus der Vor-Transaktion (txindex=1)
fn prev_key(cfg: &Cfg, f: &Fmt, prev: &(Txid, u32)) -> Option<Key> {
    let hex = rpc(cfg, "getrawtransaction", json!([shown(&prev.0), 0])).ok()?;
    let raw = hex::decode(hex.as_str()?).ok()?;
    let tx = read_tx_with(&mut Rd { b: &raw, p: 0 }, f).ok()?;
    out_key(tx.outs.get(prev.1 as usize)?.1)
}

/// Mehrere RPC-Aufrufe in einer Anfrage (JSON-RPC-Batch); Ergebnisse in Aufruf-Reihenfolge
pub fn batch(cfg: &Cfg, method: &str, params: impl Iterator<Item = Value>) -> Result<Vec<Value>, String> {
    let calls: Vec<Value> = params.enumerate().map(|(i, p)| json!({"jsonrpc": "1.0", "id": i, "method": method, "params": p})).collect();
    if calls.is_empty() {
        return Ok(Vec::new());
    }
    let v = rpc_post(cfg, &Value::Array(calls).to_string())?;
    let mut rows = v.as_array().cloned().ok_or("RPC: keine Liste")?;
    rows.sort_by_key(|r| r["id"].as_u64().unwrap_or(0));
    rows.into_iter().map(|r| if r["error"].is_null() { Ok(r["result"].clone()) } else { Err(format!("{method}: {}", r["error"]["message"])) }).collect()
}

// ------------------------------------------------------------------ Faden: Kette + Mempool nachziehen
fn step(cfg: &Cfg, c: &Chain, ux: &Mutex<Utxo>, path: &PathBuf) -> Result<bool, String> {
    let tip = rpc(cfg, "getblockcount", json!([]))?.as_u64().ok_or("getblockcount")? as u32;
    let height = {
        let mut u = ux.lock().unwrap();
        u.tip = tip;
        if tip < u.height && !u.unapply() {
            *u = Utxo { tip, ..Default::default() };
        }
        u.height
    };
    if height == 0 && ux.lock().unwrap().hash == [0; 32] {
        let g = internal(rpc(cfg, "getblockhash", json!([0]))?.as_str().unwrap_or(""))?;
        ux.lock().unwrap().hash = g;
    }
    if tip > height {
        let to = tip.min(height + BATCH);
        let hashes = batch(cfg, "getblockhash", (height + 1..=to).map(|h| json!([h])))?;
        let blocks = batch(cfg, "getblock", hashes.iter().map(|h| json!([h, false])))?;
        let raws: Vec<Vec<u8>> = blocks.iter().map(|b| hex::decode(b.as_str().unwrap_or("")).map_err(|e| e.to_string())).collect::<Result<_, _>>()?;
        let ids: Vec<Txid> = hashes.iter().map(|h| internal(h.as_str().unwrap_or(""))).collect::<Result<_, _>>()?;
        let mut u = ux.lock().unwrap();
        if u.height != height {
            return Ok(true);
        }
        for (i, raw) in raws.iter().enumerate() {
            if !u.apply(cfg, &c.fmt, raw, height + 1 + i as u32, ids[i])? {
                // Reorg: einen Block zuruecknehmen, dann neu holen
                if !u.unapply() {
                    lg(c, "Reorg tiefer als die Rueckgaengig-Daten, baue neu");
                    *u = Utxo { tip, ..Default::default() };
                }
                return Ok(true);
            }
        }
        if u.height == tip || u.height - u.saved >= 250_000 {
            if u.height == tip && u.saved == 0 {
                let (a, n) = u.size();
                lg(c, &format!("Kette eingelesen bis {}, {a} Adressen, {n} Coins", u.height));
            }
            if u.height - u.saved >= 60 || u.saved == 0 {
                if let Err(e) = u.save(path, c.magic) {
                    lg(c, &format!("Speichern: {e}"));
                }
            }
        }
        return Ok(u.height < tip);
    }
    mempool(cfg, c, ux)?;
    Ok(false)
}

fn mempool(cfg: &Cfg, c: &Chain, ux: &Mutex<Utxo>) -> Result<(), String> {
    let ids: HashSet<Txid> = rpc(cfg, "getrawmempool", json!([]))?.as_array().cloned().unwrap_or_default()
        .iter().filter_map(|t| internal(t.as_str()?).ok()).collect();
    let new: Vec<Txid> = {
        let mut u = ux.lock().unwrap();
        u.mempool.retain(|t, _| ids.contains(t));
        ids.into_iter().filter(|t| !u.mempool.contains_key(t)).take(2000).collect()
    };
    let hexes = batch(cfg, "getrawtransaction", new.iter().map(|t| json!([shown(t), 0])))
        .unwrap_or_default(); // eine inzwischen bestaetigte Tx: naechste Runde
    let mut u = ux.lock().unwrap();
    for h in hexes {
        let Some(raw) = h.as_str().and_then(|s| hex::decode(s).ok()) else { continue };
        let Ok(tx) = read_tx_with(&mut Rd { b: &raw, p: 0 }, &c.fmt) else { continue };
        let m = MemTx {
            spends: tx.ins.iter().map(|i| i.prev).collect(),
            pays: tx.outs.iter().enumerate().filter_map(|(n, (v, s))| Some((out_key(s)?, n as u32, *v))).collect(),
        };
        u.mempool.insert(tx.txid, m);
    }
    let spent: HashSet<(Txid, u32)> = u.mempool.values().flat_map(|m| m.spends.iter().copied()).collect();
    u.mem_spent = spent;
    Ok(())
}

fn run_chain(cfg: &Cfg, c: &Chain, ux: &Mutex<Utxo>) {
    let path = cfg.state.join(c.file);
    match Utxo::load(&path, c.magic) {
        Ok(mut u) => {
            // erst pruefen, wenn der Knoten antwortet (beim Booten startet er nach uns)
            let found = loop {
                match rpc(cfg, "getblockhash", json!([u.height])) {
                    Ok(h) => break h.as_str().and_then(|s| internal(s).ok()),
                    Err(e) if e.contains("out of range") => break None,
                    Err(_) => std::thread::sleep(Duration::from_secs(10)),
                }
            };
            if found == Some(u.hash) {
                lg(c, &format!("Schnappschuss bei Block {} geladen ({} Adressen)", u.height, u.coins.len()));
                u.tip = u.height;
                *ux.lock().unwrap() = u;
            } else {
                lg(c, "Schnappschuss passt nicht (mehr) zur Kette, baue neu");
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => lg(c, "baue ab Block 1"),
        Err(e) => lg(c, &format!("Schnappschuss unlesbar ({e}), baue neu")),
    }
    loop {
        match step(cfg, c, ux, &path) {
            Ok(true) => continue,
            Ok(false) => std::thread::sleep(Duration::from_secs(3)),
            Err(e) => {
                lg(c, &e);
                std::thread::sleep(Duration::from_secs(15));
            }
        }
    }
}

/// Pepecoin-Testnet (wie bisher, ueber app.utxo) und die weiteren Ketten aus UTXO_CHAINS (Vorgabe kot,ltctest),
/// jede in ihrem eigenen Faden
pub fn run(app: Arc<App>) {
    let conf = std::fs::read_to_string(app.cfg.state.join("config")).unwrap_or_default();
    let get = |k: &str| conf.lines().find_map(|l| l.strip_prefix(&format!("{k}="))).map(|v| v.trim().to_string());
    let want = get("UTXO_CHAINS").unwrap_or_else(|| "kot,ltctest".into());
    let mut list = Vec::new();
    for c in OTHER_CHAINS.iter().filter(|c| want.split(',').any(|w| w.trim() == c.id)) {
        let rpc = get(&format!("UTXO_{}_RPC", c.id.to_ascii_uppercase())).unwrap_or_else(|| c.rpc.to_string());
        let cfg = Cfg { listen: String::new(), rpc, cookie: PathBuf::new(), state: app.cfg.state.clone(),
            meshd_status: PathBuf::new(), release: PathBuf::new() };
        list.push(Arc::new(Ix { chain: c, cfg, u: Default::default() }));
    }
    let _ = OTHERS.set(list);
    let a = app.clone();
    std::thread::spawn(move || progress_file(a));
    for ix in others() {
        let ix = ix.clone();
        std::thread::spawn(move || run_chain(&ix.cfg, ix.chain, &ix.u));
    }
    // im einen Durchlauf fuehrt chaind die Guthaben (getaddresscoins); dieser Faden hat dann nichts mehr zu tun
    if crate::pass::on() {
        return;
    }
    run_chain(&app.cfg, &PEPE, &app.utxo);
}

/// Der eine Durchlauf: die Coins einer Adresse von chaind (Adressindex in seine Coin-Tabelle, Mempool eingerechnet),
/// in der Form von `Utxo::list`
fn chaind_coins(app: &App, addr: &str) -> Result<Vec<Value>, String> {
    let v = rpc(&app.cfg, "getaddresscoins", json!([addr]))?;
    Ok(v["coins"].as_array().cloned().unwrap_or_default().into_iter()
        .map(|c| json!({"txid": c["txid"], "vout": c["vout"], "sats": c["sats"], "confirmations": c["confirmations"], "scriptPubKey": c["scriptPubKey"]}))
        .collect())
}

/// Unverbrauchte Coins einer Adresse (wie listunspent, Betrag in "sats")
pub fn coins(app: &App, addr: &str) -> Result<Vec<Value>, String> {
    let k = key_of(addr).ok_or("Adresse unlesbar")?;
    let u = app.utxo.lock().unwrap();
    if !u.ready() {
        let (h, t) = u.progress();
        return Err(format!("Guthaben-Index baut noch auf (Block {h} von {t})"));
    }
    if crate::pass::on() {
        drop(u);
        return chaind_coins(app, addr);
    }
    Ok(u.list(&k))
}

/// Guthaben je Kette fuer die Pepecoin-Testnet-Adresse eines Kontos (derselbe hash160 auf jeder Kette)
pub fn wallets(app: &App, addr: &str) -> Value {
    let Some(k) = key_of(addr) else { return json!([]) };
    let one = |c: &Chain, u: &Utxo| {
        let (h, t) = u.progress();
        let ready = u.ready();
        let list = if !ready {
            Vec::new()
        } else if c.id == PEPE.id && crate::pass::on() {
            chaind_coins(app, addr).unwrap_or_default()
        } else {
            u.list(&k)
        };
        let sum = |conf: bool| list.iter().filter(|x| (x["confirmations"].as_u64().unwrap_or(0) > 0) == conf).map(|x| x["sats"].as_u64().unwrap_or(0)).sum::<u64>();
        json!({"chain": c.id, "name": c.name, "unit": c.unit, "address": address_on(c, &k), "ready": ready,
            "height": h, "tip": t, "confirmed": if ready { json!(sum(true)) } else { Value::Null },
            "unconfirmed": if ready { json!(sum(false)) } else { Value::Null }, "coins": list.len(), "send": c.id == PEPE.id})
    };
    let mut v = vec![one(&PEPE, &app.utxo.lock().unwrap())];
    for ix in others() {
        v.push(one(ix.chain, &ix.u.lock().unwrap()));
    }
    Value::Array(v)
}

/// Fuer Pruefungen: Coins einer Adresse auf einer der weiteren Ketten
pub fn coins_on(chain: &str, addr: &str) -> Result<Vec<Value>, String> {
    let ix = others().iter().find(|x| x.chain.id == chain).ok_or("Kette ohne Index")?;
    let k = key_on(ix.chain, addr).ok_or("Adresse unlesbar")?;
    let u = ix.u.lock().unwrap();
    if !u.ready() {
        return Err("Index baut noch auf".into());
    }
    Ok(u.list(&k))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_hash() {
        // P2PKH-scriptSig: <sig> <pubkey>
        let pk = [2u8; 33];
        let mut s = vec![3, 1, 2, 3, 33];
        s.extend_from_slice(&pk);
        assert_eq!(last_push(&s), Some(hash160(&pk)));
        assert_eq!(last_push(&[0x76]), None);
    }

    #[test]
    fn keys() {
        let h = [7u8; 20];
        let a = b58check(PKH, &h);
        let k = key_of(&a).unwrap();
        assert_eq!(k[0], 0);
        assert_eq!(out_key(&hex::decode(script_of(&k)).unwrap()), Some(k));
        let s = b58check(P2SH, &h);
        let k = key_of(&s).unwrap();
        assert_eq!(out_key(&hex::decode(script_of(&k)).unwrap()), Some(k));
        // andere Ketten: gleicher hash160, eigene Versionen; Litecoin liest auch das alte P2SH 196
        let kot = &OTHER_CHAINS[0];
        let ltc = &OTHER_CHAINS[1];
        let k = key_of(&a).unwrap();
        assert_eq!(key_on(kot, &address_on(kot, &k)), Some(k));
        assert!(address_on(kot, &k).starts_with('K'));
        assert_eq!(key_on(ltc, &b58check(196, &h)).map(|k| k[0]), Some(1));
        assert_eq!(key_on(kot, &a), None);
    }

    /// Kotia-Transaktion mit nTime (chaind arcade-chain tx.rs kotia_timed_tx)
    #[test]
    fn kotia_timed_tx() {
        let raw = hex::decode("01000000f0cddb6a01d17aa9770e9acc1951c5c0baa937d79ed1ef1ca2a4d682a5a38a59caf9b35a0b0100000000ffffffff03005a6202000000001976a914ecc6eedb31bc622d1f8dd722cacab2852113bfb888ac0000000000000000166a14617263616465206b6f7469612066697874757265f05f9303000000001976a914f627f2a55c5fd2f86c15d14c28dada92e7b8ccc088ac00000000").unwrap();
        let mut r = Rd { b: &raw, p: 0 };
        let tx = read_tx_with(&mut r, &OTHER_CHAINS[0].fmt).unwrap();
        assert_eq!(r.p, raw.len());
        assert_eq!(shown(&tx.txid), "bba0a60b2459c001a76c7797770c4366b5aedab73e5d4d77bc6f36a9a1b4878b");
        assert_eq!(tx.outs.len(), 3);
        assert_eq!(tx.outs[0].0, 40_000_000);
    }

    /// SegWit: die txid ist ohne Marker, Flags und Witness; HogEx (MWEB-Flag, Byte 00) liest sich auch
    #[test]
    fn segwit_txid() {
        let legacy = hex::decode("01000000010000000000000000000000000000000000000000000000000000000000000000ffffffff4d04ffff001d0104455468652054696d65732030332f4a616e2f32303039204368616e63656c6c6f72206f6e206272696e6b206f66207365636f6e64206261696c6f757420666f722062616e6b73ffffffff0100f2052a01000000434104678afdb0fe5548271967f1a67130b7105cd6a828e03909a67962e0ea1f61deb649f6bc3f4cef38c4f35504e51ec112de5c384df7ba0b8d578a4c702b6bf11d5fac00000000").unwrap();
        let f = OTHER_CHAINS[1].fmt;
        let id = read_tx_with(&mut Rd { b: &legacy, p: 0 }, &f).unwrap().txid;
        assert_eq!(shown(&id), "4a5e1e4baab89f3a32518a88c31bc87f618f76673e2cc77ab2127b7afdeda33b");
        let end = legacy.len() - 4;
        for (flag, tail) in [(1u8, vec![1u8, 2, 0xaa, 0xbb]), (9, vec![1, 2, 0xaa, 0xbb, 0]), (8, vec![0])] {
            let mut sw = legacy[..4].to_vec();
            sw.extend_from_slice(&[0, flag]);
            sw.extend_from_slice(&legacy[4..end]);
            sw.extend_from_slice(&tail);
            sw.extend_from_slice(&legacy[end..]);
            let mut r = Rd { b: &sw, p: 0 };
            assert_eq!(read_tx_with(&mut r, &f).unwrap().txid, id, "flag {flag}");
            assert_eq!(r.p, sw.len());
        }
    }
}

/// Eine einzelne Transaktion (roh, ohne Witness), z. B. aus getrawtransaction
pub fn parse_tx(b: &[u8]) -> Result<Tx<'_>, String> {
    let mut r = Rd { b, p: 0 };
    read_tx(&mut r)
}

#[cfg(test)]
mod realblocks {
    /// Handpruefung: UTXO_BLOCK=<Datei mit Block-Hex> UTXO_CHAIN=kot|ltctest cargo test realblocks -- --ignored --nocapture
    #[test]
    #[ignore]
    fn print_txids() {
        let raw = hex::decode(std::fs::read_to_string(std::env::var("UTXO_BLOCK").unwrap()).unwrap().trim()).unwrap();
        let c = super::OTHER_CHAINS.iter().find(|c| c.id == std::env::var("UTXO_CHAIN").unwrap()).unwrap();
        for t in super::read_block_with(&raw, &c.fmt).unwrap().2 {
            println!("TXID {}", super::shown(&t.txid));
        }
    }
}

/// Fortschritt jedes Index fuer die Monitor-Seite: <state>/index-progress.json (0644, ueber .new + rename),
/// {"t": Sekunden, "<Knoten-Prozess>": {"h": Index-Hoehe, "tip": Kettenspitze}, ...}. Hoechstens alle 5 s neu,
/// und nur wenn sich etwas bewegt hat (also auch einmal, wenn ein Index die Spitze erreicht).
fn progress_file(app: Arc<App>) {
    use std::os::unix::fs::PermissionsExt;
    let p = app.cfg.state.join("index-progress.json");
    let mut last = String::new();
    loop {
        std::thread::sleep(Duration::from_secs(5));
        let mut m = serde_json::Map::new();
        let mut add = |c: &Chain, u: &Utxo| {
            let (h, t) = u.progress();
            m.insert(c.proc.to_string(), json!({"h": h, "tip": t}));
        };
        add(&PEPE, &app.utxo.lock().unwrap());
        for ix in others() {
            add(ix.chain, &ix.u.lock().unwrap());
        }
        let now = Value::Object(m.clone()).to_string();
        if now == last {
            continue;
        }
        m.insert("t".into(), json!(crate::now()));
        let tmp = p.with_extension("new");
        if std::fs::write(&tmp, Value::Object(m).to_string()).is_ok() {
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o644));
            if std::fs::rename(&tmp, &p).is_ok() {
                last = now;
            }
        }
    }
}
