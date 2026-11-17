//! The stages of a chain (CHAIND_STAGED=1):
//!
//! - init: the headers to the peers' tip (their proof of work checked), then the full blocks up to there, raw to
//!   disk, each checked only against its header (merkle root, form: net.rs prep); again until nothing new comes. No
//!   coin set, no scripts: network and sequential writes, nothing else. Stopping is immediate.
//! - index: once every block is on disk, ONE pass over the local raw blocks, block by block (node.rs run_staged):
//!   the coin set and, with CHAIND_INDEX, the arcade's index. Inputs exist, are unspent and add up (checked for free
//!   while spending); the history's scripts are not checked (proof of work is trusted, as with assume-valid). The
//!   chain keeps following the tip meanwhile; the pass goes on onto the new blocks.
//! - live: the pass has caught up; every new block is fully checked, scripts included. Undo only for the last
//!   UNDO_KEEP blocks (reorgs).
//!
//! Only ONE chain of this process is in init at a time (INIT_SLOT); chains past init run as they are.

use crate::node::Shared;
use crate::store::Store;
use std::sync::atomic::Ordering;
use std::sync::Mutex;

pub const INIT: u8 = 0;
pub const INDEX: u8 = 1;
pub const LIVE: u8 = 2;
pub const UNDO_KEEP: u32 = 300;

pub fn on() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var("CHAIND_STAGED").is_ok_and(|v| v == "1"))
}

pub fn name(s: u8) -> &'static str {
    match s {
        INIT => "init",
        INDEX => "index",
        _ => "live",
    }
}

pub fn load_stage(st: &Store) -> u8 {
    st.get_meta_u32("stage").map(|v| v as u8).unwrap_or(INIT)
}

pub fn set(sh: &Shared, s: u8) {
    let st = sh.store;
    let mut w = st.env.write_txn().unwrap();
    st.meta.put(&mut w, b"stage", &(s as u32).to_le_bytes()).unwrap();
    w.commit().unwrap();
    sh.stage.store(s, Ordering::SeqCst);
}

/// The chain in init (its name), if any: one at a time in this process
static INIT_SLOT: Mutex<Option<&'static str>> = Mutex::new(None);

/// The stage, in init with its phase: init/headers, init/blocks, index, live
pub fn phase_name(sh: &Shared) -> &'static str {
    match (sh.stage.load(Ordering::SeqCst), sh.init_phase.load(Ordering::SeqCst)) {
        (INIT, 0) => "init/headers",
        (INIT, _) => "init/blocks",
        (s, _) => name(s),
    }
}

/// Init in the headers phase
pub fn in_headers_phase(sh: &Shared) -> bool {
    sh.staged && sh.stage.load(Ordering::SeqCst) == INIT && sh.init_phase.load(Ordering::SeqCst) == 0
}

/// Init in the blocks phase: the header thread waits
pub fn blocks_phase(sh: &Shared) -> bool {
    sh.staged && sh.stage.load(Ordering::SeqCst) == INIT && sh.init_phase.load(Ordering::SeqCst) == 1
}

/// The header thread got no more headers. Init, headers phase: all blocks on disk already -> init is done
/// (headers_done), else the blocks phase up to these headers. Past init: just noted.
pub fn headers_caught_up(sh: &Shared) {
    if !sh.staged || sh.stage.load(Ordering::SeqCst) != INIT {
        sh.headers_done.store(true, Ordering::SeqCst);
        return;
    }
    if sh.init_phase.load(Ordering::SeqCst) != 0 {
        return;
    }
    let (htip, stored) = (sh.htip.load(Ordering::SeqCst), sh.stored.load(Ordering::SeqCst));
    if htip > 0 && stored >= htip {
        sh.headers_done.store(true, Ordering::SeqCst);
        return;
    }
    sh.log(&format!("init: headers phase done at {htip} (the peer has no more); blocks phase {}..{htip}", stored + 1));
    sh.phase_target.store(htip, Ordering::SeqCst);
    sh.init_phase.store(1, Ordering::SeqCst);
    sh.wake();
}

/// May this chain download now? Past init: always. In init: in the blocks phase, holding the init slot (taken when free).
pub fn may_download(sh: &Shared) -> bool {
    if !sh.staged || sh.stage.load(Ordering::SeqCst) != INIT {
        return true;
    }
    if sh.init_phase.load(Ordering::SeqCst) != 1 {
        return false;
    }
    let mut s = INIT_SLOT.lock().unwrap();
    match *s {
        Some(n) => n == sh.params.name,
        None => {
            *s = Some(sh.params.name);
            sh.log("init slot taken: this chain loads (other chains in init wait)");
            true
        }
    }
}

/// Give the init slot back (init done, or stopping)
pub fn release(sh: &Shared) {
    let mut s = INIT_SLOT.lock().unwrap();
    if *s == Some(sh.params.name) {
        *s = None;
    }
}

/// Which chain holds the init slot now
pub fn init_holder() -> Option<&'static str> {
    *INIT_SLOT.lock().unwrap()
}
