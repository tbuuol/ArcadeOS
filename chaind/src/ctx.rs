//! The chain a thread works for: its settings (from its [section] of `chaind run <conf>`, or, for a node started
//! the old way, the CHAIND_* environment) and the values that differ between chains' directories (record format,
//! PPCoin-style times). One process runs several chains: every thread of a chain enters its context first
//! (`spawn`), so nothing chain-specific is process-wide.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Arc;

pub struct Ctx {
    pub name: String,
    vals: HashMap<String, String>,
    /// the directory's record format (store.rs), set when it is opened
    pub fmt: AtomicU8,
    /// PPCoin-style transactions with a time (Kotia)
    pub txtime: AtomicBool,
}

thread_local! {
    static CUR: RefCell<Option<Arc<Ctx>>> = const { RefCell::new(None) };
}

impl Ctx {
    /// A chain from its conf section (keys as CHAIND_* without the prefix, any case)
    pub fn new(name: &str, kv: &[(String, String)]) -> Arc<Ctx> {
        let mut vals: HashMap<String, String> = kv.iter().map(|(k, v)| (k.to_ascii_uppercase(), v.clone())).collect();
        vals.insert("CHAIN".into(), name.to_string());
        Arc::new(Ctx { name: name.to_string(), vals, fmt: AtomicU8::new(1), txtime: AtomicBool::new(false) })
    }

    /// A node started the old way: its settings are the CHAIND_* environment
    pub fn from_env() -> Arc<Ctx> {
        let vals: HashMap<String, String> = std::env::vars().filter_map(|(k, v)| k.strip_prefix("CHAIND_").map(|k| (k.to_string(), v))).collect();
        let name = vals.get("CHAIN").cloned().unwrap_or_else(|| "peptest".into());
        Arc::new(Ctx { name, vals, fmt: AtomicU8::new(1), txtime: AtomicBool::new(false) })
    }
}

/// This thread works for that chain from now on
pub fn enter(c: Arc<Ctx>) {
    CUR.with(|x| *x.borrow_mut() = Some(c));
}

/// The chain of this thread (a thread that never entered one: the environment's)
pub fn current() -> Arc<Ctx> {
    CUR.with(|x| {
        let mut b = x.borrow_mut();
        b.get_or_insert_with(|| {
            static ENV: std::sync::OnceLock<Arc<Ctx>> = std::sync::OnceLock::new();
            ENV.get_or_init(Ctx::from_env).clone()
        })
        .clone()
    })
}

/// A setting of this thread's chain (key without CHAIND_)
pub fn get(k: &str) -> Option<String> {
    current().vals.get(k).cloned()
}

pub fn get_or(k: &str, d: &str) -> String {
    get(k).unwrap_or_else(|| d.to_string())
}

pub fn flag(k: &str) -> bool {
    get(k).is_some_and(|v| v == "1")
}

pub fn fmt() -> u8 {
    current().fmt.load(Ordering::Relaxed)
}

pub fn txtime() -> bool {
    current().txtime.load(Ordering::Relaxed)
}

/// A thread of this chain (it enters the chain's context first)
pub fn spawn<F: FnOnce() + Send + 'static>(f: F) -> std::thread::JoinHandle<()> {
    let c = current();
    std::thread::spawn(move || {
        enter(c);
        f()
    })
}
