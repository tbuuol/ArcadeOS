//! Etappe 3a, Schritt 1: Szenarien mit gebauten Bloecken durch den echten Index (chaind-ltc) mit dem Omni-Zusatz,
//! auf Omni-Core-Regtest-Parametern. Erwartete Werte aus den Omni-Core-Tests (Spezifikation
//! /state/log/omni-state-3a-spec.md §9: S1 omni_feecache, S3 omni_stov1, S4 omni_reorg, S5 omni_freedexspec,
//! S6 omni_freeze, S7/S8 Unit-Tests) und aus dem Code (S9-S13).

use crate::base58;
use crate::params::OMNI_BTCREGTEST;
use crate::state::{OmniSink, OMNI, TOMNI};
use arcade_chain::params::ChainParams;
use arcade_chain::{Block, Hash256, Tx};
use chaind_core::mempool::{Coin, Mempool};
use chaind_core::module::Progress;
use chaind_core::ram::Pool;
use chaind_core::sink::{BlockSink, BlockSource};
use chaind_core::store::ChainStore;
use chaind_core::ChainView;
use chaind_ltc::Index;
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};

const NET: &crate::params::OmniNet = &OMNI_BTCREGTEST;
const COIN: u64 = 100_000_000;
/// 2025-12-01 00:00 UTC
const T0: u32 = 1_764_547_200;

type H = [u8; 20];

fn p2pkh(h: H) -> Vec<u8> {
    let mut s = vec![0x76, 0xa9, 20];
    s.extend(h);
    s.extend([0x88, 0xac]);
    s
}

fn p2wpkh(h: H) -> Vec<u8> {
    let mut s = vec![0x00, 20];
    s.extend(h);
    s
}

fn addr(h: H) -> String {
    base58::encode_check(NET.p2pkh, &h)
}

fn hash_of(a: &str) -> H {
    base58::decode_check(a).unwrap()[1..21].try_into().unwrap()
}

fn opreturn_omni(payload: &[u8]) -> Vec<u8> {
    let mut d = b"omni".to_vec();
    d.extend(payload);
    let mut s = vec![0x6a];
    if d.len() < 76 {
        s.push(d.len() as u8);
    } else {
        s.extend([0x4c, d.len() as u8]);
    }
    s.extend(d);
    s
}

/// Eine Transaktion, echt serialisiert und gelesen; `tag` macht Coinbases verschieden
fn raw_tx(inputs: &[(Hash256, u32)], outputs: &[(u64, Vec<u8>)], tag: u32) -> Tx {
    let mut v = 1i32.to_le_bytes().to_vec();
    v.push(inputs.len() as u8);
    for (txid, vout) in inputs {
        v.extend(txid.0);
        v.extend(vout.to_le_bytes());
        v.push(4);
        v.extend(tag.to_le_bytes());
        v.extend(0xffff_ffffu32.to_le_bytes());
    }
    v.push(outputs.len() as u8);
    for (val, s) in outputs {
        v.extend(val.to_le_bytes());
        v.push(s.len() as u8);
        v.extend(s);
    }
    v.extend(0u32.to_le_bytes());
    Tx::parse(&v).unwrap()
}

// ------------------------------------------------------------------ Nutzlasten

fn p_send(prop: u32, amount: u64) -> Vec<u8> {
    p_send_v(0, prop, amount)
}

fn p_send_v(version: u16, prop: u32, amount: u64) -> Vec<u8> {
    let mut p = version.to_be_bytes().to_vec();
    p.extend(0u16.to_be_bytes());
    p.extend(prop.to_be_bytes());
    p.extend(amount.to_be_bytes());
    p
}

fn p_send_all(version: u16, eco: u8) -> Vec<u8> {
    let mut p = version.to_be_bytes().to_vec();
    p.extend(4u16.to_be_bytes());
    p.push(eco);
    p
}

fn p_fixed(version: u16, eco: u8, prop_type: u16, name: &str, amount: u64) -> Vec<u8> {
    let mut p = version.to_be_bytes().to_vec();
    p.extend(50u16.to_be_bytes());
    p.push(eco);
    p.extend(prop_type.to_be_bytes());
    p.extend(0u32.to_be_bytes());
    for s in ["Test", "Sub", name, "http://x", "data"] {
        p.extend(s.as_bytes());
        p.push(0);
    }
    p.extend(amount.to_be_bytes());
    p
}

// ------------------------------------------------------------------ Die Testkette

/// Die Parameter von Bitcoin-Regtest ohne Muenz- und Block-Regeln: die gebauten Bloecke zahlen frische Coinbases sofort
/// aus und haben keine echten Versionen; die Regeln prueft der E2E mit echten Bloecken (examples/regtest.rs)
fn test_params() -> &'static ChainParams {
    static P: OnceLock<ChainParams> = OnceLock::new();
    P.get_or_init(|| ChainParams { value_rules: None, block_rules: None, ..arcade_chain::params::BITCOIN_REGTEST.clone() })
}

/// Dasselbe fuer Litecoin-Regtest (die Szenarien des OmniLite-Regelsatzes)
fn ltc_test_params() -> &'static ChainParams {
    static P: OnceLock<ChainParams> = OnceLock::new();
    P.get_or_init(|| ChainParams { value_rules: None, block_rules: None, ..arcade_chain::params::LITECOIN_REGTEST.clone() })
}

/// Die Bloecke im Store, fuer einen Trockenlauf des Neu-Einlesens (try_mine)
struct StoreBlocks<'a>(&'a ChainStore, u32, &'static ChainParams);

impl BlockSource for StoreBlocks<'_> {
    fn block(&self, height: u32) -> Option<Block> {
        if height > self.1 {
            return None;
        }
        Block::parse_with(&self.0.block(height)?, &self.2.format).ok()
    }
}

/// Eine Kette fuer die Szenarien: die Bloecke gehen in einen ChainStore, und der echte Index-Durchlauf des Ketten-Moduls
/// (chaind_ltc::run, mit UTXO und der Omni-Liste) traegt sie ein, dahinter der eigene Omni-Index (crate::run,
/// eigene Datenbank, Reorg mit eigenem Rueckweg, Weg 2 aus der Liste), wie live
struct Chain {
    i: Arc<Index>,
    omni: Arc<OmniSink>,
    dir: std::path::PathBuf,
    store: Arc<ChainStore>,
    progress: Arc<Progress>,
    run: Vec<std::thread::JoinHandle<()>>,
    params: &'static ChainParams,
    height: u32,
    time: u32,
    /// eine ausgebbare Muenze je Adresse (Hash), mit ihrem Skript
    utxo: HashMap<H, (Hash256, u32, u64)>,
}

impl Chain {
    fn new(tag: &str, dev_omni: bool) -> Chain {
        let s = OmniSink::new(NET);
        Chain::start(tag, if dev_omni { s } else { s.without_dev_omni() })
    }

    fn start(tag: &str, sink: OmniSink) -> Chain {
        Chain::start_on(tag, sink, test_params())
    }

    /// Auf einer anderen Kette (Litecoin-Regtest fuer OmniLite)
    fn start_on(tag: &str, sink: OmniSink, params: &'static ChainParams) -> Chain {
        let dir = std::env::temp_dir().join(format!("chaind-omni-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let omni = Arc::new(sink);
        let list = Arc::new(crate::list::OmniList::new(omni.net));
        let i = Arc::new(Index::open_with(&dir, vec![list.clone() as Arc<dyn BlockSink>]).unwrap());
        let store = Arc::new(ChainStore::open(&dir.join("blocks")).unwrap());
        let progress = Arc::new(Progress::default());
        progress.live.store(true, Ordering::SeqCst);
        // keine Skripte (die Eingaenge sind nicht signiert), kein Mempool
        progress.live_at.store(u32::MAX, Ordering::SeqCst);
        let pool = Arc::new(Pool::new(1 << 30));
        let mempool = Arc::new(Mutex::new(Mempool::new(tag, pool.clone(), 1000)));
        let view = ChainView { chain: tag.into(), params, dir: dir.clone(), store: store.clone(), progress: progress.clone(), mem: pool, mempool, blocks_out: Default::default() };
        crate::run::open(&view, &omni).unwrap();
        let (v, o, idx) = (view.clone(), omni.clone(), i.clone() as Arc<dyn chaind_core::sink::IndexReader>);
        let mut run = vec![std::thread::spawn(move || crate::run::run(v, o, list, idx))];
        let idx = i.clone();
        run.push(std::thread::spawn(move || chaind_ltc::run(view, idx)));
        Chain { i, omni, dir, store, progress, run, params, height: 0, time: T0, utxo: HashMap::new() }
    }

    /// Bis zur Hoehe `h` leere Bloecke
    fn mine_to(&mut self, h: u32) {
        while self.height < h {
            self.mine(vec![]);
        }
    }

    /// Ein Block mit Coinbase + diesen Transaktionen
    fn mine(&mut self, txs: Vec<Tx>) -> u32 {
        self.mine_cb(txs, None)
    }

    fn mine_cb(&mut self, txs: Vec<Tx>, pay: Option<(H, u64)>) -> u32 {
        let h = self.height + 1;
        let (to, v) = pay.unwrap_or(([0xcb; 20], 50 * COIN));
        let cb = raw_tx(&[(Hash256::ZERO, 0xffff_ffff)], &[(v, p2pkh(to))], h);
        if pay.is_some() {
            self.utxo.insert(to, (cb.txid, 0, v));
        }
        let mut all = vec![cb];
        all.extend(txs);
        self.try_block(all).unwrap()
    }

    /// Ein Block, der scheitern darf (Omni Core haelt an): der Fehler des Index
    fn try_mine(&mut self, txs: Vec<Tx>) -> Result<u32, String> {
        let h = self.height + 1;
        let mut all = vec![raw_tx(&[(Hash256::ZERO, 0xffff_ffff)], &[(50 * COIN, p2pkh([0xcb; 20]))], h)];
        all.extend(txs);
        self.try_block(all)
    }

    /// Den Block in den Store legen (an die Stelle des bisherigen, falls es einen gab) und warten, bis der Index ihn hat
    fn try_block(&mut self, txs: Vec<Tx>) -> Result<u32, String> {
        let h = self.height + 1;
        let prev = if h == 1 { Hash256::ZERO } else { self.store.id_at(h - 1).unwrap() };
        let mut header = arcade_chain::Header::parse(&[0u8; 80]);
        header.version = 4;
        header.prev = prev;
        header.time = self.time;
        header.bits = 0x207f_ffff;
        let mut b = Block { id: Hash256::ZERO, header, auxpow: None, txs, sig: None, extra: Vec::new() };
        b.header.merkle_root = b.computed_merkle_root();
        let mut raw = b.header.encode().to_vec();
        let n = b.txs.len();
        assert!(n < 0xfd);
        raw.push(n as u8);
        for t in &b.txs {
            raw.extend(&t.raw);
        }
        let b = Block::parse_with(&raw, &self.params.format).unwrap();
        // omni_dryrun: derselbe Block auf Wegwerf-Stand, bevor der Index ihn hat; nachher muss er genau das Verbuchte sein
        let spent = self.spent_of(&b, h);
        let dry = spent.as_ref().and_then(|s| self.omni.dry_run(&b, h, s).ok());
        self.store.put_header(h, &b.id, &b.header).unwrap();
        self.store.put_block(h, &raw).unwrap();
        self.progress.htip.store(h, Ordering::SeqCst);
        self.progress.stored.store(h, Ordering::SeqCst);
        if !self.wait_index(h) {
            // der Index oder Omni steht: den Fehler im Trockenlauf holen (ohne Commit)
            return Err(self.dry_run(h, &b, spent.as_deref()));
        }
        if let Some(dry) = dry {
            let real: Vec<(String, serde_json::Value)> = self.omni.block_txs(h).unwrap().into_iter().map(|t| (t.clone(), self.omni.transaction(&t).unwrap().unwrap())).collect();
            assert_eq!(dry, real, "Trockenlauf und Block {h}");
        }
        self.height = h;
        self.time += 600;
        Ok(h)
    }


    /// Die Muenzen, die der Block `h` ausgibt, aus dem Index bzw. aus frueheren Transaktionen desselben Blocks (vor dem
    /// Eintragen); None, wenn Index oder Omni nicht an `h - 1` stehen oder eine Muenze fehlt
    fn spent_of(&self, b: &Block, h: u32) -> Option<Vec<Vec<Coin>>> {
        if self.i.indexed() != h - 1 || self.omni.done().0 != h - 1 {
            return None;
        }
        let mut spent = Vec::new();
        for (n, t) in b.txs.iter().enumerate() {
            if t.is_coinbase() {
                spent.push(Vec::new());
                continue;
            }
            let mut coins = Vec::new();
            for i in &t.inputs {
                let (txid, vout) = (i.prevout.txid, i.prevout.vout);
                let c = self.i.coin(&txid, vout).or_else(|| {
                    let o = b.txs[..n].iter().find(|e| e.txid == txid)?.outputs.get(vout as usize)?;
                    Some(Coin { value: o.value, height: h, coinbase: false, pegout: false, script: o.script_pubkey.clone() })
                })?;
                coins.push(c);
            }
            spent.push(coins);
        }
        Some(spent)
    }

    /// Bis der Index an `h` steht und kein Neu-Einlesen mehr laeuft; false nach 5 s ohne das
    fn wait_index(&self, h: u32) -> bool {
        let t0 = std::time::Instant::now();
        while t0.elapsed() < std::time::Duration::from_secs(5) {
            if self.progress.indexed.load(Ordering::SeqCst) == h && self.i.indexed() == h && self.omni.done().0 == h && !self.omni.reparse_pending().unwrap() {
                return true;
            }
            self.progress.wake();
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
        false
    }

    /// Warum Block `h` nicht durchgeht: Omni im Trockenlauf (seit Schritt 3 haelt ein Omni-Fehler nur Omni an), sonst
    /// der Index selbst
    fn dry_run(&self, h: u32, b: &Block, spent: Option<&[Vec<Coin>]>) -> String {
        if let Some(Err(e)) = spent.map(|s| self.omni.dry_run(b, h, s)) {
            return e;
        }
        if self.i.indexed() == h {
            return format!("Omni kam nicht ueber Block {h} (steht bei {})", self.omni.done().0);
        }
        let mut w = self.i.env.write_txn().unwrap();
        match self.i.apply_block(&mut w, b, h) {
            Err(e) => e,
            Ok(_) => format!("der Index kam nicht ueber Block {h}"),
        }
    }

    /// Den obersten Block zuruecknehmen (die Kette wird kuerzer; der Index nimmt ihn als Reorg zurueck)
    fn pop(&mut self) {
        let h = self.height - 1;
        self.progress.htip.store(h, Ordering::SeqCst);
        self.progress.stored.store(h, Ordering::SeqCst);
        assert!(self.wait_index(h), "Reorg auf {h}");
        self.height = h;
    }

    /// Einer Adresse BTC geben (eigener Block)
    fn fund(&mut self, h: H, v: u64) {
        self.mine_cb(vec![], Some((h, v)));
    }

    /// Ausgeben, was `from` hat: diese Ausgaenge, der Rest (minus 1000 Gebuehr) zurueck an `from` (zuletzt)
    fn spend(&mut self, from: H, outputs: Vec<(u64, Vec<u8>)>) -> Tx {
        let (txid, vout, v) = self.utxo[&from];
        let used: u64 = outputs.iter().map(|o| o.0).sum();
        let mut outs = outputs;
        let change = v - used - 1000;
        outs.push((change, p2pkh(from)));
        let n = outs.len() as u32 - 1;
        let t = raw_tx(&[(txid, vout)], &outs, 0);
        self.utxo.insert(from, (t.txid, n, change));
        t
    }

    /// Eine Class-C-Transaktion von `from` (an `to`, falls gegeben)
    fn omni(&mut self, from: H, payload: &[u8], to: Option<H>) -> Tx {
        let mut outs = vec![(0, opreturn_omni(payload))];
        if let Some(t) = to {
            outs.push((546, p2pkh(t)));
        }
        self.spend(from, outs)
    }

    /// Mit BTC an moneyman OMNI + TOMNI kaufen (Class A, wie sendmany in den Omni-Core-Tests)
    fn buy(&mut self, from: H, btc: u64) -> Tx {
        let m = hash_of(NET.moneyman.unwrap().0);
        self.spend(from, vec![(btc, p2pkh(m))])
    }

    fn bal(&self, h: H, prop: u32) -> i64 {
        self.omni.balance(&addr(h), prop).unwrap()
    }

    fn code(&self, t: &Tx) -> Option<i64> {
        self.omni.transaction(&t.txid.to_hex()).unwrap().map(|r| r["code"].as_i64().unwrap_or(i64::MIN))
    }
}

impl Drop for Chain {
    fn drop(&mut self) {
        self.progress.stop.store(true, Ordering::SeqCst);
        self.progress.wake();
        for t in self.run.drain(..) {
            let _ = t.join();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

const A: H = [0xa1; 20];
const B: H = [0xb1; 20];
const C: H = [0xc1; 20];
const D: H = [0xd1; 20];

fn bs(n: u8) -> H {
    [0xb0 + n; 20]
}

/// A wird bezahlt und kauft fuer 10 BTC (in Block >= 101): 1000 OMNI + 1000 TOMNI
fn chain_with_buyer(tag: &str) -> Chain {
    let mut c = Chain::new(tag, false);
    c.fund(A, 50 * COIN);
    c.mine_to(101);
    let t = c.buy(A, 10 * COIN);
    c.mine(vec![t]);
    c
}

// ------------------------------------------------------------------ Szenarien

#[test]
fn s8_s13_regtest_starts_at_101_and_the_empty_state_has_the_cpp_hash() {
    let mut c = Chain::new("start", false);
    c.fund(A, 50 * COIN);
    c.mine_to(99);
    // Block 100: unter der Wasserlinie, der Kauf zaehlt nicht (und ExodusCrowdsaleAddress(100) waere noch Exodus)
    let t = c.buy(A, COIN);
    c.mine(vec![t]);
    assert_eq!(c.height, 100);
    assert_eq!(c.bal(A, OMNI), 0);
    assert_eq!(NET.sale_address(100), NET.exodus);
    assert_eq!(NET.sale_address(101), "moneyqMan7uh8FqdCA2BV5yZ8qVrc9ikLP");
    // S13: SHA256("1|mpexo...2|mpexo...") rueckwaerts (Spezifikation §7.1)
    assert_eq!(c.omni.consensus_hash().unwrap(), "fab4b4dd352eadeca0901c9ef087752caf5f644e31bd3a292f2bf8c0678d561f");
}

#[test]
fn s1_purchase_creates_and_sends_as_omni_feecache() {
    let mut c = chain_with_buyer("s1");
    assert_eq!(c.bal(A, OMNI), 100_000_000_000);
    assert_eq!(c.bal(A, TOMNI), 100_000_000_000);
    // der Kauf ist keine Omni-Transaktion
    assert!(c.omni.block_txs(c.height).unwrap().is_empty());
    let creates = [
        p_fixed(0, 1, 1, "TestA", 10_000_000),
        p_fixed(0, 1, 1, "TestB", 10_000_000),
        p_fixed(0, 1, 2, "TestC", 10_000 * COIN),
        p_fixed(0, 1, 2, "TestD", 10_000 * COIN),
        p_fixed(0, 2, 1, "TestE", 10_000_000),
        p_fixed(0, 2, 2, "TestF", 10_000_000 * COIN),
    ];
    let mut ids = Vec::new();
    for p in creates {
        let t = c.omni(A, &p, None);
        c.mine(vec![t.clone()]);
        assert_eq!(c.code(&t), Some(0));
        ids.push(c.omni.transaction(&t.txid.to_hex()).unwrap().unwrap()["property"].as_u64().unwrap() as u32);
    }
    assert_eq!(ids, vec![3, 4, 5, 6, 2_147_483_651, 2_147_483_652]);
    let want = [10_000_000i64, 10_000_000, 1_000_000_000_000, 1_000_000_000_000, 10_000_000, 1_000_000_000_000_000];
    for (id, w) in ids.iter().zip(want) {
        assert_eq!(c.bal(A, *id), w, "property {id}");
        assert_eq!(c.omni.property(*id).unwrap().unwrap()["issuer"], addr(A));
    }
    for (n, omni) in [(1u8, 50u64), (2, 100), (3, 150), (4, 200)] {
        let t = c.omni(A, &p_send(OMNI, omni * COIN), Some(bs(n)));
        c.mine(vec![t.clone()]);
        assert_eq!(c.code(&t), Some(0));
        assert_eq!(c.bal(bs(n), OMNI), (omni * COIN) as i64);
    }
    assert_eq!(c.bal(A, OMNI), 50_000_000_000);
    assert_eq!(c.bal(A, TOMNI), 100_000_000_000);
    assert_eq!(c.bal(NET_EXODUS(), OMNI), 0, "ohne Dev-OMNI");
}

#[allow(non_snake_case)]
fn NET_EXODUS() -> H {
    hash_of(NET.exodus)
}

#[test]
fn s3_sends_can_empty_the_issuer_as_omni_stov1() {
    let mut c = chain_with_buyer("s3");
    let t = c.omni(A, &p_fixed(0, 1, 1, "Indiv", 100), None);
    c.mine(vec![t]);
    let t = c.omni(A, &p_fixed(0, 1, 2, "Div", 10_000 * COIN), None);
    c.mine(vec![t]);
    let to = [C, D, bs(1), bs(2), bs(3), bs(4)];
    for (r, n) in to.iter().zip([5u64, 10, 15, 20, 25, 25]) {
        let t = c.omni(A, &p_send(3, n), Some(*r));
        c.mine(vec![t.clone()]);
        assert_eq!(c.code(&t), Some(0));
        assert_eq!(c.bal(*r, 3), n as i64);
    }
    assert_eq!(c.bal(A, 3), 0);
    assert_eq!(c.bal(A, 4), 1_000_000_000_000);
    // A #3 = 0 steht nicht im Konsens-Hash, ein weiterer Versand von #3 scheitert am Guthaben
    let t = c.omni(A, &p_send(3, 1), Some(C));
    c.mine(vec![t.clone()]);
    assert_eq!(c.code(&t), Some(-60025));
}

#[test]
fn s4_test_ecosystem_needs_no_tomni_and_a_reorg_comes_back_to_the_same_state() {
    let mut c = Chain::new("s4", false);
    let t_ = [0x7e; 20];
    c.fund(t_, 50 * COIN);
    c.mine_to(101);
    let before = c.omni.consensus_hash().unwrap();
    let mk = c.omni(t_, &p_fixed(0, 2, 2, "TESTTOKEN", 100_000 * COIN), None);
    c.mine(vec![mk.clone()]); // 102
    assert_eq!(c.omni.transaction(&mk.txid.to_hex()).unwrap().unwrap()["property"], 2_147_483_651u32);
    assert_eq!(c.bal(t_, 2_147_483_651), 10_000_000_000_000);
    let utxo_before_send = c.utxo[&t_];
    let send = c.omni(t_, &p_send(2_147_483_651, COIN), Some(D));
    c.mine(vec![send.clone()]); // 103
    assert_eq!(c.bal(D, 2_147_483_651), 100_000_000);
    // Knoten 1 hatte ein anderes 103 ohne den Versand
    c.pop();
    assert_eq!(c.bal(D, 2_147_483_651), 0);
    assert_eq!(c.bal(t_, 2_147_483_651), 10_000_000_000_000);
    assert!(c.omni.transaction(&send.txid.to_hex()).unwrap().is_none());
    assert!(c.omni.block_txs(103).unwrap().is_empty());
    c.time += 1;
    c.mine(vec![]); // 103 (anders)
    // ... und reorgt auf die Kette von Knoten 0: 103 mit dem Versand, 104
    c.pop();
    c.utxo.insert(t_, utxo_before_send);
    let send2 = c.omni(t_, &p_send(2_147_483_651, COIN), Some(D));
    assert_eq!(send2.txid, send.txid);
    c.mine(vec![send2]);
    c.mine(vec![]);
    assert_eq!(c.bal(D, 2_147_483_651), 100_000_000);
    assert_eq!(c.bal(t_, 2_147_483_651), 9_999_900_000_000);
    // die ganze Strecke zurueck: Property weg, Nummer wieder frei, Hash wie vorher
    c.pop();
    c.pop();
    c.pop();
    assert!(c.omni.property(2_147_483_651).unwrap().is_none());
    assert_eq!(c.omni.globals().unwrap().next_test, 2_147_483_651);
    assert_eq!(c.omni.consensus_hash().unwrap(), before);
}

#[test]
fn s5_divisible_send_of_two_and_a_half() {
    let mut c = chain_with_buyer("s5");
    let t = c.omni(A, &p_fixed(0, 1, 2, "Div", 100_000 * COIN), None);
    c.mine(vec![t]);
    assert_eq!(c.bal(A, 3), 10_000_000_000_000);
    let t = c.omni(A, &p_send(3, 250_000_000), Some(B));
    c.mine(vec![t.clone()]);
    assert_eq!(c.code(&t), Some(0));
    assert_eq!(c.bal(B, 3), 250_000_000);
}

#[test]
fn s6_a_frozen_sender_cannot_send_and_send_all_skips_frozen() {
    let mut c = chain_with_buyer("s6");
    let fa = [0xfa; 20];
    c.fund(fa, 50 * COIN);
    let t = c.omni(fa, &p_fixed(0, 1, 1, "Frz", 1000), None);
    c.mine(vec![t]);
    assert_eq!(c.bal(fa, 3), 1000);
    c.omni.set_frozen(&addr(fa), 3, true).unwrap();
    let t = c.omni(fa, &p_send(3, 50), Some(A));
    c.mine(vec![t.clone()]);
    assert_eq!(c.code(&t), Some(-9003));
    assert_eq!(c.bal(fa, 3), 1000);
    c.omni.set_frozen(&addr(fa), 3, false).unwrap();
    let t = c.omni(fa, &p_send(3, 50), Some(A));
    c.mine(vec![t.clone()]);
    assert_eq!(c.code(&t), Some(0));
    let t = c.omni(fa, &p_send(3, 30), Some(A));
    c.mine(vec![t]);
    assert_eq!(c.bal(fa, 3), 920);
    c.omni.set_frozen(&addr(fa), 3, true).unwrap();
    let t = c.omni(fa, &p_send_all(0, 1), Some(A));
    c.mine(vec![t.clone()]);
    assert_eq!(c.code(&t), Some(-83055));
    assert_eq!(c.bal(fa, 3), 920);
}

#[test]
fn s7_type_allowed_only_version_0_never_property_0() {
    let mut c = chain_with_buyer("s7");
    for (p, want) in [(p_send_v(0, 0, 1), -60022), (p_send_v(1, OMNI, 1), -60022), (p_send_v(0xffff, OMNI, 1), -60022), (p_send_v(0, TOMNI, 1), 0)] {
        let t = c.omni(A, &p, Some(B));
        c.mine(vec![t.clone()]);
        assert_eq!(c.code(&t), Some(want));
    }
}

#[test]
fn s9_purchase_details() {
    let mut c = Chain::new("s9", false);
    let m = hash_of(NET.moneyman.unwrap().0);
    c.fund(A, 50 * COIN);
    c.fund(B, 50 * COIN);
    c.fund(C, 50 * COIN);
    c.mine_to(101);
    // nur der erste Ausgang an moneyman zaehlt
    let t = c.spend(A, vec![(3 * COIN, p2pkh(m)), (2 * COIN, p2pkh(m))]);
    c.mine(vec![t]);
    assert_eq!(c.bal(A, OMNI), 30_000_000_000);
    assert_eq!(c.bal(A, TOMNI), 30_000_000_000);
    // eine Class-C-Transaktion, die zugleich kauft und gleich 50 OMNI weiterschickt: erst der Kauf
    // die Referenz ist der letzte Ausgang vor dem Wechselgeld, also D hinter moneyman
    let outs = vec![(0, opreturn_omni(&p_send(OMNI, 50 * COIN))), (COIN, p2pkh(m)), (546, p2pkh(D))];
    let t = c.spend(B, outs);
    c.mine(vec![t.clone()]);
    assert_eq!(c.code(&t), Some(0));
    assert_eq!(c.bal(B, OMNI), 5_000_000_000);
    assert_eq!(c.bal(B, TOMNI), 10_000_000_000);
    assert_eq!(c.bal(D, OMNI), 5_000_000_000);
    // ein Segwit-Eingang: kein Absender, kein Kauf
    let cb = raw_tx(&[(Hash256::ZERO, 0xffff_ffff)], &[(10 * COIN, p2wpkh(C))], 999);
    c.mine(vec![cb.clone()]);
    let t = raw_tx(&[(cb.txid, 0)], &[(COIN, p2pkh(m))], 0);
    c.mine(vec![t]);
    assert_eq!(c.bal(C, OMNI), 0);
}

#[test]
fn s10_simple_send_codes() {
    let mut c = chain_with_buyer("s10");
    let cases: Vec<(Vec<u8>, i64)> = vec![
        (p_send_v(1, OMNI, 1), -60022),
        (p_send(0, 1), -60022),
        (p_send(OMNI, 0), -60023),
        (p_send(OMNI, 1 << 63), -60023),
        (p_send(7, 1), -60024),
        (p_send(0x8000_0001, 1), -60024),
        (p_send(OMNI, 100_000_000_001), -60025),
    ];
    for (p, want) in cases {
        let t = c.omni(A, &p, Some(B));
        c.mine(vec![t.clone()]);
        assert_eq!(c.code(&t), Some(want), "{p:02x?}");
    }
    assert_eq!(c.bal(A, OMNI), 100_000_000_000);
    // TOMNI mit leerem Guthaben
    c.fund(B, COIN);
    let t = c.omni(B, &p_send(TOMNI, 1), Some(A));
    c.mine(vec![t.clone()]);
    assert_eq!(c.code(&t), Some(-60025));
    // an sich selbst: gueltig, nichts aendert sich; ohne Empfaenger ebenso
    let t = c.omni(A, &p_send(OMNI, 10 * COIN), Some(A));
    c.mine(vec![t.clone()]);
    assert_eq!(c.code(&t), Some(0));
    let t = c.omni(A, &p_send(OMNI, 10 * COIN), None);
    c.mine(vec![t.clone()]);
    assert_eq!(c.code(&t), Some(0));
    assert_eq!(c.omni.transaction(&t.txid.to_hex()).unwrap().unwrap()["receiver"], addr(A));
    assert_eq!(c.bal(A, OMNI), 100_000_000_000);
    // zu kurz: -9002, gar nicht verbucht
    let t = c.omni(A, &p_send(OMNI, 1)[..15], Some(B));
    c.mine(vec![t.clone()]);
    assert_eq!(c.code(&t), None);
}

#[test]
fn s11_send_all_codes_and_quirks() {
    let mut c = Chain::new("s11", false);
    let s = [0x5e; 20];
    let r = [0x9e; 20];
    c.fund(s, 50 * COIN);
    c.fund(B, 50 * COIN);
    c.fund(r, 50 * COIN);
    c.mine_to(101);
    let t = c.buy(s, 5);
    c.mine(vec![t]);
    assert_eq!(c.bal(s, OMNI), 500);
    let t = c.omni(s, &p_fixed(0, 1, 1, "Seven", 7), None);
    c.mine(vec![t]);
    let t = c.omni(s, &p_fixed(0, 2, 1, "Nine", 9), None);
    c.mine(vec![t]);
    // TOMNI erst weg, damit Oekosystem 2 nur #2147483651 hat
    let t = c.omni(s, &p_send(TOMNI, 500), Some(B));
    c.mine(vec![t]);
    let t = c.omni(s, &p_send_all(0, 1), Some(r));
    c.mine(vec![t.clone()]);
    assert_eq!(c.code(&t), Some(0));
    let rec = c.omni.transaction(&t.txid.to_hex()).unwrap().unwrap();
    assert_eq!(rec["amount"], 2);
    assert_eq!(rec["subsends"], serde_json::json!([{"property": 1, "amount": 500}, {"property": 3, "amount": 7}]));
    assert_eq!((c.bal(r, OMNI), c.bal(r, 3), c.bal(s, 2_147_483_651)), (500, 7, 9));
    let t = c.omni(s, &p_send_all(0, 2), Some(r));
    c.mine(vec![t.clone()]);
    assert_eq!(c.code(&t), Some(0));
    assert_eq!(c.bal(r, 2_147_483_651), 9);
    // nur noch Null-Eintraege: -83055; nie gesehen: -83054
    let t = c.omni(s, &p_send_all(0, 1), Some(r));
    c.mine(vec![t.clone()]);
    assert_eq!(c.code(&t), Some(-83055));
    let nobody = [0x00; 20];
    c.fund(nobody, COIN);
    let t = c.omni(nobody, &p_send_all(0, 1), Some(r));
    c.mine(vec![t.clone()]);
    assert_eq!(c.code(&t), Some(-83054));
    // Oekosystem 0 und Version 1: nicht erlaubt
    for p in [p_send_all(0, 0), p_send_all(1, 1)] {
        let t = c.omni(r, &p, Some(s));
        c.mine(vec![t.clone()]);
        assert_eq!(c.code(&t), Some(-83022));
    }
    // Oekosystem 3: die Eigenheit aus dem C++, alles aus beiden Oekosystemen geht zurueck an s
    let t = c.omni(r, &p_send_all(0, 3), Some(s));
    c.mine(vec![t.clone()]);
    assert_eq!(c.code(&t), Some(0));
    assert_eq!((c.bal(s, OMNI), c.bal(s, 3), c.bal(s, 2_147_483_651)), (500, 7, 9));
    assert_eq!(c.bal(r, OMNI), 0);
}

#[test]
fn s12_create_fixed_codes_and_ids_in_tx_order_given_back_by_a_reorg() {
    let mut c = chain_with_buyer("s12");
    let cases: Vec<(Vec<u8>, i64)> = vec![
        (p_fixed(0, 3, 1, "X", 1), -40021),
        (p_fixed(1, 1, 1, "X", 1), -40022),
        (p_fixed(0, 1, 1, "X", 0), -40023),
        (p_fixed(0, 1, 5, "X", 1), -40036),
        (p_fixed(0, 1, 66, "X", 1), -40036),
        (p_fixed(0, 1, 1, "", 1), -40037),
    ];
    for (p, want) in cases {
        let t = c.omni(A, &p, None);
        c.mine(vec![t.clone()]);
        assert_eq!(c.code(&t), Some(want));
        assert_eq!(c.omni.transaction(&t.txid.to_hex()).unwrap().unwrap()["invalidreason"].as_str().unwrap().is_empty(), false);
    }
    // ohne die letzten 8 Bytes (Menge): -9002
    let p = p_fixed(0, 1, 1, "X", 1);
    let t = c.omni(A, &p[..p.len() - 8], None);
    c.mine(vec![t.clone()]);
    assert_eq!(c.code(&t), None);
    // zwei in einem Block, B finanziert getrennt
    c.fund(B, 50 * COIN);
    let t1 = c.omni(A, &p_fixed(0, 1, 1, "One", 1), None);
    let t2 = c.omni(B, &p_fixed(0, 1, 1, "Two", 2), None);
    c.mine(vec![t1.clone(), t2.clone()]);
    let id = |t: &Tx| c.omni.transaction(&t.txid.to_hex()).unwrap().unwrap()["property"].as_u64().unwrap();
    assert_eq!((id(&t1), id(&t2)), (3, 4));
    assert_eq!(c.omni.block_txs(c.height).unwrap(), vec![t1.txid.to_hex(), t2.txid.to_hex()]);
    c.pop();
    assert_eq!(c.omni.globals().unwrap().next_main, 3);
    assert!(c.omni.property(3).unwrap().is_none());
    assert_eq!(c.bal(B, 4), 0);
}

#[test]
fn dev_omni_goes_to_exodus_and_never_back_when_time_goes_down() {
    let mut c = Chain::new("dev", true);
    c.mine(vec![]);
    // Wert fuer T0 aus der Spezifikation §4.2 (mit f64 gerechnet)
    assert_eq!(c.bal(NET_EXODUS(), OMNI), 5_630_466_937_881);
    assert_eq!(c.omni.globals().unwrap().exodus_prev, 5_630_466_937_881);
    let after_one = c.bal(NET_EXODUS(), OMNI);
    c.time = T0 - 6000;
    c.mine(vec![]);
    assert_eq!(c.bal(NET_EXODUS(), OMNI), after_one);
    c.time = T0 + 31_556_926;
    c.mine(vec![]);
    assert!(c.bal(NET_EXODUS(), OMNI) > after_one);
    c.pop();
    assert_eq!(c.bal(NET_EXODUS(), OMNI), after_one);
}

#[test]
fn d1_any_data_is_valid_and_changes_nothing() {
    // 3d §11 D1: 200 v0 mit beliebigen Bytes (auch ohne) gueltig, Hash gleich; v1 -84022
    let mut c = chain_with_buyer("anydata");
    let h0 = c.omni.consensus_hash().unwrap();
    let mut p = vec![0, 0, 0, 200];
    p.extend(b"hello");
    assert_eq!(c.one(A, &p, None).1, Some(0));
    assert_eq!(c.one(A, &[0, 0, 0, 200], None).1, Some(0));
    assert_eq!(c.one(A, &[0, 1, 0, 200, 1], None).1, Some(-84022));
    assert_eq!(c.omni.consensus_hash().unwrap(), h0);
}

#[test]
fn consensus_hash_lists_balances_by_address_then_properties_with_issuer() {
    let c = chain_with_buyer("hash");
    use sha2::{Digest, Sha256};
    let a = addr(A);
    let s = format!("{a}|1|100000000000|0|0|0{a}|2|100000000000|0|0|01|{e}2|{e}", e = NET.exodus);
    let d = Sha256::digest(s.as_bytes());
    let want: String = d.iter().rev().map(|b| format!("{b:02x}")).collect();
    assert_eq!(c.omni.consensus_hash().unwrap(), want);
}

// ================================================================== Etappe 3b (Spezifikation omni-state-3b-spec.md §9)

fn hdr(version: u16, tx_type: u16) -> Vec<u8> {
    let mut p = version.to_be_bytes().to_vec();
    p.extend(tx_type.to_be_bytes());
    p
}

fn p_sto(version: u16, prop: u32, amount: u64, dist: Option<u32>) -> Vec<u8> {
    let mut p = hdr(version, 3);
    p.extend(prop.to_be_bytes());
    p.extend(amount.to_be_bytes());
    if let Some(d) = dist {
        p.extend(d.to_be_bytes());
    }
    p
}

fn sp_part(eco: u8, prop_type: u16, name: &str) -> Vec<u8> {
    let mut p = vec![eco];
    p.extend(prop_type.to_be_bytes());
    p.extend(0u32.to_be_bytes());
    for s in ["Test", "Sub", name, "http://x", "data"] {
        p.extend(s.as_bytes());
        p.push(0);
    }
    p
}

#[allow(clippy::too_many_arguments)]
fn p_crowd(version: u16, eco: u8, prop_type: u16, name: &str, desired: u32, per_unit: u64, deadline: u64, eb: u8, pct: u8) -> Vec<u8> {
    let mut p = hdr(version, 51);
    p.extend(sp_part(eco, prop_type, name));
    p.extend(desired.to_be_bytes());
    p.extend(per_unit.to_be_bytes());
    p.extend(deadline.to_be_bytes());
    p.push(eb);
    p.push(pct);
    p
}

fn p_prop(version: u16, tx_type: u16, prop: u32) -> Vec<u8> {
    let mut p = hdr(version, tx_type);
    p.extend(prop.to_be_bytes());
    p
}

fn p_managed(version: u16, eco: u8, prop_type: u16, name: &str) -> Vec<u8> {
    let mut p = hdr(version, 54);
    p.extend(sp_part(eco, prop_type, name));
    p
}

fn p_amount(version: u16, tx_type: u16, prop: u32, amount: u64) -> Vec<u8> {
    let mut p = p_prop(version, tx_type, prop);
    p.extend(amount.to_be_bytes());
    p
}

impl Chain {
    /// Eine Transaktion in einem eigenen Block; ihr Code
    fn one(&mut self, from: H, payload: &[u8], to: Option<H>) -> (Tx, Option<i64>) {
        let t = self.omni(from, payload, to);
        self.mine(vec![t.clone()]);
        let code = self.code(&t);
        (t, code)
    }

    fn new_id(&self, t: &Tx) -> u32 {
        self.omni.transaction(&t.txid.to_hex()).unwrap().unwrap()["property"].as_u64().unwrap() as u32
    }
}

#[test]
fn c2_participation_with_issuer_bonus_and_the_hash_line() {
    let mut c = chain_with_buyer("c2");
    c.fund(B, 50 * COIN);
    c.one(A, &p_send(OMNI, 10_000_000_000), Some(B));
    let deadline = c.time as u64 + 1_000_000;
    let (t, code) = c.one(A, &p_crowd(0, 1, 2, "Crowd", OMNI, 10_000_000_000, deadline, 0, 10), None);
    assert_eq!(code, Some(0));
    let id = c.new_id(&t);
    assert_eq!(id, 3);
    assert_eq!(c.omni.units(3).unwrap(), 0, "51 legt keine Einheiten an");
    let a_omni = c.bal(A, OMNI);
    let (buy, code) = c.one(B, &p_send(OMNI, 100_000_000), Some(A));
    assert_eq!(code, Some(0));
    assert_eq!(c.bal(A, OMNI), a_omni + 100_000_000);
    assert_eq!(c.bal(B, 3), 10_000_000_000);
    assert_eq!(c.bal(A, 3), 1_000_000_000);
    let crowd = c.omni.crowdsale(&addr(A)).unwrap().unwrap();
    assert_eq!((crowd["user_created"].as_i64(), crowd["issuer_created"].as_i64()), (Some(10_000_000_000), Some(1_000_000_000)));
    let h = c.omni.history(3).unwrap();
    assert_eq!(h.len(), 1);
    assert_eq!(h[0].0, buy.txid.to_hex());
    assert_eq!(h[0].1[0], 100_000_000);
    assert_eq!(h[0].1[2], 10_000_000_000i64);
    assert_eq!(c.omni.transaction(&buy.txid.to_hex()).unwrap().unwrap()["crowdsale"]["user_tokens"], 10_000_000_000i64);
    // der Konsens-Hash mit der Crowdsale-Zeile, von Hand gebaut
    use sha2::{Digest, Sha256};
    let mut bal: Vec<(String, u32, i64)> = vec![];
    for (k, p) in [(A, OMNI), (A, TOMNI), (A, 3), (B, OMNI), (B, 3)] {
        bal.push((addr(k), p, c.bal(k, p)));
    }
    bal.sort();
    let mut s = String::new();
    for (a, p, v) in bal {
        s += &format!("{a}|{p}|{v}|0|0|0");
    }
    s += &format!("3|1|{deadline}|10000000000|1000000000");
    s += &format!("1|{e}2|{e}3|{a}", e = NET.exodus, a = addr(A));
    let want: String = Sha256::digest(s.as_bytes()).iter().rev().map(|b| format!("{b:02x}")).collect();
    assert_eq!(c.omni.consensus_hash().unwrap(), want);
}

#[test]
fn c3_early_bird_two_and_a_half_weeks() {
    let mut c = chain_with_buyer("c3");
    c.fund(B, 50 * COIN);
    c.one(A, &p_send(OMNI, 10_000_000_000), Some(B));
    let t_buy = c.time + 600; // die Zeit des Blocks nach dem Anlegen
    c.one(A, &p_crowd(0, 1, 2, "Early", OMNI, 10_000_000_000, (t_buy + 1_512_000) as u64, 10, 0), None);
    assert_eq!(c.time, t_buy);
    c.one(B, &p_send(OMNI, 100_000_000), Some(A));
    assert_eq!(c.bal(B, 3), 12_500_000_000);
    assert_eq!(c.bal(A, 3), 0);
}

#[test]
fn c4_close_gives_the_missed_bonus_and_the_codes_of_53() {
    let mut c = chain_with_buyer("c4");
    c.fund(B, 50 * COIN);
    c.one(A, &p_send(OMNI, 10_000_000_000), Some(B));
    c.one(A, &p_crowd(0, 1, 1, "Ind", OMNI, 3, c.time as u64 + 10_000_000, 0, 10), None);
    c.one(A, &p_fixed(0, 1, 1, "Other", 5), None); // #4
    for _ in 0..3 {
        c.one(B, &p_send(OMNI, 200_000_000), Some(A));
    }
    assert_eq!(c.bal(B, 3), 18);
    assert_eq!(c.bal(A, 3), 0);
    assert_eq!(c.one(B, &p_prop(0, 53, 3), None).1, Some(-40040));
    assert_eq!(c.one(A, &p_prop(0, 53, 5), None).1, Some(-40024));
    assert_eq!(c.one(A, &p_prop(0, 53, 4), None).1, Some(-40041));
    assert_eq!(c.one(A, &p_prop(0, 53, 0), None).1, Some(-40022));
    assert_eq!(c.one(A, &p_prop(1, 53, 3), None).1, Some(-40022));
    let t_close = c.time;
    let (t, code) = c.one(A, &p_prop(0, 53, 3), None);
    assert_eq!(code, Some(0));
    assert_eq!(c.omni.transaction(&t.txid.to_hex()).unwrap().unwrap()["missed_tokens"], 1);
    assert_eq!(c.bal(A, 3), 1);
    let p = c.omni.property(3).unwrap().unwrap();
    assert_eq!((p["close_early"].as_bool(), p["max_tokens"].as_bool(), p["missed_tokens"].as_i64(), p["time_closed"].as_u64()), (Some(true), Some(false), Some(1), Some(t_close as u64)));
    assert_eq!(p["txid_close"], t.txid.to_hex());
    assert!(c.omni.crowdsale(&addr(A)).unwrap().is_none());
    // danach ein gewoehnlicher Versand
    c.one(B, &p_send(OMNI, 200_000_000), Some(A));
    assert_eq!(c.bal(B, 3), 18);
}

#[test]
fn c5_expiry_at_block_begin_and_back_by_a_reorg() {
    let mut c = chain_with_buyer("c5");
    c.fund(B, 50 * COIN);
    c.one(A, &p_send(OMNI, 10_000_000_000), Some(B));
    let tc = c.time;
    // Schluss = Zeit des Anlege-Blocks (erlaubt); die Kaeufe in Bloecken mit genau dieser Zeit
    let (_, code) = c.one(A, &p_crowd(0, 1, 1, "Exp", OMNI, 3, tc as u64, 0, 10), None);
    assert_eq!(code, Some(0));
    for _ in 0..3 {
        c.time = tc;
        c.one(B, &p_send(OMNI, 200_000_000), Some(A));
    }
    assert_eq!(c.bal(B, 3), 18);
    // der erste Block danach: am Blockbeginn abgelaufen, der Versand darin ist ein gewoehnlicher
    c.time = tc + 1;
    let (t, code) = c.one(B, &p_send(OMNI, 200_000_000), Some(A));
    assert_eq!(code, Some(0));
    assert!(c.omni.transaction(&t.txid.to_hex()).unwrap().unwrap().get("crowdsale").is_none());
    assert_eq!(c.bal(A, 3), 1);
    assert_eq!(c.bal(B, 3), 18);
    let p = c.omni.property(3).unwrap().unwrap();
    assert_eq!((p["missed_tokens"].as_i64(), p["close_early"].as_bool(), p["time_closed"].as_u64()), (Some(1), Some(false), Some(0)));
    assert!(c.omni.crowdsale(&addr(A)).unwrap().is_none());
    c.pop();
    let crowd = c.omni.crowdsale(&addr(A)).unwrap().unwrap();
    assert_eq!((crowd["user_created"].as_i64(), crowd["issuer_created"].as_i64()), (Some(18), Some(0)));
    assert_eq!(c.bal(A, 3), 0);
    assert_eq!(c.omni.property(3).unwrap().unwrap()["missed_tokens"], 0);
}

#[test]
fn c6_max_tokens_closes_the_sale_in_the_same_tx() {
    let mut c = chain_with_buyer("c6");
    c.fund(B, 50 * COIN);
    c.one(A, &p_send(OMNI, 10_000_000_000), Some(B));
    c.one(A, &p_crowd(0, 1, 1, "Max", OMNI, i64::MAX as u64, c.time as u64 + 10_000_000, 0, 10), None);
    let (t, code) = c.one(B, &p_send(OMNI, 100_000_000), Some(A));
    assert_eq!(code, Some(0));
    assert_eq!(c.bal(B, 3), 8_384_883_669_867_978_007);
    assert_eq!(c.bal(A, 3), 838_488_366_986_797_800);
    assert_eq!(c.omni.units(3).unwrap(), i64::MAX);
    assert_eq!(c.omni.transaction(&t.txid.to_hex()).unwrap().unwrap()["crowdsale"]["closed_max"], true);
    let p = c.omni.property(3).unwrap().unwrap();
    assert_eq!((p["close_early"].as_bool(), p["max_tokens"].as_bool()), (Some(true), Some(true)));
    assert!(c.omni.crowdsale(&addr(A)).unwrap().is_none());
}

#[test]
fn c7_an_indivisible_desired_property_is_inflated() {
    let mut c = chain_with_buyer("c7");
    let a2 = [0xa2; 20];
    c.fund(a2, 50 * COIN);
    c.one(a2, &p_fixed(0, 1, 1, "Ind", 100), None); // #3, unteilbar
    c.one(A, &p_crowd(0, 1, 2, "Div", 3, 100_000_000, c.time as u64 + 10_000_000, 0, 0), None); // #4
    c.one(a2, &p_send(3, 5), Some(A));
    assert_eq!(c.bal(a2, 4), 500_000_000);
}

#[test]
fn c8_create_crowdsale_codes() {
    let mut c = chain_with_buyer("c8");
    let far = c.time as u64 + 10_000_000;
    let cases: Vec<(Vec<u8>, i64)> = vec![
        (p_crowd(0, 3, 2, "X", OMNI, 1, far, 0, 0), -40021),
        (p_crowd(2, 1, 2, "X", OMNI, 1, far, 0, 0), -40022),
        (p_crowd(0, 1, 2, "X", OMNI, 0, far, 0, 0), -40023),
        (p_crowd(0, 1, 2, "X", 0, 1, far, 0, 0), -40024),
        (p_crowd(0, 1, 2, "X", 9, 1, far, 0, 0), -40024),
        (p_crowd(0, 1, 5, "X", OMNI, 1, far, 0, 0), -40036),
        (p_crowd(0, 1, 2, "", OMNI, 1, far, 0, 0), -40037),
        (p_crowd(0, 1, 2, "X", OMNI, 1, 0, 0, 0), -40038),
        (p_crowd(0, 1, 2, "X", OMNI, 1, 1_000, 0, 0), -40038),
        (p_crowd(0, 1, 2, "X", OMNI, 1, 1 << 63, 0, 0), -40038),
    ];
    for (p, want) in cases {
        assert_eq!(c.one(A, &p, None).1, Some(want), "{p:02x?}");
    }
    // Version 1 gilt; ein zweiter Crowdsale desselben Absenders nicht
    assert_eq!(c.one(A, &p_crowd(1, 1, 2, "V1", OMNI, 1, far, 0, 0), None).1, Some(0));
    assert_eq!(c.one(A, &p_crowd(0, 1, 2, "Two", OMNI, 1, far, 0, 0), None).1, Some(-40039));
    // Oekosystem 2 darf OMNI wollen (Kreuzung auf Regtest nicht aktiv)
    c.fund(B, 50 * COIN);
    assert_eq!(c.one(B, &p_crowd(0, 2, 2, "Eco2", OMNI, 1, far, 0, 0), None).1, Some(0));
    // ein Byte zu kurz: -9002
    let p = p_crowd(0, 1, 2, "Short", OMNI, 1, far, 0, 0);
    c.fund(C, 50 * COIN);
    assert_eq!(c.one(C, &p[..p.len() - 1], None).1, None);
}

#[test]
fn c9_a_grant_to_a_crowdsale_issuer_takes_part() {
    let mut c = chain_with_buyer("c9");
    c.fund(C, 50 * COIN);
    c.one(A, &p_managed(0, 1, 1, "Man"), None); // #3
    c.one(C, &p_crowd(0, 1, 1, "Sale", 3, 2, c.time as u64 + 10_000_000, 0, 0), None); // #4
    let (t, code) = c.one(A, &p_amount(0, 55, 3, 5), Some(C));
    assert_eq!(code, Some(0));
    assert_eq!(c.bal(C, 3), 5);
    assert_eq!(c.bal(A, 4), 10);
    let x4: Vec<_> = c.omni.history(4).unwrap();
    assert_eq!(x4[0].1[2], 10);
    let x3: Vec<_> = c.omni.history(3).unwrap();
    assert_eq!((x3[0].0.clone(), x3[0].1.clone()), (t.txid.to_hex(), serde_json::json!([5, 0])));
}

#[test]
fn c10_c11_issuer_buys_from_itself_and_change_issuer_is_blocked_by_a_sale() {
    let mut c = chain_with_buyer("c10");
    c.fund(B, 50 * COIN);
    c.one(A, &p_fixed(0, 1, 1, "Fix", 10), None); // #3, A
    c.one(B, &p_fixed(0, 1, 1, "FixB", 10), None); // #4, B
    c.one(A, &p_crowd(0, 1, 2, "Sale", OMNI, 10_000_000_000, c.time as u64 + 10_000_000, 0, 10), None); // #5
    let a_omni = c.bal(A, OMNI);
    let (_, code) = c.one(A, &p_send(OMNI, 100_000_000), None);
    assert_eq!(code, Some(0));
    assert_eq!(c.bal(A, 5), 11_000_000_000);
    assert_eq!(c.bal(A, OMNI), a_omni);
    assert_eq!(c.one(A, &p_prop(0, 70, 3), Some(B)).1, Some(-82039));
    assert_eq!(c.one(B, &p_prop(0, 70, 4), Some(A)).1, Some(-82046));
}

#[test]
fn t1_t2_sto_rounds_up_from_the_biggest_owner_and_burns_the_fee() {
    let mut c = chain_with_buyer("t1");
    c.one(A, &p_fixed(0, 1, 1, "Sto", 100), None); // #3
    for (to, n) in [(B, 10u64), (C, 20), (D, 30)] {
        c.one(A, &p_send(3, n), Some(to));
    }
    let omni_before = c.omni.units(OMNI).unwrap();
    let (t, code) = c.one(A, &p_sto(0, 3, 7, None), None);
    assert_eq!(code, Some(0));
    assert_eq!((c.bal(A, 3), c.bal(B, 3), c.bal(C, 3), c.bal(D, 3)), (33, 10, 23, 34));
    assert_eq!(c.bal(A, OMNI), 100_000_000_000 - 2);
    assert_eq!(c.omni.units(OMNI).unwrap(), omni_before - 2, "Gebuehr verbrannt");
    let rec = c.omni.transaction(&t.txid.to_hex()).unwrap().unwrap();
    assert_eq!(rec["sto"]["receivers"], serde_json::json!([[addr(D), 4], [addr(C), 3]]));
    // T2: B und C haben je 10 (A ist ausgenommen): 3 -> die kleinere Adresse 2, die andere 1
    let mut c = chain_with_buyer("t2");
    c.one(A, &p_fixed(0, 1, 1, "Tie", 30), None);
    c.one(A, &p_send(3, 10), Some(B));
    c.one(A, &p_send(3, 10), Some(C));
    let (small, big) = if addr(B) < addr(C) { (B, C) } else { (C, B) };
    let (_, code) = c.one(A, &p_sto(0, 3, 3, None), None);
    assert_eq!(code, Some(0));
    assert_eq!((c.bal(small, 3), c.bal(big, 3), c.bal(A, 3)), (12, 11, 7));
    assert_eq!(c.bal(A, OMNI), 100_000_000_000 - 2);
}

#[test]
fn t5_t6_sto_codes_and_the_tomni_fee_in_the_test_ecosystem() {
    let mut c = chain_with_buyer("t5");
    c.one(A, &p_fixed(0, 1, 1, "Sto", 100), None); // #3
    c.one(A, &p_fixed(0, 1, 1, "Mine", 5), None); // #4, nur A
    for (to, n) in [(B, 10u64), (C, 20), (D, 30)] {
        c.one(A, &p_send(3, n), Some(to));
    }
    let cases: Vec<(Vec<u8>, i64)> = vec![
        (p_sto(1, 3, 1, Some(3)), -50022),
        (p_sto(0, 0, 1, None), -50022),
        (p_sto(0, 3, 0, None), -50023),
        (p_sto(0, 3, 1 << 63, None), -50023),
        (p_sto(0, 99, 1, None), -50024),
        (p_sto(0, 3, 41, None), -50025),
        (p_sto(0, 4, 1, None), -50026),
    ];
    for (p, want) in cases {
        assert_eq!(c.one(A, &p, None).1, Some(want), "{p:02x?}");
    }
    // Version 1 mit 16 Bytes: -9002
    assert_eq!(c.one(A, &p_sto(1, 3, 1, None), None).1, None);
    // -50028: OMNI verteilen, alles was A hat (Gebuehr kommt dazu); B hat OMNI
    c.one(A, &p_send(OMNI, COIN), Some(B));
    let all = c.bal(A, OMNI) as u64;
    assert_eq!(c.one(A, &p_sto(0, OMNI, all, None), None).1, Some(-50028));
    // -50027: E hat #3, aber kein OMNI
    let e = [0xee; 20];
    c.fund(e, 50 * COIN);
    c.one(A, &p_send(3, 5), Some(e));
    assert_eq!(c.one(e, &p_sto(0, 3, 1, None), None).1, Some(-50027));
    // T6: Test-Oekosystem, Gebuehr in TOMNI
    c.fund(B, 50 * COIN);
    let (t, _) = c.one(B, &p_fixed(0, 2, 1, "Test", 10), None);
    let id = c.new_id(&t);
    assert_eq!(id, 2_147_483_651);
    c.one(B, &p_send(id, 3), Some(C));
    assert_eq!(c.one(B, &p_sto(0, id, 2, None), None).1, Some(-50027));
    c.one(A, &p_send(TOMNI, 1), Some(B));
    assert_eq!(c.one(B, &p_sto(0, id, 2, None), None).1, Some(0));
    assert_eq!((c.bal(C, id), c.bal(B, TOMNI)), (5, 0));
    // STO v1 im Test-Oekosystem ist erlaubt (3c, Spezifikation §4.4/F2): Gebuehr 1000 TOMNI je Empfaenger in den Topf;
    // die TOMNI-Schwelle wird nie gesetzt (0), also gleich an alle TOMNI-Halter (A und B), aufgerundet, Groesster zuerst
    c.one(A, &p_send(TOMNI, 10_000), Some(B));
    let units = c.omni.units(TOMNI).unwrap();
    let (a, b) = (c.bal(A, TOMNI) as i128, c.bal(B, TOMNI) as i128 - 1000);
    let total = a + b;
    let share_a = ((a * 1000 + total - 1) / total).min(1000);
    let share_b = ((b * 1000 + total - 1) / total).min(1000 - share_a);
    let (t, code) = c.one(B, &p_sto(1, id, 1, Some(id)), None);
    assert_eq!(code, Some(0));
    assert_eq!(c.bal(C, id), 6);
    assert_eq!((c.bal(A, TOMNI) as i128, c.bal(B, TOMNI) as i128), (a + share_a, b + share_b));
    assert_eq!(c.omni.units(TOMNI).unwrap(), units);
    let rec = c.omni.transaction(&t.txid.to_hex()).unwrap().unwrap();
    assert_eq!(rec["fee_distribution"]["total"], 1000);
}

#[test]
fn m1_m2_grant_to_others_and_any_holder_may_revoke() {
    let mut c = chain_with_buyer("m1");
    let (i, sink, fa) = ([0x11; 20], [0x22; 20], [0xfa; 20]);
    c.fund(i, 50 * COIN);
    c.fund(sink, 50 * COIN);
    let (t, code) = c.one(i, &p_managed(0, 1, 1, "TestProperty"), None);
    assert_eq!((code, c.new_id(&t)), (Some(0), 3));
    let p = c.omni.property(3).unwrap().unwrap();
    assert_eq!((p["manual"].as_bool(), p["fixed"].as_bool(), p["unique"].as_bool(), p["num_tokens"].as_i64()), (Some(true), Some(false), Some(false), Some(0)));
    assert_eq!(c.one(i, &p_amount(0, 55, 3, 1000), Some(fa)).1, Some(0));
    assert_eq!((c.bal(fa, 3), c.bal(i, 3)), (1000, 0));
    assert_eq!(c.one(i, &p_amount(0, 55, 3, 1000), Some(sink)).1, Some(0));
    assert_eq!(c.one(i, &p_amount(0, 55, 3, 33), Some(sink)).1, Some(0));
    let (t, code) = c.one(sink, &p_amount(0, 56, 3, 1), None);
    assert_eq!(code, Some(0));
    assert_eq!(c.bal(sink, 3), 1032);
    assert_eq!(c.omni.units(3).unwrap(), 2032);
    assert!(c.omni.history(3).unwrap().iter().any(|(id, v)| *id == t.txid.to_hex() && *v == serde_json::json!([0, 1])));
}

#[test]
fn m3_m4_managed_nft_property_and_create_codes() {
    let mut c = chain_with_buyer("m3");
    let (t, code) = c.one(A, &p_managed(0, 2, 5, "TESTTOKEN"), None);
    assert_eq!((code, c.new_id(&t)), (Some(0), 2_147_483_651));
    let p = c.omni.property(2_147_483_651).unwrap().unwrap();
    assert_eq!((p["unique"].as_bool(), p["manual"].as_bool(), p["fixed"].as_bool()), (Some(true), Some(true), Some(false)));
    // eine NFT-Zuteilung (3d): Token 1-3 an A
    let (t, code) = c.one(A, &p_amount(0, 55, 2_147_483_651, 3), None);
    assert_eq!(code, Some(0));
    let rec = c.omni.transaction(&t.txid.to_hex()).unwrap().unwrap();
    assert_eq!((rec["tokenstart"].as_i64(), rec["tokenend"].as_i64()), (Some(1), Some(3)));
    assert_eq!(c.bal(A, 2_147_483_651), 3);
    for (p, want) in [(p_managed(0, 0, 1, "X"), -40021), (p_managed(1, 1, 1, "X"), -40022), (p_managed(0, 1, 3, "X"), -40036), (p_managed(0, 1, 66, "X"), -40036), (p_managed(0, 1, 1, ""), -40037)] {
        assert_eq!(c.one(A, &p, None).1, Some(want));
    }
    let p = p_managed(0, 1, 1, "Cut");
    assert_eq!(c.one(A, &p[..p.len() - 1], None).1, None);
}

#[test]
fn m5_m6_grant_and_revoke_codes() {
    let mut c = chain_with_buyer("m5");
    c.fund(B, 50 * COIN);
    c.one(A, &p_managed(0, 1, 1, "Man"), None); // #3
    c.one(A, &p_fixed(0, 1, 1, "Fix", 10), None); // #4
    c.one(A, &p_managed(0, 1, 5, "Nft"), None); // #5
    let cases: Vec<(Vec<u8>, Option<H>, i64)> = vec![
        (p_amount(1, 55, 3, 1), None, -82022),
        (p_amount(0, 55, 0, 1), None, -82022),
        (p_amount(0, 55, 3, 0), None, -82023),
        (p_amount(0, 55, 99, 1), None, -82024),
        (p_amount(0, 55, OMNI, 1), None, -82042),
        (p_amount(0, 55, 4, 1), None, -82042),
    ];
    for (p, to, want) in cases {
        assert_eq!(c.one(A, &p, to).1, Some(want), "{p:02x?}");
    }
    assert_eq!(c.one(B, &p_amount(0, 55, 3, 1), None).1, Some(-82043));
    assert_eq!(c.one(A, &p_amount(0, 55, 3, i64::MAX as u64), Some(B)).1, Some(0));
    let (t, code) = c.one(A, &p_amount(0, 55, 3, 1), None);
    assert_eq!(code, Some(-82044));
    assert_eq!(c.omni.transaction(&t.txid.to_hex()).unwrap().unwrap()["invalidreason"], "Unknown error");
    // ohne Referenz bekommt der Herausgeber selbst: erst Platz schaffen (B verbrennt)
    assert_eq!(c.one(B, &p_amount(0, 56, 3, 10), None).1, Some(0));
    assert_eq!(c.one(A, &p_amount(0, 55, 3, 7), None).1, Some(0));
    assert_eq!(c.bal(A, 3), 7);
    // 56
    assert_eq!(c.one(A, &p_amount(0, 56, 4, 1), None).1, Some(-82042));
    assert_eq!(c.one(A, &p_amount(0, 56, OMNI, 1), None).1, Some(-82042));
    assert_eq!(c.one(A, &p_amount(0, 56, 3, 8), None).1, Some(-82025));
    assert_eq!(c.one(A, &p_amount(0, 56, 5, 1), None).1, Some(-82027));
    let before = c.omni.units(3).unwrap();
    assert_eq!(c.one(A, &p_amount(0, 56, 3, 7), None).1, Some(0));
    assert_eq!((c.bal(A, 3), c.omni.units(3).unwrap()), (0, before - 7));
}

#[test]
fn m7_change_issuer_history_two_in_one_block_and_back_by_a_reorg() {
    let mut c = chain_with_buyer("m7");
    c.fund(B, 50 * COIN);
    c.fund(C, 50 * COIN);
    let h54 = c.height + 1;
    c.one(A, &p_managed(0, 1, 1, "Man"), None); // #3
    let h70 = c.height + 1;
    assert_eq!(c.one(A, &p_prop(0, 70, 3), Some(B)).1, Some(0));
    assert_eq!(c.one(A, &p_amount(0, 55, 3, 10), Some(A)).1, Some(-82043));
    assert_eq!(c.one(B, &p_amount(0, 55, 3, 10), None).1, Some(0));
    let p = c.omni.property(3).unwrap().unwrap();
    assert_eq!(p["issuer"], addr(B));
    assert_eq!(p["historical_issuers"], serde_json::json!([[h54, 1, addr(A)], [h70, 1, addr(B)]]));
    // eine Referenz gibt es auch, wenn der einzige Adress-Ausgang das Wechselgeld ist (dann B selbst); leer ist sie
    // erst ohne jeden Adress-Ausgang
    let (txid, vout, _) = c.utxo[&B];
    let t = raw_tx(&[(txid, vout)], &[(0, opreturn_omni(&p_prop(0, 70, 3)))], 0);
    c.mine(vec![t.clone()]);
    assert_eq!(c.code(&t), Some(-82045));
    c.fund(B, 50 * COIN);
    assert_eq!(c.one(C, &p_prop(0, 70, 3), Some(A)).1, Some(-82043));
    // eine feste Property wechselt auch
    c.one(A, &p_fixed(0, 1, 1, "Fix", 1), None); // #4
    assert_eq!(c.one(A, &p_prop(0, 70, 4), Some(C)).1, Some(0));
    // zwei Wechsel in einem Block: B -> C, dann C -> A; zurueck: wieder B
    let hash_before = c.omni.consensus_hash().unwrap();
    let t1 = c.omni(B, &p_prop(0, 70, 3), Some(C));
    let t2 = c.omni(C, &p_prop(0, 70, 3), Some(A));
    c.mine(vec![t1.clone(), t2.clone()]);
    assert_eq!((c.code(&t1), c.code(&t2)), (Some(0), Some(0)));
    assert_eq!(c.omni.property(3).unwrap().unwrap()["issuer"], addr(A));
    c.pop();
    assert_eq!(c.omni.property(3).unwrap().unwrap()["issuer"], addr(B));
    assert_eq!(c.omni.consensus_hash().unwrap(), hash_before);
}

#[path = "scenarios_3c.rs"]
mod s3c;

#[path = "scenarios_3d.rs"]
mod s3d;

#[path = "scenarios_lite.rs"]
mod slite;

#[path = "scenarios_rpc.rs"]
mod srpc;
