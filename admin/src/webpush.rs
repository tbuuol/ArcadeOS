//! Web Push Sender: VAPID (RFC 8292) + Verschluesselung "aes128gcm" (RFC 8291 / RFC 8188).
//! Versand ueber das System-curl. Der Inhalt (payload) wird nie geloggt oder zurueckgegeben.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes128Gcm, Nonce};
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64U;
use base64::Engine;
use hkdf::Hkdf;
use p256::ecdsa::{signature::Signer, Signature, SigningKey};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::{PublicKey, SecretKey};
use sha2::Sha256;

const RS: u32 = 4096;

/// VAPID-Schluesselpaar (P-256) des Servers.
pub struct Vapid {
    key: SecretKey,
}

/// Browser-Abo wie PushSubscription.toJSON() (keys base64url).
#[derive(Clone, Debug)]
pub struct Subscription {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
}

fn random_secret() -> Result<SecretKey, String> {
    for _ in 0..16 {
        let mut b = [0u8; 32];
        getrandom::getrandom(&mut b).map_err(|e| format!("getrandom: {e}"))?;
        if let Ok(k) = SecretKey::from_slice(&b) {
            return Ok(k);
        }
    }
    Err("kein gueltiger Schluessel".into())
}

fn b64u_dec(s: &str) -> Result<Vec<u8>, String> {
    B64U.decode(s.trim().trim_end_matches('=')).map_err(|e| format!("base64url: {e}"))
}

impl Vapid {
    /// Laedt den Schluessel aus `path` (JSON {"d": hex, "pub": b64url}) oder legt ihn an (0600).
    pub fn load_or_create(path: &Path) -> Result<Vapid, String> {
        if path.exists() {
            let s = std::fs::read_to_string(path).map_err(|e| format!("vapid lesen: {e}"))?;
            let v: serde_json::Value = serde_json::from_str(&s).map_err(|e| format!("vapid json: {e}"))?;
            let d = hex::decode(v["d"].as_str().unwrap_or("")).map_err(|e| format!("vapid hex: {e}"))?;
            let key = SecretKey::from_slice(&d).map_err(|_| "vapid: ungueltiger Schluessel".to_string())?;
            return Ok(Vapid { key });
        }
        let v = Vapid { key: random_secret()? };
        let j = serde_json::json!({ "d": hex::encode(v.key.to_bytes()), "pub": v.public_b64url() });
        if let Some(dir) = path.parent() {
            if !dir.as_os_str().is_empty() {
                std::fs::create_dir_all(dir).map_err(|e| format!("vapid dir: {e}"))?;
            }
        }
        let tmp = path.with_extension("tmp");
        {
            let mut o = std::fs::OpenOptions::new();
            o.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                o.mode(0o600);
            }
            let mut f = o.open(&tmp).map_err(|e| format!("vapid schreiben: {e}"))?;
            f.write_all(j.to_string().as_bytes()).map_err(|e| format!("vapid schreiben: {e}"))?;
            f.sync_all().ok();
        }
        std::fs::rename(&tmp, path).map_err(|e| format!("vapid rename: {e}"))?;
        Ok(v)
    }

    /// Unkomprimierter oeffentlicher Schluessel (65 Byte), base64url ohne Padding (applicationServerKey).
    pub fn public_b64url(&self) -> String {
        B64U.encode(self.key.public_key().to_encoded_point(false).as_bytes())
    }
}

/// RFC 8291 + RFC 8188 "aes128gcm", ein Record.
pub fn encrypt(sub: &Subscription, plaintext: &[u8]) -> Result<Vec<u8>, String> {
    let eph = random_secret()?;
    let mut salt = [0u8; 16];
    getrandom::getrandom(&mut salt).map_err(|e| format!("getrandom: {e}"))?;
    let ua_pub = b64u_dec(&sub.p256dh)?;
    let auth = b64u_dec(&sub.auth)?;
    encrypt_with(&ua_pub, &auth, plaintext, &eph, &salt)
}

fn encrypt_with(ua_pub: &[u8], auth: &[u8], plaintext: &[u8], eph: &SecretKey, salt: &[u8; 16]) -> Result<Vec<u8>, String> {
    if auth.len() != 16 {
        return Err("auth: 16 Byte erwartet".into());
    }
    if ua_pub.len() != 65 || ua_pub[0] != 4 {
        return Err("p256dh: 65 Byte unkomprimiert erwartet".into());
    }
    // Ein Record: Header(86) + plaintext + 0x02 + Tag(16) <= rs
    if 86 + plaintext.len() + 1 + 16 > RS as usize {
        return Err("Nachricht zu gross".into());
    }
    let ua = PublicKey::from_sec1_bytes(ua_pub).map_err(|_| "p256dh: ungueltiger Punkt".to_string())?;
    let as_pub = eph.public_key().to_encoded_point(false);
    let as_pub = as_pub.as_bytes();
    let shared = p256::ecdh::diffie_hellman(eph.to_nonzero_scalar(), ua.as_affine());
    let (cek, nonce) = derive(&shared.raw_secret_bytes()[..], auth, ua_pub, as_pub, salt)?;

    let mut pt = Vec::with_capacity(plaintext.len() + 1);
    pt.extend_from_slice(plaintext);
    pt.push(0x02);
    let cipher = Aes128Gcm::new_from_slice(&cek).map_err(|_| "aes key".to_string())?;
    let ct = cipher.encrypt(&Nonce::from(nonce), pt.as_slice()).map_err(|_| "aes-gcm".to_string())?;

    let mut out = Vec::with_capacity(86 + ct.len());
    out.extend_from_slice(salt);
    out.extend_from_slice(&RS.to_be_bytes());
    out.push(65);
    out.extend_from_slice(as_pub);
    out.extend_from_slice(&ct);
    Ok(out)
}

/// Schluessel/Nonce nach RFC 8291 §3.4 und RFC 8188 §2.2/2.3.
fn derive(ecdh: &[u8], auth: &[u8], ua_pub: &[u8], as_pub: &[u8], salt: &[u8]) -> Result<([u8; 16], [u8; 12]), String> {
    let mut key_info = Vec::with_capacity(14 + 130);
    key_info.extend_from_slice(b"WebPush: info\0");
    key_info.extend_from_slice(ua_pub);
    key_info.extend_from_slice(as_pub);
    let mut ikm = [0u8; 32];
    Hkdf::<Sha256>::new(Some(auth), ecdh).expand(&key_info, &mut ikm).map_err(|_| "hkdf".to_string())?;
    let hk = Hkdf::<Sha256>::new(Some(salt), &ikm);
    let mut cek = [0u8; 16];
    let mut nonce = [0u8; 12];
    hk.expand(b"Content-Encoding: aes128gcm\0", &mut cek).map_err(|_| "hkdf".to_string())?;
    hk.expand(b"Content-Encoding: nonce\0", &mut nonce).map_err(|_| "hkdf".to_string())?;
    Ok((cek, nonce))
}

/// Origin (scheme://host[:port]) des Endpoints = JWT "aud".
fn audience(endpoint: &str) -> Result<String, String> {
    let i = endpoint.find("://").ok_or("endpoint ohne scheme")?;
    let rest = &endpoint[i + 3..];
    let end = rest.find(|c| c == '/' || c == '?' || c == '#').unwrap_or(rest.len());
    if end == 0 {
        return Err("endpoint ohne host".into());
    }
    Ok(format!("{}{}", &endpoint[..i + 3], &rest[..end]))
}

/// RFC 8292: `vapid t=<JWT>, k=<public_b64url>` (ES256, exp = now + 12h).
pub fn vapid_header(v: &Vapid, endpoint: &str, subject: &str, now_unix: u64) -> String {
    let aud = audience(endpoint).unwrap_or_default();
    let header = B64U.encode(br#"{"typ":"JWT","alg":"ES256"}"#);
    let claims = serde_json::json!({ "aud": aud, "exp": now_unix + 12 * 3600, "sub": subject });
    let claims = B64U.encode(claims.to_string().as_bytes());
    let signing_input = format!("{header}.{claims}");
    let sig: Signature = SigningKey::from(&v.key).sign(signing_input.as_bytes());
    format!("vapid t={signing_input}.{}, k={}", B64U.encode(sig.to_bytes()), v.public_b64url())
}

/// Verschluesselt und schickt per curl. Rueckgabe: HTTP-Status (201 ok, 404/410 Abo weg).
pub fn send(v: &Vapid, sub: &Subscription, payload: &[u8], ttl: u32, subject: &str) -> Result<u16, String> {
    if !sub.endpoint.starts_with("https://") || sub.endpoint.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("endpoint: nur https".into());
    }
    let body = encrypt(sub, payload)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let auth = vapid_header(v, &sub.endpoint, subject, now);
    let mut child = Command::new("curl")
        .args(["-s", "-o", "/dev/null", "-w", "%{http_code}", "--max-time", "15", "-X", "POST"])
        .args(["-H", "Content-Encoding: aes128gcm"])
        .args(["-H", "Content-Type: application/octet-stream"])
        .arg("-H").arg(format!("TTL: {ttl}"))
        .args(["-H", "Urgency: high"])
        .arg("-H").arg(format!("Authorization: {auth}"))
        .args(["--data-binary", "@-", "--url"])
        .arg(&sub.endpoint)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("curl: {e}"))?;
    if let Some(mut si) = child.stdin.take() {
        si.write_all(&body).map_err(|e| format!("curl stdin: {e}"))?;
    }
    let out = child.wait_with_output().map_err(|e| format!("curl: {e}"))?;
    let code = String::from_utf8_lossy(&out.stdout).trim().parse::<u16>().unwrap_or(0);
    if code == 0 {
        return Err(format!("push: kein HTTP-Status (curl exit {:?})", out.status.code()));
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::{signature::Verifier, VerifyingKey};

    /// Empfaenger-Seite nach RFC 8291 (nur fuer Tests).
    fn decrypt(ua_priv: &SecretKey, auth: &[u8], body: &[u8]) -> Vec<u8> {
        let salt = &body[..16];
        assert_eq!(u32::from_be_bytes(body[16..20].try_into().unwrap()), RS);
        assert_eq!(body[20], 65);
        let as_pub = &body[21..86];
        let ua_pub = ua_priv.public_key().to_encoded_point(false);
        let asp = PublicKey::from_sec1_bytes(as_pub).unwrap();
        let shared = p256::ecdh::diffie_hellman(ua_priv.to_nonzero_scalar(), asp.as_affine());
        let (cek, nonce) = derive(&shared.raw_secret_bytes()[..], auth, ua_pub.as_bytes(), as_pub, salt).unwrap();
        let mut pt = Aes128Gcm::new_from_slice(&cek).unwrap().decrypt(&Nonce::from(nonce), &body[86..]).unwrap();
        assert_eq!(pt.pop(), Some(0x02));
        pt
    }

    #[test]
    fn webpush_roundtrip() {
        let ua = random_secret().unwrap();
        let mut auth = [0u8; 16];
        getrandom::getrandom(&mut auth).unwrap();
        let sub = Subscription {
            endpoint: "https://push.example.net/x".into(),
            p256dh: B64U.encode(ua.public_key().to_encoded_point(false).as_bytes()),
            auth: B64U.encode(auth),
        };
        let msg = br#"{"swap":"offer","id":42}"#;
        let body = encrypt(&sub, msg).unwrap();
        assert_eq!(body.len(), 86 + msg.len() + 1 + 16);
        assert_eq!(body[21], 4);
        assert_eq!(decrypt(&ua, &auth, &body), msg);
    }

    #[test]
    fn webpush_rfc8291_vector() {
        let d = |s: &str| b64u_dec(s).unwrap();
        let as_priv = SecretKey::from_slice(&d("yfWPiYE-n46HLnH0KqZOF1fJJU3MYrct3AELtAQ-oRw")).unwrap();
        assert_eq!(
            B64U.encode(as_priv.public_key().to_encoded_point(false).as_bytes()),
            "BP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27mlmlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A8"
        );
        let ua_pub = d("BCVxsr7N_eNgVRqvHtD0zTZsEc6-VV-JvLexhqUzORcxaOzi6-AYWXvTBHm4bjyPjs7Vd8pZGH6SRpkNtoIAiw4");
        let auth = d("BTBZMqHH6r4Tts7J_aSIgg");
        let salt: [u8; 16] = d("DGv6ra1nlYgDCS1FRnbzlw").try_into().unwrap();
        let body = encrypt_with(&ua_pub, &auth, b"When I grow up, I want to be a watermelon", &as_priv, &salt).unwrap();
        let want = "DGv6ra1nlYgDCS1FRnbzlwAAEABBBP4z9KsN6nGRTbVYI_c7VJSPQTBtkgcy27ml\
                    mlMoZIIgDll6e3vCYLocInmYWAmS6TlzAC8wEqKK6PBru3jl7A_yl95bQpu6cVPT\
                    pK4Mqgkf1CXztLVBSt2Ks3oZwbuwXPXLWyouBWLVWGNWQexSgSxsj_Qulcy4a-fN";
        assert_eq!(B64U.encode(&body), want);
        // und die Empfaenger-Seite mit dem RFC-Schluessel
        let ua_priv = SecretKey::from_slice(&d("q1dXpw3UpT5VOmu_cf_v6ih07Aems3njxI-JWgLcM94")).unwrap();
        assert_eq!(decrypt(&ua_priv, &auth, &body), b"When I grow up, I want to be a watermelon");
    }

    #[test]
    fn webpush_vapid_jwt() {
        let dir = std::env::temp_dir().join(format!("webpush-test-{}", std::process::id()));
        let path = dir.join("vapid.json");
        let v = Vapid::load_or_create(&path).unwrap();
        let v2 = Vapid::load_or_create(&path).unwrap();
        assert_eq!(v.public_b64url(), v2.public_b64url());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&dir);

        let h = vapid_header(&v, "https://updates.push.services.mozilla.com/wpush/v2/abc", "mailto:op@example.org", 1_000_000);
        let rest = h.strip_prefix("vapid t=").unwrap();
        let (jwt, k) = rest.split_once(", k=").unwrap();
        assert_eq!(k, v.public_b64url());
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        let hdr: serde_json::Value = serde_json::from_slice(&B64U.decode(parts[0]).unwrap()).unwrap();
        assert_eq!(hdr["alg"], "ES256");
        assert_eq!(hdr["typ"], "JWT");
        let c: serde_json::Value = serde_json::from_slice(&B64U.decode(parts[1]).unwrap()).unwrap();
        assert_eq!(c["aud"], "https://updates.push.services.mozilla.com");
        assert_eq!(c["exp"], 1_000_000 + 43_200);
        assert_eq!(c["sub"], "mailto:op@example.org");
        let sig_bytes = B64U.decode(parts[2]).unwrap();
        assert_eq!(sig_bytes.len(), 64);
        let sig = Signature::from_slice(&sig_bytes).unwrap();
        let pk = VerifyingKey::from_sec1_bytes(&B64U.decode(k).unwrap()).unwrap();
        pk.verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &sig).unwrap();
    }
}
