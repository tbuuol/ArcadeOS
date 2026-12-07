//! Messung (2026-12-06): der ECHTE Schreibpfad des ltcmain-Neuaufbaus (Index + OrdSink mit Runen/Sats/Meta + OmniSink)
//! in eine FRISCHE Test-LMDB, gespeist aus den Rohbloecken von chaind (blkpos.dat/blocks.dat nur lesend, eigene
//! Handles). Stapel wie index.rs run() beim Aufholen (50.000 Bloecke / 60 s je Schreib-Transaktion), set_settled =
//! Spitze − 300 (wie beim Neuaufbau: alle gemessenen Bloecke sind gesetzt). Ohne consensus::check (schreibt nichts).
//! Setzt nach einem Abbruch an der eigenen Marke (Tabelle `measure`) fort.
//!   ordmeasure <blocks-dir> <test-dir> <bis Hoehe> <max Sekunden> <Statistik alle N Bloecke> [tip]
use arcade_chain::params::LITECOIN_MAIN;
use arcade_chain::Block;
use chaind_core::sink::{BlockSink, BlockSource};
use chaind_ltc::Index;
use heed::types::Bytes;
use heed::Database;
use std::collections::BTreeMap;
use std::fs::File;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct Raw {
    blkpos: File,
    blocks: File,
}

impl Raw {
    fn raw(&self, h: u32) -> Option<Vec<u8>> {
        let mut p = [0u8; 12];
        self.blkpos.read_exact_at(&mut p, h as u64 * 12).ok()?;
        let off = u64::from_le_bytes(p[..8].try_into().unwrap());
        let n = u32::from_le_bytes(p[8..].try_into().unwrap()) as usize;
        if n == 0 {
            return None;
        }
        let mut v = vec![0u8; n];
        self.blocks.read_exact_at(&mut v, off).ok()?;
        Some(v)
    }
}

impl BlockSource for Raw {
    fn block(&self, h: u32) -> Option<Block> {
        Block::parse_with(&self.raw(h)?, &LITECOIN_MAIN.format).ok()
    }
}

fn stats(idx: &Index, dir: &Path, h: u32, secs: f64, payload: bool) {
    let env = &idx.env;
    let r = env.read_txn().unwrap();
    let info = env.info();
    let md = std::fs::metadata(dir.join("index.lmdb/data.mdb")).unwrap();
    let used = (info.last_page_number as u64 + 1) * 4096;
    println!("== Hoehe {h}  {secs:.0} s  last_page {} = {:.3} GB benutzt; data.mdb belegt {:.3} GB (st_blocks)", info.last_page_number, used as f64 / 1e9, (md.blocks() * 512) as f64 / 1e9);
    let mut total = 0u64;
    for name in ["meta", "out", "addr", "ids", "undo", "ord", "ord_undo", "ordmeta", "ordmeta_undo", "omni", "omni_undo", "measure"] {
        let Some(db): Option<Database<Bytes, Bytes>> = env.open_database(&r, Some(name)).unwrap() else { continue };
        let s = db.stat(&r).unwrap();
        let pages = (s.branch_pages + s.leaf_pages + s.overflow_pages) as u64;
        total += pages;
        let mut line = format!("{name:9} n {:>11} br {:>7} leaf {:>8} ovf {:>7} = {:>8.3} GB", s.entries, s.branch_pages, s.leaf_pages, s.overflow_pages, (pages * 4096) as f64 / 1e9);
        if payload {
            // Nutzlast (Schluessel + Wert); bei ord je Vorsilbe
            let (mut kb, mut vb) = (0u64, 0u64);
            let mut pre: BTreeMap<u8, (u64, u64, u64)> = BTreeMap::new();
            for x in db.iter(&r).unwrap() {
                let (k, v) = x.unwrap();
                kb += k.len() as u64;
                vb += v.len() as u64;
                if name == "ord" || name == "ordmeta" || name == "omni" {
                    let e = pre.entry(k.first().copied().unwrap_or(0)).or_default();
                    e.0 += 1;
                    e.1 += k.len() as u64;
                    e.2 += v.len() as u64;
                }
            }
            let fill = if pages > 0 { 100.0 * (kb + vb) as f64 / (pages * 4096) as f64 } else { 0.0 };
            line += &format!("  nutz k {:.3} + v {:.3} GB  fuell {fill:.0}%", kb as f64 / 1e9, vb as f64 / 1e9);
            println!("{line}");
            for (p, (n, k, v)) in pre {
                if n > 1000 || name == "ord" {
                    println!("      {name}[{}] n {n:>11} k {:.4} v {:.4} GB", if p.is_ascii_graphic() { (p as char).to_string() } else { format!("0x{p:02x}") }, k as f64 / 1e9, v as f64 / 1e9);
                }
            }
        } else {
            println!("{line}");
        }
    }
    // Rest bis last_page: Freelist + Haupttabelle + 2 Meta-Seiten
    println!("tabellen {:.3} GB; frei/sonst {:.3} GB ({} Seiten)", (total * 4096) as f64 / 1e9, (used - total * 4096) as f64 / 1e9, info.last_page_number as u64 + 1 - total);
}

// Freelist (FREE_DBI 0) direkt ueber die LMDB-C-Schnittstelle (heed zaehlt sie nicht; DUP_SORT-Unterbaeume von
// `addr` zaehlt mdb_stat auch nicht mit). Nur nach einem Lauf (gleiche Umgebung nicht zweimal im Prozess offen).
#[repr(C)]
struct MdbStat { psize: u32, depth: u32, branch: usize, leaf: usize, overflow: usize, entries: usize }
#[repr(C)]
struct MdbVal { size: usize, data: *const u8 }
extern "C" {
    fn mdb_env_create(env: *mut *mut u8) -> i32;
    fn mdb_env_set_maxdbs(env: *mut u8, n: u32) -> i32;
    fn mdb_env_set_mapsize(env: *mut u8, n: usize) -> i32;
    fn mdb_env_open(env: *mut u8, path: *const std::ffi::c_char, flags: u32, mode: u32) -> i32;
    fn mdb_txn_begin(env: *mut u8, parent: *mut u8, flags: u32, txn: *mut *mut u8) -> i32;
    fn mdb_stat(txn: *mut u8, dbi: u32, st: *mut MdbStat) -> i32;
    fn mdb_cursor_open(txn: *mut u8, dbi: u32, c: *mut *mut u8) -> i32;
    fn mdb_cursor_get(c: *mut u8, k: *mut MdbVal, v: *mut MdbVal, op: u32) -> i32;
}

fn freelist(dir: &Path) {
    unsafe {
        let mut env = std::ptr::null_mut();
        assert_eq!(mdb_env_create(&mut env), 0);
        mdb_env_set_maxdbs(env, 32);
        mdb_env_set_mapsize(env, 256 << 30);
        let p = std::ffi::CString::new(dir.join("index.lmdb").to_str().unwrap()).unwrap();
        assert_eq!(mdb_env_open(env, p.as_ptr(), 0x20000 | 0x400000, 0o600), 0, "open");
        let mut txn = std::ptr::null_mut();
        assert_eq!(mdb_txn_begin(env, std::ptr::null_mut(), 0x20000, &mut txn), 0);
        let mut st = MdbStat { psize: 0, depth: 0, branch: 0, leaf: 0, overflow: 0, entries: 0 };
        mdb_stat(txn, 0, &mut st);
        let mut c = std::ptr::null_mut();
        assert_eq!(mdb_cursor_open(txn, 0, &mut c), 0);
        let (mut k, mut v) = (MdbVal { size: 0, data: std::ptr::null() }, MdbVal { size: 0, data: std::ptr::null() });
        let mut free = 0u64;
        let mut op = 0; // MDB_FIRST
        while mdb_cursor_get(c, &mut k, &mut v, op) == 0 {
            free += *(v.data as *const usize) as u64; // IDL: erste Zahl = Anzahl
            op = 8; // MDB_NEXT
        }
        let mut st1 = MdbStat { psize: 0, depth: 0, branch: 0, leaf: 0, overflow: 0, entries: 0 };
        mdb_stat(txn, 1, &mut st1);
        println!("freelist: {} Seiten = {:.3} GB (FREE_DBI selbst {} Eintraege, {} Seiten); Haupttabelle {} Seiten", free, (free * 4096) as f64 / 1e9, st.entries, st.branch + st.leaf + st.overflow, st1.branch + st1.leaf + st1.overflow);
    }
}

fn main() {
    // Stichprobe ueber die Rohbloecke: jeder k-te Block von..bis, je Bucket Summen (Tx, Eingaenge, Ausgaenge mit Wert,
    // Bytes, Inscription-Umschlaege "OP_FALSE OP_IF 'ord'", Runen-OP_RETURN OP_13)
    if std::env::args().nth(1).as_deref() == Some("sample") {
        let a: Vec<String> = std::env::args().collect();
        let src = PathBuf::from(&a[2]);
        let (from, to, k, bucket): (u32, u32, u32, u32) = (a[3].parse().unwrap(), a[4].parse().unwrap(), a[5].parse().unwrap(), a[6].parse().unwrap());
        let raw = Raw { blkpos: File::open(src.join("blkpos.dat")).unwrap(), blocks: File::open(src.join("blocks.dat")).unwrap() };
        println!("bucket_ab n_bloecke tx/blk ein/blk aus_wert/blk bytes/blk insc/blk runen/blk");
        let mut b0 = from;
        while b0 < to {
            let (mut n, mut tx, mut ins, mut outs, mut bytes, mut insc, mut runes) = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
            let mut h = b0;
            while h < (b0 + bucket).min(to) {
                let r = raw.raw(h).unwrap();
                let b = Block::parse_with(&r, &LITECOIN_MAIN.format).unwrap();
                n += 1;
                bytes += r.len() as u64;
                for t in &b.txs {
                    tx += 1;
                    if !t.is_coinbase() {
                        ins += t.inputs.len() as u64;
                    }
                    outs += t.outputs.iter().filter(|o| o.value > 0).count() as u64;
                    runes += t.outputs.iter().filter(|o| o.script_pubkey.starts_with(&[0x6a, 0x5d])).count() as u64;
                    insc += t.raw.windows(6).filter(|w| *w == [0x00, 0x63, 0x03, b'o', b'r', b'd']).count() as u64;
                }
                h += k;
            }
            let f = |x: u64| x as f64 / n as f64;
            println!("{b0} {n} {:.1} {:.1} {:.1} {:.0} {:.2} {:.3}", f(tx), f(ins), f(outs), f(bytes), f(insc), f(runes));
            b0 += bucket;
        }
        return;
    }
    if std::env::args().nth(1).as_deref() == Some("free") {
        freelist(Path::new(&std::env::args().nth(2).unwrap()));
        return;
    }
    let mut a = std::env::args().skip(1);
    let src = PathBuf::from(a.next().expect("blocks-dir"));
    let dir = PathBuf::from(a.next().expect("test-dir"));
    let to: u32 = a.next().expect("bis").parse().unwrap();
    let max = Duration::from_secs(a.next().expect("max s").parse().unwrap());
    let every: u32 = a.next().expect("alle").parse().unwrap();
    let tip: u32 = a.next().map(|s| s.parse().unwrap()).unwrap_or(3_225_467);
    assert!(!dir.starts_with("/media/ssd/chaind"), "nie die Live-LMDB");
    let raw = Raw { blkpos: File::open(src.join("blkpos.dat")).unwrap(), blocks: File::open(src.join("blocks.dat")).unwrap() };

    // wie chains/ltc/src/lib.rs Ltc::start fuer ltcmain (ord_mainnet + OmniLite)
    let ord = Arc::new(
        chaind_ord::index::OrdSink::with_runes(chaind_ord::index::LTC_MAINNET, chaind_ord::runes::Network::Bitcoin)
            .with_sats()
            .with_lag(chaind_ord::index::LAG)
            .with_meta(chaind_ord::meta::config::Network::Mainnet, chaind_ord::meta::config::ProtocolProfile::Standard)
            .unwrap(),
    );
    let omni = Arc::new(chaind_omni::state::OmniSink::new(&chaind_omni::params::OMNILITE_LTC));
    let sinks: Vec<Arc<dyn BlockSink>> = vec![ord.clone(), omni.clone()];
    let idx = Index::open_with(&dir, sinks.clone()).unwrap();
    let mdb: Database<Bytes, Bytes> = {
        let mut w = idx.env.write_txn().unwrap();
        let d = idx.env.create_database(&mut w, Some("measure")).unwrap();
        w.commit().unwrap();
        d
    };
    let mut h: u32 = {
        let r = idx.env.read_txn().unwrap();
        mdb.get(&r, b"h").unwrap().map(|v| u32::from_be_bytes(v.try_into().unwrap())).unwrap_or(0)
    };
    println!("start bei {h}, bis {to}, settled {}", tip - 300);
    let t0 = Instant::now();
    let bulk: u32 = std::env::var("MEASURE_BULK").ok().map(|s| s.parse().unwrap()).unwrap_or(50_000);
    println!("Stapel {bulk} Bloecke");
    let mut next_stat = (h / every + 1) * every;
    while h < to && t0.elapsed() < max {
        idx.sink_work(&raw, h).unwrap();
        for s in &sinks {
            s.set_settled(tip - 300);
        }
        let tb = Instant::now();
        let mut w = idx.env.write_txn().unwrap();
        let mut n = 0;
        while h < to && n < bulk && tb.elapsed() < Duration::from_secs(60) && h < next_stat {
            let next = h + 1;
            let raw_b = raw.raw(next).unwrap_or_else(|| panic!("Block {next} fehlt"));
            let b = Block::parse_with(&raw_b, &LITECOIN_MAIN.format).unwrap();
            idx.apply_block_from(&mut w, &b, next, &raw).unwrap_or_else(|e| panic!("Block {next}: {e}"));
            h = next;
            n += 1;
        }
        mdb.put(&mut w, b"h", &h.to_be_bytes()).unwrap();
        w.commit().unwrap();
        println!("stapel bis {h} ({n} Bloecke, {:.1} s)", tb.elapsed().as_secs_f64());
        if h >= next_stat {
            stats(&idx, &dir, h, t0.elapsed().as_secs_f64(), true);
            next_stat += every;
        }
    }
    stats(&idx, &dir, h, t0.elapsed().as_secs_f64(), true);
}
