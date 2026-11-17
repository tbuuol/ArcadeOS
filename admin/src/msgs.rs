//! Messenger (arcm, Pepecoin-Testnet): die Regeln liegen in arcrules (msgs.rs), die Nachrichten und das
//! Schluessel-Verzeichnis fuehrt chaind (arcade.rs; Fragen: cx.rs). Hier: Class-B/Class-C-Ausgaben bauen.
//! Entschluesselt wird NUR im Browser: die Box sieht keine Inhalte, keine Empfaenger und keine geheimen Schluessel.
use super::*;
pub use arcrules::msgs::*;

// ------------------------------------------------------------------ Senden: Class B / Class C bauen

/// Gueltiger komprimierter Punkt aus 31 verschleierten Bytes (encoding.py _make_fake_pubkey)
fn fake_pubkey(obf: &[u8]) -> Option<Vec<u8>> {
    let mut r = [0u8; 1];
    getrandom::getrandom(&mut r).ok();
    for off in 0..=255u8 {
        let mut k = vec![0x02];
        k.extend_from_slice(obf);
        k.push(r[0].wrapping_add(off));
        if k256::PublicKey::from_sec1_bytes(&k).is_ok() {
            return Some(k);
        }
    }
    None
}

/// Outputs einer Class-B-Nachricht von `from` (Adresse, Pubkey): Marker + Multisig, je 0,01 PEP
pub fn class_b_outputs(from: &str, pubkey: &[u8], arcm: &[u8]) -> Result<Vec<(u64, String)>, String> {
    let mut payload = ANYDATA_HEAD.to_vec();
    payload.extend_from_slice(arcm);
    let n = payload.len().div_ceil(30);
    if n > MAX_PACKETS {
        return Err(format!("Nachricht zu lang ({} Bytes, hoechstens {})", arcm.len(), MAX_PACKETS * 30 - 4));
    }
    let hashes = obfuscation(from, n);
    let mut fakes = Vec::new();
    for i in 0..n {
        let mut plain = vec![(i + 1) as u8];
        plain.extend_from_slice(&payload[i * 30..((i + 1) * 30).min(payload.len())]);
        plain.resize(PACKET, 0);
        let obf: Vec<u8> = plain.iter().zip(&hashes[i][..PACKET]).map(|(a, b)| a ^ b).collect();
        fakes.push(fake_pubkey(&obf).ok_or("kein gueltiger Punkt")?);
    }
    let mut outs = vec![(DUST, hex::encode(marker_script()))];
    for pair in fakes.chunks(2) {
        let mut s = vec![0x51, 33];
        s.extend_from_slice(pubkey);
        for k in pair {
            s.push(33);
            s.extend_from_slice(k);
        }
        s.push(0x51 + pair.len() as u8);
        s.push(0xae);
        outs.push((DUST, hex::encode(s)));
    }
    Ok(outs)
}

/// OP_RETURN einer Schluessel-Ankuendigung: "arcd" || AnyData || "arcm" 01 03 pk [01 hash160 0] [03 len tag]
pub fn announce_output(pubkey: &[u8; 32], addr_h160: &[u8], tag: Option<&str>) -> String {
    let mut d = MARKER.to_vec();
    d.extend_from_slice(&ANYDATA_HEAD);
    d.extend_from_slice(ARCM);
    d.extend_from_slice(&[1, 3]);
    d.extend_from_slice(pubkey);
    d.push(1);
    d.extend_from_slice(addr_h160);
    d.push(0);
    if let Some(t) = tag.filter(|t| d.len() + 2 + t.len() <= 80) {
        d.push(3);
        d.push(t.len() as u8);
        d.extend_from_slice(t.as_bytes());
    }
    op_return_script(&d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn class_b_roundtrip() {
        let from = "nfqSKD76CiBuoAMZNkUBuiHYSaPxG2KidZ";
        let pk = k256::SecretKey::from_slice(&[7u8; 32]).unwrap().public_key();
        let pkb = k256::elliptic_curve::sec1::ToEncodedPoint::to_encoded_point(&pk, true).as_bytes().to_vec();
        let msg: Vec<u8> = b"arcm\x01\x01\x00\x05hello, this is a message that spans several packets of thirty bytes".to_vec();
        let outs = class_b_outputs(from, &pkb, &msg).unwrap();
        let scripts: Vec<Vec<u8>> = outs.iter().map(|o| hex::decode(&o.1).unwrap()).collect();
        let pairs: Vec<(u64, &[u8])> = scripts.iter().map(|s| (DUST, s.as_slice())).collect();
        let data = decode_class_b(from, &pairs).unwrap();
        assert_eq!(&data[..4], &ANYDATA_HEAD);
        assert_eq!(&data[4..4 + msg.len()], &msg[..]);
        assert!(data[4 + msg.len()..].iter().all(|b| *b == 0));
        assert_eq!(obfuscation(from, 2)[1], sha256(hex::encode_upper(sha256(from.as_bytes())).as_bytes()));
    }

    /// Ankuendigung mit langem @name (80 Bytes) muss als PUSHDATA1 lesbar sein - wie am 2026-11-15 mit @zzmsgtest1
    #[test]
    fn announce_long_tag_readable() {
        for tag in ["ab", "tbuuol", "zzmsgtest1", "abcdefghijkl"] {
            let s = hex::decode(announce_output(&[9u8; 32], &[1u8; 20], Some(tag))).unwrap();
            let d = op_return_data(&s).expect("OP_RETURN lesbar");
            let p = d.strip_prefix(MARKER).unwrap().strip_prefix(&ANYDATA_HEAD).unwrap();
            let (key, _, _) = announcement(p).expect("Ankuendigung lesbar");
            assert_eq!(key, hex::encode([9u8; 32]));
            assert!(p.ends_with(tag.as_bytes()) || d.len() + 2 + tag.len() > 80);
        }
    }
}
