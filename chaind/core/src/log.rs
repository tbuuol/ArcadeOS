//! One line per message on stderr: seconds since the process started, the chain, the text.

use std::sync::OnceLock;
use std::time::Instant;

static START: OnceLock<Instant> = OnceLock::new();

pub fn init() {
    START.get_or_init(Instant::now);
}

pub fn uptime() -> f64 {
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// A line for a chain ("" = the process itself)
pub fn log(chain: &str, msg: &str) {
    if chain.is_empty() {
        eprintln!("[{:>9.1}s] {msg}", uptime());
    } else {
        eprintln!("[{:>9.1}s] {chain}: {msg}", uptime());
    }
}
