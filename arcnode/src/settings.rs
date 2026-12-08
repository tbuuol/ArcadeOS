//! Die Kette, wie arcade-v1 sie eingebaut hat (crates/arcaded/arctest.json; dieselbe Datei wie admin/src/arctest.json)
//! und der Zeitbeweis.
//!
//! Zeitbeweis (VDF) wie im Plan (Schritt 4): bis zum hoechsten Pruefpunkt der Version (arctest.json "checkpoints") nur
//! die Form, dort muss genau der Block der Version stehen (Chain prueft das); darueber voll. Eigene, schon gepruefte
//! Bloecke beim Start ebenso nur die Form (wie v1 TrustStored).

use std::cell::Cell;
use std::sync::OnceLock;

use arcade_arc::block::{Key, Payout, TimeProof};
use arcade_arc::chain::Genesis;
use arcade_arc::merkle::Hash;
use arcade_arc::params::{self, Net, TESTNET};
use arcade_arc::registry::Registry;
use arcade_arc::time::{ChiaVdf, TimeProofs};
use arcade_chain::params::ChainParams;
use arcade_chain::Hash256;
use serde_json::Value;

/// Der Name im Mesh
pub const NET: &str = "arctest";

const SETTINGS: &str = include_str!("arctest.json");

pub struct Def {
    pub net: Net,
    pub genesis: Genesis,
    /// Block 0
    pub zero: Hash256,
    pub zero_hex: String,
    pub checkpoints: Vec<(u64, Hash256)>,
    /// Die hoechste Hoehe mit Pruefpunkt (0: keiner)
    pub top_checkpoint: u64,
    pub holders: Vec<(Key, u64, Payout)>,
    pub segment_bytes: u64,
    pub params: &'static ChainParams,
}

fn hash32(v: &Value) -> Result<Hash, String> {
    hex::decode(v.as_str().ok_or("missing")?).ok().and_then(|b| b.try_into().ok()).ok_or_else(|| "not 64 hex".to_string())
}

/// Base58Check: (Version, 20 Bytes)
fn base58check(s: &str) -> Option<(u8, Vec<u8>)> {
    let b = bs58::decode(s).into_vec().ok()?;
    if b.len() != 25 {
        return None;
    }
    let (body, check) = b.split_at(21);
    if arcade_chain::hash::sha256d(body).0[..4] != *check {
        return None;
    }
    Some((body[0], body[1..].to_vec()))
}

pub fn parse(text: &str) -> Result<Def, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let net = TESTNET;
    if v["net"] != net.key {
        return Err("arctest.json: wrong net".into());
    }
    let g = &v["genesis"];
    let opt = |k: &str| -> Result<Option<Hash>, String> { if g[k].is_string() { hash32(&g[k]).map(Some) } else { Ok(None) } };
    let genesis = Genesis {
        time: g["time"].as_u64().ok_or("genesis.time")?,
        closed_list: hash32(&g["closed_list"])?,
        final_list: hash32(&g["final_list"])?,
        beacon_1: hash32(&g["beacon_1"])?,
        beacon_2: hash32(&g["beacon_2"])?,
        difficulty: g["difficulty"].as_str().and_then(|d| d.parse().ok()).filter(|d| *d >= 1).ok_or("genesis.difficulty")?,
        code: opt("code")?,
        ledger: opt("ledger")?,
    };
    if !v["list"].is_null() || !v["rules"].is_null() {
        // arcade-v1 kennt dafuer eigene Wege (Registry::from_list, eigene Regel-Folge); die eingebaute arctest.json hat sie nicht
        return Err("arctest.json: \"list\"/\"rules\" are not supported here".into());
    }
    let mut holders = Vec::new();
    for h in v["holders"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
        let key: Key = h["key"].as_str().and_then(|k| hex::decode(k).ok()).and_then(|b| b.try_into().ok()).ok_or("holder key")?;
        let bytes = h["bytes"].as_u64().ok_or("holder bytes")?;
        let (version, hash) = h["pay"].as_str().and_then(base58check).ok_or("holder pay address")?;
        let mut pay = [version; 21];
        pay[1..].copy_from_slice(&hash);
        holders.push((key, bytes, pay));
    }
    let segment_bytes = match &v["segment_bytes"] {
        Value::Null => params::SEGMENT_BYTES,
        n => n.as_u64().filter(|b| (1..=params::SEGMENT_BYTES).contains(b)).ok_or("segment_bytes")?,
    };
    let mut checkpoints = Vec::new();
    for c in v["checkpoints"].as_array().map(Vec::as_slice).unwrap_or(&[]) {
        let h = c[0].as_u64().ok_or("checkpoint height")?;
        let id = Hash256::from_hex(c[1].as_str().ok_or("checkpoint id")?).map_err(|e| e.to_string())?;
        checkpoints.push((h, id));
    }
    let top_checkpoint = checkpoints.iter().map(|c| c.0).max().unwrap_or(0);
    let zero = genesis.id(&net);
    let params = arcade_arc::store::chain_params(&net, &zero);
    Ok(Def { net, genesis, zero, zero_hex: zero.to_hex(), checkpoints, top_checkpoint, holders, segment_bytes, params })
}

pub fn def() -> &'static Def {
    static D: OnceLock<Def> = OnceLock::new();
    D.get_or_init(|| parse(SETTINGS).expect("eingebaute arctest.json"))
}

/// Das Register von Block 0 (die Halter aus arctest.json), wie v1 registry_of
pub fn registry() -> Result<Registry, String> {
    let d = def();
    Registry::new(&d.net, &d.holders, d.segment_bytes).ok_or_else(|| "arctest.json: the holders list doesn't hold".into())
}

// ------------------------------------------------------------------ Zeitbeweis

thread_local! {
    static TRUST: Cell<bool> = const { Cell::new(false) };
}

/// Solange gehalten, gelten Zeitbeweise auf diesem Faden nur nach ihrer Form: beim Start (eigene, schon gepruefte
/// Bloecke) und unter dem hoechsten Pruefpunkt.
pub struct Trust;

impl Trust {
    pub fn hold() -> Trust {
        TRUST.with(|t| t.set(true));
        Trust
    }
}

impl Drop for Trust {
    fn drop(&mut self) {
        TRUST.with(|t| t.set(false));
    }
}

fn trusted() -> bool {
    TRUST.with(|t| t.get())
}

/// Chias VDF
#[derive(Clone, Copy, Debug, Default)]
pub struct Clock;

impl TimeProofs for Clock {
    fn verify(&self, challenge: &Hash, steps: u64, proof: &TimeProof) -> bool {
        if trusted() {
            return true;
        }
        ChiaVdf.verify(challenge, steps, proof)
    }
    fn verify_pot(&self, challenge: &Hash, steps: u64, proof: &TimeProof, most: usize) -> bool {
        if trusted() {
            return arcade_arc::time::segments(proof, steps, most).is_some();
        }
        ChiaVdf.verify_pot(challenge, steps, proof, most)
    }
    fn takes_time(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_built_in_settings_read() {
        let d = def();
        assert_eq!(d.net.key, NET);
        assert_eq!(d.holders.len(), 2);
        assert_eq!(d.top_checkpoint, 7700);
        assert!(registry().is_ok());
        // dieselbe Kennung von Block 0 wie der Admin sie heute nutzt (arc.rs block0)
        assert_eq!(d.zero_hex.len(), 64);
    }

    #[test]
    fn trust_is_per_thread_and_ends() {
        assert!(!trusted());
        {
            let _t = Trust::hold();
            assert!(trusted());
            assert!(!std::thread::spawn(trusted).join().unwrap());
        }
        assert!(!trusted());
    }
}
