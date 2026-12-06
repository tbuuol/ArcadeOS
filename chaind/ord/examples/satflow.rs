//! Messung vor dem ltcmain-Neuaufbau (Ordinals-Plan Schritt 4): der Sat-Fluss von ord (--index-sats) ueber die
//! Rohbloecke von chaind, nur im Speicher, ohne Inscriptions. Gleiche Regeln wie updater.rs index_utxo_entries /
//! index_transaction_sats (FIFO, Coinbase zuletzt mit Subsidy + Gebuehren, Rest -> lost), nichts wird geschrieben.
//! Liest blkpos.dat/blocks.dat nur (eigene Datei-Handles, read-only); chaind laeuft unberuehrt weiter.
//!
//! Misst: Anzahl R-Eintraege (Ausgaenge mit Ranges) und Ranges, Ranges des HogAddr (HogEx Ausgang 0), groesster
//! Ausgang, R(null) (lost), und die Schreibmenge, die der Index haette (neue R + Rueckweg-Kopie der verbrauchten R +
//! R(null) neu), gesamt und davon HogAddr – nach dem alten Modell (Rueckweg je Block); seit Plan Schritt 10.2 schreibt
//! der Index unterhalb der gesetzten Hoehe keinen Rueckweg mehr, die Spalten sind dort eine Obergrenze.
//!   satflow <dir mit blkpos.dat/blocks.dat> <bis Hoehe> [alle N Bloecke eine Zeile]
use arcade_chain::params::LITECOIN_MAIN;
use arcade_chain::Block;
use chaind_ord::index::entry::{sat_range_load, sat_range_store};
use chaind_ord::Height;
use std::collections::HashMap;
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::time::Instant;

type Key = [u8; 36];

fn key(txid: &[u8; 32], vout: u32) -> Key {
  let mut k = [0u8; 36];
  k[..32].copy_from_slice(txid);
  k[32..].copy_from_slice(&vout.to_le_bytes());
  k
}

fn main() {
  let mut a = std::env::args().skip(1);
  let dir = std::path::PathBuf::from(a.next().expect("dir"));
  let to: u32 = a.next().expect("bis Hoehe").parse().unwrap();
  let every: u32 = a.next().map(|s| s.parse().unwrap()).unwrap_or(10_000);
  // Pruefung: fuer Hoehen ab SATFLOW_SHOW je Block Subsidy, Coinbase-Eingang, Coinbase-Ausgaben, verloren
  let show: u32 = std::env::var("SATFLOW_SHOW").ok().map(|s| s.parse().unwrap()).unwrap_or(u32::MAX);
  let blkpos = File::open(dir.join("blkpos.dat")).expect("blkpos.dat");
  let blocks = File::open(dir.join("blocks.dat")).expect("blocks.dat");
  let read = |h: u32| -> Option<Vec<u8>> {
    let mut p = [0u8; 12];
    blkpos.read_exact_at(&mut p, h as u64 * 12).ok()?;
    let off = u64::from_le_bytes(p[..8].try_into().unwrap());
    let n = u32::from_le_bytes(p[8..].try_into().unwrap()) as usize;
    if n == 0 {
      return None;
    }
    let mut v = vec![0u8; n];
    blocks.read_exact_at(&mut v, off).ok()?;
    Some(v)
  };

  let mut utxo: HashMap<Key, Vec<u8>> = HashMap::new();
  let mut lost: u64 = 0; // Ranges in R(null)
  let mut total_ranges: u64 = 0; // Ranges in allen R ausser null
  let (mut w_all, mut w_hog, mut w_lost) = (0u64, 0u64, 0u64); // Bytes, die der Index schreiben wuerde
  let mut hog_ranges: u64 = 0;
  let mut hog_max: u64 = 0;
  let mut max_out: (u64, u32) = (0, 0);
  let t0 = Instant::now();
  println!("hoehe  r_eintraege  ranges  hogaddr_ranges  hogaddr_max  groesster_ausgang(hoehe)  lost_ranges  geschrieben_GB  davon_hogaddr_GB  lost_GB  sek");

  for height in 0..=to {
    let block = if height == 0 {
      chaind_ord::index::updater::genesis_block()
    } else {
      let raw = read(height).unwrap_or_else(|| panic!("Block {height} fehlt"));
      Block::parse_with(&raw, &LITECOIN_MAIN.format).unwrap_or_else(|e| panic!("Block {height}: {e}"))
    };
    let h = Height(height);
    let mut coinbase_inputs: Vec<u8> = Vec::new();
    if h.subsidy() > 0 {
      let start = h.starting_sat();
      coinbase_inputs.extend(sat_range_store((start.n(), (start + h.subsidy()).n())));
    }
    let mut lost_new: Vec<u8> = Vec::new();
    for (i, tx) in block.txs.iter().enumerate().skip(1).chain(block.txs.iter().enumerate().take(1)) {
      let mut inputs: Vec<u8> = Vec::new();
      if i == 0 {
        inputs = std::mem::take(&mut coinbase_inputs);
      } else {
        for input in &tx.inputs {
          if let Some(r) = utxo.remove(&key(&input.prevout.txid.0, input.prevout.vout)) {
            w_all += r.len() as u64; // Rueckweg-Kopie
            total_ranges -= (r.len() / 11) as u64;
            inputs.extend(r);
          }
        }
      }
      // index_transaction_sats
      let mut it = inputs.chunks_exact(11).map(|c| sat_range_load(c.try_into().unwrap()));
      let mut pending: Option<(u64, u64)> = None;
      for (vout, out) in tx.outputs.iter().enumerate() {
        let mut ranges: Vec<u8> = Vec::new();
        let mut remaining = out.value;
        while remaining > 0 {
          let range = match pending.take() {
            Some(r) => r,
            None => it.next().unwrap_or_else(|| panic!("Hoehe {height} Tx {i}: zu wenig Eingaenge fuer die Ausgaenge")),
          };
          let count = range.1 - range.0;
          let assigned = if count > remaining {
            let middle = range.0 + remaining;
            pending = Some((middle, range.1));
            (range.0, middle)
          } else {
            range
          };
          ranges.extend_from_slice(&sat_range_store(assigned));
          remaining -= assigned.1 - assigned.0;
        }
        if !ranges.is_empty() {
          let n = (ranges.len() / 11) as u64;
          w_all += ranges.len() as u64;
          total_ranges += n;
          if tx.hogex && vout == 0 {
            w_hog += 2 * ranges.len() as u64; // neu + spaeter als Rueckweg-Kopie
            hog_ranges = n;
            hog_max = hog_max.max(n);
          }
          if n > max_out.0 {
            max_out = (n, height);
          }
          utxo.insert(key(&tx.txid.0, vout as u32), ranges);
        }
      }
      let mut leftover: Vec<u8> = Vec::new();
      if let Some(r) = pending {
        leftover.extend(sat_range_store(r));
      }
      for r in it {
        leftover.extend(sat_range_store(r));
      }
      if i == 0 {
        lost_new.extend(leftover);
      } else {
        coinbase_inputs.extend(leftover);
      }
    }
    if height >= show {
      let cb = &block.txs[0];
      let claimed: u64 = cb.outputs.iter().map(|o| o.value).sum();
      let lost_amt: u64 = lost_new.chunks_exact(11).map(|c| { let r = sat_range_load(c.try_into().unwrap()); r.1 - r.0 }).sum();
      println!("SHOW {height} id {} subsidy {} coinbase_out {claimed} n_out {} lost {lost_amt} lost_ranges {} txs {}", block.id.to_hex(), h.subsidy(), cb.outputs.len(), lost_new.len() / 11, block.txs.len());
    }
    if !lost_new.is_empty() {
      lost += (lost_new.len() / 11) as u64;
      // R(null) wird gelesen, verlaengert und ganz neu geschrieben, Rueckweg-Kopie des alten Werts
      let b = lost * 11 * 2;
      w_all += b;
      w_lost += b;
    }
    if height % every == 0 || height == to {
      println!(
        "{height} {} {total_ranges} {hog_ranges} {hog_max} {}({}) {lost} {:.2} {:.2} {:.2} {}",
        utxo.len(),
        max_out.0,
        max_out.1,
        w_all as f64 / 1e9,
        w_hog as f64 / 1e9,
        w_lost as f64 / 1e9,
        t0.elapsed().as_secs()
      );
    }
  }
}
