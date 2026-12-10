//! Messung: der ltcmain-Index weiter ab der Hoehe einer KOPIE, aus den Rohbloecken (nur lesend), mit und ohne
//! Schreib-Puffer (index::Buffer). Sinks und Stapel wie index.rs run() beim Aufholen, ohne consensus::check.
//!   cachemeasure run <blocks-dir> <kopie-dir> <bis Hoehe> plain|buffer <tip> [Sekunden je Stapel]
//!   cachemeasure cmp <dir-a> <dir-b>      alle Tabellen Eintrag fuer Eintrag (ids/undo: der gemeinsame Teil am Ende)
use arcade_chain::params::LITECOIN_MAIN;
use arcade_chain::Block;
use chaind_core::sink::{BlockSink, BlockSource};
use chaind_ltc::Index;
use heed::types::Bytes;
use heed::{Database, EnvFlags, EnvOpenOptions};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct Raw {
    blkpos: File,
    blocks: File,
}

impl BlockSource for Raw {
    fn block(&self, h: u32) -> Option<Block> {
        let mut p = [0u8; 12];
        self.blkpos.read_exact_at(&mut p, h as u64 * 12).ok()?;
        let n = u32::from_le_bytes(p[8..].try_into().unwrap()) as usize;
        if n == 0 {
            return None;
        }
        let mut v = vec![0u8; n];
        self.blocks.read_exact_at(&mut v, u64::from_le_bytes(p[..8].try_into().unwrap())).ok()?;
        Block::parse_with(&v, &LITECOIN_MAIN.format).ok()
    }
}

fn run(a: &[String]) {
    let (src, dir, to, buffer, tip) = (PathBuf::from(&a[0]), PathBuf::from(&a[1]), a[2].parse::<u32>().unwrap(), a[3] == "buffer", a[4].parse::<u32>().unwrap());
    let secs = a.get(5).map_or(if buffer { 300 } else { 60 }, |s| s.parse().unwrap());
    assert!(!dir.starts_with("/media"), "nie die Live-LMDB");
    let raw = Raw { blkpos: File::open(src.join("blkpos.dat")).unwrap(), blocks: File::open(src.join("blocks.dat")).unwrap() };
    let ord = Arc::new(
        chaind_ord::index::OrdSink::with_runes(chaind_ord::index::LTC_MAINNET, chaind_ord::runes::Network::Bitcoin)
            .with_sats()
            .with_lag(chaind_ord::index::LAG)
            .with_meta(chaind_ord::meta::config::Network::Mainnet, chaind_ord::meta::config::ProtocolProfile::Standard)
            .unwrap(),
    );
    let proto = Arc::new(chaind_protocols::sink::ProtocolsSink::new(chaind_protocols::LTC_MAINNET, ord.clone()));
    let omni = Arc::new(chaind_omni::state::OmniSink::new(&chaind_omni::params::OMNILITE_LTC));
    let sinks: Vec<Arc<dyn BlockSink>> = vec![ord, proto, omni];
    let idx = Index::open_with(&dir, sinks.clone()).unwrap();
    let meta: Database<Bytes, Bytes> = {
        let r = idx.env.read_txn().unwrap();
        idx.env.open_database(&r, Some("meta")).unwrap().unwrap()
    };
    let from = idx.indexed();
    let mut h = from;
    println!("ab {h} bis {to}, {}", a[3]);
    let t0 = Instant::now();
    while h < to {
        idx.sink_work(&raw, h).unwrap();
        for s in &sinks {
            s.set_settled(tip - 300);
        }
        let tb = Instant::now();
        let start = h;
        let mut w = idx.env.write_txn().unwrap();
        if buffer {
            idx.buffer_begin();
        }
        while h < to && tb.elapsed() < Duration::from_secs(secs) && idx.buffered() < chaind_ltc::BUFFER_MAX {
            let b = raw.block(h + 1).unwrap();
            idx.apply_block_from(&mut w, &b, h + 1, &raw).unwrap_or_else(|e| panic!("Block {}: {e}", h + 1));
            h += 1;
        }
        let (mb, work, tf) = (idx.buffered() >> 20, tb.elapsed().as_secs_f64(), Instant::now());
        idx.buffer_flush(&mut w).unwrap();
        meta.put(&mut w, b"indexed", &h.to_be_bytes()).unwrap();
        let flush = tf.elapsed().as_secs_f64();
        w.commit().unwrap();
        println!("bis {h}: {} Bloecke, {work:.1} s, Puffer {mb} MB, schreiben {flush:.1} s, commit {:.1} s, letzte Seite {}", h - start, tf.elapsed().as_secs_f64() - flush, idx.env.info().last_page_number);
    }
    let s = t0.elapsed().as_secs_f64();
    println!("GESAMT {} Bloecke in {s:.1} s = {:.2} Bl/s", h - from, (h - from) as f64 / s);
}

fn cmp(a: &Path, b: &Path) {
    let open = |d: &Path| unsafe { EnvOpenOptions::new().map_size(256 << 30).max_dbs(32).flags(EnvFlags::READ_ONLY).open(d.join("index.lmdb")) }.unwrap();
    let (ea, eb) = (open(a), open(b));
    let (ra, rb) = (ea.read_txn().unwrap(), eb.read_txn().unwrap());
    let mut bad = 0;
    for name in ["meta", "out", "addr", "ids", "undo", "ord", "ordmeta", "protocols", "omni", "omni_undo"] {
        let t = |e: &heed::Env, r: &heed::RoTxn| e.open_database::<Bytes, Bytes>(r, Some(name)).unwrap();
        let (Some(da), Some(db)) = (t(&ea, &ra), t(&eb, &rb)) else {
            println!("{name}: fehlt");
            continue;
        };
        let (na, nb) = (da.len(&ra).unwrap(), db.len(&rb).unwrap());
        let same = if name == "ids" || name == "undo" {
            da.rev_iter(&ra).unwrap().zip(db.rev_iter(&rb).unwrap()).all(|(x, y)| x.unwrap() == y.unwrap())
        } else {
            na == nb && da.iter(&ra).unwrap().zip(db.iter(&rb).unwrap()).all(|(x, y)| x.unwrap() == y.unwrap())
        };
        bad += !same as u32;
        println!("{name}: {na} / {nb} Eintraege, {}", if same { "gleich" } else { "UNGLEICH" });
    }
    std::process::exit(bad as i32);
}

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    match a[0].as_str() {
        "run" => run(&a[1..]),
        _ => cmp(Path::new(&a[1]), Path::new(&a[2])),
    }
}
