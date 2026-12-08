//! Wallet-Beweise eines Kontos (arcade-v1 walletproofs.rs, Plan 2026-12-08 "wie v1"): jede Adresse des Kontos auf
//! jeder Coin (die Legacy-Adresse des ersten Schluessels, m/44'/<Coin-Type>'/0'/0/0, wie v1 every_signer mit tag_key
//! Index 0) signiert, dass sie zur ARCADE-Adresse des Kontos gehoert (A:// op 7, arcl/aproto.rs). Andere zahlen dann
//! an @name auf jeder dieser Coins (wallets.rs pay_to).
//!
//! Hier hat die Box keine Schluessel: der BROWSER leitet die Adressen ab und signiert, nach dem Unlock und nur wenn
//! sich der Satz von dem auf der Kette unterscheidet (wie v1 publish ohne force). Die Box nennt den Stand auf der Kette
//! und die Coins (info), prueft jeden Datensatz genau (jede Signatur, der Satz hoeher als der auf der Kette, hoechstens 7)
//! und baut die unsignierte Transaktion (arcpay.rs fund), die der Browser signiert.

use serde_json::{json, Value};

use crate::arcl::aproto;
use crate::App;

/// Stand fuer das Konto `account`: was die Kette haelt, ab wann op 7 gilt, und welche Coins zu beweisen sind
pub fn info(account: &str) -> Value {
    let owner = crate::home::arc_address(account).unwrap_or_default();
    let tip = crate::arc::status()["headers"].as_u64().unwrap_or(0);
    let proven: Vec<Value> = crate::arcgit::proven(&owner).into_iter().map(|(c, a, h)| json!([c, a, h])).collect();
    // wie v1 every_signer: alle Coins von ALL_CHAINS (ARCADE selbst ist der Eigentuemer, nicht bewiesen)
    let coins: Vec<Value> = arcade_chain::params::ALL_CHAINS.iter()
        .map(|p| json!({"key": p.key, "name": p.name, "coin": p.bip44_coin_type, "pkh": p.p2pkh_version})).collect();
    json!({"owner": owner, "known_from": aproto::known_from(crate::arc::NET), "tip": tip, "set": crate::arcgit::proof_set(&owner),
        "proven": proven, "coins": coins, "magic": aproto::WALLET_MAGIC, "max": aproto::MAX_WALLETS})
}

/// Ein wallets-Datensatz (Koerper hex: set ‖ Beweise) des Kontos als unsignierte ARCADE-Transaktion
pub fn offer(app: &App, account: &str, body_hex: &str) -> Result<Value, (u16, String)> {
    let owner = crate::home::arc_address(account).ok_or((400, "no ARCADE address".to_string()))?;
    let body = hex::decode(body_hex).map_err(|_| (400, "body is not hex".to_string()))?;
    let data = aproto::data(aproto::OP_WALLETS, &body);
    let (set, proofs) = match aproto::parse_wallets(&data) {
        Some(Ok(x)) => x,
        Some(Err(e)) => return Err((400, e.to_string())),
        None => return Err((400, "not a wallets record".into())),
    };
    let tip = crate::arc::status()["headers"].as_u64().unwrap_or(0);
    if !aproto::known_from(crate::arc::NET).is_some_and(|f| tip + 1 >= f) {
        return Err((409, "wallet proofs are not known on this network yet".into()));
    }
    if set < crate::arcgit::proof_set(&owner) {
        return Err((409, "the chain already holds a newer set of your proofs".into()));
    }
    if let Some(bad) = proofs.iter().find(|w| !aproto::wallet_proof_ok(&owner, w)) {
        return Err((400, format!("the proof of {} {} doesn't check", bad.coin, bad.address)));
    }
    crate::arcpay::fund(app, account, &crate::msgs::anydata_bytes(&data), "#Wallet proofs")
}
