//! tests/sparse.rs (ord-metaprotocols 0.1.1), Engine-Teil. Die Referenz holt die Betraege der Eingaenge per RPC (Eltern-
//! Txs, `source`); hier kommen sie wie in chaind aus den ausgegebenen Muenzen (`fund_tx` = Eltern bekannt). Nicht hier:
//! Download-Zaehler/RPC-Anfragen, der Fall "fehlende Eltern-Tx" (chaind kennt jede ausgegebene Muenze) und
//! incorrect_historical_transaction_cannot_advance_state (Txid-Pruefung der RPC-Antwort).
use super::*;
use crate::meta::{
    plugins::names::Registration,
    types::coin_key,
};

fn fresh() -> Harness {
    store(Network::Mainnet)
}

fn prevout(tx: &Transaction, vout: u32) -> OutPoint {
    OutPoint {
        txid: tx.compute_txid(),
        vout,
    }
}

fn registration(store: &Harness, name: &str) -> Registration {
    serde_json::from_value(
        store
            .query_json(format!("plugin/ltc_names/name/{name}").as_bytes())
            .unwrap()
            .unwrap(),
    )
    .unwrap()
}

fn mainnet_genesis() -> Hash256 {
    Hash256::from_hex(Network::Mainnet.genesis()).unwrap()
}

#[test]
fn starts_at_inscription_height_and_ignores_plain_outputs_with_same_block_spends() {
    let store = fresh();
    let empty = store.snapshot_hash().unwrap();
    let funding = coinbase(1, vec![output(100, 1), output(200, 2)]);
    let unrelated_funding = coinbase(2, vec![output(1000, 3)]);
    let unrelated = transaction(
        vec![(prevout(&unrelated_funding, 0), None)],
        vec![output(999, 4)],
    );
    let reveal = transaction(
        vec![(prevout(&funding, 0), Some("alice.ltc"))],
        vec![output(100, 5)],
    );
    let moved = transaction(
        vec![(prevout(&funding, 1), None), (prevout(&reveal, 0), None)],
        vec![output(200, 6), output(100, 7)],
    );
    let height = Network::Mainnet.first_inscription();
    let block = block(
        mainnet_genesis(),
        height,
        vec![
            coinbase(
                height,
                vec![output(Network::Mainnet.subsidy(height) + 1, 8)],
            ),
            unrelated.clone(),
            reveal.clone(),
            moved.clone(),
        ],
    );
    store.fund_tx(&funding);
    store.fund_tx(&unrelated_funding);
    store.fund_tx(&unrelated);
    store.fund_tx(&reveal);
    let stats = store.apply_block(&registry(), height, &block, 0).unwrap();
    assert_eq!(stats.inscriptions, 1);
    let record = registration(&store, "alice.ltc");
    assert_eq!(
        record.inscription.owner.unwrap().script,
        hex::encode(script(7))
    );
    assert!(matches!(
        record.inscription.location,
        Location::Output { offset: 0, .. }
    ));
    let keys = [
        prevout(&funding, 0),
        prevout(&funding, 1),
        prevout(&unrelated, 0),
        prevout(&reveal, 0),
        prevout(&moved, 0),
        prevout(&moved, 1),
    ]
    .map(coin_key);
    let stored: Vec<_> = keys.iter().map(|key| store.query_bytes(key)).collect();
    assert!(stored[..5].iter().all(Option::is_none));
    assert!(stored[5].is_some());
    let expected = store.snapshot_hash().unwrap();
    store.rollback_tip().unwrap();
    assert_eq!(store.snapshot_hash().unwrap(), empty);
    assert!(store.tip().is_none());
    store.apply_block(&registry(), height, &block, 0).unwrap();
    assert_eq!(store.snapshot_hash().unwrap(), expected);
}

#[test]
fn fee_inscription_resolves_preceding_plain_transaction_fee_and_commits_once() {
    let store = fresh();
    let funding = coinbase(1, vec![output(100, 1)]);
    let unrelated_funding = coinbase(2, vec![output(200, 2)]);
    let plain = transaction(
        vec![(prevout(&unrelated_funding, 0), None)],
        vec![output(150, 3)],
    );
    let reveal = transaction(
        vec![(prevout(&funding, 0), Some("fees.ltc"))],
        vec![output(0, 4)],
    );
    let height = Network::Mainnet.first_inscription();
    let block = block(
        mainnet_genesis(),
        height,
        vec![
            coinbase(
                height,
                vec![
                    output(Network::Mainnet.subsidy(height) + 50, 5),
                    output(100, 6),
                ],
            ),
            plain,
            reveal,
        ],
    );
    store.fund_tx(&funding);
    store.fund_tx(&unrelated_funding);
    store.apply_block(&registry(), height, &block, 0).unwrap();
    let record = registration(&store, "fees.ltc");
    assert_eq!(
        record.inscription.owner.unwrap().script,
        hex::encode(script(6))
    );
    assert_eq!(record.inscription.sequence, 0);
    assert!(matches!(
        record.inscription.location,
        Location::Output { offset: 0, .. }
    ));
}

#[test]
fn unrelated_inscriptions_keep_occupancy_for_reinscription_validity() {
    let store = fresh();
    let funding = coinbase(1, vec![output(100, 1)]);
    let first = transaction(
        vec![(prevout(&funding, 0), Some("unrelated content"))],
        vec![output(100, 2)],
    );
    let height = Network::Mainnet.first_inscription();
    let first_block = block(
        mainnet_genesis(),
        height,
        vec![
            coinbase(height, vec![output(Network::Mainnet.subsidy(height), 3)]),
            first.clone(),
        ],
    );
    store.fund_tx(&funding);
    store.apply_block(&registry(), height, &first_block, 0).unwrap();
    let second = transaction(
        vec![(prevout(&first, 0), Some("alice.ltc"))],
        vec![output(100, 4)],
    );
    let second_block = block(
        first_block.id,
        height + 1,
        vec![
            coinbase(
                height + 1,
                vec![output(Network::Mainnet.subsidy(height + 1), 5)],
            ),
            second,
        ],
    );
    store.apply_block(&registry(), height + 1, &second_block, 0).unwrap();
    assert!(store
        .query_json(b"plugin/ltc_names/name/alice.ltc")
        .unwrap()
        .is_none());
}

#[test]
fn ltc20_starts_empty_and_settles_only_the_first_sparse_transfer() {
    let store = fresh();
    let funding = coinbase(1, vec![output(100, 1), output(100, 1), output(100, 1)]);
    let deploy = transaction(
        vec![(
            prevout(&funding, 0),
            Some(r#"{"p":"ltc-20","op":"deploy","tick":"coin","max":"100","dec":"0"}"#),
        )],
        vec![output(100, 1)],
    );
    let mint = transaction(
        vec![(
            prevout(&funding, 1),
            Some(r#"{"p":"ltc-20","op":"mint","tick":"coin","amt":"100"}"#),
        )],
        vec![output(100, 1)],
    );
    let transfer = transaction(
        vec![(
            prevout(&funding, 2),
            Some(r#"{"p":"ltc-20","op":"transfer","tick":"coin","amt":"40"}"#),
        )],
        vec![output(100, 1)],
    );
    let moved = transaction(vec![(prevout(&transfer, 0), None)], vec![output(100, 2)]);
    let again = transaction(vec![(prevout(&moved, 0), None)], vec![output(100, 1)]);
    let height = Network::Mainnet.first_inscription();
    let block = block(
        mainnet_genesis(),
        height,
        vec![
            coinbase(height, vec![output(Network::Mainnet.subsidy(height), 3)]),
            deploy,
            mint,
            transfer.clone(),
            moved.clone(),
            again,
        ],
    );
    store.fund_tx(&funding);
    store.fund_tx(&transfer);
    store.fund_tx(&moved);
    assert!(store
        .query_json(b"plugin/ltc20/token/coin")
        .unwrap()
        .is_none());
    store.apply_block(&registry(), height, &block, 0).unwrap();
    for (owner, amount) in [(1, "60"), (2, "40")] {
        let key = format!("plugin/ltc20/balance/coin/{}", hex::encode(script(owner)));
        let balance = store.query_json(key.as_bytes()).unwrap().unwrap();
        assert_eq!(balance["available"], amount);
        assert_eq!(balance["reserved"], "0");
    }
    let expected = store.snapshot_hash().unwrap();
    store.rollback_tip().unwrap();
    assert!(store
        .query_json(b"plugin/ltc20/token/coin")
        .unwrap()
        .is_none());
    store.apply_block(&registry(), height, &block, 0).unwrap();
    assert_eq!(store.snapshot_hash().unwrap(), expected);
}
