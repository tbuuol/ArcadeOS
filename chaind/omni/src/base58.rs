//! Base58Check, wie die Adressen der Ketten (Omni vergleicht Absender und Empfaenger als Text, und die Class-B-
//! Verschleierung haengt am Text des Absenders)

const ALPHABET: &[u8; 58] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

fn checksum(data: &[u8]) -> [u8; 4] {
    let h = arcade_chain::hash::sha256(&arcade_chain::hash::sha256(data));
    [h[0], h[1], h[2], h[3]]
}

pub fn encode(data: &[u8]) -> String {
    let zeros = data.iter().take_while(|b| **b == 0).count();
    let mut digits: Vec<u8> = Vec::with_capacity(data.len() * 138 / 100 + 1);
    for &byte in &data[zeros..] {
        let mut carry = byte as u32;
        for d in digits.iter_mut() {
            carry += (*d as u32) << 8;
            *d = (carry % 58) as u8;
            carry /= 58;
        }
        while carry > 0 {
            digits.push((carry % 58) as u8);
            carry /= 58;
        }
    }
    let mut s = String::with_capacity(zeros + digits.len());
    s.extend(std::iter::repeat('1').take(zeros));
    s.extend(digits.iter().rev().map(|d| ALPHABET[*d as usize] as char));
    s
}

/// Version + Nutzdaten mit Pruefsumme
pub fn encode_check(version: u8, payload: &[u8]) -> String {
    let mut v = Vec::with_capacity(1 + payload.len() + 4);
    v.push(version);
    v.extend_from_slice(payload);
    let c = checksum(&v);
    v.extend_from_slice(&c);
    encode(&v)
}

pub fn decode(s: &str) -> Option<Vec<u8>> {
    let zeros = s.bytes().take_while(|b| *b == b'1').count();
    let mut bytes: Vec<u8> = Vec::new();
    for c in s.bytes().skip(zeros) {
        let mut carry = ALPHABET.iter().position(|a| *a == c)? as u32;
        for b in bytes.iter_mut() {
            carry += (*b as u32) * 58;
            *b = (carry & 0xff) as u8;
            carry >>= 8;
        }
        while carry > 0 {
            bytes.push((carry & 0xff) as u8);
            carry >>= 8;
        }
    }
    let mut out = vec![0u8; zeros];
    out.extend(bytes.iter().rev());
    Some(out)
}

/// Dekodiert und prueft die Pruefsumme; gibt Version + Nutzdaten
pub fn decode_check(s: &str) -> Option<Vec<u8>> {
    let v = decode(s)?;
    if v.len() < 5 {
        return None;
    }
    let (body, c) = v.split_at(v.len() - 4);
    (checksum(body) == c).then(|| body.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_checksum() {
        let a = "LTceXoduS2cetpWJSe47M25i5oKjEccN1h";
        let v = decode_check(a).unwrap();
        assert_eq!(encode_check(v[0], &v[1..]), a);
        assert!(decode_check("LTceXoduS2cetpWJSe47M25i5oKjEccN1i").is_none());
        assert_eq!(encode_check(0, &[0u8; 20]), "1111111111111111111114oLvT2");
    }
}
