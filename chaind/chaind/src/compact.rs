//! `chaind compact --data <dir> --chain <name>[,<name>...]`: a chain's index (LMDB, `<data>/<name>/data/index.lmdb`)
//! written again, dense (Nutzer 2026-12-01: "Kompaktieren klingt vernuenftig").
//!
//! Why: LMDB keeps its data in 4 KB pages of a B-tree. Keys at random (outpoints) split pages again and again, so they
//! stay about half full; and pages freed when coins are spent stay in the file (reused, never given back). The LTC main
//! index held 15.8 GB of tables (out alone at 38 % fill) and 8.4 GB of free pages for about 8 GB of data.
//!
//! How: every table written again into a new environment `index.lmdb.compact`, in key order with MDB_APPEND (and
//! MDB_APPENDDUP within a key of a DUP_SORT table): LMDB then fills each page before it starts the next, and a new file
//! has no free pages. (LMDB's own compacting copy, MDB_CP_COMPACT, only drops the free pages: the half-full pages stay
//! half full - tested on tBTC 2026-12-01: out unchanged at 527k leaf pages.) Then the copy is checked against the original, table by table, EVERY key and value in order;
//! only then `index.lmdb` becomes `index.lmdb.vor-compact` and the copy takes its place, owned as the old one was. The old
//! one is kept until it is deleted by hand (once the chain runs on the new one). Nothing is changed when a check fails.
//! chaind must not run (the copy would miss what it writes meanwhile): refused while a `chaind --list` process exists.

use heed::types::Bytes;
use heed::{Database, DatabaseFlags, Env, EnvFlags, EnvOpenOptions, PutFlags};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

fn open(dir: &Path, flags: EnvFlags) -> Result<Env, String> {
    // the map as large as the file says (WRITE_MAP makes data.mdb the map's size): never smaller than the module's
    let size = std::fs::metadata(dir.join("data.mdb")).map(|m| m.len() as usize).map_err(|e| format!("{}: {e}", dir.display()))?;
    unsafe { EnvOpenOptions::new().map_size(size.max(1 << 30)).max_dbs(32).flags(flags).open(dir) }.map_err(|e| format!("{}: lmdb: {e}", dir.display()))
}

/// The names of the tables in an environment (the keys of its main database)
fn tables(env: &Env) -> Result<Vec<String>, String> {
    let r = env.read_txn().map_err(|e| e.to_string())?;
    let main: Database<Bytes, Bytes> = env.open_database(&r, None).map_err(|e| e.to_string())?.ok_or("no main database")?;
    let mut names = Vec::new();
    for item in main.iter(&r).map_err(|e| e.to_string())? {
        let (k, _) = item.map_err(|e| e.to_string())?;
        names.push(String::from_utf8(k.to_vec()).map_err(|_| "a table name that is not text")?);
    }
    Ok(names)
}

/// Every table of `a` and `b` the same: names, entries, and every key and value in order. Gives (table, entries).
pub fn same(a: &Env, b: &Env) -> Result<Vec<(String, u64)>, String> {
    let (na, nb) = (tables(a)?, tables(b)?);
    if na != nb {
        return Err(format!("tables differ: {na:?} / {nb:?}"));
    }
    let (ra, rb) = (a.read_txn().map_err(|e| e.to_string())?, b.read_txn().map_err(|e| e.to_string())?);
    let mut out = Vec::new();
    for name in na {
        let da: Database<Bytes, Bytes> = a.open_database(&ra, Some(&name)).map_err(|e| e.to_string())?.ok_or("table gone")?;
        let db: Database<Bytes, Bytes> = b.open_database(&rb, Some(&name)).map_err(|e| e.to_string())?.ok_or("table gone")?;
        let (sa, sb) = (da.stat(&ra).map_err(|e| e.to_string())?, db.stat(&rb).map_err(|e| e.to_string())?);
        if sa.entries != sb.entries {
            return Err(format!("{name}: {} entries / {}", sa.entries, sb.entries));
        }
        let mut ib = db.iter(&rb).map_err(|e| e.to_string())?;
        let mut n = 0u64;
        for x in da.iter(&ra).map_err(|e| e.to_string())? {
            let (ka, va) = x.map_err(|e| e.to_string())?;
            let (kb, vb) = ib.next().ok_or_else(|| format!("{name}: the copy ends after {n} entries"))?.map_err(|e| e.to_string())?;
            if ka != kb || va != vb {
                return Err(format!("{name}: entry {n} differs"));
            }
            n += 1;
        }
        if ib.next().is_some() {
            return Err(format!("{name}: the copy has more than {n} entries"));
        }
        out.push((name, n));
    }
    Ok(out)
}

/// The flags a table was made with: the main database's record of a named table is LMDB's MDB_db, its md_flags the
/// u16 after the 4-byte pad (the persistent ones: REVERSEKEY 0x02, DUPSORT 0x04, INTEGERKEY 0x08, DUPFIXED 0x10,
/// INTEGERDUP 0x20, REVERSEDUP 0x40)
fn table_flags(env: &Env, name: &str) -> Result<DatabaseFlags, String> {
    let r = env.read_txn().map_err(|e| e.to_string())?;
    let main: Database<Bytes, Bytes> = env.open_database(&r, None).map_err(|e| e.to_string())?.ok_or("no main database")?;
    let rec = main.get(&r, name.as_bytes()).map_err(|e| e.to_string())?.ok_or("table gone")?;
    let f = u16::from_le_bytes(rec.get(4..6).ok_or("short table record")?.try_into().unwrap()) as u32;
    DatabaseFlags::from_bits(f & 0x7e).ok_or_else(|| format!("{name}: table flags {f:#x}"))
}

/// Every table of `from` into the new, empty environment at `to`, in key order, appended: pages full, no free pages
fn repack(from: &Env, to: &Path, map_size: usize) -> Result<(), String> {
    const CHUNK: u64 = 500_000; // entries per write transaction
    let dst = unsafe { EnvOpenOptions::new().map_size(map_size).max_dbs(32).flags(EnvFlags::WRITE_MAP | EnvFlags::NO_SYNC).open(to) }.map_err(|e| format!("{}: lmdb: {e}", to.display()))?;
    // the flags first: LMDB allows one read transaction per thread and environment
    let list: Vec<(String, DatabaseFlags)> = tables(from)?.into_iter().map(|n| table_flags(from, &n).map(|f| (n, f))).collect::<Result<_, _>>()?;
    let r = from.read_txn().map_err(|e| e.to_string())?;
    for (name, flags) in list {
        let dup = flags.contains(DatabaseFlags::DUP_SORT);
        let src: Database<Bytes, Bytes> = from.open_database(&r, Some(&name)).map_err(|e| e.to_string())?.ok_or("table gone")?;
        let mut w = dst.write_txn().map_err(|e| e.to_string())?;
        let db: Database<Bytes, Bytes> = dst.database_options().types::<Bytes, Bytes>().name(&name).flags(flags).create(&mut w).map_err(|e| e.to_string())?;
        let mut last: Option<Vec<u8>> = None;
        let mut n = 0u64;
        for x in src.iter(&r).map_err(|e| e.to_string())? {
            let (k, v) = x.map_err(|e| e.to_string())?;
            let put = if dup && last.as_deref() == Some(k) { PutFlags::APPEND_DUP } else { PutFlags::APPEND };
            db.put_with_flags(&mut w, put, k, v).map_err(|e| format!("{name}: {e}"))?;
            if last.as_deref() != Some(k) {
                last = Some(k.to_vec());
            }
            n += 1;
            if n % CHUNK == 0 {
                w.commit().map_err(|e| e.to_string())?;
                w = dst.write_txn().map_err(|e| e.to_string())?;
            }
        }
        w.commit().map_err(|e| e.to_string())?;
    }
    drop(r);
    dst.force_sync().map_err(|e| e.to_string())?;
    dst.prepare_for_closing().wait();
    Ok(())
}

fn chaind_running() -> bool {
    let me = std::process::id().to_string();
    std::fs::read_dir("/proc").map(|d| {
        d.flatten().any(|e| {
            let pid = e.file_name().to_string_lossy().to_string();
            pid != me && pid.bytes().all(|c| c.is_ascii_digit()) && std::fs::read(e.path().join("cmdline")).is_ok_and(|c| {
                let args: Vec<&[u8]> = c.split(|b| *b == 0).collect();
                args.first().is_some_and(|a| a.ends_with(b"chaind")) && args.iter().any(|a| *a == b"--list")
            })
        })
    }).unwrap_or(false)
}

fn used_bytes(env: &Env) -> u64 {
    (env.info().last_page_number as u64 + 1) * 4096
}

/// Compact one index directory (`.../index.lmdb`). Gives (bytes used before, after, tables checked).
pub fn compact_dir(ix: &Path) -> Result<(u64, u64, Vec<(String, u64)>), String> {
    let copy = PathBuf::from(format!("{}.compact", ix.display()));
    let keep = PathBuf::from(format!("{}.vor-compact", ix.display()));
    if keep.exists() {
        return Err(format!("{} is there still (delete it once the chain runs on the compacted index)", keep.display()));
    }
    let _ = std::fs::remove_dir_all(&copy);
    std::fs::create_dir_all(&copy).map_err(|e| format!("{}: {e}", copy.display()))?;
    let before;
    {
        let env = open(ix, EnvFlags::READ_ONLY)?;
        before = used_bytes(&env);
        let map = std::fs::metadata(ix.join("data.mdb")).map(|m| m.len() as usize).map_err(|e| e.to_string())?.max(1 << 30);
        repack(&env, &copy, map).inspect_err(|_| {
            let _ = std::fs::remove_dir_all(&copy);
        })?;
        let new = open(&copy, EnvFlags::READ_ONLY)?;
        let checked = same(&env, &new).inspect_err(|_| {
            let _ = std::fs::remove_dir_all(&copy);
        })?;
        let after = used_bytes(&new);
        // really closed (heed keeps opened environments per path; the paths are swapped next)
        new.prepare_for_closing().wait();
        env.prepare_for_closing().wait();
        // the copy as the old one: owner, group, modes
        let m = std::fs::metadata(ix).map_err(|e| e.to_string())?;
        for p in [copy.clone(), copy.join("data.mdb")] {
            std::os::unix::fs::chown(&p, Some(m.uid()), Some(m.gid())).map_err(|e| format!("{}: {e}", p.display()))?;
        }
        let _ = std::fs::remove_file(copy.join("lock.mdb"));
        std::fs::rename(ix, &keep).map_err(|e| format!("{}: {e}", ix.display()))?;
        if let Err(e) = std::fs::rename(&copy, ix) {
            let _ = std::fs::rename(&keep, ix); // back as it was
            return Err(format!("{}: {e}", copy.display()));
        }
        return Ok((before, after, checked));
    }
}

pub fn run(args: &[String]) -> ! {
    let arg = |k: &str| args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned();
    let (Some(data), Some(chains)) = (arg("--data"), arg("--chain")) else {
        eprintln!("usage: chaind compact --data <dir> --chain <name>[,<name>...]   (chaind must be stopped)");
        std::process::exit(2)
    };
    if chaind_running() {
        eprintln!("error: chaind is running; stop it first (/etc/init.d/S64chaind stop)");
        std::process::exit(1)
    }
    let mut failed = false;
    for chain in chains.split(',').map(str::trim).filter(|c| !c.is_empty()) {
        let ix = Path::new(&data).join(chain).join("data").join("index.lmdb");
        let t0 = std::time::Instant::now();
        match compact_dir(&ix) {
            Ok((before, after, checked)) => {
                let list: Vec<String> = checked.iter().map(|(n, e)| format!("{n} {e}")).collect();
                println!("{chain}: {:.2} GB -> {:.2} GB in {:.0} s, every entry the same ({}); old: {}.vor-compact",
                    before as f64 / 1e9, after as f64 / 1e9, t0.elapsed().as_secs_f64(), list.join(", "), ix.display());
            }
            Err(e) => {
                eprintln!("{chain}: not compacted: {e}");
                failed = true;
            }
        }
    }
    std::process::exit(if failed { 1 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_compacted_index_holds_the_same_and_takes_less() {
        let dir = std::env::temp_dir().join(format!("compact-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ix = dir.join("index.lmdb");
        std::fs::create_dir_all(&ix).unwrap();
        {
            let env = unsafe { EnvOpenOptions::new().map_size(256 << 20).max_dbs(8).flags(EnvFlags::WRITE_MAP).open(&ix) }.unwrap();
            let mut w = env.write_txn().unwrap();
            let out: Database<Bytes, Bytes> = env.create_database(&mut w, Some("out")).unwrap();
            let addr: Database<Bytes, Bytes> = env.database_options().types::<Bytes, Bytes>().name("addr").flags(heed::DatabaseFlags::DUP_SORT).create(&mut w).unwrap();
            // keys at random (as outpoints), half of them deleted again: pages half full and free pages
            let mut x: u64 = 7;
            let mut keys = Vec::new();
            for i in 0..60_000u32 {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                let k = x.to_be_bytes();
                out.put(&mut w, &k, &i.to_be_bytes()).unwrap();
                addr.put(&mut w, &[(i % 50) as u8], &k).unwrap();
                keys.push(k);
            }
            for k in keys.iter().step_by(2) {
                out.delete(&mut w, k).unwrap();
            }
            w.commit().unwrap();
            env.prepare_for_closing().wait();
        }
        let (before, after, checked) = compact_dir(&ix).unwrap();
        assert!(after < before, "{after} < {before}");
        assert_eq!(checked, vec![("addr".to_string(), 60_000), ("out".to_string(), 30_000)]);
        assert!(dir.join("index.lmdb.vor-compact").exists());
        // the compacted one opens and holds the same as the kept one
        let a = open(&dir.join("index.lmdb.vor-compact"), EnvFlags::READ_ONLY).unwrap();
        let b = open(&ix, EnvFlags::READ_ONLY).unwrap();
        assert_eq!(same(&a, &b).unwrap().len(), 2);
        // the table flags came along (addr DUP_SORT, out plain)
        assert!(table_flags(&b, "addr").unwrap().contains(DatabaseFlags::DUP_SORT));
        assert!(table_flags(&b, "out").unwrap().is_empty());
        a.prepare_for_closing().wait();
        b.prepare_for_closing().wait();
        // a second run refuses while the kept one is there
        assert!(compact_dir(&ix).unwrap_err().contains("vor-compact"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
