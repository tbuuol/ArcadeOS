//! tests/unit/api_protocols.rs (ord-metaprotocols 0.1.1), Litecoin-Teil. Nicht hier: die Bitcoin-Faelle (brc-20, bns,
//! sats), der clap-Alias "opi-classic", die redb-Umkopie (storage_copy::migrate) und die HTTP-API (axum).
use super::*;
use crate::meta::config::ProtocolProfile;
use serde_json::{json, Value};

fn setup(chain: Chain) -> (Harness, Arc<Registry>) {
    let registry = Arc::new(
        Registry::with_profile(chain, Network::Regtest, &[], ProtocolProfile::Standard).unwrap(),
    );
    let store = store_with(Network::Regtest, &registry);
    (store, registry)
}
fn block(chain: Chain, height: u32, previous: &str, branch: u8) -> BlockRef {
    let mut block = reference(height, previous, branch);
    if height == 0 {
        block.hash = chain.params(Network::Regtest).genesis();
    }
    block
}
fn hashes(store: &Harness, id: &str, height: u32) -> Value {
    store
        .query_json(format!("opi/{id}/hash/{height:010}").as_bytes())
        .unwrap()
        .unwrap()
}
fn sha(rows: &[String]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(rows.join("|").as_bytes()))
}

#[test]
fn fee_release_precedes_later_token_operations_in_the_same_block() {
    use crate::meta::plugins::tokens::Balance;
    let (store, registry) = setup(Chain::Litecoin);
    let genesis = genesis(Network::Regtest);
    store.apply_block(&registry, 0, &genesis, 0).unwrap();
    let mut previous = genesis.id;
    let mut note = None;
    for (height, body) in [
        (
            1,
            r#"{"p":"ltc-20","op":"deploy","tick":"TEST","max":"100","dec":"0"}"#,
        ),
        (2, r#"{"p":"ltc-20","op":"mint","tick":"TEST","amt":"80"}"#),
        (
            3,
            r#"{"p":"ltc-20","op":"transfer","tick":"TEST","amt":"30"}"#,
        ),
    ] {
        let input = OutPoint {
            txid: [height as u8; 32],
            vout: 0,
        };
        store.fund(input, 100);
        let tx = transaction(vec![(input, Some(body))], vec![output(100, 1)]);
        if height == 3 {
            note = Some(OutPoint {
                txid: tx.compute_txid(),
                vout: 0,
            });
        }
        let block = super::block(
            previous,
            height,
            vec![
                coinbase(height, vec![output(Network::Regtest.subsidy(height), 9)]),
                tx,
            ],
        );
        store.apply_block(&registry, height, &block, 0).unwrap();
        previous = block.id;
    }
    let note = note.unwrap();
    let fees = transaction(vec![(note, None)], vec![]);
    let input = OutPoint {
        txid: [4; 32],
        vout: 0,
    };
    store.fund(input, 100);
    let next = transaction(
        vec![(
            input,
            Some(r#"{"p":"ltc-20","op":"transfer","tick":"TEST","amt":"80"}"#),
        )],
        vec![output(100, 1)],
    );
    let block = super::block(
        previous,
        4,
        vec![
            coinbase(4, vec![output(Network::Regtest.subsidy(4) + 100, 9)]),
            fees,
            next,
        ],
    );
    store.apply_block(&registry, 4, &block, 0).unwrap();
    let balance: Balance = serde_json::from_value(
        store
            .query_json(format!("plugin/ltc20/balance/test/{}", owner(1).script).as_bytes())
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(balance.available.0, 0);
    assert_eq!(balance.reserved.0, 80);
    assert_eq!(hashes(&store, "ltc20", 4)["event_count"], 2);
    let fee = store
        .query_json(b"opi/ltc20/activity/0000000004/0000000000")
        .unwrap()
        .unwrap();
    assert_eq!(fee["using_tx_id"], "4:1");
    let report = store.state_hashes(&registry, None).unwrap();
    assert_eq!(report.engine.unwrap().schema, "opi-inscription-engine-v1");
}

#[test]
fn upstream_reference_vectors_and_amount_boundaries() {
    let fixture: Value = serde_json::from_str(include_str!("fixtures/event-hashes.json")).unwrap();
    assert_eq!(fixture["revision"], crate::meta::event_hash::REVISION);
    for vector in fixture["vectors"].as_array().unwrap() {
        let mut stream = crate::meta::event_hash::Stream::default();
        for row in vector["rows"].as_array().unwrap() {
            stream.push(row.as_str().unwrap().as_bytes());
        }
        let hash = stream.finish();
        assert_eq!(hash, vector["block_event_hash"]);
        assert_eq!(crate::meta::event_hash::cumulative(None, &hash), hash);
        assert_eq!(
            crate::meta::event_hash::cumulative(Some(&hash), &hash),
            vector["second_cumulative_event_hash"]
        );
    }
    for (amount, decimals, expected) in [
        (1, 0, "1"),
        (1, 2, "0.01"),
        (100, 2, "1.00"),
        (1, 18, "0.000000000000000001"),
    ] {
        assert_eq!(crate::meta::event_hash::decimal(amount, decimals), expected);
    }
    assert_eq!(
        crate::meta::event_hash::scaled(u64::MAX as u128, 0).unwrap(),
        (u64::MAX as u128) * 10u128.pow(18)
    );
    assert!(crate::meta::event_hash::scaled(u128::MAX, 0).is_err());
    assert!(
        crate::meta::event_hash::sort_key("\u{10000}") < crate::meta::event_hash::sort_key("\u{e000}")
    );
}

#[test]
fn all_chains_emit_exact_classic_events_and_reorg_hashes_atomically() {
    for chain in [Chain::Litecoin] {
        let (store, registry) = setup(chain);
        let tag = chain.token_profile().1;
        let token = chain.token_profile().0;
        let maps = chain.map_profile().0;
        let b0 = block(chain, 0, "", 0);
        let deploy = event(
            1,
            Some(&format!(
                r#"{{"p":"{tag}","op":"deploy","tick":"TEST","max":"100","dec":"2"}}"#
            )),
            Some(owner(1)),
        );
        let mint = event(
            2,
            Some(&format!(
                r#"{{"p":"{tag}","op":"mint","tick":"tEsT","amt":"80"}}"#
            )),
            Some(owner(1)),
        );
        let transfer = event(
            3,
            Some(&format!(
                r#"{{"p":"{tag}","op":"transfer","tick":"TeST","amt":"30"}}"#
            )),
            Some(owner(1)),
        );
        store
            .commit(b0.clone(), |state| {
                for e in [&deploy, &mint, &transfer] {
                    registry.apply(&b0, e, state)?;
                }
                registry.apply(
                    &b0,
                    &event(
                        4,
                        Some(&format!("0{}", chain.map_profile().1)),
                        Some(owner(1)),
                    ),
                    state,
                )?;
                Ok(BlockStats::default())
            })
            .unwrap();
        let script = owner(1).script;
        let rows = vec![
            format!(
                "deploy-inscribe;{};{script};test;TEST;100.00;2;100.00;false",
                deploy.inscription.id
            ),
            format!(
                "mint-inscribe;{};{script};test;tEsT;80.00;",
                mint.inscription.id
            ),
            format!(
                "transfer-inscribe;{};{script};test;TeST;30.00",
                transfer.inscription.id
            ),
        ];
        let first = hashes(&store, token, 0);
        assert_eq!(first["block_event_hash"], sha(&rows));
        assert_eq!(first["cumulative_event_hash"], first["block_event_hash"]);
        assert_eq!(
            hashes(&store, maps, 0)["block_event_hash"],
            sha(&[format!("inscribe;{:064x}i0;0", 4)])
        );
        let b1 = block(chain, 1, &b0.hash, 0);
        let mut moved = transfer.clone();
        moved.created = false;
        moved.body = None;
        moved.inscription.owner = Some(owner(2));
        moved.destination = Some(owner(2));
        store
            .commit(b1.clone(), |state| {
                registry.apply(&b1, &moved, state)?;
                Ok(BlockStats::default())
            })
            .unwrap();
        let second = hashes(&store, token, 1);
        assert_eq!(
            second["block_event_hash"],
            sha(&[format!(
                "transfer-transfer;{};{script};{};test;TeST;30.00",
                transfer.inscription.id,
                owner(2).script
            )])
        );
        assert_eq!(hashes(&store, maps, 1)["block_event_hash"], sha(&[]));
        // Pinned before the public profile/module rename: metadata, logical
        // commitments and raw stored state must all remain identical.
        let fixture: Value = serde_json::from_str(include_str!("fixtures/event-hashes.json")).unwrap();
        let mut report = serde_json::to_value(store.state_hashes(&registry, None).unwrap()).unwrap();
        report
            .as_object_mut()
            .unwrap()
            .remove("application_version");
        let contract = json!({"manifest":store.manifest(&registry),"report":report,"storage_hash":store.snapshot_hash().unwrap()});
        assert_eq!(
            contract,
            fixture["identities"][serde_json::to_value(chain).unwrap().as_str().unwrap()]
        );
        let state_before = store.snapshot_hash().unwrap();
        assert_eq!(hashes(&store, token, 1), second);
        store.rollback_tip().unwrap();
        assert!(store
            .query_json(format!("opi/{token}/hash/0000000001").as_bytes())
            .unwrap()
            .is_none());
        store
            .commit(b1.clone(), |state| {
                registry.apply(&b1, &moved, state)?;
                Ok(BlockStats::default())
            })
            .unwrap();
        assert_eq!(state_before, store.snapshot_hash().unwrap());
        store.rollback_tip().unwrap();
        moved.sent_as_fee = true;
        let fork = block(chain, 1, &b0.hash, 1);
        store
            .commit(fork.clone(), |state| {
                registry.apply(&fork, &moved, state)?;
                Ok(BlockStats::default())
            })
            .unwrap();
        assert_ne!(
            hashes(&store, token, 1)["cumulative_event_hash"],
            second["cumulative_event_hash"]
        );
        assert_eq!(hashes(&store, token, 0), first);
    }
}
