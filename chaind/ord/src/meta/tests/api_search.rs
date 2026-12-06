//! tests/api_search.rs der Referenz ueber die RPC-Routen (ltcnames_search / litemaps_search). Der grosse Test der
//! Referenz laeuft dort mit Bitcoin (bns/bitmaps); die Suchlogik ist dieselbe, hier mit ltc_names/litemaps und deren
//! Feldnamen (litemaps/litemap_number) und nur einer Speicherform (die Referenz prueft gepackt und normalisiert).
//! Doppelte Werte (prefix=a&prefix=b) gibt es in einem JSON-Objekt nicht.
use super::token_queries::route;
use super::*;
use crate::meta::config::ProtocolProfile;
use serde_json::{json, Value};
use std::collections::BTreeSet;

const HEIGHT: u32 = i32::MAX as u32;
fn inscription(id: u32) -> Value {
    let mut ins = event(id, None, None).inscription;
    ins.height = HEIGHT;
    serde_json::to_value(ins).unwrap()
}
fn commit(store: &Harness, numbers: &[u32], names: &[&str], names_plugin: &str, maps_plugin: &str) {
    store
        .commit_from(
            HEIGHT,
            BlockRef {
                height: HEIGHT,
                hash: "11".repeat(32),
                previous_hash: "00".repeat(32),
                timestamp: 1,
            },
            |state| {
                for (i, name) in names.iter().enumerate() {
                    state.put_bytes(
                        format!("plugin/{names_plugin}/name/{name}").as_bytes(),
                        &serde_json::to_vec(&json!({"name":name,"claimed_height":null,"inscription":inscription(i as u32+1)}))?,
                    )?;
                }
                for (i, n) in numbers.iter().enumerate() {
                    state.put_bytes(
                        format!("plugin/{maps_plugin}/claim/{n}").as_bytes(),
                        &serde_json::to_vec(&json!({"name":format!("{n}.bitmap"),"claimed_height":n,"inscription":inscription(i as u32+10000)}))?,
                    )?;
                }
                Ok(Default::default())
            },
        )
        .unwrap();
}
fn setup(network: Network) -> (Harness, Registry) {
    let registry = Registry::with_profile(Chain::Litecoin, network, &[], ProtocolProfile::Standard).unwrap();
    (store_with(network, &registry), registry)
}

#[test]
fn search_pages_use_existing_keys_in_numeric_or_unicode_order_and_preserve_state() {
    let mut numbers: BTreeSet<u32> = [
        0, 1, 2, 9, 10, 11, 12, 19, 20, 99, 100, 101, 109, 110, 119, 120, 129, 199, 1000, 1001, 10000, 100000,
        2_000_000_000, 2_147_483_647,
    ]
    .into_iter()
    .collect();
    let mut seed = 17u32;
    for _ in 0..600 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        numbers.insert(seed % 1_000_000);
    }
    numbers.extend(1_000_000..1_002_000);
    let numbers: Vec<u32> = numbers.into_iter().collect();
    let names = [
        "alice.btc",
        "alice.sats",
        "alicia.sats",
        "allen.sats",
        "ally.btc",
        "bob.sats",
        "%_\\.sats",
        "i\u{307}z.sats",
        "a\u{3c2}.sats",
        "a\u{3c3}a.sats",
        "a\u{3c3}b.sats",
        "sigma.\u{3c3}",
        "sigma.\u{3c2}",
    ];
    let (store, registry) = setup(Network::Regtest);
    commit(&store, &numbers, &names, "ltc_names", "litemaps");
    let before = store.snapshot_hash().unwrap();
    let get = |plugin: &str, query: &[(&str, &str)]| route(&store, &registry, plugin, "search", query);
    for prefix in ["0", "1", "10", "12", "9", "2147483647", "2147483648", "00", "012"] {
        let expected: Vec<u64> = numbers
            .iter()
            .filter(|n| n.to_string().starts_with(prefix))
            .map(|n| u64::from(*n))
            .collect();
        let mut actual = Vec::new();
        let mut after: Option<u64> = None;
        loop {
            let after_text = after.map(|n| n.to_string());
            let mut query = vec![("prefix", prefix), ("limit", "17")];
            if let Some(after) = &after_text {
                query.push(("after", after));
            }
            let r = get("litemaps", &query).unwrap();
            assert_eq!(r["prefix"], prefix);
            assert_eq!(r["limit"], 17);
            let rows = r["litemaps"].as_array().unwrap();
            assert!(rows.len() <= 17);
            actual.extend(rows.iter().map(|row| {
                assert_eq!(row["block_height"], HEIGHT);
                row["litemap_number"].as_u64().unwrap()
            }));
            if !r["has_more"].as_bool().unwrap() {
                assert!(r["next_after"].is_null());
                break;
            }
            let next = r["next_after"].as_u64().unwrap();
            assert!(after.is_none_or(|a| next > a));
            after = Some(next);
            assert!(actual.len() <= numbers.len());
        }
        assert_eq!(actual, expected, "prefix {prefix}");
    }
    let r = get("ltc-names", &[("prefix", "AL"), ("namespace", "SATS"), ("limit", "2")]).unwrap();
    assert_eq!(r["prefix"], "al");
    assert_eq!(r["namespace"], "sats");
    assert_eq!(
        r["names"].as_array().unwrap().iter().map(|r| r["name"].as_str().unwrap()).collect::<Vec<_>>(),
        ["alice.sats", "alicia.sats"]
    );
    assert_eq!(r["has_more"], true);
    assert_eq!(r["next_after"], "alicia.sats");
    let r = get(
        "ltc_names",
        &[("prefix", "AL"), ("namespace", "SATS"), ("after", "alicia.sats"), ("limit", "2")],
    )
    .unwrap();
    assert_eq!(r["names"][0]["name"], "allen.sats");
    assert_eq!(r["has_more"], false);
    assert!(r["next_after"].is_null());
    for (query, expected) in [
        (vec![("prefix", "a\u{3a3}")], vec!["a\u{3c2}.sats", "a\u{3c3}a.sats", "a\u{3c3}b.sats"]),
        (vec![("prefix", "\u{130}")], vec!["i\u{307}z.sats"]),
        (vec![("prefix", "%_\\")], vec!["%_\\.sats"]),
        (vec![("prefix", "sigma"), ("namespace", "\u{3a3}")], vec!["sigma.\u{3c2}", "sigma.\u{3c3}"]),
    ] {
        let r = get("ltc_names", &query).unwrap();
        assert_eq!(
            r["names"].as_array().unwrap().iter().map(|r| r["name"].as_str().unwrap()).collect::<Vec<_>>(),
            expected,
            "{query:?}"
        );
    }
    for (plugin, query) in [
        ("ltc_names", vec![]),
        ("ltc_names", vec![("prefix", "")]),
        ("ltc_names", vec![("prefix[]", "a")]),
        ("ltc_names", vec![("prefix", "a"), ("limit", "0")]),
        ("ltc_names", vec![("prefix", "a"), ("limit", "501")]),
        ("ltc_names", vec![("prefix", "a"), ("limit", "1e2")]),
        ("ltc_names", vec![("prefix", "a"), ("namespace", "\0")]),
        ("litemaps", vec![("prefix", "-1")]),
        ("litemaps", vec![("prefix", "1"), ("after", "")]),
        ("litemaps", vec![("prefix", "1"), ("after", "2147483648")]),
        ("litemaps", vec![("prefix", "12345678901")]),
        ("litemaps", vec![("prefix", "x")]),
    ] {
        assert_eq!(get(plugin, &query).unwrap_err().0, -8, "{plugin} {query:?}");
    }
    assert_eq!(get("ltc20", &[("prefix", "x")]).unwrap_err().0, -5);
    assert_eq!(store.snapshot_hash().unwrap(), before);
    store.rollback_tip().unwrap();
    let r = get("ltc_names", &[("prefix", "a")]).unwrap();
    assert!(r["names"].as_array().unwrap().is_empty());
    let r = get("litemaps", &[("prefix", "1")]).unwrap();
    assert!(r["litemaps"].as_array().unwrap().is_empty());
}

#[test]
fn litecoin_search_checks() {
    let (store, registry) = setup(Network::Mainnet);
    commit(
        &store,
        &[1, 10, 11, 100],
        &["alice.ltc", "alicia.ltc", "bob.ltc", "a\u{3c2}.ltc", "a\u{3c3}a.ltc"],
        "ltc_names",
        "litemaps",
    );
    let before = store.snapshot_hash().unwrap();
    let get = |plugin: &str, query: &[(&str, &str)]| route(&store, &registry, plugin, "search", query);
    let r = get("ltc-names", &[("prefix", "AL"), ("namespace", "LTC"), ("limit", "1")]).unwrap();
    assert_eq!(r["names"][0]["name"], "alice.ltc");
    assert_eq!(r["next_after"], "alice.ltc");
    let r = get(
        "ltc_names",
        &[("prefix", "AL"), ("namespace", "LTC"), ("after", "alice.ltc"), ("limit", "1")],
    )
    .unwrap();
    assert_eq!(r["names"][0]["name"], "alicia.ltc");
    assert_eq!(r["has_more"], false);
    let r = get("ltc_names", &[("prefix", "a\u{3a3}")]).unwrap();
    assert_eq!(r["names"].as_array().unwrap().len(), 2);
    let r = get("litemaps", &[("prefix", "1"), ("limit", "2")]).unwrap();
    assert_eq!(
        r["litemaps"].as_array().unwrap().iter().map(|v| v["litemap_number"].as_u64().unwrap()).collect::<Vec<_>>(),
        [1, 10]
    );
    assert!(r.get("bitmaps").is_none());
    assert_eq!(r["next_after"], 10);
    let r = get("litemaps", &[("prefix", "1"), ("limit", "2"), ("after", "10")]).unwrap();
    assert_eq!(
        r["litemaps"].as_array().unwrap().iter().map(|v| v["litemap_number"].as_u64().unwrap()).collect::<Vec<_>>(),
        [11, 100]
    );
    assert_eq!(r["has_more"], false);
    assert_eq!(get("sns", &[("prefix", "a")]).unwrap_err().0, -5);
    assert_eq!(get("bitmap", &[("prefix", "1")]).unwrap_err().0, -5);
    assert_eq!(store.snapshot_hash().unwrap(), before);
}
