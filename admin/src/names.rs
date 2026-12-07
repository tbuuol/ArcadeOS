//! @names ueber die Chains (Plan Kotia/ARCADE, Schritte 3 und 4): gelesen wird zuerst auf der Heimat, dann auf ARCADE
//! (wie arcade-v1 hometag.rs, dort ARCADE -> Heimat). Ein Schluessel = eine Person: ein Name, den ein Schluessel auf
//! einer der beiden Chains haelt, gehoert diesem Schluessel; Adressen werden ueber den hash160 verglichen (home.rs).
//!
//! * Heimat Kotia: eigener Namens-Index aus den Kotia-Bloecken des eigenen Knotens (chaind-ng, Lese-Port), dieselben
//!   Regeln wie bisher auf Pepecoin Testnet (main.rs Index::apply, dogecoin-arcade state.py _tag: Claim, Uebergabe;
//!   Absender = erster Input, aus dessen scriptSig). Ab home.tag_start; jeder Block muss an den vorigen anschliessen,
//!   sonst wird zurueckgenommen (Schnappschuesse vor jedem Block, der etwas aendert; die letzten KEEP Kennungen), bei
//!   einem tieferen Umbau neu ab dem Anfang. Stand: <state>/tags-kot.json.
//! * Heimat Pepecoin Testnet (Rueckweg): der bisherige Index in main.rs (app.index).
//! * ARCADE: der eigene Ledger aus den geliehenen, selbst geprueften Bloecken (arcgit.rs).
//!
//! Namensschutz (E1): ein Name, den auf ARCADE ein ANDERER Schluessel haelt, kann auf der Heimat nicht geclaimt werden.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde_json::{json, Value};

use crate::{log, op_return_data, parse_tag_data, App, Index, KIND_CLAIM};

/// so viele Blockkennungen werden fuer den Anschluss behalten (tiefer: neu ab dem Anfang)
const KEEP: usize = 200;
const BATCH: u32 = 100;

#[derive(Default)]
struct Kot {
    ix: Index,
    /// (Hoehe, Kennung) der letzten Bloecke
    ids: VecDeque<(u64, [u8; 32])>,
    /// (Hoehe des Blocks, Index VOR diesem Block) fuer Bloecke, die etwas geaendert haben
    snaps: VecDeque<(u64, Index)>,
    tip: Option<u64>,
    error: String,
}

fn kot() -> &'static Mutex<Kot> {
    static K: OnceLock<Mutex<Kot>> = OnceLock::new();
    K.get_or_init(Default::default)
}

static PATH: OnceLock<PathBuf> = OnceLock::new();

fn path() -> PathBuf {
    PATH.get().cloned().unwrap_or_else(|| PathBuf::from("/state/arcade/tags-kot.json"))
}

fn set_path(p: PathBuf) {
    let _ = PATH.set(p);
}

impl Clone for Index {
    fn clone(&self) -> Index {
        Index { height: self.height, hash: self.hash.clone(), tags: self.tags.clone(), by_addr: self.by_addr.clone() }
    }
}

// ------------------------------------------------------------------ Kotia-Index

/// Die Adresse eines Ausgabe-Skripts mit den Versionen der Heimat (P2PKH, P2SH)
fn script_address_home(spk: &[u8]) -> Option<String> {
    let h = crate::home::home();
    if spk.len() == 25 && spk[0] == 0x76 && spk[1] == 0xa9 && spk[2] == 0x14 && spk[23] == 0x88 && spk[24] == 0xac {
        return Some(crate::b58check(h.pkh, &spk[3..23]));
    }
    if spk.len() == 23 && spk[0] == 0xa9 && spk[1] == 0x14 && spk[22] == 0x87 {
        return Some(crate::b58check(h.p2sh, &spk[2..22]));
    }
    None
}

/// Die @name-Eintraege eines Blocks: (Art, Name, Absender, Referenz, txid)
fn tag_ops(b: &arcade_chain::Block) -> Vec<(u8, String, String, Option<String>, String)> {
    let h = crate::home::home();
    let ver = crate::msgs::Ver { pkh: h.pkh, p2sh: h.p2sh };
    let mut out = Vec::new();
    for t in b.txs.iter().skip(1) {
        let Some((kind, tag)) = t.outputs.iter().find_map(|o| op_return_data(&o.script_pubkey).filter(|d| d.starts_with(crate::MARKER))).and_then(|d| parse_tag_data(&d)) else {
            continue;
        };
        let Some(first) = t.inputs.first() else { continue };
        let tin = crate::utxo::TxIn { prev: (first.prevout.txid.0, first.prevout.vout), sig: &first.script_sig };
        let Some(sender) = crate::msgs::input_addr_on(&tin, &ver) else { continue };
        // Empfaenger einer Uebergabe wie main.rs index_block (tx.py determine_reference)
        let addrs: Vec<String> = t.outputs.iter().filter_map(|o| script_address_home(&o.script_pubkey)).collect();
        let reference = match addrs.len() {
            0 => None,
            1 => Some(addrs[0].clone()),
            _ => {
                let (mut r, mut change_removed) = (None, false);
                for a in &addrs {
                    if *a == sender && !change_removed {
                        change_removed = true;
                        continue;
                    }
                    r = Some(a.clone());
                }
                r
            }
        };
        out.push((kind, tag, sender, reference, t.txid.to_hex()));
    }
    out
}

fn save(k: &Kot) {
    let mut ix = k.ix.clone();
    // der Anschluss gehoert in die Datei: Kennung des Blocks, auf dem der Index steht
    ix.hash = k.ids.back().map(|x| hex::encode(x.1)).unwrap_or_default();
    ix.save(&path());
}

fn fresh() -> Kot {
    Kot { ix: Index { height: crate::home::home().tag_start - 1, ..Default::default() }, ..Default::default() }
}

/// Bloecke `from..=to` vom eigenen Knoten der Heimat
fn blocks(from: u64, to: u64) -> Result<Vec<arcade_chain::Block>, String> {
    let h = crate::home::home();
    let (Some(port), Some(p)) = (h.port, h.params) else { return Err("the home chain has no own node".into()) };
    let calls: Vec<(String, Value)> = (from..=to).map(|n| ("getblockhash".to_string(), json!([n]))).collect();
    let ids = crate::appnets::own_batch(port, &calls)?;
    let calls: Vec<(String, Value)> = ids.iter().map(|id| ("getblock".to_string(), json!([id, false]))).collect();
    let raws = crate::appnets::own_batch(port, &calls)?;
    let mut out = Vec::with_capacity(raws.len());
    for (id, r) in ids.iter().zip(raws) {
        let raw = r.as_str().and_then(|s| hex::decode(s).ok()).ok_or("getblock: no hex")?;
        let b = arcade_chain::Block::parse_with(&raw, &p.format).map_err(|e| format!("block {id}: {e}"))?;
        if Some(b.id.to_hex().as_str()) != id.as_str() {
            return Err(format!("block {id}: another block came"));
        }
        out.push(b);
    }
    Ok(out)
}

fn tip() -> Result<u64, String> {
    let port = crate::home::home().port.ok_or("the home chain has no own node")?;
    crate::appnets::own_batch(port, &[("getblockcount".into(), json!([]))])?.first().and_then(Value::as_u64).ok_or_else(|| "getblockcount".into())
}

/// Auf den letzten gemeinsamen Block zuruecknehmen. false: nichts Gemeinsames mehr (neu ab dem Anfang)
fn rewind(k: &mut Kot) -> Result<bool, String> {
    let port = crate::home::home().port.ok_or("no node")?;
    while let Some((h, id)) = k.ids.back().copied() {
        let now = crate::appnets::own_batch(port, &[("getblockhash".into(), json!([h]))])?;
        if now.first().and_then(Value::as_str) == Some(arcade_chain::Hash256(id).to_hex().as_str()) {
            // Zustand bei h: der fruehste Schnappschuss eines Blocks ueber h (sein Zustand ist der vor ihm)
            if let Some(pos) = k.snaps.iter().position(|(b, _)| *b > h) {
                k.ix = k.snaps[pos].1.clone();
                k.snaps.truncate(pos);
            }
            k.ix.height = h;
            log(&format!("Namen (Kotia): Umbau der Kette, zurueck auf Block {h}"));
            return Ok(true);
        }
        k.ids.pop_back();
    }
    Ok(false)
}

fn step(app: &App) -> Result<bool, String> {
    let tip = tip()?;
    let height = {
        let mut k = kot().lock().unwrap();
        k.tip = Some(tip);
        if tip < k.ix.height && !rewind(&mut k)? {
            *k = fresh();
        }
        k.ix.height
    };
    if tip <= height {
        return Ok(false);
    }
    let to = tip.min(height + BATCH as u64);
    let got = blocks(height + 1, to)?;
    let mut changed = false;
    let mut k = kot().lock().unwrap();
    if k.ix.height != height {
        return Ok(true);
    }
    for (i, b) in got.iter().enumerate() {
        let h = height + 1 + i as u64;
        if let Some((_, last)) = k.ids.back() {
            if b.header.prev.0 != *last {
                if !rewind(&mut k)? {
                    *k = fresh();
                }
                return Ok(true);
            }
        }
        let ops = tag_ops(b);
        if !ops.is_empty() {
            let before = k.ix.clone();
            k.snaps.push_back((h, before));
            for (kind, tag, sender, reference, txid) in ops {
                k.ix.apply(kind, &tag, &sender, reference.as_deref(), &txid, h);
                log(&format!("Kotia-Block {h}: @{tag} {} {sender}", if kind == KIND_CLAIM { "beansprucht von" } else { "uebergeben von" }));
            }
            changed = true;
        }
        k.ix.height = h;
        k.ids.push_back((h, b.id.0));
        while k.ids.len() > KEEP {
            k.ids.pop_front();
        }
        let floor = k.ids.front().map(|x| x.0).unwrap_or(0);
        while k.snaps.front().is_some_and(|(b, _)| *b < floor) {
            k.snaps.pop_front();
        }
    }
    if changed || k.ix.height == tip || k.ix.height % 2_000 < BATCH as u64 {
        save(&k);
    }
    let more = k.ix.height < tip;
    drop(k);
    if changed {
        app.write_about();
    }
    Ok(more)
}

/// Der Namens-Index der Heimat Kotia (nur wenn HOME=kot)
pub fn run(app: Arc<App>) {
    if !crate::home::is_kot() {
        return;
    }
    set_path(app.cfg.state.join("tags-kot.json"));
    {
        let mut k = kot().lock().unwrap();
        *k = fresh();
        let ix = Index::load(&path());
        // eine Datei von einem anderen Anfang (oder keine): neu ab tag_start
        if ix.height >= crate::home::home().tag_start {
            if let Ok(id) = hex::decode(&ix.hash).ok().and_then(|v| <[u8; 32]>::try_from(v).ok()).ok_or(()) {
                k.ids.push_back((ix.height, id));
            }
            k.ix = ix;
        }
    }
    loop {
        match step(&app) {
            Ok(true) => continue,
            Ok(false) => {
                kot().lock().unwrap().error.clear();
                std::thread::sleep(Duration::from_secs(15));
            }
            Err(e) => {
                let mut k = kot().lock().unwrap();
                if k.error != e {
                    log(&format!("Namen (Kotia): {e}"));
                }
                k.error = e;
                drop(k);
                std::thread::sleep(Duration::from_secs(30));
            }
        }
    }
}

// ------------------------------------------------------------------ Abfragen

/// Ist der Namens-Index der Heimat auf dem Stand der Kette?
pub fn ready(app: &App) -> bool {
    if crate::home::is_kot() {
        let k = kot().lock().unwrap();
        return k.tip.is_some_and(|t| k.ix.height >= t);
    }
    crate::chain_tip(app).map(|t| app.index.lock().unwrap().height + 1 >= t).unwrap_or(false)
}

/// Hoehe des Namens-Index der Heimat
pub fn height(app: &App) -> u64 {
    if crate::home::is_kot() {
        return kot().lock().unwrap().ix.height;
    }
    app.index.lock().unwrap().height
}

fn home_tag_of(app: &App, home_addr: &str) -> Option<String> {
    if crate::home::is_kot() {
        return kot().lock().unwrap().ix.by_addr.get(home_addr).cloned();
    }
    app.index.lock().unwrap().by_addr.get(home_addr).cloned()
}

fn home_holder(app: &App, tag: &str) -> Option<(String, String, u64)> {
    if crate::home::is_kot() {
        return kot().lock().unwrap().ix.tags.get(tag).cloned();
    }
    app.index.lock().unwrap().tags.get(tag).cloned()
}

/// Der @name des Schluessels hinter `addr` (Adresse irgendeiner bekannten Chain): Heimat, dann ARCADE
pub fn tag_of(app: &App, addr: &str) -> Option<String> {
    let h = crate::home::key_hash(addr)?;
    home_tag_of(app, &crate::home::address(&h)).or_else(|| crate::arcgit::tag_of_address(&crate::b58check(crate::arc::params().p2pkh_version, &h)))
}

/// Wo ein Name gehalten wird
#[derive(Clone, Debug, PartialEq)]
pub struct Holder {
    /// die Adresse des Schluessels in der Form der Heimat
    pub address: String,
    /// "home" (die Heimat-Chain) oder "arcade"
    pub chain: &'static str,
    pub txid: String,
    pub height: u64,
}

/// Wer den Namen haelt: Heimat, dann ARCADE
pub fn holder(app: &App, tag: &str) -> Option<Holder> {
    if let Some((a, tx, h)) = home_holder(app, tag) {
        return Some(Holder { address: crate::home::norm(&a), chain: "home", txid: tx, height: h });
    }
    let (a, h) = crate::arcgit::tag_holder(tag)?;
    Some(Holder { address: crate::home::norm(&a), chain: "arcade", txid: String::new(), height: h as u64 })
}

/// Haelt der Schluessel von `addr` den Namen (auf irgendeiner der Chains)?
pub fn holds(app: &App, tag: &str, addr: &str) -> bool {
    let Some(me) = crate::home::key_hash(addr) else { return false };
    home_holder(app, tag).is_some_and(|(a, _, _)| crate::home::key_hash(&a) == Some(me))
        || crate::arcgit::tag_holder(tag).is_some_and(|(a, _)| crate::home::key_hash(&a) == Some(me))
}

/// Alle bekannten Namen als Adresse (Heimat-Form) -> Name: Heimat gewinnt vor ARCADE
pub fn all_by_addr(app: &App) -> std::collections::HashMap<String, String> {
    let mut m: std::collections::HashMap<String, String> = crate::arcgit::all_tags().into_iter().map(|(t, a)| (crate::home::norm(&a), t)).collect();
    let home: Vec<(String, String)> = if crate::home::is_kot() {
        kot().lock().unwrap().ix.by_addr.iter().map(|(a, t)| (a.clone(), t.clone())).collect()
    } else {
        app.index.lock().unwrap().by_addr.iter().map(|(a, t)| (a.clone(), t.clone())).collect()
    };
    m.extend(home);
    m
}

/// Kann `addr` den Namen auf der Heimat claimen? (frei auf der Heimat UND, nach E1, auf ARCADE frei oder schon
/// derselbe Schluessel). Err: warum nicht (fuer die Seite)
pub fn claim_check(app: &App, tag: &str, addr: &str) -> Result<(), String> {
    if let Some((a, _, _)) = home_holder(app, tag) {
        let mine = crate::home::key_hash(&a) == crate::home::key_hash(addr);
        return Err(if mine { "already yours".into() } else { "taken".into() });
    }
    if let Some((a, _)) = crate::arcgit::tag_holder(tag) {
        if crate::home::key_hash(&a) != crate::home::key_hash(addr) {
            return Err("taken on the ARCADE chain by someone else".into());
        }
    }
    Ok(())
}

/// Stand fuer die Seiten (Admin-Status)
pub fn status(app: &App) -> Value {
    if crate::home::is_kot() {
        let k = kot().lock().unwrap();
        return json!({"chain": "kot", "height": k.ix.height, "tip": k.tip, "names": k.ix.tags.len(), "error": k.error});
    }
    let ix = app.index.lock().unwrap();
    json!({"chain": "test", "height": ix.height, "names": ix.tags.len()})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_claim_and_a_handover_are_read_from_a_block_with_home_addresses() {
        // Pepecoin Testnet als Heimat (ohne Einstellung): Absender aus dem scriptSig des ersten Inputs
        let sk = k256::SecretKey::from_slice(&[5u8; 32]).unwrap();
        let pk = k256::elliptic_curve::sec1::ToEncodedPoint::to_encoded_point(&sk.public_key(), true).as_bytes().to_vec();
        let mut sig = vec![71u8];
        sig.extend(vec![0x30; 71]);
        sig.push(33);
        sig.extend_from_slice(&pk);
        let claim = hex::decode(crate::op_return_script(&crate::tag_data("bob", KIND_CLAIM))).unwrap();
        let tx = |outs: Vec<(u64, Vec<u8>)>, n: u8| arcade_chain::Tx {
            version: 1,
            time: None,
            inputs: vec![arcade_chain::tx::TxIn { prevout: arcade_chain::tx::OutPoint { txid: arcade_chain::Hash256([n; 32]), vout: 0 }, script_sig: sig.clone(), sequence: u32::MAX, witness: vec![] }],
            outputs: outs.into_iter().map(|(value, script_pubkey)| arcade_chain::tx::TxOut { value, script_pubkey }).collect(),
            lock_time: 0,
            txid: arcade_chain::Hash256([n; 32]),
            raw: vec![],
            hogex: false,
        };
        let coinbase = tx(vec![], 0);
        let header = arcade_chain::header::Header { version: 1, prev: arcade_chain::Hash256([0; 32]), merkle_root: arcade_chain::Hash256([0; 32]), time: 0, bits: 0, nonce: 0 };
        let b = arcade_chain::Block { header, txs: vec![coinbase, tx(vec![(0, claim)], 1)], id: arcade_chain::Hash256([1; 32]), auxpow: None, sig: None, extra: vec![] };
        let ops = tag_ops(&b);
        let me = crate::b58check(crate::home::TEST.pkh, &crate::hash160(&pk));
        assert_eq!(ops.len(), 1);
        assert_eq!((ops[0].0, ops[0].1.as_str(), ops[0].2.as_str()), (KIND_CLAIM, "bob", me.as_str()));
        let mut ix = Index::default();
        ix.apply(ops[0].0, &ops[0].1, &ops[0].2, ops[0].3.as_deref(), &ops[0].4, 7);
        assert_eq!(ix.by_addr.get(&me).map(String::as_str), Some("bob"));
    }
}
