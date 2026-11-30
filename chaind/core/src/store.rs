//! A chain's files in its directory. The core keeps no database: coins and indexes are the module's (its own DB).
//!
//!   headers.dat  the best chain's headers, 112 bytes each at height * 112: block id (32) + header (80)
//!   blocks.dat   raw blocks as they came, appended; blkpos.dat: 12 bytes per height (offset u64, length u32)
//!   core.state   htip and stored (heights), written whole and renamed in place
//!
//! The formats are the same as chaind's first generation, so a directory of raw blocks from there can be adopted.

use arcade_chain::{Hash256, Header};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};

pub const HREC: u64 = 112;

pub struct ChainStore {
    dir: PathBuf,
    headers: File,
    blocks: File,
    blkpos: File,
    blocks_len: AtomicU64,
    /// block id (first 8 bytes) -> height on the best chain; rebuilt from headers.dat at start
    ids: RwLock<HashMap<u64, u32>>,
    state: Mutex<()>,
}

fn open(dir: &Path, name: &str) -> std::io::Result<File> {
    OpenOptions::new().read(true).write(true).create(true).truncate(false).open(dir.join(name))
}

fn key8(id: &Hash256) -> u64 {
    u64::from_le_bytes(id.0[..8].try_into().unwrap())
}

impl ChainStore {
    pub fn open(dir: &Path) -> Result<ChainStore, String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let f = |n: &str| open(dir, n).map_err(|e| format!("{}/{n}: {e}", dir.display()));
        let blocks = f("blocks.dat")?;
        let len = blocks.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(ChainStore {
            dir: dir.to_path_buf(),
            headers: f("headers.dat")?,
            blkpos: f("blkpos.dat")?,
            blocks,
            blocks_len: len.into(),
            ids: RwLock::new(HashMap::new()),
            state: Mutex::new(()),
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Take over the raw blocks of a directory of chaind's first generation (same files: headers.dat, blocks.dat,
    /// blkpos.dat), so a chain need not be downloaded again (Kotia, plan stage B, 2026-11-30). `from` is only read; `to`
    /// must hold no headers yet. The state written is the highest height up to which every header links to the one
    /// below and every block is there, starting at `genesis`; stage Init (not Live): the core goes on from there, and
    /// the module indexes everything when the chain is Live. With `live` the state says Live at that height at once.
    /// Returns that height.
    pub fn adopt(from: &Path, to: &Path, genesis: &Hash256, live: bool) -> Result<u32, String> {
        std::fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
        if std::fs::metadata(to.join("headers.dat")).map(|m| m.len()).unwrap_or(0) > 0 {
            return Err(format!("{} already holds headers: nothing taken over", to.display()));
        }
        for n in ["headers.dat", "blocks.dat", "blkpos.dat"] {
            std::fs::copy(from.join(n), to.join(n)).map_err(|e| format!("{} -> {}: {e}", from.join(n).display(), to.join(n).display()))?;
        }
        let st = ChainStore::open(to)?;
        match st.header(0) {
            Some((id, _)) if id == *genesis => {}
            _ => return Err("block 0 is not this chain's genesis: nothing taken over".into()),
        }
        let n = (std::fs::metadata(to.join("headers.dat")).map_err(|e| e.to_string())?.len() / HREC) as u32;
        let mut top = 0;
        let mut below = *genesis;
        for h in 1..n {
            let Some((id, hd)) = st.header(h) else { break };
            if hd.prev != below || st.block_len(h) == 0 {
                break;
            }
            below = id;
            top = h;
        }
        // live: the adopted blocks count as checked and current (stage Live at once, live_at = their height; the user's
        // choice for Kotia 2026-11-30, whose peers were gone: the data was checked in full by chaind-old and by the replay)
        st.write_state(top, top, live, if live { top } else { 0 })?;
        Ok(top)
    }

    /// The stored length of block `height` (0: not stored), without reading it.
    pub fn block_len(&self, height: u32) -> u32 {
        let mut p = [0u8; 12];
        if self.blkpos.read_exact_at(&mut p, height as u64 * 12).is_err() {
            return 0;
        }
        u32::from_le_bytes(p[8..].try_into().unwrap())
    }

    // ---- headers.dat ----
    pub fn put_header(&self, height: u32, id: &Hash256, h: &Header) -> Result<(), String> {
        let mut rec = [0u8; HREC as usize];
        rec[..32].copy_from_slice(&id.0);
        rec[32..].copy_from_slice(&h.encode());
        self.headers.write_all_at(&rec, height as u64 * HREC).map_err(|e| format!("headers.dat: {e}"))
    }

    pub fn header(&self, height: u32) -> Option<(Hash256, Header)> {
        let mut rec = [0u8; HREC as usize];
        self.headers.read_exact_at(&mut rec, height as u64 * HREC).ok()?;
        Some((Hash256(rec[..32].try_into().unwrap()), Header::parse(rec[32..].try_into().unwrap())))
    }

    pub fn id_at(&self, height: u32) -> Option<Hash256> {
        let mut id = [0u8; 32];
        self.headers.read_exact_at(&mut id, height as u64 * HREC).ok()?;
        Some(Hash256(id))
    }

    // ---- id -> height ----
    pub fn index_id(&self, id: &Hash256, height: u32) {
        self.ids.write().unwrap().insert(key8(id), height);
    }

    pub fn unindex_id(&self, id: &Hash256) {
        self.ids.write().unwrap().remove(&key8(id));
    }

    /// The height of a block id on the best chain.
    pub fn height_of(&self, id: &Hash256) -> Option<u32> {
        let h = *self.ids.read().unwrap().get(&key8(id))?;
        (self.id_at(h).as_ref() == Some(id)).then_some(h)
    }

    pub fn load_ids(&self, htip: u32) {
        let mut m = self.ids.write().unwrap();
        m.clear();
        for h in 0..=htip {
            if let Some(id) = self.id_at(h) {
                m.insert(key8(&id), h);
            }
        }
    }

    // ---- blocks.dat ----
    pub fn put_block(&self, height: u32, raw: &[u8]) -> Result<(), String> {
        let off = self.blocks_len.fetch_add(raw.len() as u64, Ordering::SeqCst);
        self.blocks.write_all_at(raw, off).map_err(|e| format!("blocks.dat: {e}"))?;
        let mut p = [0u8; 12];
        p[..8].copy_from_slice(&off.to_le_bytes());
        p[8..].copy_from_slice(&(raw.len() as u32).to_le_bytes());
        self.blkpos.write_all_at(&p, height as u64 * 12).map_err(|e| format!("blkpos.dat: {e}"))
    }

    pub fn block(&self, height: u32) -> Option<Vec<u8>> {
        let mut p = [0u8; 12];
        self.blkpos.read_exact_at(&mut p, height as u64 * 12).ok()?;
        let off = u64::from_le_bytes(p[..8].try_into().unwrap());
        let n = u32::from_le_bytes(p[8..].try_into().unwrap()) as usize;
        if n == 0 {
            return None;
        }
        let mut v = vec![0u8; n];
        self.blocks.read_exact_at(&mut v, off).ok()?;
        Some(v)
    }

    pub fn sync_files(&self) {
        let _ = self.headers.sync_data();
        let _ = self.blocks.sync_data();
        let _ = self.blkpos.sync_data();
    }

    // ---- core.state ----
    /// (htip, stored, live, live_at); 0, 0, false, 0 when the directory is new
    pub fn read_state(&self) -> (u32, u32, bool, u32) {
        let t = std::fs::read_to_string(self.dir.join("core.state")).unwrap_or_default();
        let get = |k: &str| t.lines().find_map(|l| l.strip_prefix(k)).and_then(|v| v.trim().parse().ok()).unwrap_or(0);
        (get("htip="), get("stored="), get("live=") == 1, get("live_at="))
    }

    /// Files first (so what the state says is on disk), then the state, atomically.
    pub fn write_state(&self, htip: u32, stored: u32, live: bool, live_at: u32) -> Result<(), String> {
        let _g = self.state.lock().unwrap();
        self.sync_files();
        let tmp = self.dir.join("core.state.tmp");
        std::fs::write(&tmp, format!("htip={htip}\nstored={stored}\nlive={}\nlive_at={live_at}\n", live as u8)).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, self.dir.join("core.state")).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(n: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("chaind-store-{n}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn blocks_state_and_ids_round_trip() {
        let d = tmp("a");
        let s = ChainStore::open(&d).unwrap();
        s.put_block(1, b"hello").unwrap();
        s.put_block(2, b"world!").unwrap();
        assert_eq!(s.block(1).unwrap(), b"hello");
        assert_eq!(s.block(2).unwrap(), b"world!");
        assert!(s.block(3).is_none());
        assert_eq!(s.read_state(), (0, 0, false, 0));
        s.write_state(7, 2, true, 5).unwrap();
        drop(s);
        let s = ChainStore::open(&d).unwrap();
        assert_eq!(s.read_state(), (7, 2, true, 5));
        assert_eq!(s.block(2).unwrap(), b"world!");
        s.put_block(3, b"again").unwrap(); // appends after what was there
        assert_eq!(s.block(3).unwrap(), b"again");
        assert_eq!(s.block(1).unwrap(), b"hello");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn headers_and_height_of() {
        let d = tmp("b");
        let s = ChainStore::open(&d).unwrap();
        let h = Header::parse(&[0u8; 80]);
        let id = Hash256([9u8; 32]);
        s.put_header(5, &id, &h).unwrap();
        s.index_id(&id, 5);
        assert_eq!(s.id_at(5), Some(id));
        assert_eq!(s.height_of(&id), Some(5));
        s.unindex_id(&id);
        assert_eq!(s.height_of(&id), None);
        s.load_ids(5);
        assert_eq!(s.height_of(&id), Some(5));
        let _ = std::fs::remove_dir_all(&d);
    }
}
