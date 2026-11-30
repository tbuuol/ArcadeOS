//! The core's one config file, re-read while it runs. Minimal on purpose: a line per chain, pointing at its module.
//!
//! ```text
//! # name = module
//! ltctest = ltc
//! peptest = pep
//! ```
//!
//! Everything a chain needs beyond that is in the chain's own `chain.conf` (`<data>/<name>/chain.conf`): `dir` (its
//! directory: the module's database, the RPC cookie), `blocks_dir` (the core's files: headers, raw blocks; default `dir`),
//! `rpc`, `rpc_share`, `cookie`, `peers`, `downloaders`, `batch`, `relay`, `min_fee_per_kb` (`ChainConf`).
//! The core keeps no list of chains of its own: what is in this file is what runs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainEntry {
    pub name: String,
    pub module: String,
}

fn valid_name(s: &str) -> bool {
    !s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

/// The chain list from the file's text. An error anywhere refuses the whole file (the old list stays in force).
pub fn parse_list(text: &str) -> Result<Vec<ChainEntry>, String> {
    let mut out: Vec<ChainEntry> = Vec::new();
    for (i, l) in text.lines().enumerate() {
        let l = l.split('#').next().unwrap_or("").trim();
        if l.is_empty() {
            continue;
        }
        let (n, m) = l.split_once('=').ok_or_else(|| format!("line {}: expected 'name = module'", i + 1))?;
        let (n, m) = (n.trim(), m.trim());
        if !valid_name(n) || !valid_name(m) {
            return Err(format!("line {}: names are a-z, 0-9, _ and - (at most 32)", i + 1));
        }
        if out.iter().any(|e| e.name == n) {
            return Err(format!("line {}: chain '{n}' twice", i + 1));
        }
        out.push(ChainEntry { name: n.to_string(), module: m.to_string() });
    }
    Ok(out)
}

/// Watches the file: `poll` answers only when it changed (its time or size), with the new list or why it is refused.
pub struct Watcher {
    path: PathBuf,
    seen: Option<(SystemTime, u64)>,
}

impl Watcher {
    pub fn new(path: &Path) -> Watcher {
        Watcher { path: path.to_path_buf(), seen: None }
    }

    pub fn poll(&mut self) -> Option<Result<Vec<ChainEntry>, String>> {
        let stamp = match std::fs::metadata(&self.path) {
            Ok(m) => (m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len()),
            Err(e) => {
                // a file that vanished is reported once; the running chains stay as they are
                if self.seen.take().is_some() {
                    return Some(Err(format!("{}: {e}", self.path.display())));
                }
                return None;
            }
        };
        if self.seen == Some(stamp) {
            return None;
        }
        self.seen = Some(stamp);
        Some(std::fs::read_to_string(&self.path).map_err(|e| format!("{}: {e}", self.path.display())).and_then(|t| parse_list(&t)))
    }
}

/// A chain's own settings: KEY=VALUE lines, keys in any case. A missing file is an empty one.
#[derive(Clone, Debug, Default)]
pub struct ChainConf {
    vals: HashMap<String, String>,
}

impl ChainConf {
    pub fn parse(text: &str) -> ChainConf {
        let vals = text
            .lines()
            .map(|l| l.split('#').next().unwrap_or("").trim())
            .filter_map(|l| l.split_once('='))
            .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
            .collect();
        ChainConf { vals }
    }

    pub fn load(path: &Path) -> ChainConf {
        ChainConf::parse(&std::fs::read_to_string(path).unwrap_or_default())
    }

    pub fn get(&self, k: &str) -> Option<&str> {
        self.vals.get(&k.to_ascii_lowercase()).map(|s| s.as_str())
    }

    pub fn get_u64(&self, k: &str, default: u64) -> u64 {
        self.get(k).and_then(|v| v.parse().ok()).unwrap_or(default)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_parses() {
        let l = parse_list("# c\nltctest = ltc\n\n  peptest=pep # x\n").unwrap();
        assert_eq!(l, vec![ChainEntry { name: "ltctest".into(), module: "ltc".into() }, ChainEntry { name: "peptest".into(), module: "pep".into() }]);
    }

    #[test]
    fn list_refuses_bad_files_whole() {
        assert!(parse_list("ltctest = ltc\nnonsense\n").is_err());
        assert!(parse_list("a = x\na = y\n").is_err());
        assert!(parse_list("A B = x\n").is_err());
        assert!(parse_list("a = \n").is_err());
        assert_eq!(parse_list("").unwrap(), vec![]);
    }

    #[test]
    fn chain_conf() {
        let c = ChainConf::parse("DIR=/x\npeers = a:1,b:2 # two\n");
        assert_eq!(c.get("dir"), Some("/x"));
        assert_eq!(c.get("PEERS"), Some("a:1,b:2"));
        assert_eq!(c.get_u64("downloaders", 6), 6);
    }

    #[test]
    fn watcher_reports_changes_only() {
        let d = std::env::temp_dir().join(format!("chaind-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let f = d.join("chains.list");
        let mut w = Watcher::new(&f);
        assert!(w.poll().is_none()); // no file yet
        std::fs::write(&f, "a = x\n").unwrap();
        assert_eq!(w.poll().unwrap().unwrap().len(), 1);
        assert!(w.poll().is_none()); // unchanged
        std::fs::write(&f, "a = x\nb = y\n").unwrap();
        assert_eq!(w.poll().unwrap().unwrap().len(), 2);
        std::fs::write(&f, "garbage\n").unwrap();
        assert!(w.poll().unwrap().is_err());
        let _ = std::fs::remove_dir_all(&d);
    }
}
