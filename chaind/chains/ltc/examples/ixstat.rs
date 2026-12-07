//! What a module index (index.lmdb) holds: entries and pages per table, free pages. Reads only, without the lock file
//! (run as root it would otherwise create lock.mdb owned by root, and chaind, uid 1014, could not open the index).
//!   cargo run --release --example ixstat -- <dir with index.lmdb>
use heed::types::Bytes;
use heed::{Database, EnvFlags, EnvOpenOptions};

fn main() {
    let dir = std::env::args().nth(1).expect("dir");
    let env = unsafe { EnvOpenOptions::new().map_size(256 << 30).max_dbs(32).flags(EnvFlags::READ_ONLY | EnvFlags::NO_LOCK).open(std::path::Path::new(&dir).join("index.lmdb")) }.expect("open");
    let r = env.read_txn().expect("txn");
    let info = env.info();
    let psize = 4096u64;
    println!("last page {} ({:.2} GB used in the file), map {:.1} GB", info.last_page_number, (info.last_page_number as u64 * psize) as f64 / 1e9, info.map_size as f64 / 1e9);
    let mut total = 0u64;
    // the index and its sinks (Ordinals: ord/meta, Omni), each with its undo
    for name in ["meta", "out", "addr", "ids", "undo", "ord", "ord_undo", "ordmeta", "ordmeta_undo", "omni", "omni_undo"] {
        let Some(db): Option<Database<Bytes, Bytes>> = env.open_database(&r, Some(name)).expect("db") else { continue };
        let s = db.stat(&r).expect("stat");
        let pages = (s.branch_pages + s.leaf_pages + s.overflow_pages) as u64;
        total += pages;
        println!("{name:9} entries {:>12}  depth {}  branch {:>9} leaf {:>9} overflow {:>7}  = {:.2} GB", s.entries, s.depth, s.branch_pages, s.leaf_pages, s.overflow_pages, (pages * psize) as f64 / 1e9);
    }
    println!("tables {:.2} GB; the rest of the used file is free pages (reused, not given back)", (total * psize) as f64 / 1e9);
}
