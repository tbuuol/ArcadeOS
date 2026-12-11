//! Die Omni-Liste (Schritt 3 des Index-Neubaus, Nutzer 2026-12-11): der Muenzindex schreibt jede Transaktion, die
//! Omni sein KOENNTE, mit Skript und Betrag jedes Eingangs in eine eigene Tabelle seiner Datenbank, in derselben
//! Schreib-Transaktion wie die Muenzen. Der Omni-Index (eigene Datenbank, eigener Thread) liest nur diese Liste und
//! die Block-Koepfe: er schlaegt nie eine Muenze nach und liest keine Bloecke. Omni neu aufbauen = die Liste neu lesen.
//!
//! Kandidat: die Erkennung von Omni (decode::class_at) mit OP_RETURN ab jedem Block. Nur dieser eine Teil haengt am
//! Omni-Stand (Feature 1, NULLDATA_BLOCK); ohne ihn ist die Liste eine Obermenge: es fehlt keine, es koennen einige zu
//! viel sein, die Omni dann wie bisher selbst verwirft.
//!
//! Schluessel: Hoehe BE | Position im Block BE. Wert: Laenge der rohen Transaktion u32 BE, die rohe Transaktion, dann
//! die Eingaenge wie `I` (Anzahl u32 BE, je Eingang Betrag u64 BE, Skriptlaenge u32 BE, Skript).

use crate::params::OmniNet;
use arcade_chain::{Block, Tx};
use chaind_core::kv::{Env, RoTxn, RwTxn, Table};
use chaind_core::mempool::Coin;
use std::ops::Bound;
use std::sync::OnceLock;

type R<T> = Result<T, String>;

/// Kann die Transaktion an `height` Omni sein? (Obermenge, siehe oben)
pub fn candidate(net: &OmniNet, tx: &Tx, height: u32) -> bool {
    height >= net.start && crate::decode::class_at(net, tx, height, i64::MIN).is_some()
}

/// Ein Eintrag: Position im Block, rohe Transaktion, (Skript, Betrag) je Eingang
pub type Entry = (u32, Vec<u8>, Vec<(Vec<u8>, u64)>);

pub struct OmniList {
    pub net: &'static OmniNet,
    t: OnceLock<Table>,
}

impl OmniList {
    pub fn new(net: &'static OmniNet) -> OmniList {
        OmniList { net, t: OnceLock::new() }
    }

    fn table(&self) -> R<Table> {
        self.t.get().copied().ok_or_else(|| "omnilist: nicht geoeffnet".to_string())
    }

    /// Die Eintraege eines Blocks, in der Reihenfolge im Block
    pub fn block(&self, r: &RoTxn, height: u32) -> R<Vec<Entry>> {
        let t = self.table()?;
        let mut out = Vec::new();
        for x in t.prefix_iter(r, &height.to_be_bytes()).map_err(|e| e.to_string())? {
            let (k, v) = x.map_err(|e| e.to_string())?;
            let pos = u32::from_be_bytes(k.get(4..8).and_then(|s| s.try_into().ok()).ok_or("omnilist: Schluessel unlesbar")?);
            out.push(decode(pos, &v).ok_or_else(|| format!("omnilist: Eintrag {height}/{pos} unlesbar"))?);
        }
        Ok(out)
    }

    /// Die Eintraege der Bloecke `from..=to` in einem Durchgang, je Hoehe
    pub fn range(&self, r: &RoTxn, from: u32, to: u32) -> R<std::collections::BTreeMap<u32, Vec<Entry>>> {
        let t = self.table()?;
        let (lo, hi) = (key(from, 0), key(to, u32::MAX));
        let mut out: std::collections::BTreeMap<u32, Vec<Entry>> = Default::default();
        for x in t.range(r, (Bound::Included(&lo[..]), Bound::Included(&hi[..]))).map_err(|e| e.to_string())? {
            let (k, v) = x.map_err(|e| e.to_string())?;
            let h = u32::from_be_bytes(k.get(..4).and_then(|s| s.try_into().ok()).ok_or("omnilist: Schluessel unlesbar")?);
            let pos = u32::from_be_bytes(k.get(4..8).and_then(|s| s.try_into().ok()).ok_or("omnilist: Schluessel unlesbar")?);
            out.entry(h).or_default().push(decode(pos, &v).ok_or_else(|| format!("omnilist: Eintrag {h}/{pos} unlesbar"))?);
        }
        Ok(out)
    }

    /// Wie viele Eintraege (Status, Vergleich)
    pub fn len(&self, r: &RoTxn) -> R<u64> {
        self.table()?.len(r).map_err(|e| e.to_string())
    }
}

fn key(height: u32, pos: u32) -> [u8; 8] {
    let mut k = [0u8; 8];
    k[..4].copy_from_slice(&height.to_be_bytes());
    k[4..].copy_from_slice(&pos.to_be_bytes());
    k
}

fn encode(raw: &[u8], coins: &[Coin]) -> Vec<u8> {
    let mut v = Vec::with_capacity(8 + raw.len() + coins.iter().map(|c| 12 + c.script.len()).sum::<usize>());
    v.extend((raw.len() as u32).to_be_bytes());
    v.extend(raw);
    v.extend((coins.len() as u32).to_be_bytes());
    for c in coins {
        v.extend(c.value.to_be_bytes());
        v.extend((c.script.len() as u32).to_be_bytes());
        v.extend(&c.script);
    }
    v
}

fn decode(pos: u32, v: &[u8]) -> Option<Entry> {
    let len = u32::from_be_bytes(v.get(..4)?.try_into().ok()?) as usize;
    let raw = v.get(4..4 + len)?.to_vec();
    let coins = crate::state::decode_inputs(v.get(4 + len..)?)?;
    Some((pos, raw, coins))
}

impl chaind_core::sink::BlockSink for OmniList {
    fn name(&self) -> &'static str {
        "omnilist"
    }

    fn open(&self, env: &Env, w: &mut RwTxn) -> R<()> {
        let t = env.create_table(w, "omnilist").map_err(|e| e.to_string())?;
        let _ = self.t.set(t);
        Ok(())
    }

    fn connect(&self, w: &mut RwTxn, block: &Block, height: u32, spent: &[Vec<Coin>]) -> R<()> {
        if height < self.net.start {
            return Ok(());
        }
        let t = self.table()?;
        for (i, tx) in block.txs.iter().enumerate() {
            if candidate(self.net, tx, height) {
                let coins = spent.get(i).map(Vec::as_slice).unwrap_or(&[]);
                t.put(w, &key(height, i as u32), &encode(&tx.raw, coins)).map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }

    fn disconnect(&self, w: &mut RwTxn, height: u32) -> R<()> {
        let t = self.table()?;
        let (from, to) = (key(height, 0), key(height, u32::MAX));
        t.delete_range(w, (Bound::Included(&from[..]), Bound::Included(&to[..]))).map_err(|e| e.to_string())
    }
}
