//! Tests von ord-metaprotocols 0.1.1 (tests/*.rs, Litecoin-Teil), Zeile fuer Zeile. Statt redb-Store, Manifest und
//! bitcoin-Typen: `Harness` = eine LMDB-Umgebung mit der Tabelle `meta`/`meta_undo` (wie im Index), Bloecke als
//! arcade_chain-Typen (echt serialisiert), Eingangsbetraege aus den Ausgaengen frueherer Testbloecke (wie chaind's
//! `spent`). `commit`/`apply_block`/`rollback_tip`/`query_json`/`snapshot_hash` bilden die Store-Aufrufe nach.
//! common/mod.rs der Referenz = dieses Modul.
#![allow(dead_code)]

mod engine;
mod protocols;
mod api_protocols;
mod protocol_parsing;
mod state_hashes;
mod sparse;
mod chains;
mod classic_unicode;
mod litecoin_upgrade;
mod activity;
mod token_queries;
mod api_search;

use crate::index::store::Store as Table;
use crate::meta::{
    chain,
    config::{Chain, ChainParams, Network},
    error::Result,
    plugins::Registry,
    store::{MetaBatch, State},
    types::{BlockRef, BlockStats, Inscription, InscriptionEvent, Location, OutPoint, Owner},
};
use crate::script::{Builder, Witness, OP_ENDIF, OP_IF};
use arcade_chain::{hash::sha256d, Block, Hash256, Tx};
use chaind_core::mempool::Coin;
use heed::{Env, EnvOpenOptions};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

pub fn registry() -> Arc<Registry> {
    Arc::new(
        Registry::for_chain(
            Chain::Litecoin,
            &["ltc20".into(), "ltc_names".into(), "litemaps".into()],
        )
        .unwrap(),
    )
}

/// Store + Manifest der Referenz (start_height 0 wie in ihren synthetischen Tests)
pub struct Harness {
    env: Env,
    table: Table,
    dir: std::path::PathBuf,
    params: ChainParams,
    standard: Vec<String>,
    /// alle Ausgaenge der Testbloecke (Betrag), fuer `spent`
    outputs: std::cell::RefCell<HashMap<OutPoint, u64>>,
    tips: std::cell::RefCell<Vec<BlockRef>>,
    /// die ganze Tabelle vor jedem Block: die Datenbank hat keinen Rueckweg mehr (Nutzer 2026-12-06), die
    /// Reorg-Faelle der Referenz-Tests nehmen den Block hier im Test zurueck
    snapshots: std::cell::RefCell<Vec<Vec<(Vec<u8>, Vec<u8>)>>>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = self.env.clone().prepare_for_closing();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

pub fn store(network: Network) -> Harness {
    store_with(network, &registry())
}

pub fn store_with(network: Network, registry: &Registry) -> Harness {
    static N: AtomicU32 = AtomicU32::new(0);
    let dir = std::env::temp_dir().join(format!(
        "chaind-meta-{}-{}",
        N.fetch_add(1, Ordering::SeqCst),
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let env = unsafe { EnvOpenOptions::new().map_size(1 << 30).max_dbs(4).open(&dir) }.unwrap();
    let mut w = env.write_txn().unwrap();
    let table = Table::open_named(&env, &mut w, "ordmeta").unwrap();
    {
        // Store::open: die Index-Identitaet (wie OrdSink::open)
        let mut b = table.batch(&mut w, 0);
        crate::meta::routes::record_identity(&mut MetaBatch(&mut b, Chain::Litecoin.params(network))).unwrap();
    }
    w.commit().unwrap();
    Harness {
        env,
        table,
        dir,
        params: Chain::Litecoin.params(network),
        standard: registry
            .iter()
            .filter(|plugin| plugin.standard())
            .map(|plugin| plugin.info().id)
            .collect(),
        outputs: Default::default(),
        tips: Default::default(),
        snapshots: Default::default(),
    }
}

impl Harness {
    /// Store::commit
    pub fn commit<F>(&self, block: BlockRef, apply: F) -> Result<()>
    where
        F: FnOnce(&mut State<'_>) -> Result<BlockStats>,
    {
        self.commit_from(0, block, apply)
    }

    /// Store::commit mit Manifest-start_height (Wiedergabe-Untergrenze) wie in den Referenz-Tests mit eigenem Anker
    pub fn commit_from<F>(&self, start_height: u32, block: BlockRef, apply: F) -> Result<()>
    where
        F: FnOnce(&mut State<'_>) -> Result<BlockStats>,
    {
        let snapshot = self.rows();
        let mut w = self.env.write_txn().unwrap();
        {
            let mut b = self.table.batch(&mut w, block.height);
            let mut kv = MetaBatch(&mut b, self.params);
            crate::meta::store::commit(
                &mut kv,
                self.params,
                start_height,
                &self.standard,
                &block,
                |state| apply(state),
            )?;
        }
        w.commit().unwrap();
        self.tips.borrow_mut().push(block);
        self.snapshots.borrow_mut().push(snapshot);
        Ok(())
    }

    /// indexer::apply_block(_with_values): Betraege der Eingaenge aus den frueheren Testbloecken
    pub fn apply_block(
        &self,
        registry: &Registry,
        height: u32,
        block: &Block,
        wire_bytes: u64,
    ) -> Result<BlockStats> {
        let spent: Vec<Vec<Coin>> = block
            .txs
            .iter()
            .enumerate()
            .map(|(index, tx)| {
                if index == 0 {
                    return Vec::new();
                }
                tx.inputs
                    .iter()
                    .map(|input| Coin {
                        value: *self
                            .outputs
                            .borrow()
                            .get(&OutPoint {
                                txid: input.prevout.txid.0,
                                vout: input.prevout.vout,
                            })
                            .expect("test input spends a known output"),
                        height: 0,
                        coinbase: false,
                        pegout: false,
                        script: Vec::new(),
                    })
                    .collect()
            })
            .collect();
        let snapshot = self.rows();
        let mut w = self.env.write_txn().unwrap();
        let stats = {
            let mut b = self.table.batch(&mut w, height);
            let mut kv = MetaBatch(&mut b, self.params);
            crate::meta::indexer::apply_block(
                &mut kv,
                registry,
                self.params,
                height,
                block,
                &spent,
                wire_bytes,
            )?
        };
        w.commit().unwrap();
        for tx in &block.txs {
            for (vout, output) in tx.outputs.iter().enumerate() {
                self.outputs.borrow_mut().insert(
                    OutPoint {
                        txid: tx.txid.0,
                        vout: vout as u32,
                    },
                    output.value,
                );
            }
        }
        self.tips.borrow_mut().push(chain::block_ref(height, block));
        self.snapshots.borrow_mut().push(snapshot);
        Ok(stats)
    }


    /// InputValues::insert: Betrag eines Ausgangs, der in keinem Testblock steht
    pub fn fund(&self, outpoint: OutPoint, value: u64) {
        self.outputs.borrow_mut().insert(outpoint, value);
    }

    /// Store::state_hashes (Checkpoint = zuletzt eingetragener Block, Wiedergabe ab 0)
    pub fn state_hashes(
        &self,
        registry: &Registry,
        plugin: Option<&str>,
    ) -> Result<crate::meta::state_hash::HashReport> {
        let r = self.env.read_txn().unwrap();
        let read = crate::meta::view::MetaRead {
            table: &self.table,
            r: &r,
        };
        crate::meta::view::state_hashes(
            &read,
            registry,
            self.params,
            0,
            plugin,
            self.tips.borrow().last().cloned(),
            None,
        )
    }

    /// Manifest der Referenz (logischer Teil), fuer den Vergleich mit ihren Fixtures
    pub fn manifest(&self, registry: &Registry) -> serde_json::Value {
        serde_json::json!({
            "chain": registry.chain(),
            "network": self.params.network,
            "plugin_setup": registry.setup(),
            "plugins": registry.info(),
            "ruleset": crate::meta::config::RULESET,
            "schema": 4,
            "start_height": 0,
        })
    }

    /// Alle Ausgaenge einer Tx, die in keinem Testblock steht (sparse.rs: Eltern per RPC)
    pub fn fund_tx(&self, tx: &Transaction) {
        let txid = tx.compute_txid();
        for (vout, output) in tx.output.iter().enumerate() {
            self.fund(OutPoint { txid, vout: vout as u32 }, output.value);
        }
    }

    /// Store::state_hashes mit erwarteter Checkpoint-Hoehe/-Hash
    pub fn state_hashes_at(
        &self,
        registry: &Registry,
        plugin: Option<&str>,
        expected_height: Option<u32>,
        expected_hash: Option<&str>,
    ) -> Result<crate::meta::state_hash::HashReport> {
        let checkpoint = self.tips.borrow().last().cloned();
        crate::meta::error::ensure!(
            expected_height.is_none_or(|h| checkpoint.as_ref().is_some_and(|p| p.height == h))
                && expected_hash.is_none_or(|h| checkpoint.as_ref().is_some_and(|p| p.hash == h)),
            "checkpoint changed; request hashes again at a matching height and block hash"
        );
        self.state_hashes(registry, plugin)
    }

    pub fn tip(&self) -> Option<BlockRef> {
        self.tips.borrow().last().cloned()
    }
    /// Store::rollback_tip (Rueckweg des obersten Blocks)
    pub fn rollback_tip(&self) -> Result<()> {
        let height = self.tips.borrow().last().expect("no block to roll back").height;
        let mut w = self.env.write_txn().unwrap();
        {
            // die Pruefungen der Referenz (nur an der Spitze); den Zustand setzt danach der Schnappschuss
            let mut b = self.table.batch(&mut w, height);
            crate::meta::store::rollback(&mut MetaBatch(&mut b, self.params), height)?;
        }
        let snapshot = self.snapshots.borrow_mut().pop().expect("snapshot");
        self.tips.borrow_mut().pop();
        // nur die Zustandszeilen (frueher: Rueckweg); die Hilfstabellen unter AUX schrieb die Referenz ohne Rueckweg,
        // `rollback` oben hat sie wie dort zurueckgenommen
        let state = |k: &[u8], v: &[u8]| crate::meta::store::logical(k, v).unwrap().0.first() != Some(&crate::meta::store::AUX);
        let r: Vec<Vec<u8>> = self.table.iter_all(&w).unwrap().into_iter().filter(|(k, v)| state(k, v)).map(|(k, _)| k).collect();
        for k in r {
            self.table.delete_raw(&mut w, &k).unwrap();
        }
        for (k, v) in snapshot.into_iter().filter(|(k, v)| state(k, v)) {
            self.table.put_raw(&mut w, &k, &v).unwrap();
        }
        w.commit().unwrap();
        Ok(())
    }

    /// Die ganze Tabelle, wie gespeichert
    fn rows(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        let r = self.env.read_txn().unwrap();
        self.table.iter_all(&r).unwrap()
    }

    /// Lesen wie die Routen (ein Lese-Stand der Tabelle `meta`)
    pub fn ctx<R>(&self, registry: &Registry, f: impl FnOnce(&crate::meta::routes::Ctx<'_, '_, '_>) -> R) -> R {
        let r = self.env.read_txn().unwrap();
        let read = crate::meta::view::MetaRead {
            table: &self.table,
            r: &r,
        };
        f(&crate::meta::routes::Ctx {
            read: &read,
            registry,
            params: self.params,
        })
    }

    /// Store::backfill_activity_batch (eine Schreib-Transaktion; bei Fehler verworfen)
    pub fn backfill_activity_batch(&self, registry: &Registry, limit: usize) -> Result<bool> {
        let mut w = self.env.write_txn().unwrap();
        let done = {
            let mut b = self.table.batch(&mut w, 0);
            crate::meta::activity::backfill_activity_batch(
                &mut MetaBatch(&mut b, self.params),
                &registry.setup(),
                self.params,
                self.params.first_inscription(),
                limit,
            )?
        };
        w.commit().unwrap();
        Ok(done)
    }

    /// Store::address_activity
    pub fn address_activity(
        &self,
        registry: &Registry,
        plugin: &str,
        query: crate::meta::activity::ActivityQuery,
    ) -> Result<serde_json::Value> {
        self.ctx(registry, |ctx| {
            crate::meta::activity::address_activity(
                ctx.read,
                &registry.setup(),
                self.params,
                self.params.first_inscription(),
                plugin,
                query,
            )
        })
    }

    /// Store::token_query
    pub fn token_query(
        &self,
        registry: &Registry,
        plugin: &str,
        kind: &str,
        query: crate::meta::activity::tokens::TokenQuery,
    ) -> Result<serde_json::Value> {
        self.ctx(registry, |ctx| {
            crate::meta::activity::tokens::token_query(ctx.read, &registry.setup(), self.params, plugin, kind, query)
        })
    }

    /// Store::status (wie die RPC-Methode ordmeta_status, Kettenspitze = eingetragene Spitze)
    pub fn status(&self, registry: &Registry) -> Result<serde_json::Value> {
        let r = self.env.read_txn().unwrap();
        let (undo_blocks, undo_bytes, undo_start_height) = (0, 0, None);
        let runtime = crate::meta::routes::Runtime {
            source_tip: self.tip().map_or(0, |t| t.height),
            undo_blocks,
            undo_bytes,
            undo_start_height,
            undo_retention_blocks: 0,
            database_bytes: self.env.real_disk_size().unwrap(),
            total_rows: self.table.len(&r).unwrap(),
        };
        drop(r);
        self.ctx(registry, |ctx| crate::meta::routes::status(ctx, &runtime))
    }

    /// Die eingetragene Spitze (Store::tip, Tabelle blocks)
    pub fn indexed_tip(&self) -> Option<BlockRef> {
        let r = self.env.read_txn().unwrap();
        let read = crate::meta::view::MetaRead {
            table: &self.table,
            r: &r,
        };
        crate::meta::store::tip(&read).unwrap().map(|s| s.block)
    }

    fn all(&self) -> Vec<(Vec<u8>, Vec<u8>)> {
        let r = self.env.read_txn().unwrap();
        let read = crate::meta::view::MetaRead { table: &self.table, r: &r };
        let mut all: Vec<_> = read
            .prefix(b"")
            .unwrap()
            .into_iter()
            // nur STATE der Referenz: die Hilfstabellen (blocks, activity, ...) unter AUX nicht
            .filter(|(k, _)| k.first() != Some(&crate::meta::store::AUX))
            .collect();
        all.sort();
        all
    }

    pub fn query_bytes(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.all().into_iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// Store::query_json
    pub fn query_json(&self, key: &[u8]) -> Result<Option<serde_json::Value>> {
        self.query_bytes(key)
            .map(|value| Ok(serde_json::from_slice(&value)?))
            .transpose()
    }

    /// Store::snapshot_hash: sha256 ueber alle logischen Paare in Schluessel-Reihenfolge
    pub fn snapshot_hash(&self) -> Result<String> {
        use sha2::{Digest, Sha256};
        let mut engine = Sha256::new();
        for (key, value) in self.all() {
            engine.update((key.len() as u64).to_le_bytes());
            engine.update(&key);
            engine.update((value.len() as u64).to_le_bytes());
            engine.update(&value);
        }
        Ok(hex::encode(engine.finalize()))
    }
}

pub fn reference(height: u32, previous: &str, branch: u8) -> BlockRef {
    BlockRef {
        height,
        hash: if height == 0 {
            Network::Mainnet.genesis().into()
        } else {
            sha256d(format!("{branch}:{height}").as_bytes()).to_hex()
        },
        previous_hash: previous.into(),
        timestamp: height,
    }
}
pub fn owner(tag: u8) -> Owner {
    chain::owner(&script(tag), Network::Mainnet)
}
pub fn script(tag: u8) -> Vec<u8> {
    let mut bytes = vec![0, 20];
    bytes.extend([tag; 20]);
    bytes
}

/// bitcoin::TxOut
#[derive(Clone)]
pub struct TxOut {
    pub value: u64,
    pub script_pubkey: Vec<u8>,
}
pub fn output(value: u64, tag: u8) -> TxOut {
    TxOut {
        value,
        script_pubkey: script(tag),
    }
}

/// bitcoin::Transaction vor dem Serialisieren (Witness laesst sich noch setzen); `tx()` = die echte Tx
#[derive(Clone)]
pub struct Transaction {
    pub input: Vec<TxIn>,
    pub output: Vec<TxOut>,
}
#[derive(Clone)]
pub struct TxIn {
    pub previous_output: OutPoint,
    pub script_sig: Vec<u8>,
    pub witness: Witness,
}
impl Transaction {
    pub fn tx(&self) -> Tx {
        let compact = |v: &mut Vec<u8>, n: usize| arcade_chain::encode::write_varint(v, n as u64);
        let segwit = self.input.iter().any(|i| !i.witness.0.is_empty());
        let mut v = 2i32.to_le_bytes().to_vec();
        if segwit {
            v.extend([0, 1]);
        }
        compact(&mut v, self.input.len());
        for input in &self.input {
            v.extend(input.previous_output.txid);
            v.extend(input.previous_output.vout.to_le_bytes());
            compact(&mut v, input.script_sig.len());
            v.extend(&input.script_sig);
            v.extend(0xffff_ffffu32.to_le_bytes());
        }
        compact(&mut v, self.output.len());
        for output in &self.output {
            v.extend(output.value.to_le_bytes());
            compact(&mut v, output.script_pubkey.len());
            v.extend(&output.script_pubkey);
        }
        if segwit {
            for input in &self.input {
                compact(&mut v, input.witness.0.len());
                for element in &input.witness.0 {
                    compact(&mut v, element.len());
                    v.extend(element);
                }
            }
        }
        v.extend(0u32.to_le_bytes());
        Tx::parse(&v).unwrap()
    }
    pub fn compute_txid(&self) -> [u8; 32] {
        self.tx().txid.0
    }
}
pub fn coinbase(height: u32, outputs: Vec<TxOut>) -> Transaction {
    Transaction {
        input: vec![TxIn {
            previous_output: OutPoint {
                txid: [0; 32],
                vout: u32::MAX,
            },
            script_sig: height.to_le_bytes().to_vec(),
            witness: Witness::new(),
        }],
        output: outputs,
    }
}
pub fn transaction(inputs: Vec<(OutPoint, Option<&str>)>, outputs: Vec<TxOut>) -> Transaction {
    Transaction {
        input: inputs
            .into_iter()
            .map(|(previous_output, body)| TxIn {
                previous_output,
                script_sig: Vec::new(),
                witness: body.map(witness).unwrap_or_default(),
            })
            .collect(),
        output: outputs,
    }
}
pub fn witness(body: &str) -> Witness {
    let script = Builder::new()
        .push_opcode(0x00) // push_int(0)
        .push_opcode(OP_IF)
        .push_slice(b"ord")
        .push_slice([1])
        .push_slice(b"text/plain")
        .push_opcode(0x00) // push_int(0)
        .push_slice(body.as_bytes())
        .push_opcode(OP_ENDIF)
        .into_script();
    Witness::from_slice(&[vec![], script.into_bytes(), vec![0xc0; 33]])
}
/// Testblock (Zeit/Nonce = Hoehe), Block-Id = sha256d(Kopf)
pub fn block(previous: Hash256, height: u32, transactions: Vec<Transaction>) -> Block {
    let txs: Vec<Tx> = transactions.iter().map(Transaction::tx).collect();
    let header = arcade_chain::header::Header {
        version: 1,
        prev: previous,
        merkle_root: arcade_chain::hash::merkle_root(&txs.iter().map(|tx| tx.txid).collect::<Vec<_>>()),
        time: height,
        bits: 0x207fffff,
        nonce: height,
    };
    Block {
        id: sha256d(&header.encode()),
        header,
        auxpow: None,
        txs,
        sig: None,
        extra: Vec::new(),
    }
}
/// common/mod.rs genesis(): der echte Litecoin-Genesis-Block (fixtures/genesis.hex), fuer Testnet/Regtest mit deren
/// Kopf-Feldern; die Block-Id ist dann der Genesis-Hash des Netzes
pub fn genesis(network: Network) -> Block {
    let bytes = hex::decode(include_str!("fixtures/genesis.hex").trim()).unwrap();
    let mut block = Block::parse(&bytes).unwrap();
    match network {
        Network::Mainnet => {}
        Network::Testnet => {
            block.header.time = 1486949366;
            block.header.nonce = 293345;
        }
        Network::Regtest => {
            block.header.time = 1296688602;
            block.header.nonce = 0;
            block.header.bits = 0x207fffff;
        }
    }
    block.id = sha256d(&block.header.encode());
    assert_eq!(chain::block_ref(0, &block).hash, network.genesis());
    block
}
pub fn event(id: u32, body: Option<&str>, owner: Option<Owner>) -> InscriptionEvent {
    let created = body.is_some();
    InscriptionEvent {
        transfer_id: None,
        parent_id: None,
        destination: owner.clone(),
        inscription: Inscription {
            id: format!("{id:064x}i0"),
            sequence: id as u64,
            number: id as i64,
            height: 0,
            transaction_index: id,
            envelope_index: 0,
            cursed: false,
            vindicated: false,
            owner,
            location: Location::Output {
                outpoint: format!("{id:064x}:0"),
                offset: 0,
            },
        },
        transaction: format!("{:064x}", id + 1000),
        created,
        sent_as_fee: false,
        content_type: created.then(|| "text/plain".into()),
        content_encoding: None,
        body: body.map(|body| body.as_bytes().to_vec()),
    }
}
