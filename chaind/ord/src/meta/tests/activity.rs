//! tests/activity.rs der Referenz. E2 (nur Litecoin): wo sie Bitcoin nimmt (brc20/bns/bitmaps), hier ltc20/ltc_names/
//! litemaps; die Schleife ueber alle Ketten nur fuer Litecoin. Erwartete Zahlen, die an Bitcoin haengen, sind
//! angemerkt (bns nimmt dort auch den Kartennamen 0.bitmap an, ltc_names nur .ltc). Die HTTP-Tests laufen ueber die
//! RPC-Methoden (rpc.rs: Abfrage-Struktur und Fehlerklassen); "Wiederoeffnen" ist hier derselbe Speicher.
use super::*;
use crate::meta::{
    activity::{ActivityQuery, Order},
    config::ProtocolProfile,
};
use serde_json::{json, Value};

fn setup(chain: Chain) -> (Harness, Arc<Registry>) {
    let registry = Arc::new(
        Registry::with_profile(chain, Network::Regtest, &[], ProtocolProfile::Standard).unwrap(),
    );
    (store_with(Network::Regtest, &registry), registry)
}
fn ready(store: &Harness, registry: &Registry, batch: usize) {
    for _ in 0..100 {
        if store.backfill_activity_batch(registry, batch).unwrap() {
            return;
        }
    }
    panic!("activity backfill did not finish");
}
fn block(store: &Harness, height: u32, branch: u8) -> BlockRef {
    let previous = store
        .indexed_tip()
        .map(|b| b.hash)
        .unwrap_or_else(|| "0".repeat(64));
    let mut b = reference(height, &previous, branch);
    if height == 0 {
        b.hash = Network::Regtest.genesis().into();
    }
    b
}
fn commit(store: &Harness, registry: &Registry, height: u32, events: &[InscriptionEvent], branch: u8) {
    let b = block(store, height, branch);
    store
        .commit(b.clone(), |state| {
            for event in events {
                registry.apply(&b, event, state)?;
            }
            Ok(BlockStats::default())
        })
        .unwrap();
}
fn history(store: &Harness, registry: &Registry) {
    let chain = registry.chain();
    let tag = chain.token_profile().1;
    commit(store, registry, 0, &[], 1);
    let deploy = |id, tick: &str| {
        event(
            id,
            Some(&json!({"p":tag,"op":"deploy","tick":tick,"max":"1000","dec":"0"}).to_string()),
            Some(owner(1)),
        )
    };
    commit(store, registry, 1, &[deploy(10, "TEST"), deploy(11, "OTHR")], 1);
    let mint = |id, tick: &str, amount: &str| {
        event(
            id,
            Some(&json!({"p":tag,"op":"mint","tick":tick,"amt":amount}).to_string()),
            Some(owner(1)),
        )
    };
    let mut events = vec![mint(12, "TEST", "80"), mint(13, "OTHR", "50")];
    if let Some((_, suffix)) = chain.name_profile() {
        events.push(event(20, Some(&format!("alice{suffix}")), Some(owner(1))));
    }
    events.push(event(21, Some(&format!("0{}", chain.map_profile().1)), Some(owner(1))));
    commit(store, registry, 2, &events, 1);
    let mut events = vec![event(
        30,
        Some(&json!({"p":tag,"op":"transfer","tick":"TEST","amt":"30"}).to_string()),
        Some(owner(1)),
    )];
    if chain.name_profile().is_some() {
        events.push(event(20, None, Some(owner(2))));
    }
    events.push(event(21, None, Some(owner(2))));
    commit(store, registry, 3, &events, 1);
    commit(store, registry, 4, &[event(30, None, Some(owner(2)))], 1);
}
fn query(script: u8, ticker: Option<&str>) -> ActivityQuery {
    ActivityQuery {
        pkscript: Some(owner(script).script),
        ticker: ticker.map(str::to_owned),
        ..Default::default()
    }
}
fn data(value: &Value) -> &Vec<Value> {
    value["data"].as_array().unwrap()
}

#[test]
fn token_backfill_is_complete_resumable_and_hash_neutral_on_every_chain() {
    for chain in [Chain::Litecoin] {
        let (store, registry) = setup(chain);
        history(&store, &registry);
        let snapshot = store.snapshot_hash().unwrap();
        let roots = serde_json::to_value(store.state_hashes(&registry, None).unwrap()).unwrap();
        assert!(!store.backfill_activity_batch(&registry, 1).unwrap());
        assert!(store
            .address_activity(&registry, chain.token_profile().0, query(1, Some("TEST")))
            .unwrap_err()
            .to_string()
            .contains("incomplete"));
        ready(&store, &registry, 1);
        ready(&store, &registry, 1); // Reopening/preparation cannot duplicate events.
        let id = chain.token_profile().0;
        let all = store.address_activity(&registry, id, ActivityQuery::default()).unwrap();
        assert_eq!(data(&all).len(), 6);
        assert_eq!(all["coverage"]["complete_for_requested_range"], true);
        let sender = store.address_activity(&registry, id, query(1, Some("TeSt"))).unwrap();
        assert_eq!(data(&sender).len(), 4);
        assert_eq!(
            data(&sender)
                .iter()
                .map(|v| v["action"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["deploy", "mint", "transfer-inscribe", "transfer-settle"]
        );
        let recipient = store.address_activity(&registry, id, query(2, Some("test"))).unwrap();
        assert_eq!(data(&recipient).len(), 1);
        assert_eq!(recipient["data"][0]["amount"], "30");
        for tag in [1, 2] {
            let activity = store.address_activity(&registry, id, query(tag, Some("test"))).unwrap();
            let mut available = 0i128;
            let mut reserved = 0i128;
            for row in data(&activity) {
                for participant in row["participants"].as_array().unwrap() {
                    if participant["pkscript"] == owner(tag).script {
                        available += participant["available_delta"].as_str().unwrap().parse::<i128>().unwrap();
                        reserved += participant["reserved_delta"].as_str().unwrap().parse::<i128>().unwrap();
                    }
                }
            }
            let balance = store
                .query_json(format!("plugin/{id}/balance/test/{}", owner(tag).script).as_bytes())
                .unwrap()
                .unwrap();
            assert_eq!(available.to_string(), balance["available"]);
            assert_eq!(reserved.to_string(), balance["reserved"]);
        }
        let ticker = store
            .address_activity(
                &registry,
                id,
                ActivityQuery {
                    ticker: Some("test".into()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(data(&ticker).len(), 4);
        assert_eq!(data(&store.address_activity(&registry, id, query(99, None)).unwrap()).len(), 0);
        assert_eq!(store.snapshot_hash().unwrap(), snapshot);
        assert_eq!(serde_json::to_value(store.state_hashes(&registry, None).unwrap()).unwrap(), roots);
        let (live, live_registry) = setup(chain);
        ready(&live, &live_registry, 2);
        history(&live, &live_registry);
        assert_eq!(live.snapshot_hash().unwrap(), snapshot);
        assert_eq!(
            live.address_activity(&live_registry, id, ActivityQuery::default()).unwrap()["data"],
            all["data"]
        );
        assert_eq!(serde_json::to_value(live.state_hashes(&live_registry, None).unwrap()).unwrap(), roots);
        assert_eq!(store.status(&registry).unwrap()["index"]["database_rows"]["activity_events"], 6);
        let maps = store.address_activity(&registry, chain.map_profile().0, query(1, None)).unwrap();
        assert!(data(&maps).is_empty());
        assert_eq!(maps["coverage"]["from_height"], 5);
        assert_eq!(maps["coverage"]["complete_for_requested_range"], false);
        commit(&store, &registry, 5, &[event(21, None, Some(owner(3)))], 1);
        let maps = store
            .address_activity(
                &registry,
                chain.map_profile().0,
                ActivityQuery {
                    from_height: Some(5),
                    ..query(3, None)
                },
            )
            .unwrap();
        assert_eq!(data(&maps).len(), 1);
        assert_eq!(maps["coverage"]["complete_for_requested_range"], true);
    }
}

#[test]
fn missing_token_history_stops_backfill_instead_of_claiming_complete_coverage() {
    let (store, registry) = setup(Chain::Litecoin);
    history(&store, &registry);
    let b = block(&store, 5, 1);
    store
        .commit(b, |state| {
            state.remove(b"plugin/ltc20/history/0000000002/0000000000")?;
            Ok(BlockStats::default())
        })
        .unwrap();
    assert!(store
        .backfill_activity_batch(&registry, 100)
        .unwrap_err()
        .to_string()
        .contains("source history is missing"));
    assert!(store.address_activity(&registry, "ltc20", ActivityQuery::default()).is_err());
}

#[test]
fn missing_accepted_events_are_detected_even_when_an_entire_block_is_absent() {
    for removed in [
        vec!["0000000002/0000000000"],
        vec!["0000000002/0000000000", "0000000002/0000000001"],
        vec!["0000000004/0000000000"],
    ] {
        let (store, registry) = setup(Chain::Litecoin);
        history(&store, &registry);
        let b = block(&store, 5, 1);
        store
            .commit(b, |state| {
                for position in &removed {
                    state.remove(format!("opi/ltc20/activity/{position}").as_bytes())?;
                }
                Ok(BlockStats::default())
            })
            .unwrap();
        assert!(
            store.backfill_activity_batch(&registry, 100).is_err(),
            "missing source events must fail closed"
        );
        assert!(store.address_activity(&registry, "ltc20", ActivityQuery::default()).is_err());
    }
}

#[test]
fn address_pagination_survives_new_blocks_binds_filters_and_rejects_reorgs() {
    let (store, registry) = setup(Chain::Litecoin);
    ready(&store, &registry, 2);
    history(&store, &registry);
    let mut q = query(1, Some("test"));
    q.limit = Some(2);
    let first = store.address_activity(&registry, "ltc20", q.clone()).unwrap();
    let cursor = first["next_cursor"].as_str().unwrap().to_owned();
    commit(&store, &registry, 5, &[], 1);
    q.cursor = Some(cursor.clone());
    let second = store.address_activity(&registry, "ltc20", q.clone()).unwrap();
    assert_eq!(data(&first).len() + data(&second).len(), 4);
    assert_eq!(first["checkpoint"], second["checkpoint"]);
    assert_eq!(second["indexed_tip"]["height"], 5);
    q.ticker = Some("othr".into());
    assert!(store
        .address_activity(&registry, "ltc20", q.clone())
        .unwrap_err()
        .to_string()
        .contains("another query"));
    q = query(1, Some("test"));
    q.order = Some(Order::Desc);
    q.limit = Some(1);
    let first_desc = store.address_activity(&registry, "ltc20", q.clone()).unwrap();
    assert_eq!(first_desc["data"][0]["action"], "transfer-settle");
    q.cursor = Some(first_desc["next_cursor"].as_str().unwrap().into());
    assert_eq!(
        store.address_activity(&registry, "ltc20", q).unwrap()["data"][0]["action"],
        "transfer-inscribe"
    );
    store.rollback_tip().unwrap();
    store.rollback_tip().unwrap();
    commit(&store, &registry, 4, &[event(30, None, Some(owner(3)))], 2);
    let mut q = query(1, Some("test"));
    q.cursor = Some(cursor);
    assert!(store
        .address_activity(&registry, "ltc20", q)
        .unwrap_err()
        .to_string()
        .starts_with("checkpoint changed"));
    assert!(data(&store.address_activity(&registry, "ltc20", query(2, None)).unwrap()).is_empty());
    assert_eq!(data(&store.address_activity(&registry, "ltc20", query(3, None)).unwrap()).len(), 1);
}

#[test]
fn new_names_maps_and_namespaces_include_both_sides_and_rollback_atomically() {
    let (store, registry) = setup(Chain::Litecoin);
    ready(&store, &registry, 2);
    history(&store, &registry);
    for plugin in ["ltc_names", "litemaps"] {
        let sender = store.address_activity(&registry, plugin, query(1, None)).unwrap();
        // Referenz (Bitcoin): bns 4, weil BNS auch den Kartennamen 0.bitmap annimmt; ltc_names nimmt nur .ltc an.
        assert_eq!(data(&sender).len(), 2);
        assert_eq!(sender["data"][0]["action"], "register");
        assert_eq!(data(&sender).last().unwrap()["action"], "move");
        assert_eq!(data(&store.address_activity(&registry, plugin, query(2, None)).unwrap()).len(), 1);
    }
    let snapshot = store.snapshot_hash().unwrap();
    let b = block(&store, 5, 1);
    let result = store.commit(b.clone(), |state| {
        registry.apply(&b, &event(20, None, Some(owner(3))), state)?;
        crate::meta::error::bail!("cancelled block")
    });
    assert!(result.is_err());
    assert_eq!(snapshot, store.snapshot_hash().unwrap());
    assert!(data(&store.address_activity(&registry, "ltc_names", query(3, None)).unwrap()).is_empty());
    commit(
        &store,
        &registry,
        5,
        &[event(40, Some(r#"{"p":"sns","op":"ns","ns":"audit"}"#), Some(owner(1)))],
        1,
    );
    let namespaces = store
        .address_activity(
            &registry,
            "ltc_names",
            ActivityQuery {
                from_height: Some(5),
                ..query(1, None)
            },
        )
        .unwrap();
    assert_eq!(namespaces["data"][0]["action"], "namespace-register");
    assert_eq!(data(&namespaces).len(), 1);
    store.rollback_tip().unwrap();
    store.rollback_tip().unwrap();
    store.rollback_tip().unwrap();
    assert!(data(&store.address_activity(&registry, "ltc_names", query(2, None)).unwrap()).is_empty());
    assert!(data(&store.address_activity(&registry, "litemaps", query(2, None)).unwrap()).is_empty());
}

#[test]
fn fee_refunds_and_self_transfers_combine_roles_and_reconcile_deltas() {
    for fee in [false, true] {
        let (store, registry) = setup(Chain::Litecoin);
        ready(&store, &registry, 2);
        history(&store, &registry);
        store.rollback_tip().unwrap();
        let mut spend = event(30, None, Some(owner(if fee { 9 } else { 1 })));
        spend.sent_as_fee = fee;
        commit(&store, &registry, 4, &[spend], 2);
        let result = store.address_activity(&registry, "ltc20", query(1, Some("test"))).unwrap();
        let settlement = data(&result).last().unwrap();
        assert_eq!(settlement["fee_refund"], fee);
        assert_eq!(settlement["participants"].as_array().unwrap().len(), 1);
        assert_eq!(settlement["participants"][0]["available_delta"], "30");
        assert_eq!(settlement["participants"][0]["reserved_delta"], "-30");
        assert!(data(&store.address_activity(&registry, "ltc20", query(9, None)).unwrap()).is_empty());
    }
}

/// HTTP-Anfrage der Referenz als RPC-Methode: (Methode, Query) -> Ergebnis oder (Code, Text)
fn rpc(store: &Harness, registry: &Registry, method: &str, query: &[(&str, &str)]) -> std::result::Result<Value, (i64, String)> {
    let query: HashMap<String, String> = query.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    let (_, plugin, route) = crate::meta::rpc::ROUTES.iter().find(|(m, _, _)| *m == method).unwrap();
    store.ctx(registry, |ctx| crate::meta::rpc::route_with(ctx, plugin, route, &query, None))
}

#[test]
fn activity_api_supports_addresses_aliases_tickers_and_validation() {
    let (store, registry) = setup(Chain::Litecoin);
    ready(&store, &registry, 2);
    history(&store, &registry);
    let address = chain::address(&script(1), Network::Regtest).unwrap();
    for (method, query) in [
        ("ltc20_events", vec![("address", address.as_str()), ("ticker", "TEST"), ("limit", "2")]),
        ("ltcnames_events", vec![("limit", "1")]),
        ("litemaps_events", vec![("limit", "1")]),
    ] {
        let value = rpc(&store, &registry, method, &query).unwrap();
        assert!(!data(&value).is_empty(), "{method}");
    }
    for (method, query) in [
        ("ltc20_events", vec![("limit", "201")]),
        ("ltcnames_events", vec![("ticker", "test")]),
        ("ltc20_events", vec![("pkscript", "zz")]),
        ("ltc20_events", vec![("address", "bad")]),
        ("ltc20_events", vec![("order", "bad")]),
        ("ltc20_events", vec![("unknown", "1")]),
    ] {
        assert_eq!(rpc(&store, &registry, method, &query).unwrap_err().0, -8, "{method} {query:?}");
    }
}

#[test]
fn committed_queries_remain_available_while_derived_activity_is_preparing() {
    let (store, registry) = setup(Chain::Litecoin);
    history(&store, &registry);
    assert!(!store.backfill_activity_batch(&registry, 1).unwrap());
    let hash = store.ctx(&registry, |ctx| {
        let tip = crate::meta::store::tip(ctx.read).unwrap().map(|s| s.block);
        let query: HashMap<String, String> = [("block_height".to_string(), "4".to_string())].into();
        crate::meta::protocol::request(ctx.read, &registry, ctx.params, tip.as_ref(), "ltc20", "get_hash_of_all_activity", &query)
    });
    assert!(hash.is_ok());
    assert!(rpc(&store, &registry, "ltc20_ticker", &[("ticker", "test")]).is_ok());
    // Referenz: 503 SERVICE_UNAVAILABLE ("activity index ...") -> -1
    let error = rpc(&store, &registry, "ltc20_events", &[("ticker", "test")]).unwrap_err();
    assert_eq!(error.0, -1);
    assert!(error.1.starts_with("activity index"));
}
