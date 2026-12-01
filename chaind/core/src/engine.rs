//! Runs the chains of the chain list, and follows the list while it runs: a line added starts that chain, a line
//! removed stops it (cleanly, its state written), a line changed restarts only that chain. The core never holds a
//! list of chains of its own and never needs to stop for any of it.

use crate::config::{ChainConf, ChainEntry, Watcher};
use crate::log::log;
use crate::module::{ChainModule, ChainView, Progress};
use crate::ram::Pool;
use crate::mempool::{Mempool, DEFAULT_MIN_FEE_PER_KB};
use crate::relay::Relay;
use crate::rpc::{self, RpcCtx};
use crate::slot::InitSlot;
use crate::sync::Chain;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

struct Running {
    entry: ChainEntry,
    chain: Arc<Chain>,
    progress: Arc<Progress>,
    handles: Vec<JoinHandle<()>>,
    /// the RPC cookie file: removed when the chain has stopped (as Core does)
    cookie: Option<PathBuf>,
    /// the relay connections: closed at once when the chain stops
    relay: Option<Arc<Relay>>,
}

impl Running {
    fn finished(&self) -> bool {
        self.handles.iter().all(|h| h.is_finished())
    }
}

pub struct Engine {
    modules: Vec<Box<dyn ChainModule>>,
    list: PathBuf,
    root: PathBuf,
    pool: Arc<Pool>,
    slot: Arc<InitSlot>,
    running: HashMap<String, Running>,
    /// stopped, but their threads have not all ended yet (a peer read can take a minute to time out)
    closing: Vec<Running>,
    retry: HashMap<String, Instant>,
}

impl Engine {
    /// `list`: the chain list file; `root`: the directory holding a directory per chain; `ram`: the pool's bytes.
    pub fn new(modules: Vec<Box<dyn ChainModule>>, list: PathBuf, root: PathBuf, ram: u64) -> Engine {
        Engine { modules, list, root, pool: Arc::new(Pool::new(ram)), slot: Arc::new(InitSlot::new()), running: HashMap::new(), closing: Vec::new(), retry: HashMap::new() }
    }

    fn start_chain(&mut self, e: &ChainEntry) -> Result<(), String> {
        let module = self.modules.iter().find(|m| m.name() == e.module).ok_or_else(|| format!("no module '{}' is compiled in", e.module))?;
        let params = module.params(&e.name).ok_or_else(|| format!("module '{}' has no chain '{}'", e.module, e.name))?;
        let base = self.root.join(&e.name);
        let conf = ChainConf::load(&base.join("chain.conf"));
        // where it is kept, as the chain's conf says: `dir` = the chain's directory (the module's database, the RPC
        // cookie); `blocks_dir` = the core's files (headers, raw blocks, state), e.g. on a big disk; it defaults to `dir`
        let dir = conf.get("dir").map(PathBuf::from).unwrap_or_else(|| base.join("data"));
        let blocks_dir = conf.get("blocks_dir").map(PathBuf::from).unwrap_or_else(|| dir.clone());
        let progress = Arc::new(Progress::default());
        let chain = Chain::open(&e.name, params, &blocks_dir, &conf, self.pool.clone(), self.slot.clone(), progress.clone())?;
        let mempool = Arc::new(std::sync::Mutex::new(Mempool::new(&e.name, self.pool.clone(), conf.get_u64("min_fee_per_kb", DEFAULT_MIN_FEE_PER_KB))));
        let blocks_out = Arc::new(crate::module::BlockOut::default());
        let view = ChainView { chain: e.name.clone(), params, dir: dir.clone(), store: chain.store.clone(), progress: progress.clone(), mem: self.pool.clone(), mempool: mempool.clone(), blocks_out: blocks_out.clone() };
        let handles = chain.spawn();
        let mut r = Running { entry: e.clone(), chain: chain.clone(), progress: progress.clone(), handles, cookie: None, relay: None };
        // what fails from here on: the threads already running go to `closing` (they must end before the same
        // files are opened again)
        let fail = |this: &mut Engine, r: Running, why: String| {
            r.progress.stop.store(true, Ordering::SeqCst);
            r.chain.wake();
            if let Some(rl) = &r.relay {
                rl.shutdown();
            }
            this.slot.release(&r.entry.name);
            this.closing.push(r);
            Err(why)
        };
        let run = match module.start(&e.name, view, &conf) {
            Ok(run) => run,
            Err(why) => return fail(self, r, format!("module '{}': {why}", e.module)),
        };
        r.handles.extend(run.handles);
        // RPC: the cookie port and the share port, as the chain's conf says (none: no RPC)
        // the mempool and its relay peers, if the module gives the coins to check against
        if let Some(coins) = run.coins {
            let relay = Relay::new(chain.clone(), mempool.clone(), coins);
            r.handles.extend(relay.spawn(conf.get_u64("relay", 2) as usize));
            blocks_out.set(relay.clone());
            r.relay = Some(relay);
        }
        // incoming peers (a seed node: block data out; checked transactions in when a relay runs), when the conf says
        // listen=<addr[,addr]>
        if let Some(binds) = conf.get("listen") {
            // the port of the first listen address goes out as our own address (relay), once peers agree where we are
            if let (Some(relay), Some(port)) = (&r.relay, binds.split(',').next().and_then(|b| b.trim().rsplit(':').next()).and_then(|p| p.parse::<u16>().ok())) {
                relay.advertise_port(port);
            }
            match crate::listen::start(chain.clone(), r.relay.clone(), binds) {
                Ok(hs) => r.handles.extend(hs),
                Err(why) => return fail(self, r, why),
            }
        }
        let ctx = Arc::new(RpcCtx { chain: chain.clone(), module: run.rpc, slot: self.slot.clone(), pool: self.pool.clone(), mempool, relay: r.relay.clone() });
        if let Some(bind) = conf.get("rpc") {
            let path = conf.get("cookie").map(PathBuf::from).unwrap_or_else(|| dir.join(".cookie"));
            match rpc::write_cookie(&path).and_then(|c| rpc::start(ctx.clone(), bind, Some(c))) {
                Ok(h) => {
                    r.handles.push(h);
                    r.cookie = Some(path);
                }
                Err(why) => return fail(self, r, why),
            }
        }
        if let Some(bind) = conf.get("rpc_share") {
            match rpc::start(ctx, bind, None) {
                Ok(h) => r.handles.push(h),
                Err(why) => return fail(self, r, why),
            }
        }
        log(&e.name, &format!("started (module {}, dir {}, blocks in {}, headers {}, blocks {}, stage {})", e.module, dir.display(), blocks_dir.display(), chain.htip(), chain.stored(), chain.stage().name()));
        self.running.insert(e.name.clone(), r);
        Ok(())
    }

    fn stop_chain(&mut self, name: &str) {
        if let Some(r) = self.running.remove(name) {
            log(name, "stopping");
            r.progress.stop.store(true, Ordering::SeqCst);
            r.chain.wake();
            if let Some(rl) = &r.relay {
                rl.shutdown();
            }
            self.slot.release(name);
            self.closing.push(r);
        }
    }

    /// Bring the running chains in line with the list.
    fn apply(&mut self, list: Vec<ChainEntry>) {
        let names: Vec<String> = list.iter().map(|e| e.name.clone()).collect();
        let gone: Vec<String> = self.running.iter().filter(|(n, r)| !names.contains(n) || list.iter().any(|e| &e.name == *n && e.module != r.entry.module)).map(|(n, _)| n.clone()).collect();
        for n in gone {
            self.stop_chain(&n);
        }
        self.retry.retain(|n, _| names.contains(n));
        for e in list {
            if self.running.contains_key(&e.name) {
                continue;
            }
            self.try_start(&e);
        }
    }

    fn try_start(&mut self, e: &ChainEntry) {
        // its old threads must be gone before the same files are opened again
        if self.closing.iter().any(|r| r.entry.name == e.name) {
            self.retry.insert(e.name.clone(), Instant::now() + Duration::from_secs(5));
            return;
        }
        if let Err(why) = self.start_chain(e) {
            log(&e.name, &format!("not started: {why} (trying again in a minute)"));
            self.retry.insert(e.name.clone(), Instant::now() + Duration::from_secs(60));
        } else {
            self.retry.remove(&e.name);
        }
    }

    fn status(&self) {
        for (n, r) in &self.running {
            let net = r.chain.network_height().map(|h| h.to_string()).unwrap_or_else(|| "?".into());
            let ps = r.chain.book().stats();
            log(
                n,
                &format!(
                    "headers {} / network {net} | blocks on disk {} | indexed {} | pool {} MB of {} MB (this chain {} MB) | stage: {} | init slot: {} | peers {} known, {} connected, {} resting, {} connects, {} drops",
                    r.chain.htip(),
                    r.chain.stored(),
                    r.progress.indexed.load(Ordering::SeqCst),
                    self.pool.used() >> 20,
                    self.pool.total() >> 20,
                    self.pool.used_by(n) >> 20,
                    r.progress.stage().name(),
                    self.slot.holder().unwrap_or_else(|| "free".into()),
                    ps.known, ps.connected, ps.paused, ps.connects, ps.drops,
                ),
            );
        }
    }

    /// The loop: every few seconds look at the chain list, tidy up stopped chains, now and then say where they are.
    pub fn run(&mut self, stop: &AtomicBool) {
        let mut watcher = Watcher::new(&self.list);
        let mut last_status = Instant::now();
        log("", &format!("chaind {} up: chain list {}, chains in {}, pool {} MB", env!("CARGO_PKG_VERSION"), self.list.display(), self.root.display(), self.pool.total() >> 20));
        let mut wanted: Vec<ChainEntry> = Vec::new();
        while !stop.load(Ordering::SeqCst) {
            if let Some(r) = watcher.poll() {
                match r {
                    Ok(list) => {
                        log("", &format!("chain list read: {}", if list.is_empty() { "no chains".to_string() } else { list.iter().map(|e| format!("{} ({})", e.name, e.module)).collect::<Vec<_>>().join(", ") }));
                        wanted = list.clone();
                        self.apply(list);
                    }
                    Err(why) => log("", &format!("chain list refused, nothing changes: {why}")),
                }
            }
            // chains that could not start, or were waiting for their old threads
            let due: Vec<String> = self.retry.iter().filter(|(_, t)| Instant::now() >= **t).map(|(n, _)| n.clone()).collect();
            for n in due {
                if let Some(e) = wanted.iter().find(|e| e.name == n).cloned() {
                    self.try_start(&e);
                }
            }
            // closed chains whose threads are all gone leave the pool
            let mut i = 0;
            while i < self.closing.len() {
                if self.closing[i].finished() {
                    let r = self.closing.remove(i);
                    for h in r.handles {
                        let _ = h.join();
                    }
                    self.pool.forget(&r.entry.name);
                    r.chain.persist();
                    if let Some(c) = &r.cookie {
                        let _ = std::fs::remove_file(c);
                    }
                    log(&r.entry.name, "stopped");
                } else {
                    i += 1;
                }
            }
            if last_status.elapsed() >= Duration::from_secs(60) {
                self.status();
                last_status = Instant::now();
            }
            std::thread::sleep(Duration::from_secs(1));
        }
        self.shutdown();
    }

    /// Everything stops cleanly: threads asked to end, state written. Waits up to two minutes.
    pub fn shutdown(&mut self) {
        log("", "stopping");
        let names: Vec<String> = self.running.keys().cloned().collect();
        for n in names {
            self.stop_chain(&n);
        }
        let end = Instant::now() + Duration::from_secs(120);
        while !self.closing.is_empty() && Instant::now() < end {
            let mut i = 0;
            while i < self.closing.len() {
                if self.closing[i].finished() {
                    let r = self.closing.remove(i);
                    for h in r.handles {
                        let _ = h.join();
                    }
                    r.chain.persist();
                    if let Some(c) = &r.cookie {
                        let _ = std::fs::remove_file(c);
                    }
                    log(&r.entry.name, "stopped");
                } else {
                    i += 1;
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        for r in &self.closing {
            r.chain.persist();
            log(&r.entry.name, "threads still busy (a peer read); state written");
        }
    }
}
