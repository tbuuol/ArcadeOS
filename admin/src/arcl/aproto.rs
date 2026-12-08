//! A:// op 7 **wallets** aus arcade-v1 (crates/arcade-ledger/src/aproto.rs, Stand 2026-11-30, MIT-Lizenz, Copyright
//! die Autoren von arcade-v1): Beweise, dass der Autor eines A://-Eintrags (seine ARCADE-Adresse) die Schluessel
//! seiner Adressen auf anderen Coins haelt. Wire, Nachricht, Magic, Satz-Regeln und Grenzen genau wie dort; nur die
//! Signatur wird mit k256 statt secp256k1 zurueckgerechnet und das Skript der Adresse kommt aus wallets.rs script_to.
//!
//! Wire: AnyData-Daten `"A://"` ‖ (1 << 4 | 7) ‖ `set` (u64 big-endian) ‖ Eintraege `coin` (u8 Laenge ‖ Chain-Kennung
//! wie `doge`) ‖ `address` (u8 Laenge ‖ Text) ‖ 65 Byte wiederherstellbare Signatur von [`wallet_proof_message`]
//! (Core-signmessage mit [`WALLET_MAGIC`]). Hoechstens [`MAX_WALLETS`] Eintraege; jeder muss stimmen, sonst zaehlt der
//! Eintrag nicht. Ein hoeherer Satz ersetzt die Beweise des Autors, derselbe ergaenzt, ein niedrigerer aendert nichts.
//! Bekannt ab [`known_from`] (arctest: Block 2000, arcade-v1 walletproofs.rs known_from).

use arcade_chain::params::ChainParams;

pub const MARKER: &[u8] = b"A://";
pub const VERSION: u8 = 1;
pub const OP_WALLETS: u8 = 7;
/// Die signmessage-Magic der Wallet-Beweise: eine fuer alle Coins, damit ein Beweis nichts als Nachricht einer Coin heisst
pub const WALLET_MAGIC: &str = "ARCADE Signed Message:\n";
/// Eintraege je wallets-Datensatz hoechstens
pub const MAX_WALLETS: usize = 7;

/// Ab welcher Hoehe das ARCADE-Netz `net` op 7 kennt (arcade-v1 walletproofs.rs known_from)
pub fn known_from(net: &str) -> Option<u64> {
    match net {
        "arctest" => Some(2_000),
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct WalletProof {
    pub coin: String,
    pub address: String,
    pub sig: [u8; 65],
}

/// Was der Schluessel einer Adresse signiert, um zu beweisen, dass sie dem A://-Autor `owner` (seiner ARCADE-Adresse) gehoert
pub fn wallet_proof_message(owner: &str, coin: &str, address: &str) -> String {
    format!("ARCADE wallet proof: {owner} holds {coin} {address}")
}

pub fn core_digest(message: &str) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut m = Vec::new();
    for b in [WALLET_MAGIC.as_bytes(), message.as_bytes()] {
        m.push(b.len() as u8); // beide unter 253 Bytes: ein Byte varint
        m.extend_from_slice(b);
    }
    Sha256::digest(Sha256::digest(&m)).into()
}

/// Der oeffentliche Schluessel hinter einer 65-Byte-Signatur (Kopf 27..34) und ob die Adresse aus dem komprimierten kommt
fn recover(digest: &[u8; 32], sig: &[u8; 65]) -> Option<(Vec<u8>, bool)> {
    use k256::ecdsa::{RecoveryId, Signature, VerifyingKey};
    if !(27..=34).contains(&sig[0]) {
        return None;
    }
    let compressed = sig[0] >= 31;
    let mut rec = (sig[0] - 27) & 3;
    let mut s = Signature::from_slice(&sig[1..]).ok()?;
    // secp256k1 (arcade-v1) nimmt auch ein hohes s; k256 prueft nur niedrige: umdrehen, Paritaet mit
    if let Some(n) = s.normalize_s() {
        s = n;
        rec ^= 1;
    }
    let vk = VerifyingKey::recover_from_prehash(digest, &s, RecoveryId::from_byte(rec)?).ok()?;
    Some((vk.to_encoded_point(compressed).as_bytes().to_vec(), compressed))
}

/// Ob `w` ein guter Beweis fuer `owner` ist: seine Coin ist eine bekannte, und der Schluessel, den die Signatur
/// zurueckgibt, zahlt dort an seine Adresse (P2PKH, P2SH-P2WPKH oder P2WPKH).
pub fn wallet_proof_ok(owner: &str, w: &WalletProof) -> bool {
    let Some(p) = coin_params(&w.coin) else { return false };
    let Ok(want) = crate::wallets::script_to(p, &w.address) else { return false };
    let Some((pk, compressed)) = recover(&core_digest(&wallet_proof_message(owner, &w.coin, &w.address)), &w.sig) else { return false };
    let h = hex::encode(crate::hash160(&pk));
    let mut ok = want == format!("76a914{h}88ac");
    if compressed {
        let wpkh = format!("0014{h}");
        let nested = hex::encode(crate::hash160(&hex::decode(&wpkh).unwrap_or_default()));
        ok = ok || want == wpkh || want == format!("a914{nested}87");
    }
    ok
}

/// Die Coin zu einer Chain-Kennung (arcade_chain params::by_key)
pub fn coin_params(key: &str) -> Option<&'static ChainParams> {
    arcade_chain::params::by_key(key)
}

/// Der Koerper eines wallets-Datensatzes
pub fn wallets_body(set: u64, proofs: &[WalletProof]) -> Vec<u8> {
    let mut b = set.to_be_bytes().to_vec();
    for w in proofs {
        b.push(w.coin.len() as u8);
        b.extend_from_slice(w.coin.as_bytes());
        b.push(w.address.len() as u8);
        b.extend_from_slice(w.address.as_bytes());
        b.extend_from_slice(&w.sig);
    }
    b
}

/// AnyData-Daten eines A://-Eintrags (ohne den AnyData-Kopf)
pub fn data(op: u8, body: &[u8]) -> Vec<u8> {
    let mut d = MARKER.to_vec();
    d.push(VERSION << 4 | op);
    d.extend_from_slice(body);
    d
}

/// Ein wallets-Datensatz aus AnyData-Daten: None = kein A:// op 7, Some(Err) = kaputt (zaehlt nicht)
pub fn parse_wallets(d: &[u8]) -> Option<Result<(u64, Vec<WalletProof>), &'static str>> {
    if d.len() < 5 || &d[..4] != MARKER || d[4] & 0x0f != OP_WALLETS {
        return None;
    }
    if d[4] >> 4 != VERSION {
        return Some(Err("unknown A:// version"));
    }
    Some(wallets_of(&d[5..]))
}

fn wallets_of(body: &[u8]) -> Result<(u64, Vec<WalletProof>), &'static str> {
    if body.len() < 8 {
        return Err("a wallets record is a set number and its proofs");
    }
    let set = u64::from_be_bytes(body[..8].try_into().expect("8 bytes"));
    let mut rest = &body[8..];
    let mut proofs = Vec::new();
    let text = |r: &mut &[u8], most: usize| -> Result<String, &'static str> {
        let (&n, more) = r.split_first().ok_or("a wallet proof is cut short")?;
        let n = n as usize;
        if n == 0 || n > most || more.len() < n {
            return Err("a wallet proof is cut short");
        }
        let t = std::str::from_utf8(&more[..n]).map_err(|_| "a wallet proof's coin and address are text")?;
        if !t.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err("a wallet proof's coin and address are letters and digits");
        }
        *r = &more[n..];
        Ok(t.to_string())
    };
    while !rest.is_empty() {
        let coin = text(&mut rest, 12)?;
        let address = text(&mut rest, 100)?;
        let sig: [u8; 65] = rest.get(..65).ok_or("a wallet proof is cut short")?.try_into().map_err(|_| "a wallet proof is cut short")?;
        rest = &rest[65..];
        proofs.push(WalletProof { coin, address, sig });
    }
    if proofs.len() > MAX_WALLETS {
        return Err("a wallets record holds at most 7 proofs (none: an empty set, which clears them)");
    }
    Ok((set, proofs))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sign(sk: &k256::ecdsa::SigningKey, owner: &str, coin: &str, addr: &str) -> [u8; 65] {
        let (s, rec) = sk.sign_prehash_recoverable(&core_digest(&wallet_proof_message(owner, coin, addr))).unwrap();
        let mut out = [0u8; 65];
        out[0] = 31 + rec.to_byte();
        out[1..].copy_from_slice(&s.to_bytes());
        out
    }

    /// Wie arcade-v1 wallet_proofs_check_for_every_kind_of_address_and_only_for_their_owner
    #[test]
    fn proofs_check_only_for_their_owner_and_coin() {
        let sk = k256::ecdsa::SigningKey::from_slice(&[3u8; 32]).unwrap();
        let pk = sk.verifying_key().to_encoded_point(true).as_bytes().to_vec();
        let h = crate::hash160(&pk);
        let owner = crate::arcl::address::base58check(83, &h);
        let ltc = coin_params("ltc").unwrap();
        let doge = coin_params("doge").unwrap();
        let la = crate::arcl::address::base58check(ltc.p2pkh_version, &h);
        let da = crate::arcl::address::base58check(doge.p2pkh_version, &h);
        let w = WalletProof { coin: "ltc".into(), address: la.clone(), sig: sign(&sk, &owner, "ltc", &la) };
        assert!(wallet_proof_ok(&owner, &w));
        assert!(!wallet_proof_ok("aZMeFRxRBPVUTxKssZ6LrQFpYNqren87Zx", &w), "another owner");
        assert!(!wallet_proof_ok(&owner, &WalletProof { coin: "doge".into(), ..w.clone() }), "another coin");
        let d = WalletProof { coin: "doge".into(), address: da.clone(), sig: sign(&sk, &owner, "doge", &da) };
        assert!(wallet_proof_ok(&owner, &d));
        let other = k256::ecdsa::SigningKey::from_slice(&[4u8; 32]).unwrap();
        assert!(!wallet_proof_ok(&owner, &WalletProof { sig: sign(&other, &owner, "ltc", &la), ..w.clone() }), "someone else's key");
        // Wire hin und zurueck, Grenzen wie v1
        let rec = data(OP_WALLETS, &wallets_body(9, &[w.clone(), d.clone()]));
        assert_eq!(parse_wallets(&rec), Some(Ok((9, vec![w.clone(), d]))));
        assert_eq!(parse_wallets(&data(OP_WALLETS, &wallets_body(10, &[]))), Some(Ok((10, vec![]))));
        assert!(matches!(parse_wallets(&data(OP_WALLETS, &[1, 2, 3])), Some(Err(_))));
        assert!(matches!(parse_wallets(&data(OP_WALLETS, &wallets_body(9, &vec![w.clone(); 8]))), Some(Err(_))));
        assert_eq!(parse_wallets(&data(6, b"hello")), None);
        // die Nachricht und Magic genau wie v1
        assert_eq!(wallet_proof_message("aX", "ltc", "LY"), "ARCADE wallet proof: aX holds ltc LY");
    }
}
