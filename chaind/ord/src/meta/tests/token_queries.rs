//! tests/token_queries.rs der Referenz (Litecoin). Die HTTP-Teile laufen ueber die RPC-Routen (rpc::route_with):
//! Ergebnis = `result` der Referenz, Fehler = (Code, Text) nach ihrem HTTP-Status (400 -8, 404 -5, 503 -1).
//! Nicht portiert: die Phase "recovering" (chaind's Index hat keinen eigenen Wiederherstellungs-Zustand; bevor er
//! antworten darf, lehnt chain.ready() ab) und die BRC-20-Pfade by_contract/explorer (gibt es nur auf Bitcoin; hier
//! keine Methode).
use super::*;
use crate::meta::{activity::tokens::TokenQuery, config::ProtocolProfile, types::inscription_key};
use serde_json::{json, Value};

fn setup() -> (Harness, Registry) {
    let registry = Registry::with_profile(Chain::Litecoin, Network::Regtest, &[], ProtocolProfile::Standard).unwrap();
    (store_with(Network::Regtest, &registry), registry)
}
fn apply(store: &Harness, registry: &Registry, height: u32, mut events: Vec<InscriptionEvent>) {
    let previous = store
        .indexed_tip()
        .map(|b| b.hash)
        .unwrap_or_else(|| "0".repeat(64));
    let mut block = reference(height, &previous, 1);
    if height == 0 {
        block.hash = Network::Regtest.genesis().into();
    }
    store
        .commit(block.clone(), |state| {
            for event in &mut events {
                if event.created {
                    event.inscription.height = height;
                    if event
                        .body
                        .as_ref()
                        .is_some_and(|b| serde_json::from_slice::<Value>(b).is_ok_and(|v| v["op"] == "transfer"))
                    {
                        state.put(&inscription_key(&event.inscription.id), &event.inscription)?;
                    }
                }
                registry.apply(&block, event, state)?;
            }
            Ok(BlockStats::default())
        })
        .unwrap();
}
fn op(id: u32, operation: &str, extra: Value) -> InscriptionEvent {
    let mut payload = json!({"p":"ltc-20","op":operation,"tick":"TEST"});
    payload.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    event(id, Some(&payload.to_string()), Some(owner(1)))
}
fn ready(store: &Harness, registry: &Registry) {
    while !store.backfill_activity_batch(registry, 1000).unwrap() {}
}
fn query(store: &Harness, registry: &Registry, kind: &str, query: TokenQuery) -> Value {
    store.token_query(registry, "ltc20", kind, query).unwrap()
}
fn token(store: &Harness, registry: &Registry) -> Value {
    query(
        store,
        registry,
        "token",
        TokenQuery {
            ticker: Some("test".into()),
            ..Default::default()
        },
    )["data"]
        .clone()
}

/// Eine RPC-Route auf dem Harness (Methode der Familie oder Plugin + Route); die Belegt-Sperre der Durchsichten
/// (HASH_JOBS) ist prozessweit, parallele Tests warten deshalb kurz
pub fn route(
    store: &Harness,
    registry: &Registry,
    plugin: &str,
    route: &str,
    query: &[(&str, &str)],
) -> std::result::Result<Value, (i64, String)> {
    let query: HashMap<String, String> = query.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    for _ in 0..1000 {
        let result = store.ctx(registry, |ctx| crate::meta::rpc::route_with(ctx, plugin, route, &query, None));
        if !matches!(&result, Err((_, m)) if m.ends_with("retry later")) {
            return result;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    panic!("query stayed busy");
}

#[test]
fn live_token_counters_are_atomic_reorg_aware_and_hash_neutral() {
    let (store, registry) = setup();
    apply(&store, &registry, 0, vec![]);
    apply(&store, &registry, 1, vec![op(10, "deploy", json!({"max":"1000","dec":"2"}))]);
    apply(
        &store,
        &registry,
        2,
        vec![op(11, "mint", json!({"amt":"10.25"})), op(12, "mint", json!({"amt":"2"}))],
    );
    let before = store.snapshot_hash().unwrap();
    ready(&store, &registry);
    assert_eq!(store.snapshot_hash().unwrap(), before);
    let t = token(&store, &registry);
    assert_eq!(t["transactions"], 3);
    assert_eq!(t["supply_minted"], "12.25");
    assert_eq!(t["mint_start_id"], format!("{:064x}i0", 11));
    assert_eq!(t["mint_end_id"], format!("{:064x}i0", 12));
    apply(
        &store,
        &registry,
        3,
        vec![op(13, "transfer", json!({"amt":"1.25"})), op(14, "transfer", json!({"amt":"2"}))],
    );
    let q = TokenQuery {
        address: Some(owner(1).script),
        ticker: Some("test".into()),
        limit: Some(1),
        page: Some(2),
        ..Default::default()
    };
    let notes = query(&store, &registry, "notes", q);
    assert_eq!(notes["total"], 2);
    assert_eq!(notes["data"][0]["inscription_num"], 14);
    assert_eq!(notes["data"][0]["amount"], "2");
    assert_eq!(token(&store, &registry)["transactions"], 5);
    let b = reference(4, &store.indexed_tip().unwrap().hash, 2);
    assert!(store
        .commit(b.clone(), |state| {
            let mut e = op(15, "mint", json!({"amt":"1"}));
            e.inscription.height = 4;
            state.put(&inscription_key(&e.inscription.id), &e.inscription)?;
            registry.apply(&b, &e, state)?;
            crate::meta::error::bail!("abort fixture")
        })
        .is_err());
    assert_eq!(token(&store, &registry)["transactions"], 5);
    assert_eq!(store.indexed_tip().unwrap().height, 3);
    store.rollback_tip().unwrap();
    assert_eq!(token(&store, &registry)["transactions"], 3);
    store.rollback_tip().unwrap();
    let t = token(&store, &registry);
    assert_eq!(t["transactions"], 1);
    assert_eq!(t["supply_minted"], "0");
    assert!(t["mint_start_id"].is_null());
    assert!(t["mint_end_id"].is_null());
    apply(&store, &registry, 2, vec![op(16, "mint", json!({"amt":"3"}))]);
    let t = token(&store, &registry);
    assert_eq!(t["transactions"], 2);
    assert_eq!(t["mint_start_id"], format!("{:064x}i0", 16));
    assert_eq!(t["mint_end_id"], format!("{:064x}i0", 16));
}

#[test]
fn native_token_sorts_and_page_boundaries_are_stable() {
    let (store, registry) = setup();
    apply(&store, &registry, 0, vec![]);
    ready(&store, &registry);
    let mut other = op(10, "deploy", json!({"max":"1000","dec":"0"}));
    other.body = Some(br#"{"p":"ltc-20","op":"deploy","tick":"OTHR","max":"1000","dec":"0"}"#.to_vec());
    apply(&store, &registry, 1, vec![other, op(30, "deploy", json!({"max":"1000","dec":"0"}))]);
    let mut other = op(12, "mint", json!({"amt":"3"}));
    other.body = Some(br#"{"p":"ltc-20","op":"mint","tick":"OTHR","amt":"3"}"#.to_vec());
    let mut second = op(13, "mint", json!({"amt":"5"}));
    second.inscription.owner = Some(owner(2));
    second.destination = Some(owner(2));
    apply(&store, &registry, 2, vec![op(11, "mint", json!({"amt":"10"})), other, second]);
    assert_eq!(
        query(
            &store,
            &registry,
            "tokens",
            TokenQuery {
                sort: Some("id".into()),
                limit: Some(1),
                ..Default::default()
            }
        )["data"][0]["ticker"],
        "othr"
    );
    for sort in ["holders", "transactions"] {
        let first = query(
            &store,
            &registry,
            "tokens",
            TokenQuery {
                sort: Some(sort.into()),
                limit: Some(1),
                ..Default::default()
            },
        );
        assert_eq!(first["total"], 2);
        assert_eq!(first["data"][0]["ticker"], "test");
        let second = query(
            &store,
            &registry,
            "tokens",
            TokenQuery {
                sort: Some(sort.into()),
                page: Some(2),
                limit: Some(1),
                ..Default::default()
            },
        );
        assert_eq!(second["data"][0]["ticker"], "othr");
    }
}

#[test]
fn token_query_http_contract_rejects_unready_and_bad_queries() {
    let (store, registry) = setup();
    apply(&store, &registry, 0, vec![]);
    // Referenz: 503 (Zaehler werden vorbereitet) -> -1
    assert_eq!(route(&store, &registry, "ltc20", "tickers/statistics", &[]).unwrap_err().0, -1);
    ready(&store, &registry);
    let body = route(
        &store,
        &registry,
        "ltc20",
        "tickers/statistics",
        &[("sort", "transactions"), ("page", "1"), ("limit", "24")],
    )
    .unwrap();
    assert_eq!(body["total"], 0);
    assert_eq!(body["indexed_tip"]["height"], 0);
    for query in [[("sort", "invalid")], [("limit", "201")], [("unknown", "1")]] {
        assert_eq!(route(&store, &registry, "ltc20", "tickers/statistics", &query).unwrap_err().0, -8, "{query:?}");
    }
}

#[test]
fn opi_token_resources_share_units_pagination_and_reorgs_across_chains() {
    for chain in [Chain::Litecoin] {
        let (store, registry) = setup();
        let (plugin, protocol) = chain.token_profile();
        let owner_for = |tag: u8| chain::owner(&script(tag), Network::Regtest);
        let op = |id, operation, extra| {
            let mut e = op(id, operation, extra);
            let mut payload: Value = serde_json::from_slice(e.body.as_ref().unwrap()).unwrap();
            payload["p"] = json!(protocol);
            e.body = Some(serde_json::to_vec(&payload).unwrap());
            e.inscription.owner = Some(owner_for(1));
            e.destination = Some(owner_for(1));
            e
        };
        apply(&store, &registry, 0, vec![]);
        apply(&store, &registry, 1, vec![op(10, "deploy", json!({"max":"1000","dec":"2"}))]);
        let mut second = op(12, "mint", json!({"amt":"20"}));
        second.inscription.owner = Some(owner_for(2));
        second.destination = Some(owner_for(2));
        apply(&store, &registry, 2, vec![op(11, "mint", json!({"amt":"10.25"})), second]);
        ready(&store, &registry);
        apply(&store, &registry, 3, vec![op(13, "transfer", json!({"amt":"1.25"}))]);
        let address = owner_for(1).address.unwrap();
        let before = store.snapshot_hash().unwrap();
        let get = |route_name: &str, query: &[(&str, &str)]| route(&store, &registry, plugin, route_name, query);
        let ticker = get("ticker", &[("ticker", "TEST")]).unwrap();
        assert_eq!(ticker["tick"], "test");
        assert_eq!(ticker["decimals"], 18);
        assert_eq!(ticker["ticker_decimals"], 2);
        assert_eq!(ticker["max_supply"], "1000000000000000000000");
        assert_eq!(ticker["prog_holders"], 0);
        assert!(ticker["prog_contract_address"].is_null());
        let list = get("tickers", &[("search", "TE"), ("offset", "0"), ("limit", "1")]).unwrap();
        assert_eq!(list["tickers"][0]["tick"], "test");
        assert_eq!(list["offset"], 0);
        assert_eq!(list["limit"], 1);
        assert_eq!(list["has_more"], false);
        let balances = get("address/balances", &[("address", &address), ("offset", "0"), ("limit", "1")]).unwrap();
        assert_eq!(balances["address"], address);
        assert!(balances["evm_address"].is_null());
        let balance = &balances["balances"][0];
        assert_eq!(balance["balance"], "10250000000000000000");
        assert_eq!(balance["available_balance"], "9000000000000000000");
        assert_eq!(balance["prog_balance"], "0");
        assert_eq!(balance["total_balance"], balance["balance"]);
        assert_eq!(balance["decimals"], 18);
        assert_eq!(balance["ticker_decimals"], 2);
        let first = get("ticker/holders", &[("ticker", "TEST"), ("offset", "0"), ("limit", "1")]).unwrap();
        assert_eq!(first["holders"][0]["balance"], "20000000000000000000");
        assert_eq!(first["has_more"], true);
        let holders = get("ticker/holders", &[("ticker", "test"), ("offset", "1"), ("limit", "1")]).unwrap();
        let holder = &holders["holders"][0];
        assert_eq!(holder["address"], address);
        assert_eq!(holder["available_balance"], "9000000000000000000");
        assert_eq!(holder["total_balance"], "10250000000000000000");
        assert_eq!(holder["prog_balance"], "0");
        assert!(holder["evm_address"].is_null());
        assert_eq!(holders["offset"], 1);
        assert_eq!(holders["has_more"], false);
        let empty = get("ticker/holders", &[("ticker", "test"), ("offset", "2"), ("limit", "1")]).unwrap();
        assert_eq!(empty["holders"], json!([]));
        assert_eq!(empty["has_more"], false);
        // Unknown/invalid-looking addresses follow OPI's empty-wallet lookup contract.
        let unknown = get("address/balances", &[("address", "unknown")]).unwrap();
        assert_eq!(unknown["balances"], json!([]));
        // (doppelte Werte "offset=0&offset=1" gibt es in einem JSON-Objekt nicht)
        for (path, query) in [
            ("ticker/holders", vec![("ticker", "test"), ("limit", "0")]),
            ("address/balances", vec![]),
            ("ticker/holders", vec![("ticker", "test"), ("limit[]", "1")]),
        ] {
            assert_eq!(get(path, &query).unwrap_err().0, -8, "{path} {query:?}");
        }
        let missing = get("ticker", &[("ticker", "none")]).unwrap_err();
        assert_eq!(missing, (-5, "ticker not found".to_string()));
        for other in [chain.map_profile().0, "disabled-token"] {
            assert_eq!(route(&store, &registry, other, "ticker/holders", &[("ticker", "test")]).unwrap_err().0, -5);
        }
        for method in ["ltc20_ticker_by_contract", "ltc20_explorer_tokens"] {
            assert!(!crate::meta::rpc::methods().iter().any(|m| m == method));
        }
        assert_eq!(store.snapshot_hash().unwrap(), before);
        store.rollback_tip().unwrap();
        let restored = get("address/balances", &[("address", &address)]).unwrap();
        assert_eq!(restored["block_height"], 2);
        assert_eq!(restored["balances"][0]["available_balance"], "10250000000000000000");
    }
}
