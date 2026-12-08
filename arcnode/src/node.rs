//! Die Kette selbst (Plan Schritte 2, 4, 6): arcade_arc::chain::Chain mit dem Register der Kette (Registry), voll
//! geprueft wie bei arcade-v1 (crates/arcaded/src/arcsvc.rs take/new_tip/take_tx):
//! Kopf (Verkettung, Hoehe, Regel-Version, Zeit, Schwierigkeit, Unterschrift des Schreibers, Los/VRF, Gewicht aus dem
//! Register, Zeitbeweis/VDF ueber dem Pruefpunkt) und Inhalt (Block::check, Reihenfolge, Coins: Eingaenge unverbraucht,
//! Betraege, Unterschriften, Speicher-Teil, Blobs). Umbau bis 100 Bloecke tief; die Kette haelt alle Zweige.
//!
//! Grenze in Stufe 1: Betrugsbeweise ueber Quell-Ketten (BadHeader, BadOrd, BadCoins, TxChallenge) brauchen deren
//! Koepfe. Dieser Knoten folgt keiner Quell-Kette (keine Sources), ein Zweig mit einem solchen Beweis WARTET dann
//! (BlockError::Waiting) und wird klar gemeldet (status.waiting, Log), statt falsch angenommen.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Instant;

use arcade_arc::block::{Block, BlockError};
use arcade_arc::chain::{Accepted, Chain, ChainError, Storage};
use arcade_arc::time::TimeProofs;
use arcade_arc::coins::{self, TxError};
use arcade_arc::pool::{Pool, PoolError};
use arcade_arc::registry::Registry;
use arcade_chain::{Hash256, Tx};

use crate::index::Index;
use crate::settings::{def, Clock, Trust};
use crate::store::Store;

pub type ArcChain = Chain<Clock, Registry>;

/// Bytes des Mempools hoechstens (wie v1 POOL_BYTES)
const POOL_BYTES: usize = 64 << 20;
/// So viele abgelehnte Transaktionen merkt er sich bis zum naechsten Block
const REFUSED_TXS: usize = 20_000;

pub struct State {
    pub chain: ArcChain,
    pub pool: Pool,
    /// Transaktionen, die nicht genommen wurden, bis zum naechsten Block
    pub refused: HashSet<Hash256>,
    pub index: Index,
    pub store: Store,
    /// Warum ein besserer Zweig wartet (Betrugsbeweis ueber eine Quell-Kette), wenn einer wartet
    pub waiting: Option<String>,
    /// Wann der Kopf zuletzt wechselte
    pub since: Instant,
}

static ST: OnceLock<Mutex<State>> = OnceLock::new();

pub fn st() -> MutexGuard<'static, State> {
    ST.get().expect("arcnode: the chain isn't started").lock().unwrap_or_else(|e| e.into_inner())
}

pub fn started() -> bool {
    ST.get().is_some()
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Die Kette aus dem Speicher in `dir` aufbauen: jeder gespeicherte Block erneut gegen die Regeln (Zeitbeweise nur
/// nach Form, sie wurden beim Eintreffen geprueft), dann der Index.
pub fn start(dir: &Path) -> Result<(), String> {
    let d = def();
    let (store, blocks) = Store::open(dir, &d.zero)?;
    crate::blobs::init(dir.join("blobs"));
    let mut chain = Chain::new(d.net, &d.genesis, Clock, crate::settings::registry()?, &d.checkpoints);
    let t0 = Instant::now();
    let held = blocks.len();
    let refused = {
        let _trust = Trust::hold();
        // mit den Bytes ihrer Blobs, soweit sie hier sind (die Kette nimmt alte Bloecke auch ohne)
        let blocks: Vec<Block> = blocks.iter().map(crate::blobs::attach).collect();
        arcade_arc::log::replay(&mut chain, blocks)
    };
    let mut index = Index::open(&dir.join("index"))?;
    let t1 = Instant::now();
    let (back, added) = catch_up(&chain, &mut index)?;
    eprintln!("arcnode: index on disk: {back} blocks taken back, {added} added in {:.1} s, {} transactions", t1.elapsed().as_secs_f64(), index.txs());
    eprintln!("arcnode: {held} stored blocks read back in {:.1} s ({refused} no longer taken), tip {} {}", t0.elapsed().as_secs_f64(), chain.tip().height, chain.tip().id.to_hex());
    let st = State { chain, pool: Pool::new(POOL_BYTES), refused: HashSet::new(), index, store, waiting: None, since: Instant::now() };
    ST.set(Mutex::new(st)).map_err(|_| "already started".to_string())
}

/// Den Index an den besten Zweig der Kette angleichen: steht er auf einem Block, den der Zweig nicht (mehr) hat
/// (Umbau, abgeschnittener Schreibvorgang), zuruecknehmen, bis er passt; dann die fehlenden Bloecke dazu.
/// (zurueckgenommen, dazugekommen)
pub fn catch_up<T: TimeProofs, S: Storage>(chain: &Chain<T, S>, index: &mut Index) -> Result<(u64, u64), String> {
    let mut back = 0u64;
    while let Some((h, id)) = index.tip() {
        if chain.id_at(h) == Some(id) {
            break;
        }
        index.undo(id)?;
        back += 1;
    }
    let from = index.tip().map(|x| x.0 + 1).unwrap_or(1);
    for h in from..=chain.tip().height {
        if let Some(id) = chain.id_at(h) {
            join_block(chain, index, &id)?;
        }
    }
    Ok((back, (chain.tip().height + 1).saturating_sub(from)))
}

/// Block `id` des besten Zweigs in den Index (die Skripte seiner Eingaenge aus den Bloecken davor)
fn join_block<T: TimeProofs, S: Storage>(chain: &Chain<T, S>, index: &mut Index, id: &Hash256) -> Result<(), String> {
    let Some(b) = chain.block(id) else { return Ok(()) };
    let mut prev: HashMap<(Hash256, u32), Vec<u8>> = HashMap::new();
    for t in b.txs.iter().filter(|t| !t.is_coinbase()) {
        for i in &t.inputs {
            if let Some(s) = script_of(chain, index, &i.prevout.txid, i.prevout.vout) {
                prev.insert((i.prevout.txid, i.prevout.vout), s);
            }
        }
    }
    index.join(*id, b.header.height, b.header.prev, &b.txs, &|t, v| prev.get(&(*t, v)).cloned())
}

/// Das Skript einer Ausgabe einer Transaktion des besten Zweigs
fn script_of<T: TimeProofs, S: Storage>(chain: &Chain<T, S>, index: &Index, txid: &Hash256, vout: u32) -> Option<Vec<u8>> {
    let (_, block) = index.tx(txid)?;
    let b = chain.block(&block)?;
    b.txs.iter().find(|t| t.txid == *txid)?.outputs.get(vout as usize).map(|o| o.script_pubkey.clone())
}

/// Ob ein abgelehnter Block die Regeln brach (Schuld des Absenders), nicht nur zu frueh, zu alt oder ohne Vorgaenger kam
pub fn broke_rules(e: &ChainError) -> bool {
    !matches!(e, ChainError::Orphan | ChainError::AheadOfClock | ChainError::TooDeep | ChainError::KnownInvalid | ChainError::Block(BlockError::Waiting(_)))
}

/// Einen Block nehmen (von einer Arcade): pruefen, speichern, Blobs ablegen, Kopf nachfuehren
pub fn take(block: Block) -> Result<Accepted, ChainError> {
    let d = def();
    let block = block.with_blob_ids(&d.net);
    let id = block.id();
    let mut st = st();
    // Unter dem hoechsten Pruefpunkt: Zeitbeweise nach Form (die Kette verlangt dort genau die Bloecke der Version)
    let _trust = (block.header.height <= d.top_checkpoint).then(Trust::hold);
    let got = match st.chain.accept(block.clone(), now()) {
        Err(ChainError::Block(BlockError::Waiting(why))) => {
            note_waiting(&mut st, why);
            return Err(ChainError::Block(BlockError::Waiting(why)));
        }
        r => r?,
    };
    for proof in st.chain.take_evidence() {
        // Stufe 1 schreibt keine Bloecke: nur melden
        eprintln!("arcnode: writer {} signed two blocks on one parent", hex::encode(&proof.a.writer[..8]));
    }
    if got == Accepted::Known {
        return Ok(got);
    }
    crate::blobs::keep_block(&block);
    let kept = st.chain.block(&id).cloned().expect("just taken");
    if let Err(e) = st.store.append(&kept) {
        eprintln!("arcnode: {e}");
    }
    if let Accepted::Tip { undone, joined } = &got {
        new_tip(&mut st, undone, joined);
    }
    Ok(got)
}

fn note_waiting(st: &mut State, why: &str) {
    if st.waiting.as_deref() != Some(why) {
        eprintln!("arcnode: a better branch WAITS: {why} (fraud proof about a source chain this node doesn't follow; stage 1)");
        st.waiting = Some(why.to_string());
    }
}

/// Der Kopf wechselte: Index, Mempool und wartende Blobs folgen
fn new_tip(st: &mut State, undone: &[Hash256], joined: &[Hash256]) {
    st.since = Instant::now();
    st.waiting = None;
    let net = def().net;
    // von oben nach unten (so nennt die Kette sie); der Index braucht dafuer nur seine eigenen Eintraege
    for id in undone {
        if let Err(x) = st.index.undo(*id) {
            eprintln!("arcnode: {x}");
        }
    }
    for id in joined {
        if let Err(x) = join_block(&st.chain, &mut st.index, id) {
            eprintln!("arcnode: {x}");
        }
    }
    let back: Vec<Tx> = undone.iter().rev().filter_map(|id| st.chain.block(id)).flat_map(|b| b.txs.iter().skip(1).cloned()).collect();
    let (pool, chain) = (&mut st.pool, &st.chain);
    pool.retip_with(chain.coins(), chain.tip().height + 1, back, &net, &|id| chain.blob_state(id).cloned());
    let (pool, chain) = (&mut st.pool, &st.chain);
    let gone = pool.drop_bad_upgrades(&net, chain.tip().height + 1, &|id| chain.blob_state(id).cloned());
    if gone > 0 {
        eprintln!("arcnode: {gone} waiting transactions dropped: a blob upgrade they carry no longer holds");
    }
    st.refused.clear();
    let named: HashSet<arcade_arc::merkle::Hash> = st.pool.iter().flat_map(|w| w.blobs.iter().map(|b| b.0)).collect();
    crate::blobs::forget_except(&named);
}

/// Einen wartenden besseren Zweig erneut versuchen
pub fn retry_waiting() {
    let mut st = st();
    if !st.chain.is_waiting() {
        return;
    }
    match st.chain.retry() {
        Ok(Some(Accepted::Tip { undone, joined })) => {
            eprintln!("arcnode: a branch that waited is the tip now");
            new_tip(&mut st, &undone, &joined);
        }
        Ok(_) => {}
        Err(ChainError::Block(BlockError::Waiting(why))) => note_waiting(&mut st, why),
        Err(e) => eprintln!("arcnode: a branch that waited: {e}"),
    }
}

/// Eine Transaktion (von einer Arcade oder ueber die RPC): in den Mempool, wenn sie dort warten darf. Ihre Gebuehr.
pub fn take_tx(raw: &[u8]) -> Result<(Hash256, u64), PoolError> {
    if raw.len() > coins::MAX_ONE_TX_BYTES {
        return Err(PoolError::Tx(TxError::TooBig));
    }
    let tx = Tx::parse_with(raw, &arcade_arc::block::TX_FORMAT).map_err(|_| PoolError::Tx(TxError::Format))?;
    let id = tx.txid;
    let net = def().net;
    let mut g = st();
    let st = &mut *g;
    if st.refused.contains(&id) {
        return Err(PoolError::Refused);
    }
    // die Blobs ihrer Eintraege, die die Kette nicht hat, muessen hier sein (mitgekommen oder vorher als "bl")
    if let Some(r) = arcade_arc::blob::records(&tx).into_iter().find(|r| {
        let b = r.id(&net);
        !st.chain.holds_blob(&b) && !crate::blobs::here(&b)
    }) {
        eprintln!("arcnode: transaction {} refused: the bytes of blob {} aren't here", id.to_hex(), hex::encode(r.id(&net)));
        return Err(PoolError::BlobMissing);
    }
    let chain = &st.chain;
    match st.pool.add_with(tx, chain.coins(), chain.tip().height + 1, &net, &|b| chain.blob_state(b).cloned()) {
        Ok(fee) => Ok((id, fee)),
        Err(e) => {
            // ein fehlender Coin kann noch kommen; alles andere bleibt bis zum naechsten Block abgelehnt
            if !matches!(e, PoolError::Known | PoolError::Tx(TxError::MissingCoin)) && st.refused.len() < REFUSED_TXS {
                st.refused.insert(id);
            }
            Err(e)
        }
    }
}
