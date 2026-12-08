//! Blobs der ARCADE-Chain (Arcade Git: Manifeste, Git-Packs, Texte), die hier fehlen: vom eigenen Knoten (arcnode,
//! Knoten-Plan Schritt 9). Der Knoten haelt die Blobs der Bloecke, die er nimmt; fehlt ihm einer (ein alter Block
//! ohne die Bytes), holt er ihn von den Arcades im Mesh ("bq", Stuecke zu 48 000 Bytes) und prueft, dass die Bytes zur
//! Kennung passen. Dieser Admin prueft das noch einmal, bevor er speichert: nichts Ungeprueftes wird ausgeliefert.

use serde_json::json;

/// Ein Blob, der hier fehlt, vom Knoten holen (der ihn notfalls im Mesh holt), pruefen und speichern.
/// Ok(()) = er liegt jetzt hier.
pub fn fetch(id_hex: &str) -> Result<(), String> {
    if crate::appnets::blob(id_hex).is_some() {
        return Ok(());
    }
    let id: [u8; 32] = hex::decode(id_hex).ok().and_then(|b| b.try_into().ok()).ok_or("not a blob id")?;
    let r = crate::arc::one("getblob", json!([id_hex, true]))?;
    let bytes = r["hex"].as_str().and_then(|s| hex::decode(s).ok()).ok_or("ARCADE node: blob without bytes")?;
    if crate::arc::blob_id(&bytes) != id {
        return Err("ARCADE node: the bytes aren't the blob's".into());
    }
    let kind = r["kind"].as_str().unwrap_or("").chars().filter(|c| !c.is_control()).take(arcade_arc::blob::MAX_TYPE).collect();
    // Klasse wie der Knoten sie kennt (255: ueber das Mesh geholt, nicht aus einem Block)
    let class = r["class"].as_u64().map(|c| c.min(255) as u8).unwrap_or(255);
    let x = crate::arc::BlobOut { id, bytes, kind, encoding: (r["gz"] == true) as u8, class };
    crate::appnets::save_blob(&x)
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_blob_id_is_from_its_bytes() {
        // ARCADE_TEST_BLOB=<Datei> pruefen, dass ihre Kennung ihr Dateiname ist (ein von einer Arcade geholter Blob)
        if let Ok(p) = std::env::var("ARCADE_TEST_BLOB") {
            let b = std::fs::read(&p).unwrap();
            let name = std::path::Path::new(&p).file_name().unwrap().to_string_lossy().trim_start_matches("b-").to_string();
            assert_eq!(hex::encode(crate::arc::blob_id(&b)), name);
        }
        assert_ne!(crate::arc::blob_id(b"a"), crate::arc::blob_id(b"b"));
        // keine Kennung: gar nicht gefragt
        assert!(super::fetch("xyz").is_err());
    }
}
