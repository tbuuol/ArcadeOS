//! The database of a module's index: RocksDB (as LevelDB in Litecoin Core: sorted runs, written in one go, no page is
//! read before it is written), with the few calls the indexes need.
//!
//! - an `Env` is one database (one directory), a `Table` one column family in it
//! - a `RoTxn` reads one consistent picture (a snapshot)
//! - a `RwTxn` is the only writer: its changes stay in memory, its own reads see them, and `commit` writes them in ONE
//!   atomic batch over all tables. Dropped without commit it leaves nothing. So a batch of many blocks is written once,
//!   and what is made and removed again inside it is never a row on disk.
//!
//! What a crash leaves: always the state after a whole commit. A small commit goes through the write-ahead log, synced.
//! A large one (catching up) skips the log and is flushed to table files before `commit` returns; `atomic_flush` makes
//! the files of all tables valid together or not at all, and one batch is never split over two flushes.

use rocksdb::{
    BoundColumnFamily, BlockBasedOptions, BottommostLevelCompaction, Cache, CompactOptions, DBCompressionType, DBRawIteratorWithThreadMode, FlushOptions,
    MultiThreaded, Options, ReadOptions, SnapshotWithThreadMode, WriteBatch, WriteOptions,
};
use std::collections::BTreeMap;
use std::ops::{Bound, Deref};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, Once, OnceLock, RwLock};

type Db = rocksdb::DBWithThreadMode<MultiThreaded>;
type Raw<'a> = DBRawIteratorWithThreadMode<'a, Db>;
pub type Pair = (Vec<u8>, Vec<u8>);

#[derive(Debug)]
pub struct Error(String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<rocksdb::Error> for Error {
    fn from(e: rocksdb::Error) -> Error {
        Error(format!("rocksdb: {e}"))
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// A commit of at least this size skips the log and goes straight into table files
const LARGE: usize = 64 << 20;
/// No key is longer (a whole table is cleared up to this end)
const MAX_KEY: usize = 1024;
/// What an entry of a transaction takes in memory besides its key and value (tree, two allocations)
const ENTRY: u64 = 96;

/// One block cache for all databases of the process
static CACHE: OnceLock<Cache> = OnceLock::new();

/// The size of the block cache all databases share; only before the first one is opened
pub fn set_block_cache(bytes: usize) {
    let _ = CACHE.set(Cache::new_lru_cache(bytes));
}

fn cache() -> &'static Cache {
    CACHE.get_or_init(|| Cache::new_lru_cache(128 << 20))
}

/// musl gives a C++ thread 128 KB of stack; RocksDB's background threads are written for far more
fn thread_stacks() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let mut a: libc::pthread_attr_t = std::mem::zeroed();
        if libc::pthread_attr_init(&mut a) == 0 {
            if libc::pthread_attr_setstacksize(&mut a, 8 << 20) == 0 {
                pthread_setattr_default_np(&a);
            }
            libc::pthread_attr_destroy(&mut a);
        }
    });
}

extern "C" {
    fn pthread_setattr_default_np(a: *const libc::pthread_attr_t) -> libc::c_int;
}

/// How a table is used
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// single keys, most of them hashes: filters, fast compression
    Point,
    /// records read in ranges, much text: stronger compression
    Text,
}

fn kind_of(table: &str) -> Kind {
    match table {
        "protocols" | "omni" | "omni_undo" => Kind::Text,
        _ => Kind::Point,
    }
}

fn table_options(kind: Kind) -> Options {
    let mut b = BlockBasedOptions::default();
    b.set_block_cache(cache());
    b.set_bloom_filter(10.0, false);
    b.set_cache_index_and_filter_blocks(true);
    b.set_pin_l0_filter_and_index_blocks_in_cache(true);
    b.set_format_version(5);
    b.set_block_size(if kind == Kind::Text { 16 << 10 } else { 4 << 10 });
    let mut o = Options::default();
    o.set_block_based_table_factory(&b);
    o.set_compression_type(DBCompressionType::Lz4);
    if kind == Kind::Text {
        o.set_bottommost_compression_type(DBCompressionType::Zstd);
    }
    o.set_write_buffer_size(32 << 20);
    o.set_level_compaction_dynamic_level_bytes(true);
    o
}

/// A column family's handle, held as long as the database is open
type Handle = Arc<BoundColumnFamily<'static>>;

struct Inner {
    /// the tables opened in this process; a `Table` is an index into it. Before `db`: dropped before it closes.
    tables: RwLock<Vec<(String, Handle)>>,
    db: Db,
    /// every column family there is ("default" too)
    all: RwLock<std::collections::BTreeSet<String>>,
    writer: Mutex<()>,
}

#[derive(Clone)]
pub struct Env(Arc<Inner>);

#[derive(Clone, Copy, Debug)]
pub struct Table(usize);

impl Env {
    pub fn open(dir: &Path) -> Result<Env> {
        thread_stacks();
        std::fs::create_dir_all(dir).map_err(|e| Error(format!("{}: {e}", dir.display())))?;
        let mut o = Options::default();
        o.create_if_missing(true);
        o.set_atomic_flush(true);
        o.set_max_background_jobs(3);
        o.set_max_subcompactions(2);
        o.set_max_open_files(512);
        o.set_bytes_per_sync(1 << 20);
        o.set_keep_log_file_num(4);
        o.set_max_log_file_size(8 << 20);
        // CURRENT is there as soon as a database is; what else fails to list is an error, not an empty database
        let have = if dir.join("CURRENT").exists() { Db::list_cf(&o, dir)? } else { vec!["default".to_string()] };
        let db = Db::open_cf_with_opts(&o, dir, have.iter().map(|n| (n.as_str(), table_options(kind_of(n)))))?;
        Ok(Env(Arc::new(Inner { db, all: RwLock::new(have.into_iter().collect()), tables: RwLock::new(Vec::new()), writer: Mutex::new(()) })))
    }

    /// Only read a database, also one another process has open (what it had committed to its files or log by now)
    pub fn open_read_only(dir: &Path) -> Result<Env> {
        thread_stacks();
        let o = Options::default();
        let have = Db::list_cf(&o, dir)?;
        let db = Db::open_cf_descriptors_read_only(&o, dir, have.iter().map(|n| rocksdb::ColumnFamilyDescriptor::new(n, table_options(kind_of(n)))), false)?;
        Ok(Env(Arc::new(Inner { db, all: RwLock::new(have.into_iter().collect()), tables: RwLock::new(Vec::new()), writer: Mutex::new(()) })))
    }

    /// Open a table that exists; None = there is none
    pub fn open_table(&self, name: &str) -> Option<Table> {
        let h = self.0.db.cf_handle(name)?;
        let mut t = self.0.tables.write().unwrap();
        let at = t.iter().position(|x| x.0 == name).unwrap_or_else(|| {
            // SAFETY: the handle borrows the database; both live in `Inner`, which drops the handles first and gives
            // none of them out
            let h: Handle = unsafe { std::mem::transmute::<Arc<BoundColumnFamily<'_>>, Handle>(h) };
            t.push((name.to_string(), h));
            t.len() - 1
        });
        Some(Table(at))
    }

    /// Open a table, made (empty) if there is none. A new table stays, also when the transaction is dropped.
    pub fn create_table(&self, _w: &mut RwTxn, name: &str) -> Result<Table> {
        if self.0.db.cf_handle(name).is_none() {
            self.0.db.create_cf(name, &table_options(kind_of(name)))?;
            self.0.all.write().unwrap().insert(name.to_string());
        }
        self.open_table(name).ok_or_else(|| Error(format!("table {name} cannot be opened")))
    }

    /// The names of all tables, sorted
    pub fn tables(&self) -> Vec<String> {
        self.0.all.read().unwrap().iter().filter(|n| *n != "default").cloned().collect()
    }

    pub fn read_txn(&self) -> Result<RoTxn<'_>> {
        let snap = self.0.db.snapshot();
        let mut opts = ReadOptions::default();
        opts.set_snapshot(&snap);
        Ok(RoTxn { env: &self.0, opts, snap: Some(snap), changes: Arc::default(), held: Vec::new() })
    }

    /// A picture of the disk now with `layer` over it: what is in the layer counts, the rest is the disk's
    pub fn read_txn_with(&self, layer: &Layer) -> Result<RoTxn<'_>> {
        let mut r = self.read_txn()?;
        r.changes = layer.0.clone();
        Ok(r)
    }

    /// The only writer: waits for another one to end
    pub fn write_txn(&self) -> Result<RwTxn<'_>> {
        // a writer that panicked has written nothing: the lock guards no data
        let lock = self.0.writer.lock().unwrap_or_else(|e| e.into_inner());
        Ok(RwTxn { r: RoTxn { env: &self.0, opts: ReadOptions::default(), snap: None, changes: Arc::default(), held: Vec::new() }, tail: WriteBatch::default(), bytes: 0, _lock: lock })
    }

    /// Merge each table into one sorted run (after a build: least space, fastest reads)
    pub fn compact(&self) -> Result<()> {
        let mut c = CompactOptions::default();
        c.set_bottommost_level_compaction(BottommostLevelCompaction::ForceOptimized);
        for n in self.tables() {
            if let Some(h) = self.0.db.cf_handle(&n) {
                self.0.db.compact_range_cf_opt(&h, None::<&[u8]>, None::<&[u8]>, &c);
            }
        }
        Ok(())
    }

    /// Bytes of the files of all tables
    pub fn size_on_disk(&self) -> u64 {
        self.tables().iter().map(|n| self.disk_bytes(n)).sum()
    }

    /// Bytes of a table's files on disk
    pub fn disk_bytes(&self, name: &str) -> u64 {
        let Some(h) = self.0.db.cf_handle(name) else { return 0 };
        self.0.db.property_int_value_cf(&h, "rocksdb.total-sst-files-size").ok().flatten().unwrap_or(0)
    }
}

/// What a transaction changed in one table
#[derive(Default, Clone)]
struct Changes {
    /// everything on disk is gone; only `map` counts
    cleared: bool,
    /// None = removed
    map: BTreeMap<Box<[u8]>, Option<Box<[u8]>>>,
}

/// What a write transaction changed, kept in memory without ever being written (`RwTxn::into_layer`): read over the
/// disk with `Env::read_txn_with`, as the transaction itself read it. For Ord's last blocks (user 2026-12-11: Ord up to
/// the tip, the blocks a reorg can take kept in RAM). Shared, never copied: a reader holds it as long as it reads.
#[derive(Clone, Default)]
pub struct Layer(Arc<Vec<Changes>>);

impl Layer {
    /// Entries it holds (all tables), for status
    pub fn len(&self) -> usize {
        self.0.iter().map(|c| c.map.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// One consistent picture of the database; inside a `RwTxn` with its own changes
pub struct RoTxn<'t> {
    env: &'t Inner,
    /// for single reads (with the snapshot); before it: dropped first
    opts: ReadOptions,
    /// None inside a write transaction: nobody else writes
    snap: Option<SnapshotWithThreadMode<'t, Db>>,
    /// by `Table`
    changes: Arc<Vec<Changes>>,
    /// by `Table`: what is on disk, if the write transaction holds it whole (`Table::hold`)
    held: Vec<Option<Held>>,
}

type Held = BTreeMap<Box<[u8]>, Box<[u8]>>;

impl RoTxn<'_> {
    /// New options for a scan (they carry its bounds)
    fn scan_opts(&self) -> ReadOptions {
        let mut o = ReadOptions::default();
        if let Some(s) = &self.snap {
            o.set_snapshot(s);
        }
        o
    }

    fn held(&self, t: Table) -> Option<&Held> {
        self.held.get(t.0)?.as_ref()
    }

    fn name(&self, t: Table) -> String {
        self.env.tables.read().unwrap()[t.0].0.clone()
    }

    fn cf(&self, t: Table) -> Handle {
        self.env.tables.read().unwrap()[t.0].1.clone()
    }
}

pub struct RwTxn<'t> {
    r: RoTxn<'t>,
    /// already in its final form (`append`): not seen by reads, goes out with the commit
    tail: WriteBatch,
    bytes: u64,
    _lock: MutexGuard<'t, ()>,
}

impl<'t> Deref for RwTxn<'t> {
    type Target = RoTxn<'t>;
    fn deref(&self) -> &RoTxn<'t> {
        &self.r
    }
}

impl RwTxn<'_> {
    fn changes(&mut self, t: Table) -> &mut Changes {
        // the writer's own: never shared while it writes (a `Layer` is made only at its end), so no copy is made here
        let changes = Arc::make_mut(&mut self.r.changes);
        if changes.len() <= t.0 {
            changes.resize_with(t.0 + 1, Changes::default);
        }
        &mut changes[t.0]
    }

    fn set(&mut self, t: Table, k: &[u8], v: Option<&[u8]>) -> Result<()> {
        if k.is_empty() || k.len() > MAX_KEY {
            return Err(Error(format!("{}: a key of {} bytes", self.name(t), k.len())));
        }
        let new = v.map_or(0, |v| v.len() as u64);
        let map = &mut self.changes(t).map;
        let old = match map.get_mut(k) {
            Some(slot) => {
                let old = slot.as_ref().map_or(0, |v| v.len() as u64);
                *slot = v.map(Into::into);
                old
            }
            None => {
                map.insert(k.into(), v.map(Into::into));
                self.bytes += ENTRY + k.len() as u64;
                0
            }
        };
        self.bytes = self.bytes + new - old;
        Ok(())
    }

    /// What the transaction holds in memory (0: nothing written; an empty write batch's 12-byte header is not counted)
    pub fn bytes(&self) -> u64 {
        self.bytes + if self.tail.is_empty() { 0 } else { self.tail.size_in_bytes() as u64 }
    }

    /// Final changes from a buffer (`crate::cache`): they go into the commit as they are. Reads of this transaction do
    /// not see them, so this is the last step before the commit.
    pub fn append<K: AsRef<[u8]>>(&mut self, t: Table, entries: impl Iterator<Item = (K, Option<Box<[u8]>>)>) -> Result<()> {
        let h = self.r.cf(t);
        for (k, v) in entries {
            match v {
                Some(v) => self.tail.put_cf(&h, k, v),
                None => self.tail.delete_cf(&h, k),
            }
        }
        Ok(())
    }

    /// Its changes as a `Layer` instead of a commit: nothing is written, the writer's lock is free again. Only changes
    /// its own reads see go into it: a transaction with `append`ed entries (a buffer's) cannot become one.
    pub fn into_layer(mut self) -> Result<Layer> {
        if !self.tail.is_empty() {
            return Err(Error("a layer cannot hold appended entries (a buffer was flushed into it)".into()));
        }
        Ok(Layer(std::mem::take(&mut self.r.changes)))
    }

    /// Everything on disk, in all tables, or nothing
    pub fn commit(mut self) -> Result<()> {
        let mut batch = std::mem::take(&mut self.tail);
        let env = self.r.env;
        let changes = Arc::try_unwrap(std::mem::take(&mut self.r.changes)).unwrap_or_else(|a| (*a).clone());
        for (i, c) in changes.into_iter().enumerate() {
            if !c.cleared && c.map.is_empty() {
                continue;
            }
            let h = self.r.cf(Table(i));
            if c.cleared {
                batch.delete_range_cf(&h, &[][..], &[0xff; MAX_KEY + 1][..]);
            }
            for (k, v) in c.map {
                match v {
                    Some(v) => batch.put_cf(&h, k, v),
                    None if c.cleared => {}
                    None => batch.delete_cf(&h, k),
                }
            }
        }
        if batch.is_empty() {
            return Ok(());
        }
        let large = batch.size_in_bytes() >= LARGE;
        let mut o = WriteOptions::default();
        if large {
            o.disable_wal(true);
        } else {
            o.set_sync(true);
        }
        env.db.write_opt(batch, &o)?;
        if large {
            let hs: Vec<_> = env.all.read().unwrap().iter().filter_map(|n| env.db.cf_handle(n)).collect();
            let mut f = FlushOptions::default();
            f.set_wait(true);
            env.db.flush_cfs_opt(&hs.iter().collect::<Vec<_>>(), &f)?;
        }
        Ok(())
    }
}

/// The first key after all keys with this prefix; None = there is none (0xff...)
fn after_prefix(pre: &[u8]) -> Option<Vec<u8>> {
    let mut v = pre.to_vec();
    while let Some(last) = v.pop() {
        if last < 0xff {
            v.push(last + 1);
            return Some(v);
        }
    }
    None
}

impl Table {
    pub fn get(&self, r: &RoTxn, k: &[u8]) -> Result<Option<Vec<u8>>> {
        if let Some(c) = r.changes.get(self.0) {
            if let Some(v) = c.map.get(k) {
                return Ok(v.as_ref().map(|v| v.to_vec()));
            }
            if c.cleared {
                return Ok(None);
            }
        }
        if let Some(h) = r.held(*self) {
            return Ok(h.get(k).map(|v| v.to_vec()));
        }
        Ok(r.env.db.get_cf_opt(&r.cf(*self), k, &r.opts)?)
    }

    /// For a long write transaction: the table's entries on disk into memory, if they take at most `max` bytes there;
    /// its reads then ask the disk no more. They stay right: nobody else writes until this transaction ends.
    pub fn hold(&self, w: &mut RwTxn, max: u64) -> Result<bool> {
        if w.held(*self).is_some() {
            return Ok(true);
        }
        let (mut held, mut bytes) = (Held::new(), 0);
        let mut raw = w.r.env.db.raw_iterator_cf_opt(&w.r.cf(*self), w.r.scan_opts());
        raw.seek_to_first();
        while let (Some(k), Some(v)) = (raw.key(), raw.value()) {
            bytes += ENTRY + (k.len() + v.len()) as u64;
            if bytes > max {
                return Ok(false);
            }
            held.insert(k.into(), v.into());
            raw.next();
        }
        raw.status()?;
        drop(raw);
        if w.r.held.len() <= self.0 {
            w.r.held.resize_with(self.0 + 1, || None);
        }
        w.r.held[self.0] = Some(held);
        Ok(true)
    }

    /// The values of many keys, in their order
    pub fn get_many(&self, r: &RoTxn, keys: &[impl AsRef<[u8]>]) -> Result<Vec<Option<Vec<u8>>>> {
        if r.changes.get(self.0).is_some_and(|c| c.cleared || !c.map.is_empty()) || r.held(*self).is_some() {
            return keys.iter().map(|k| self.get(r, k.as_ref())).collect();
        }
        let got = r.env.db.batched_multi_get_cf_opt(&r.cf(*self), keys, false, &r.opts);
        got.into_iter().map(|x| Ok(x?.map(|v| v.to_vec()))).collect()
    }

    pub fn put(&self, w: &mut RwTxn, k: &[u8], v: &[u8]) -> Result<()> {
        w.set(*self, k, Some(v))
    }

    pub fn delete(&self, w: &mut RwTxn, k: &[u8]) -> Result<()> {
        w.set(*self, k, None)
    }

    /// Remove every entry
    pub fn clear(&self, w: &mut RwTxn) -> Result<()> {
        let c = w.changes(*self);
        c.cleared = true;
        let gone: u64 = std::mem::take(&mut c.map).iter().map(|(k, v)| ENTRY + k.len() as u64 + v.as_ref().map_or(0, |v| v.len() as u64)).sum();
        w.bytes -= gone;
        Ok(())
    }

    /// Remove the entries in a range (read first: for short ranges)
    pub fn delete_range(&self, w: &mut RwTxn, range: (Bound<&[u8]>, Bound<&[u8]>)) -> Result<()> {
        let keys = self.range(w, range)?.map(|x| x.map(|(k, _)| k)).collect::<Result<Vec<_>>>()?;
        for k in keys {
            self.delete(w, &k)?;
        }
        Ok(())
    }

    fn scan<'r>(&self, r: &'r RoTxn, (lo, hi): (Bound<&[u8]>, Bound<&[u8]>), rev: bool) -> Result<Iter<'r>> {
        // RocksDB's bounds are [lower, upper): the other two kinds are the next possible key
        let next = |k: &[u8]| [k, &[0]].concat();
        let lo = match lo {
            Bound::Included(k) => k.to_vec(),
            Bound::Excluded(k) => next(k),
            Bound::Unbounded => Vec::new(),
        };
        let hi = match hi {
            Bound::Included(k) => Some(next(k)),
            Bound::Excluded(k) => Some(k.to_vec()),
            Bound::Unbounded => None,
        };
        let empty = hi.as_ref().is_some_and(|h| *h <= lo);
        let c = r.changes.get(self.0);
        let disk = if empty || c.is_some_and(|c| c.cleared) {
            None
        } else if let Some(h) = r.held(*self) {
            let mut range = h.range::<[u8], _>((Bound::Included(&lo[..]), hi.as_deref().map_or(Bound::Unbounded, Bound::Excluded)));
            let at = if rev { range.next_back() } else { range.next() };
            Some(Disk::Held { range, at })
        } else {
            let mut o = r.scan_opts();
            o.set_iterate_lower_bound(lo.clone());
            if let Some(h) = &hi {
                o.set_iterate_upper_bound(h.clone());
            }
            let mut raw = r.env.db.raw_iterator_cf_opt(&r.cf(*self), o);
            if rev {
                raw.seek_to_last();
            } else {
                raw.seek_to_first();
            }
            Some(Disk::Raw(raw))
        };
        let own = match c {
            Some(c) if !empty => {
                let hi = hi.as_deref().map_or(Bound::Unbounded, Bound::Excluded);
                Some(c.map.range::<[u8], _>((Bound::Included(&lo[..]), hi)))
            }
            _ => None,
        };
        let mut it = Iter { disk, own, held: None, rev };
        it.held = it.next_own();
        Ok(it)
    }

    pub fn iter<'r>(&self, r: &'r RoTxn) -> Result<Iter<'r>> {
        self.scan(r, (Bound::Unbounded, Bound::Unbounded), false)
    }

    pub fn range<'r>(&self, r: &'r RoTxn, range: (Bound<&[u8]>, Bound<&[u8]>)) -> Result<Iter<'r>> {
        self.scan(r, range, false)
    }

    /// The same, the last one first
    pub fn rev_range<'r>(&self, r: &'r RoTxn, range: (Bound<&[u8]>, Bound<&[u8]>)) -> Result<Iter<'r>> {
        self.scan(r, range, true)
    }

    pub fn prefix_iter<'r>(&self, r: &'r RoTxn, pre: &[u8]) -> Result<Iter<'r>> {
        let end = after_prefix(pre);
        self.scan(r, (Bound::Included(pre), end.as_deref().map_or(Bound::Unbounded, Bound::Excluded)), false)
    }

    pub fn rev_prefix_iter<'r>(&self, r: &'r RoTxn, pre: &[u8]) -> Result<Iter<'r>> {
        let end = after_prefix(pre);
        self.scan(r, (Bound::Included(pre), end.as_deref().map_or(Bound::Unbounded, Bound::Excluded)), true)
    }

    pub fn is_empty(&self, r: &RoTxn) -> Result<bool> {
        Ok(self.iter(r)?.next().transpose()?.is_none())
    }

    /// How many entries, for status reports: counted while the table is small, RocksDB's estimate above that
    pub fn rows(&self, r: &RoTxn) -> Result<u64> {
        let est = r.env.db.property_int_value_cf(&r.cf(*self), "rocksdb.estimate-num-keys")?.unwrap_or(0);
        if est < 100_000 {
            self.len(r)
        } else {
            Ok(est)
        }
    }

    /// How many entries: reads the whole table (RocksDB keeps no exact count)
    pub fn len(&self, r: &RoTxn) -> Result<u64> {
        let mut n = 0;
        for x in self.iter(r)? {
            x?;
            n += 1;
        }
        Ok(n)
    }
}

/// Where a scan reads what is on disk: there, or in the copy the transaction holds
enum Disk<'r> {
    Raw(Raw<'r>),
    Held { range: std::collections::btree_map::Range<'r, Box<[u8]>, Box<[u8]>>, at: Option<(&'r Box<[u8]>, &'r Box<[u8]>)> },
}

impl Disk<'_> {
    fn key(&self) -> Option<&[u8]> {
        match self {
            Disk::Raw(r) => r.key(),
            Disk::Held { at, .. } => at.map(|x| &x.0[..]),
        }
    }

    fn value(&self) -> Option<&[u8]> {
        match self {
            Disk::Raw(r) => r.value(),
            Disk::Held { at, .. } => at.map(|x| &x.1[..]),
        }
    }

    fn step(&mut self, rev: bool) {
        match self {
            Disk::Raw(r) if rev => r.prev(),
            Disk::Raw(r) => r.next(),
            Disk::Held { range, at } => *at = if rev { range.next_back() } else { range.next() },
        }
    }

    fn status(&self) -> std::result::Result<(), rocksdb::Error> {
        match self {
            Disk::Raw(r) => r.status(),
            Disk::Held { .. } => Ok(()),
        }
    }
}

type Own<'r> = (&'r [u8], Option<&'r [u8]>);

/// The entries on disk and those of the transaction, in key order (or backwards)
pub struct Iter<'r> {
    disk: Option<Disk<'r>>,
    own: Option<std::collections::btree_map::Range<'r, Box<[u8]>, Option<Box<[u8]>>>>,
    /// the next one of `own`
    held: Option<Own<'r>>,
    rev: bool,
}

impl<'r> Iter<'r> {
    fn next_own(&mut self) -> Option<Own<'r>> {
        let o = self.own.as_mut()?;
        let (k, v) = if self.rev { o.next_back() } else { o.next() }?;
        Some((k, v.as_deref()))
    }

    fn step_disk(&mut self) {
        if let Some(d) = &mut self.disk {
            d.step(self.rev);
        }
    }
}

impl Iterator for Iter<'_> {
    type Item = Result<Pair>;

    fn next(&mut self) -> Option<Result<Pair>> {
        use std::cmp::Ordering::*;
        loop {
            let disk = self.disk.as_ref().and_then(|d| d.key());
            if disk.is_none() {
                // the end, or an error: never taken for the end
                if let Some(Err(e)) = self.disk.as_ref().map(|d| d.status()) {
                    self.disk = None;
                    self.own = None;
                    self.held = None;
                    return Some(Err(e.into()));
                }
            }
            // which of the two comes first; Equal = both have the key, the transaction's counts
            let first = match (disk, &self.held) {
                (None, None) => return None,
                (Some(_), None) => Less,
                (None, Some(_)) => Greater,
                (Some(d), Some((k, _))) if self.rev => (*k).cmp(d),
                (Some(d), Some((k, _))) => d.cmp(k),
            };
            if first == Less {
                let d = self.disk.as_ref().unwrap();
                let pair = (d.key().unwrap().to_vec(), d.value().unwrap().to_vec());
                self.step_disk();
                return Some(Ok(pair));
            }
            if first == Equal {
                self.step_disk();
            }
            let (k, v) = self.held.take().unwrap();
            self.held = self.next_own();
            if let Some(v) = v {
                return Some(Ok((k.to_vec(), v.to_vec())));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(n: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("chaind-kv-{n}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn all(it: Result<Iter>) -> Vec<Pair> {
        it.unwrap().map(|x| x.unwrap()).collect()
    }

    #[test]
    fn nothing_written_is_zero_bytes() {
        let d = tmp("bytes");
        let env = Env::open(&d).unwrap();
        let mut w = env.write_txn().unwrap();
        let a = env.create_table(&mut w, "a").unwrap();
        w.commit().unwrap();
        let mut w = env.write_txn().unwrap();
        assert_eq!(w.bytes(), 0);
        a.put(&mut w, b"k", b"1").unwrap();
        assert!(w.bytes() > 0);
        drop(w);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_dropped_transaction_leaves_nothing_a_commit_everything() {
        let d = tmp("commit");
        let env = Env::open(&d).unwrap();
        let mut w = env.write_txn().unwrap();
        let (a, b) = (env.create_table(&mut w, "a").unwrap(), env.create_table(&mut w, "b").unwrap());
        a.put(&mut w, b"k", b"1").unwrap();
        assert_eq!(a.get(&w, b"k").unwrap().unwrap(), b"1");
        drop(w);
        assert!(a.get(&env.read_txn().unwrap(), b"k").unwrap().is_none());
        let before = env.read_txn().unwrap();
        let mut w = env.write_txn().unwrap();
        a.put(&mut w, b"k", b"2").unwrap();
        b.put(&mut w, b"k", b"3").unwrap();
        w.commit().unwrap();
        assert!(a.get(&before, b"k").unwrap().is_none(), "a reader keeps its picture");
        drop(before);
        drop(env);
        let env = Env::open(&d).unwrap();
        assert_eq!(env.tables(), vec!["a", "b"]);
        let (a, b) = (env.open_table("a").unwrap(), env.open_table("b").unwrap());
        assert!(env.open_table("c").is_none());
        let r = env.read_txn().unwrap();
        assert_eq!((a.get(&r, b"k").unwrap().unwrap(), b.get(&r, b"k").unwrap().unwrap()), (b"2".to_vec(), b"3".to_vec()));
        drop(r);
        drop(env);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_large_commit_is_in_table_files_without_the_log() {
        let d = tmp("large");
        let env = Env::open(&d).unwrap();
        let mut w = env.write_txn().unwrap();
        let (a, b) = (env.create_table(&mut w, "a").unwrap(), env.create_table(&mut w, "b").unwrap());
        let v = vec![7u8; 1000];
        w.append(a, (0u32..70_000).map(|i| (i.to_be_bytes(), Some(v.clone().into_boxed_slice())))).unwrap();
        b.put(&mut w, b"done", b"x").unwrap();
        w.commit().unwrap();
        // what a crash would leave: the files as they are now, without the logs
        let c = tmp("large-copy");
        std::fs::create_dir_all(&c).unwrap();
        for f in std::fs::read_dir(&d).unwrap().flatten() {
            let n = f.file_name().into_string().unwrap();
            if n != "LOCK" && !n.ends_with(".log") {
                std::fs::copy(f.path(), c.join(&n)).unwrap();
            }
        }
        let e2 = Env::open(&c).unwrap();
        let r = e2.read_txn().unwrap();
        assert_eq!(e2.open_table("a").unwrap().len(&r).unwrap(), 70_000);
        assert_eq!(e2.open_table("b").unwrap().get(&r, b"done").unwrap().unwrap(), b"x");
        drop(r);
        drop((env, e2));
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_dir_all(&c);
    }

    /// Random work against a plain ordered map: gets, ranges both ways, prefixes, clears, inside and after transactions
    #[test]
    fn the_same_as_an_ordered_map() {
        let d = tmp("model");
        let env = Env::open(&d).unwrap();
        let mut w = env.write_txn().unwrap();
        let t = env.create_table(&mut w, "t").unwrap();
        w.commit().unwrap();
        let mut x = 88172645463325252u64;
        let mut rnd = move || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        // short keys of few letters, 0x00 and 0xff among them: prefixes and bounds at the edges
        let mut key = {
            let mut r2 = 0x9e3779b97f4a7c15u64;
            move || {
                r2 ^= r2 << 13;
                r2 ^= r2 >> 7;
                r2 ^= r2 << 17;
                (0..1 + r2 % 4).map(|i| [0u8, 1, b'a', 0xfe, 0xff][((r2 >> (8 + 8 * i)) % 5) as usize]).collect::<Vec<u8>>()
            }
        };
        let mut model = BTreeMap::<Vec<u8>, Vec<u8>>::new();
        for round in 0..150 {
            let mut w = env.write_txn().unwrap();
            let mut m = model.clone();
            // in two of three rounds the table is held in memory, from the start or with changes already made
            let hold = [0, 20, 99][round % 3];
            for step in 0..60 {
                if step == hold {
                    assert!(!t.hold(&mut w, 0).unwrap() || model.is_empty());
                    assert!(t.hold(&mut w, u64::MAX).unwrap());
                }
                let k = key();
                match rnd() % 100 {
                    0..=44 => {
                        let v = vec![rnd() as u8; (rnd() % 20) as usize];
                        t.put(&mut w, &k, &v).unwrap();
                        m.insert(k, v);
                    }
                    45..=69 => {
                        t.delete(&mut w, &k).unwrap();
                        m.remove(&k);
                    }
                    70 => {
                        t.clear(&mut w).unwrap();
                        m.clear();
                    }
                    71..=79 => assert_eq!(t.get(&w, &k).unwrap(), m.get(&k).cloned()),
                    80..=89 => {
                        let want: Vec<Pair> = m.iter().filter(|(x, _)| x.starts_with(&k)).map(|(a, b)| (a.clone(), b.clone())).collect();
                        assert_eq!(all(t.prefix_iter(&w, &k)), want);
                        assert_eq!(all(t.rev_prefix_iter(&w, &k)), want.into_iter().rev().collect::<Vec<_>>());
                    }
                    _ => {
                        let b = key();
                        let (lo, hi) = match rnd() % 4 {
                            0 => (Bound::Included(&k[..]), Bound::Excluded(&b[..])),
                            1 => (Bound::Excluded(&k[..]), Bound::Included(&b[..])),
                            2 => (Bound::Unbounded, Bound::Included(&b[..])),
                            _ => (Bound::Excluded(&k[..]), Bound::Unbounded),
                        };
                        let inside = |x: &[u8]| {
                            (match lo { Bound::Included(l) => x >= l, Bound::Excluded(l) => x > l, _ => true })
                                && (match hi { Bound::Included(h) => x <= h, Bound::Excluded(h) => x < h, _ => true })
                        };
                        let want: Vec<Pair> = m.iter().filter(|(x, _)| inside(x)).map(|(a, b)| (a.clone(), b.clone())).collect();
                        assert_eq!(all(t.range(&w, (lo, hi))), want);
                        assert_eq!(all(t.rev_range(&w, (lo, hi))), want.into_iter().rev().collect::<Vec<_>>());
                    }
                }
            }
            if round % 5 == 4 {
                drop(w); // thrown away
            } else {
                w.commit().unwrap();
                model = m;
            }
            let r = env.read_txn().unwrap();
            assert_eq!(all(t.iter(&r)), model.iter().map(|(a, b)| (a.clone(), b.clone())).collect::<Vec<_>>());
            let ks: Vec<Vec<u8>> = (0..10).map(|_| key()).collect();
            assert_eq!(t.get_many(&r, &ks).unwrap(), ks.iter().map(|k| model.get(k).cloned()).collect::<Vec<_>>());
        }
        drop(env);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Ord's RAM layer (2026-12-11): a transaction's changes kept unwritten, read over the disk by other readers
    #[test]
    fn a_layer_is_read_over_the_disk_and_the_disk_catching_up_changes_nothing() {
        let d = tmp("layer");
        let env = Env::open(&d).unwrap();
        let mut w = env.write_txn().unwrap();
        let t = env.create_table(&mut w, "t").unwrap();
        for k in [b"a", b"b", b"c", b"d"] {
            t.put(&mut w, k, b"disk").unwrap();
        }
        w.commit().unwrap();
        // the layer: two blocks' changes (one changed, one removed, one new), never committed
        let mut w = env.write_txn().unwrap();
        t.put(&mut w, b"b", b"layer").unwrap();
        t.delete(&mut w, b"c").unwrap();
        t.put(&mut w, b"e", b"layer").unwrap();
        let layer = w.into_layer().unwrap();
        assert_eq!(layer.len(), 3);
        let want: Vec<Pair> = [(b"a", &b"disk"[..]), (b"b", b"layer"), (b"d", b"disk"), (b"e", b"layer")].iter().map(|(k, v)| (k.to_vec(), v.to_vec())).collect();
        let r = env.read_txn_with(&layer).unwrap();
        assert_eq!(all(t.iter(&r)), want);
        assert_eq!(all(t.rev_range(&r, (Bound::Unbounded, Bound::Unbounded))).into_iter().rev().collect::<Vec<_>>(), want);
        assert_eq!(t.get(&r, b"c").unwrap(), None);
        assert_eq!(t.get(&r, b"e").unwrap().unwrap(), b"layer");
        drop(r);
        // nothing was written, and the writer is free
        let plain = env.read_txn().unwrap();
        assert_eq!(t.get(&plain, b"b").unwrap().unwrap(), b"disk");
        assert_eq!(t.get(&plain, b"e").unwrap(), None);
        drop(plain);
        // the disk catches up with the first of the layer's blocks (same keys, same end values): the same picture
        let mut w = env.write_txn().unwrap();
        t.put(&mut w, b"b", b"layer").unwrap();
        t.delete(&mut w, b"c").unwrap();
        w.commit().unwrap();
        assert_eq!(all(t.iter(&env.read_txn_with(&layer).unwrap())), want);
        // a reader of the old layer keeps its picture while a new layer is made
        let old = env.read_txn_with(&layer).unwrap();
        let mut w = env.write_txn().unwrap();
        t.put(&mut w, b"f", b"next").unwrap();
        let next = w.into_layer().unwrap();
        assert_eq!(all(t.iter(&old)), want);
        assert_eq!(all(t.iter(&env.read_txn_with(&next).unwrap())).len(), 4);
        drop(old);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_transaction_with_appended_entries_cannot_become_a_layer() {
        let d = tmp("layer-tail");
        let env = Env::open(&d).unwrap();
        let mut w = env.write_txn().unwrap();
        let t = env.create_table(&mut w, "t").unwrap();
        w.append(t, [(b"k".to_vec(), Some(Box::from(&b"v"[..])))].into_iter()).unwrap();
        assert!(w.into_layer().is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
