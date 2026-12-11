//! chaind core: what every blockchain needs, and nothing a single chain needs.
//!
//! - `config`   the minimal chain list the core re-reads while it runs (a line per chain: name = module)
//! - `ram`      ONE memory pool for the whole process; chains take from it and give back, by need
//! - `slot`     the init slot: only one chain at a time may do its first big sync (fixed in code)
//! - `store`    a chain's files: headers, raw blocks (no database: the index is the module's)
//! - `sync`     headers (proof of work on all cores), raw blocks to disk
//! - `net`      one lasting connection per peer (as Core): headers, blocks, transactions go over it
//! - `ahead`    reads and parses the next blocks on several threads while the index works on this one
//! - `kv`       the database of a module's index (RocksDB)
//! - `cache`    a write buffer in memory for a module's index while it catches up (as Core's coins cache)
//! - `module`   what a chain module offers the core and what the core offers it
//! - `engine`   adds, changes and removes chains while the process runs
//!
//! The core knows no chain: it never names one and has no dependency on a module. The process (`chaind`) is the
//! only place that says which modules are compiled in.

pub mod addr;
pub mod ahead;
pub mod cache;
pub mod config;
pub mod consensus;
pub mod engine;
pub mod kv;
pub mod listen;
pub mod log;
pub mod mempool;
pub mod net;
pub mod peers;
pub mod module;
pub mod ram;
pub mod rpc;
pub mod sink;
pub mod slot;
pub mod store;
pub mod sync;
pub mod txindex;

pub use module::{ChainModule, ChainView, Stage};
