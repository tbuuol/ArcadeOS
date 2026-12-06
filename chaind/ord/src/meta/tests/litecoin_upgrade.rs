//! tests/litecoin_upgrade.rs (ord-metaprotocols 0.1.1): die Litecoin-Mainnet-Regeln (Profil standard) gleich dem
//! Manifest des laufenden Referenz-Index (fixtures/litecoin-production-manifest.json). Manifest = logischer Teil (Kette,
//! Netz, Plugin-Parameter/-Versionen, Ruleset, erste Inscription-Hoehe); "schema" ist die Speicherform der Referenz.
use super::*;
use crate::meta::config::{ProtocolProfile, RULESET};

#[test]
fn current_litecoin_rules_match_the_existing_production_manifest_without_replay() {
    let registry = Registry::with_profile(
        Chain::Litecoin,
        Network::Mainnet,
        &[],
        ProtocolProfile::Standard,
    )
    .unwrap();
    let expected: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/litecoin-production-manifest.json")).unwrap();
    let manifest = serde_json::json!({
        "chain": registry.chain(),
        "network": Network::Mainnet,
        "plugin_setup": registry.setup(),
        "plugins": registry.info(),
        "ruleset": RULESET,
        "schema": 6,
        "start_height": Chain::Litecoin.params(Network::Mainnet).first_inscription(),
    });
    assert_eq!(manifest, expected);
}
