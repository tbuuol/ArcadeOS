//! Index ueber den besten Zweig, auf der NVMe (Plan K3: /state/arcnode/data/index), in LMDB wie die Indizes von
//! chaind. Inhalt wie der ARCADE-Index von arcade-v1 (arcade-chaindb Kern + Addresses-Index):
//!   - Transaktion -> Hoehe und Block
//!   - Verlauf je Adresse mit Betraegen (wie v1 SCRIPT_HIST: empfangen / ausgegeben je Transaktion)
//!   - unverbrauchte Coins je Adresse als Tabelle (wie v1 BY_SCRIPT)
//!   - wer eine Ausgabe ausgab (wie v1 SPENDS)
//! "Adresse" ist dabei die Skript-Kennung von v1 (schema.rs script_id, 21 Bytes): P2PKH und P2PK desselben
//! Schluessels sind eine Adresse, P2SH die eigene, alles andere sha256 des Skripts.
//!
//! Jeder Block ist ein Schreibvorgang (ganz oder gar nicht, auch bei Stromausfall), mit ihm der Stand "bis zu welchem
//! Block". Was ein Block geaendert hat, steht in seinem blk-Eintrag; damit wird er beim Umbau zurueckgenommen, ohne
//! die Kette zu fragen. Beim Start wird nur nachgeholt, was fehlt (node::catch_up).
//!
//! Tabellen (Hoehen und Zahlen big-endian):
//!   tx     txid -> Hoehe (8) | Block (32)
//!   utxo   txid | vout (4) -> Kennung (21) | Hoehe (8) | Betrag (8) | Coinbase (1) | Skript
//!   coins  Kennung | Hoehe | txid | vout -> Betrag (8) | Coinbase (1) | Skript
//!   hist   Kennung | Hoehe | txid -> empfangen (8) | ausgegeben (8)
//!   spent  txid | vout -> txid des Ausgebenden (32) | Eingang (4) | Hoehe (8)
//!   blk    Block -> Hoehe | Vorgaenger | txids | hist-Schluessel | spent-Schluessel | neue utxo | verbrauchte utxo
//!   meta   "form", "tip" -> Hoehe | Block, "txs" -> Anzahl

use std::collections::BTreeMap;
use std::path::Path;

use arcade_chain::hash::{hash160, sha256};
use arcade_chain::{Hash256, OutPoint, Tx};
use heed::types::Bytes;
use heed::{Database, Env, EnvOpenOptions, RoTxn, RwTxn};

/// Form der Tabellen; eine andere Form wird verworfen und neu gebaut
const FORM: &[u8] = b"arcnode-index-2";
/// Groesse der Abbildung (nur Adressraum, die Datei waechst mit dem Inhalt)
const MAP_BYTES: usize = 32 << 30;

pub type Sid = [u8; 21];

type Db = Database<Bytes, Bytes>;

pub struct Index {
    env: Env,
    tx: Db,
    utxo: Db,
    coins: Db,
    hist: Db,
    spent: Db,
    blk: Db,
    meta: Db,
}

/// Ein Coin aus dem Index
#[derive(Debug, Clone, PartialEq)]
pub struct Coin {
    pub out: OutPoint,
    pub value: u64,
    pub height: u64,
    pub coinbase: bool,
    pub script: Vec<u8>,
}

/// Ein Eintrag im Verlauf einer Adresse
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hist {
    pub height: u64,
    pub txid: Hash256,
    pub received: u64,
    pub spent: u64,
}

fn e(x: heed::Error) -> String {
    format!("index: {x}")
}

/// Die Adress-Kennung eines Skripts, genau wie arcade-v1 (arcade-chaindb schema.rs script_id)
pub fn script_id(s: &[u8]) -> Sid {
    let mut id = [0u8; 21];
    if s.len() == 25 && s[0] == 0x76 && s[1] == 0xa9 && s[2] == 0x14 && s[23] == 0x88 && s[24] == 0xac {
        id[1..].copy_from_slice(&s[3..23]);
    } else if s.len() == 23 && s[0] == 0xa9 && s[1] == 0x14 && s[22] == 0x87 {
        id[0] = 1;
        id[1..].copy_from_slice(&s[2..22]);
    } else if (s.len() == 35 && s[0] == 33 && s[34] == 0xac) || (s.len() == 67 && s[0] == 65 && s[66] == 0xac) {
        id[1..].copy_from_slice(&hash160(&s[1..s.len() - 1]));
    } else {
        id[0] = 2;
        id[1..].copy_from_slice(&sha256(s)[..20]);
    }
    id
}

fn k_out(op: &OutPoint) -> Vec<u8> {
    let mut k = op.txid.0.to_vec();
    k.extend_from_slice(&op.vout.to_be_bytes());
    k
}

fn k_coin(sid: &Sid, h: u64, op: &OutPoint) -> Vec<u8> {
    let mut k = sid.to_vec();
    k.extend_from_slice(&h.to_be_bytes());
    k.extend_from_slice(&k_out(op));
    k
}

fn k_hist(sid: &Sid, h: u64, txid: &Hash256) -> Vec<u8> {
    let mut k = sid.to_vec();
    k.extend_from_slice(&h.to_be_bytes());
    k.extend_from_slice(&txid.0);
    k
}

fn hash_at(b: &[u8], at: usize) -> Option<Hash256> {
    Some(Hash256(b.get(at..at + 32)?.try_into().ok()?))
}

fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// utxo-Wert: Kennung | Hoehe | Betrag | Coinbase | Skript
struct Utxo {
    sid: Sid,
    h: u64,
    value: u64,
    cb: bool,
    script: Vec<u8>,
}

impl Utxo {
    fn enc(&self) -> Vec<u8> {
        let mut v = self.sid.to_vec();
        v.extend_from_slice(&self.h.to_be_bytes());
        v.extend_from_slice(&self.value.to_be_bytes());
        v.push(self.cb as u8);
        v.extend_from_slice(&self.script);
        v
    }

    fn dec(b: &[u8]) -> Option<Utxo> {
        Some(Utxo { sid: b.get(..21)?.try_into().ok()?, h: u64_at(b, 21)?, value: u64_at(b, 29)?, cb: *b.get(37)? == 1, script: b.get(38..)?.to_vec() })
    }

    /// Wert in coins: Betrag | Coinbase | Skript
    fn coin_val(&self) -> Vec<u8> {
        let mut v = self.value.to_be_bytes().to_vec();
        v.push(self.cb as u8);
        v.extend_from_slice(&self.script);
        v
    }
}

/// Was ein Block geaendert hat (blk-Eintrag)
#[derive(Default)]
struct Rec {
    h: u64,
    prev: Hash256,
    txids: Vec<Hash256>,
    hist: Vec<Vec<u8>>,
    spent: Vec<Vec<u8>>,
    created: Vec<Vec<u8>>,
    /// verbrauchte utxo: Schluessel, alter Wert
    used: Vec<(Vec<u8>, Vec<u8>)>,
}

fn put_list(o: &mut Vec<u8>, l: &[Vec<u8>]) {
    o.extend_from_slice(&(l.len() as u32).to_be_bytes());
    for x in l {
        o.extend_from_slice(&(x.len() as u32).to_be_bytes());
        o.extend_from_slice(x);
    }
}

fn get_list(b: &[u8], at: &mut usize) -> Option<Vec<Vec<u8>>> {
    let n = u32_at(b, *at)? as usize;
    *at += 4;
    let mut v = Vec::with_capacity(n.min(1 << 16));
    for _ in 0..n {
        let l = u32_at(b, *at)? as usize;
        *at += 4;
        v.push(b.get(*at..*at + l)?.to_vec());
        *at += l;
    }
    Some(v)
}

impl Rec {
    fn enc(&self) -> Vec<u8> {
        let mut o = self.h.to_be_bytes().to_vec();
        o.extend_from_slice(&self.prev.0);
        put_list(&mut o, &self.txids.iter().map(|t| t.0.to_vec()).collect::<Vec<_>>());
        put_list(&mut o, &self.hist);
        put_list(&mut o, &self.spent);
        put_list(&mut o, &self.created);
        let flat: Vec<Vec<u8>> = self.used.iter().flat_map(|(k, v)| [k.clone(), v.clone()]).collect();
        put_list(&mut o, &flat);
        o
    }

    fn dec(b: &[u8]) -> Option<Rec> {
        let mut at = 40;
        let txids = get_list(b, &mut at)?.iter().map(|t| hash_at(t, 0)).collect::<Option<Vec<_>>>()?;
        let hist = get_list(b, &mut at)?;
        let spent = get_list(b, &mut at)?;
        let created = get_list(b, &mut at)?;
        let flat = get_list(b, &mut at)?;
        let used = flat.chunks(2).filter(|c| c.len() == 2).map(|c| (c[0].clone(), c[1].clone())).collect();
        Some(Rec { h: u64_at(b, 0)?, prev: hash_at(b, 8)?, txids, hist, spent, created, used })
    }
}

impl Index {
    /// Den Index in `dir` oeffnen (anlegen, wenn er fehlt; in anderer Form: leeren und neu bauen lassen)
    pub fn open(dir: &Path) -> Result<Index, String> {
        std::fs::create_dir_all(dir).map_err(|x| format!("{}: {x}", dir.display()))?;
        let env = unsafe { EnvOpenOptions::new().map_size(MAP_BYTES).max_dbs(8).open(dir) }.map_err(e)?;
        let mut w = env.write_txn().map_err(e)?;
        let mut db = |name: &str| -> Result<Db, String> { env.create_database(&mut w, Some(name)).map_err(e) };
        let (tx, utxo, coins, hist, spent, blk, meta) = (db("tx")?, db("utxo")?, db("coins")?, db("hist")?, db("spent")?, db("blk")?, db("meta")?);
        if meta.get(&w, b"form").map_err(e)? != Some(FORM) {
            for d in [&tx, &utxo, &coins, &hist, &spent, &blk, &meta] {
                d.clear(&mut w).map_err(e)?;
            }
            meta.put(&mut w, b"form", FORM).map_err(e)?;
        }
        w.commit().map_err(e)?;
        Ok(Index { env, tx, utxo, coins, hist, spent, blk, meta })
    }

    fn read(&self) -> Result<RoTxn<'_>, String> {
        self.env.read_txn().map_err(e)
    }

    /// Bis zu welchem Block der Index reicht (Hoehe, Block); None = leer
    pub fn tip(&self) -> Option<(u64, Hash256)> {
        let r = self.read().ok()?;
        let v = self.meta.get(&r, b"tip").ok()??;
        Some((u64_at(v, 0)?, hash_at(v, 8)?))
    }

    fn set_tip(&self, w: &mut RwTxn, h: u64, id: &Hash256) -> Result<(), String> {
        let mut v = h.to_be_bytes().to_vec();
        v.extend_from_slice(&id.0);
        self.meta.put(w, b"tip", &v).map_err(e)
    }

    fn add_txs(&self, w: &mut RwTxn, by: i64) -> Result<(), String> {
        let n = self.meta.get(w, b"txs").map_err(e)?.and_then(|v| u64_at(v, 0)).unwrap_or(0);
        self.meta.put(w, b"txs", &(n as i64 + by).max(0).to_be_bytes()).map_err(e)
    }

    /// Block `id` auf Hoehe `h` (Vorgaenger `prev`) kommt auf den besten Zweig. Die Ausgaben, die seine Eingaenge
    /// verbrauchen, stehen im Index (Bloecke davor, oder weiter vorn in diesem Block).
    pub fn join(&mut self, id: Hash256, h: u64, prev: Hash256, txs: &[Tx]) -> Result<(), String> {
        let mut w = self.env.write_txn().map_err(e)?;
        let mut rec = Rec { h, prev, ..Default::default() };
        let mut loc = h.to_be_bytes().to_vec();
        loc.extend_from_slice(&id.0);
        let mut added = 0i64;
        let mut missing = 0usize;
        for t in txs {
            rec.txids.push(t.txid);
            if self.tx.get(&w, &t.txid.0).map_err(e)?.is_none() {
                added += 1;
            }
            self.tx.put(&mut w, &t.txid.0, &loc).map_err(e)?;
            // je Adresse: empfangen, ausgegeben
            let mut moved: BTreeMap<Sid, (u64, u64)> = BTreeMap::new();
            if !t.is_coinbase() {
                for (n, i) in t.inputs.iter().enumerate() {
                    let k = k_out(&i.prevout);
                    let Some(old) = self.utxo.get(&w, &k).map_err(e)?.map(<[u8]>::to_vec) else {
                        missing += 1;
                        continue;
                    };
                    let Some(u) = Utxo::dec(&old) else { continue };
                    self.utxo.delete(&mut w, &k).map_err(e)?;
                    self.coins.delete(&mut w, &k_coin(&u.sid, u.h, &i.prevout)).map_err(e)?;
                    let mut sp = t.txid.0.to_vec();
                    sp.extend_from_slice(&(n as u32).to_be_bytes());
                    sp.extend_from_slice(&h.to_be_bytes());
                    self.spent.put(&mut w, &k, &sp).map_err(e)?;
                    rec.spent.push(k.clone());
                    rec.used.push((k, old));
                    moved.entry(u.sid).or_default().1 += u.value;
                }
            }
            for (n, o) in t.outputs.iter().enumerate() {
                // keine Coins: OP_RETURN, zu lange Skripte (die Regel der Kette, arcade-arc script::unspendable; v1
                // laesst sie ebenso aus Coins und Verlauf)
                if arcade_arc::script::unspendable(&o.script_pubkey) {
                    continue;
                }
                let op = OutPoint { txid: t.txid, vout: n as u32 };
                let u = Utxo { sid: script_id(&o.script_pubkey), h, value: o.value, cb: t.is_coinbase(), script: o.script_pubkey.clone() };
                let k = k_out(&op);
                self.utxo.put(&mut w, &k, &u.enc()).map_err(e)?;
                self.coins.put(&mut w, &k_coin(&u.sid, h, &op), &u.coin_val()).map_err(e)?;
                rec.created.push(k);
                moved.entry(u.sid).or_default().0 += o.value;
            }
            for (sid, (rcv, snt)) in moved {
                let k = k_hist(&sid, h, &t.txid);
                let mut v = rcv.to_be_bytes().to_vec();
                v.extend_from_slice(&snt.to_be_bytes());
                self.hist.put(&mut w, &k, &v).map_err(e)?;
                rec.hist.push(k);
            }
        }
        if missing > 0 {
            eprintln!("arcnode: index: block {} at {h} spends {missing} outputs the index doesn't hold", id.to_hex());
        }
        self.blk.put(&mut w, &id.0, &rec.enc()).map_err(e)?;
        self.add_txs(&mut w, added)?;
        self.set_tip(&mut w, h, &id)?;
        w.commit().map_err(e)
    }

    /// Der oberste Block `id` verlaesst den besten Zweig; der Index steht danach auf seinem Vorgaenger.
    /// Braucht die Kette nicht (alles steht im blk-Eintrag).
    pub fn undo(&mut self, id: Hash256) -> Result<(), String> {
        let mut w = self.env.write_txn().map_err(e)?;
        let rec = {
            let raw = self.blk.get(&w, &id.0).map_err(e)?.ok_or_else(|| format!("index: block {} not in the index", id.to_hex()))?;
            Rec::dec(raw).ok_or("index: unreadable block record")?
        };
        // erst die verbrauchten Coins zurueck, dann die neuen weg (ein im selben Block erzeugter und verbrauchter
        // Coin ist danach also weg)
        for (k, old) in &rec.used {
            let Some(u) = Utxo::dec(old) else { continue };
            let op = OutPoint { txid: hash_at(k, 0).ok_or("index: bad key")?, vout: u32_at(k, 32).ok_or("index: bad key")? };
            self.utxo.put(&mut w, k, old).map_err(e)?;
            self.coins.put(&mut w, &k_coin(&u.sid, u.h, &op), &u.coin_val()).map_err(e)?;
        }
        for k in &rec.created {
            let Some(u) = self.utxo.get(&w, k).map_err(e)?.and_then(Utxo::dec) else { continue };
            let op = OutPoint { txid: hash_at(k, 0).ok_or("index: bad key")?, vout: u32_at(k, 32).ok_or("index: bad key")? };
            self.utxo.delete(&mut w, k).map_err(e)?;
            self.coins.delete(&mut w, &k_coin(&u.sid, u.h, &op)).map_err(e)?;
        }
        for k in &rec.spent {
            self.spent.delete(&mut w, k).map_err(e)?;
        }
        for k in &rec.hist {
            self.hist.delete(&mut w, k).map_err(e)?;
        }
        let mut gone = 0i64;
        for t in &rec.txids {
            if self.tx.get(&w, &t.0).map_err(e)?.and_then(|v| hash_at(v, 8)) == Some(id) {
                self.tx.delete(&mut w, &t.0).map_err(e)?;
                gone += 1;
            }
        }
        self.blk.delete(&mut w, &id.0).map_err(e)?;
        self.add_txs(&mut w, -gone)?;
        self.set_tip(&mut w, rec.h.saturating_sub(1), &rec.prev)?;
        w.commit().map_err(e)
    }

    pub fn tx(&self, txid: &Hash256) -> Option<(u64, Hash256)> {
        let r = self.read().ok()?;
        let v = self.tx.get(&r, &txid.0).ok()??;
        Some((u64_at(v, 0)?, hash_at(v, 8)?))
    }

    /// Verlauf einer Adresse (Kennung ihres Skripts), aelteste zuerst
    pub fn history(&self, script: &[u8]) -> Vec<Hist> {
        let Ok(r) = self.read() else { return Vec::new() };
        let Ok(it) = self.hist.prefix_iter(&r, &script_id(script)) else { return Vec::new() };
        it.filter_map(|x| x.ok())
            .filter_map(|(k, v)| Some(Hist { height: u64_at(k, 21)?, txid: hash_at(k, 29)?, received: u64_at(v, 0)?, spent: u64_at(v, 8)? }))
            .collect()
    }

    /// Unverbrauchte Coins einer Adresse, aelteste zuerst
    pub fn coins(&self, script: &[u8]) -> Vec<Coin> {
        let Ok(r) = self.read() else { return Vec::new() };
        let Ok(it) = self.coins.prefix_iter(&r, &script_id(script)) else { return Vec::new() };
        it.filter_map(|x| x.ok())
            .filter_map(|(k, v)| {
                Some(Coin { out: OutPoint { txid: hash_at(k, 29)?, vout: u32_at(k, 61)? }, value: u64_at(v, 0)?, height: u64_at(k, 21)?,
                            coinbase: *v.get(8)? == 1, script: v.get(9..)?.to_vec() })
            })
            .collect()
    }

    /// Wer eine Ausgabe ausgab: (Transaktion, Eingang, Hoehe)
    pub fn spender(&self, op: &OutPoint) -> Option<(Hash256, u32, u64)> {
        let r = self.read().ok()?;
        let v = self.spent.get(&r, &k_out(op)).ok()??;
        Some((hash_at(v, 0)?, u32_at(v, 32)?, u64_at(v, 36)?))
    }

    pub fn txs(&self) -> usize {
        let Ok(r) = self.read() else { return 0 };
        self.meta.get(&r, b"txs").ok().flatten().and_then(|v| u64_at(v, 0)).unwrap_or(0) as usize
    }

    /// Alle unverbrauchten Coins (Vergleich mit der Coin-Menge der Kette)
    pub fn all_coins(&self) -> Vec<(OutPoint, u64)> {
        let Ok(r) = self.read() else { return Vec::new() };
        let Ok(it) = self.utxo.iter(&r) else { return Vec::new() };
        it.filter_map(|x| x.ok()).filter_map(|(k, v)| Some((OutPoint { txid: hash_at(k, 0)?, vout: u32_at(k, 32)? }, Utxo::dec(v)?.value))).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcade_chain::{TxIn, TxOut};

    fn p2pkh(b: u8) -> Vec<u8> {
        let mut s = vec![0x76, 0xa9, 0x14];
        s.extend_from_slice(&[b; 20]);
        s.extend_from_slice(&[0x88, 0xac]);
        s
    }

    fn tx(ins: &[(Hash256, u32)], outs: &[(&[u8], u64)], salt: u8) -> Tx {
        let inputs = if ins.is_empty() {
            vec![TxIn { prevout: OutPoint { txid: Hash256([0; 32]), vout: u32::MAX }, script_sig: vec![salt], sequence: 0, witness: vec![] }]
        } else {
            ins.iter().map(|(t, v)| TxIn { prevout: OutPoint { txid: *t, vout: *v }, script_sig: vec![salt], sequence: 0, witness: vec![] }).collect()
        };
        Tx { version: 1, time: None, inputs, outputs: outs.iter().map(|(s, v)| TxOut { value: *v, script_pubkey: s.to_vec() }).collect(),
             lock_time: 0, txid: Hash256([salt; 32]), raw: vec![], hogex: false }
    }

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("arcnode-index-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn script_ids_are_v1s() {
        // P2PK eines Schluessels = P2PKH desselben Schluessels
        let key = [2u8; 33];
        let mut pk = vec![33];
        pk.extend_from_slice(&key);
        pk.push(0xac);
        let mut pkh = vec![0x76, 0xa9, 0x14];
        pkh.extend_from_slice(&hash160(&key));
        pkh.extend_from_slice(&[0x88, 0xac]);
        assert_eq!(script_id(&pk), script_id(&pkh));
        assert_eq!(script_id(&pkh)[0], 0);
        let mut sh = vec![0xa9, 0x14];
        sh.extend_from_slice(&[9; 20]);
        sh.push(0x87);
        assert_eq!(script_id(&sh)[0], 1);
        assert_eq!(script_id(b"\x51\x21")[0], 2);
    }

    #[test]
    fn join_and_undo_keep_coins_history_and_spends_to_the_best_branch_on_disk() {
        let d = dir("join");
        let (a, b) = (p2pkh(0xaa), p2pkh(0xbb));
        let (b0, b1, b2) = (Hash256([0xb0; 32]), Hash256([0xb1; 32]), Hash256([0xb2; 32]));
        let mut ix = Index::open(&d).unwrap();
        // Block 1: 50 an A
        ix.join(b1, 1, b0, &[tx(&[], &[(&a, 50)], 1)]).unwrap();
        assert_eq!(ix.coins(&a).len(), 1);
        // Block 2: A zahlt 30 an B, 20 zurueck an A; dieselbe Transaktion im Block wird weiter ausgegeben (B -> A)
        let t2 = tx(&[(Hash256([1; 32]), 0)], &[(&b, 30), (&a, 20)], 2);
        let t3 = tx(&[(Hash256([2; 32]), 0)], &[(&a, 30)], 3);
        ix.join(b2, 2, b1, &[tx(&[], &[(&b, 1)], 9), t2, t3]).unwrap();
        let h = ix.history(&a);
        assert_eq!(h.iter().map(|x| (x.height, x.txid.0[0], x.received, x.spent)).collect::<Vec<_>>(), vec![(1, 1, 50, 0), (2, 2, 20, 50), (2, 3, 30, 0)]);
        assert_eq!(ix.history(&b).iter().map(|x| (x.txid.0[0], x.received, x.spent)).collect::<Vec<_>>(), vec![(2, 30, 0), (3, 0, 30), (9, 1, 0)]);
        assert_eq!(ix.coins(&a).iter().map(|c| c.value).sum::<u64>(), 50);
        assert_eq!(ix.coins(&b).iter().map(|c| (c.value, c.coinbase)).collect::<Vec<_>>(), vec![(1, true)]);
        assert_eq!(ix.spender(&OutPoint { txid: Hash256([1; 32]), vout: 0 }), Some((Hash256([2; 32]), 0, 2)));
        assert_eq!(ix.spender(&OutPoint { txid: Hash256([2; 32]), vout: 0 }), Some((Hash256([3; 32]), 0, 2)));
        assert_eq!((ix.txs(), ix.tip()), (4, Some((2, b2))));
        // wieder geoeffnet: alles noch da; Block 2 zurueck = Stand nach Block 1
        drop(ix);
        let mut ix = Index::open(&d).unwrap();
        assert_eq!(ix.all_coins().len(), 3);
        ix.undo(b2).unwrap();
        assert_eq!(ix.coins(&a).iter().map(|c| (c.out.txid.0[0], c.value)).collect::<Vec<_>>(), vec![(1, 50)]);
        assert!(ix.coins(&b).is_empty() && ix.history(&b).is_empty());
        assert_eq!(ix.history(&a).len(), 1);
        assert!(ix.spender(&OutPoint { txid: Hash256([1; 32]), vout: 0 }).is_none());
        assert_eq!((ix.txs(), ix.tip(), ix.all_coins().len()), (1, Some((1, b1)), 1));
        ix.undo(b1).unwrap();
        assert_eq!((ix.txs(), ix.tip(), ix.all_coins().len()), (0, Some((0, b0)), 0));
        assert!(ix.undo(b1).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
