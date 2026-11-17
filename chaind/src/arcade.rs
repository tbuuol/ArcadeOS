//! The arcade's index (Pepecoin testnet, CHAIND_INDEX=1): @names, messages (arcm), inscriptions, app cards,
//! transfers, swaps and bundles, by the rules of arcrules (one copy, also used by arcadeos-admin to build
//! transactions). It follows the chain's pass: the data transactions with the coins their inputs spent (index.rs,
//! written with the coins) and their raw bytes from the raw blocks; nothing else is read and nothing stored twice.
//! Its state is three small snapshots in <dir>/arcade/ (replayed from the data entries after a crash), served to
//! arcadeos-admin through RPC (arcadeinfo, arcadestate, getinscriptioncontent).

use crate::node::Shared;
use arcrules::apps::Idx;
use arcrules::msgs::Msgs;
use arcrules::names::Index;
use arcrules::tx::{parse_tx, Tx};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct Arcade {
    pub apps: Idx,
    pub msgs: Msgs,
    pub names: Index,
    /// changes of each (apps, msgs, names): arcadeos-admin fetches a state only when its version moved
    pub versions: [u64; 3],
    dir: PathBuf,
}

const ACTIVATION: u32 = arcrules::ACTIVATION as u32;
const BATCH: u32 = 500;

impl Arcade {
    fn height(&self) -> u32 {
        self.apps.height.min(self.msgs.height).min(self.names.height as u32)
    }

    fn save(&self) {
        let _ = std::fs::create_dir_all(&self.dir);
        self.apps.save(&self.dir.join("apps.json"));
        self.msgs.save(&self.dir.join("msgs.json"));
        self.names.save(&self.dir.join("names.json"));
    }

    fn load(dir: PathBuf) -> Arcade {
        let (mut apps, version) = Idx::load(&dir.join("apps.json"));
        if version != arcrules::apps::VERSION || !apps.insc.values().all(|i| i.piece_h.len() == i.pieces.len()) {
            apps = Idx { height: ACTIVATION - 1, ..Default::default() };
        }
        let msgs = Msgs::load(&dir.join("msgs.json"));
        let names = Index::load(&dir.join("names.json"));
        Arcade { apps, msgs, names, versions: [1, 1, 1], dir }
    }

    /// All three back to block `to` (a reorg, or a snapshot ahead of the coins)
    fn rewind(&mut self, sh: &Shared, to: u32) {
        let to = to.max(ACTIVATION - 1);
        let hash = sh.store.id_at(to).map(|h| h.0).unwrap_or([0; 32]);
        if self.apps.height > to {
            let _ = self.apps.rewind(to, hash);
            self.versions[0] += 1;
        }
        if self.msgs.height > to {
            let _ = self.msgs.rewind(to + 1, hash);
            self.versions[1] += 1;
        }
        if self.names.height > to as u64 {
            // the name index is small: from the start (as arcadeos-admin always did)
            self.names = Index { height: ACTIVATION as u64 - 1, ..Default::default() };
            self.versions[2] += 1;
        }
    }
}

/// One block for the readers: height, hash, parent, its data transactions (position, raw, inputs' (address, value))
struct DBlock {
    h: u32,
    hash: [u8; 32],
    prev: [u8; 32],
    txs: Vec<(u32, Vec<u8>, Vec<(Option<String>, u64)>)>,
}

fn read_blocks(sh: &Shared, from: u32, to: u32) -> Result<Vec<DBlock>, String> {
    let st = sh.store;
    let r = st.env.read_txn().map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for h in from..=to {
        let (id, hd) = st.header(h).ok_or(format!("no header {h}"))?;
        let mut recs = Vec::new();
        for item in st.data.prefix_iter(&r, &h.to_be_bytes()).map_err(|e| e.to_string())? {
            let (k, v) = item.map_err(|e| e.to_string())?;
            let pos = u16::from_be_bytes(k[4..6].try_into().unwrap());
            let ins = crate::index::decode_inputs(v).ok_or(format!("data record {h}/{pos}"))?;
            recs.push((pos, ins));
        }
        let mut txs = Vec::new();
        if !recs.is_empty() {
            let b = arcade_chain::Block::parse_with(&st.block(h).ok_or(format!("no block {h}"))?, &sh.params.format).map_err(|e| e.to_string())?;
            for (pos, ins) in recs {
                let t = b.txs.get(pos as usize).ok_or(format!("no tx {h}/{pos}"))?;
                txs.push((pos as u32, t.raw.clone(), ins.into_iter().map(|(v, s)| (arcrules::script_address(&s), v)).collect()));
            }
        }
        out.push(DBlock { h, hash: id.0, prev: hd.prev.0, txs });
    }
    Ok(out)
}

/// Read blocks into the three readers (each skips what it has); true: something changed
fn feed(a: &mut Arcade, sh: &Shared, blocks: &[DBlock], marker: &[u8]) -> Result<bool, String> {
    let mut changed = false;
    for b in blocks {
        let parsed: Vec<(u32, Tx, &Vec<(Option<String>, u64)>)> =
            b.txs.iter().map(|(pos, raw, ins)| Ok((*pos, parse_tx(raw)?, ins))).collect::<Result<_, String>>()?;
        // a reorg under the readers: back 20 blocks, read again
        let behind = |hash: &[u8; 32]| *hash != [0; 32] && *hash != b.prev;
        if (a.apps.height + 1 == b.h && behind(&a.apps.hash)) || (a.msgs.height + 1 == b.h && behind(&a.msgs.hash)) {
            sh.log(&format!("arcade: reorg at block {}, reading the last blocks again", b.h));
            a.rewind(sh, b.h.saturating_sub(20));
            return Ok(true);
        }
        if a.apps.height + 1 == b.h {
            for (pos, tx, ins) in &parsed {
                let mut look = |t: &[u8; 32], n: u32| tx.ins.iter().position(|i| i.prev == (*t, n)).and_then(|i| ins.get(i).cloned());
                a.apps.apply(tx, marker, b.h, *pos, &mut look);
            }
            if !parsed.is_empty() {
                a.versions[0] += 1;
                changed = true;
            }
            a.apps.height = b.h;
            a.apps.hash = b.hash;
        }
        if a.msgs.height + 1 == b.h {
            for (_, tx, _) in &parsed {
                if let Some((from, p)) = arcrules::msgs::extract(tx, marker) {
                    a.msgs.add(b.h, arcrules::tx::shown(&tx.txid), from, p);
                    a.versions[1] += 1;
                    changed = true;
                }
            }
            a.msgs.height = b.h;
            a.msgs.hash = b.hash;
        }
        if a.names.height + 1 == b.h as u64 {
            let hash_shown = arcrules::tx::shown(&b.hash);
            if a.names.height >= arcrules::ACTIVATION && !a.names.hash.is_empty() && arcrules::tx::shown(&b.prev) != a.names.hash {
                a.rewind(sh, b.h.saturating_sub(20));
                return Ok(true);
            }
            for (_, tx, ins) in &parsed {
                let Some((kind, tag)) = tx.outs.iter().find_map(|(_, s)| arcrules::op_return_data(s).filter(|d| d.starts_with(arcrules::MARKER))).and_then(|d| arcrules::parse_tag_data(&d)) else { continue };
                // the sender (Class C): the owner of the FIRST input (tx.py determine_sender)
                let Some(sender) = ins.first().and_then(|i| i.0.clone()) else { continue };
                let addrs: Vec<String> = tx.outs.iter().filter_map(|(_, s)| arcrules::script_address(s)).collect();
                let reference = arcrules::names::reference_of(&addrs, &sender);
                a.names.apply(kind, &tag, &sender, reference.as_deref(), &arcrules::tx::shown(&tx.txid), b.h as u64);
                sh.log(&format!("arcade: block {}: @{tag} {} {sender}", b.h, if kind == arcrules::KIND_CLAIM { "claimed by" } else { "handed on by" }));
                a.versions[2] += 1;
                changed = true;
            }
            a.names.height = b.h as u64;
            a.names.hash = hash_shown;
        }
    }
    Ok(changed)
}

/// Start the arcade's readers for this chain (CHAIND_INDEX): load the snapshots, then follow what the pass wrote.
pub fn start(sh: Arc<Shared>, dir: PathBuf) {
    let a = Arcade::load(dir.join("arcade"));
    sh.log(&format!("arcade: from block {} (inscriptions {}, names {}, messages {})", a.height(), a.apps.inscriptions, a.names.tags.len(), a.msgs.items.len()));
    *sh.arcade.lock().unwrap() = Some(a);
    std::thread::spawn(move || {
        let marker = arcrules::msgs::marker();
        let mut saved = std::time::Instant::now();
        let mut dirty = false;
        while !sh.stop.load(Ordering::Relaxed) {
            let written = sh.flushed.load(Ordering::SeqCst);
            let step = (|| -> Result<bool, String> {
                let mut g = sh.arcade.lock().unwrap();
                let a = g.as_mut().unwrap();
                if a.height() > written && written >= ACTIVATION {
                    a.rewind(&sh, written);
                }
                let from = a.height() + 1;
                if from > written {
                    return Ok(false);
                }
                let to = written.min(from + BATCH - 1);
                drop(g);
                let blocks = read_blocks(&sh, from, to)?;
                let mut g = sh.arcade.lock().unwrap();
                let a = g.as_mut().unwrap();
                if feed(a, &sh, &blocks, &marker)? {
                    dirty = true;
                }
                Ok(to < written)
            })();
            match step {
                Ok(more) => {
                    let at_tip = !more;
                    if dirty && (at_tip || saved.elapsed() > Duration::from_secs(60)) {
                        if let Some(a) = sh.arcade.lock().unwrap().as_ref() {
                            a.save();
                        }
                        saved = std::time::Instant::now();
                        dirty = false;
                    }
                    if more {
                        continue;
                    }
                }
                Err(e) => sh.log(&format!("arcade: {e}")),
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        if let Some(a) = sh.arcade.lock().unwrap().as_ref() {
            a.save();
        }
    });
}

/// For getstageinfo / arcadeinfo
pub fn info(sh: &Shared) -> Value {
    match sh.arcade.lock().unwrap().as_ref() {
        Some(a) => json!({"height": a.height(), "apps": a.apps.height, "msgs": a.msgs.height, "names": a.names.height,
            "versions": a.versions, "inscriptions": a.apps.inscriptions, "cards": a.apps.cards.len(), "tags": a.names.tags.len(), "items": a.msgs.items.len()}),
        None => Value::Null,
    }
}

/// arcadestate <apps|msgs|names> [version]: the state, unless the asker has this version already
pub fn state(sh: &Shared, kind: &str, have: Option<u64>) -> Result<Value, String> {
    let g = sh.arcade.lock().unwrap();
    let a = g.as_ref().ok_or("no arcade index (CHAIND_INDEX)")?;
    let (i, v) = match kind {
        "apps" => (0, None),
        "msgs" => (1, None),
        "names" => (2, None),
        _ => return Err(format!("unknown state {kind}")),
    };
    let _: Option<()> = v;
    if have == Some(a.versions[i]) {
        return Ok(json!({"version": a.versions[i]}));
    }
    let s = match i {
        0 => a.apps.to_value(),
        1 => a.msgs.to_value(),
        _ => a.names.to_value(),
    };
    Ok(json!({"version": a.versions[i], "state": s}))
}

/// The content of an inscription, from the raw blocks of its pieces
pub fn content(sh: &Shared, txid: &str) -> Result<(String, Vec<u8>), (u16, String)> {
    let ins = {
        let g = sh.arcade.lock().unwrap();
        let a = g.as_ref().ok_or((503, "no arcade index".to_string()))?;
        a.apps.insc.get(txid).cloned().ok_or((404, "no such inscription".to_string()))?
    };
    let mut raws = Vec::new();
    for (t, h) in ins.pieces.iter().zip(&ins.piece_h) {
        let id = arcade_chain::Hash256::from_hex(t).map_err(|_| (502, "piece id".to_string()))?;
        let raw = sh.store.block(*h).ok_or((503, format!("block {h} not on disk")))?;
        let b = arcade_chain::Block::parse_with(&raw, &sh.params.format).map_err(|e| (502, e.to_string()))?;
        let tx = b.txs.into_iter().find(|x| x.txid == id).ok_or((502, format!("piece {t} not in block {h}")))?;
        raws.push(tx.raw);
    }
    let body = arcrules::apps::assemble(&ins, &raws, &arcrules::msgs::marker())?;
    Ok((ins.ctype, body))
}
