//! Schalter fuer den Merge-Miner der Box (Reiter "Miner"). Der Admin schaltet nicht selbst (er laeuft nicht als root):
//! er schreibt nur die Schalter-Datei `miner.on` mit der boot_id dieses Systemstarts. Ein Waechter als root
//! (mergemine/switch.sh) startet und stoppt den Miner danach und schreibt den Stand nach /state/web/monitor/miner.json,
//! den auch die Monitor-Seite zeigt. Nach einem Reboot passt die boot_id nicht mehr: der Schalter ist dann aus.

use serde_json::{json, Value};
use std::path::Path;

const STATUS: &str = "/state/web/monitor/miner.json";
const BOOT_ID: &str = "/proc/sys/kernel/random/boot_id";
/// so alt darf der Stand des Waechters hoechstens sein (Sekunden), sonst laeuft er nicht
const FRESH: u64 = 30;

fn boot_id() -> String {
    std::fs::read_to_string(BOOT_ID).unwrap_or_default().trim().to_string()
}

/// Der signierte Text: wie die Apps, mit "miner on" oder "miner off"
pub fn message(node: &str, nonce: &str, on: bool) -> String {
    format!("arcadeos-miner\n{node}\n{nonce}\nminer {}", if on { "on" } else { "off" })
}

fn switch_on(file: &Path, boot: &str) -> bool {
    !boot.is_empty() && std::fs::read_to_string(file).is_ok_and(|s| s.trim() == boot)
}

fn write_switch(file: &Path, on: bool, boot: &str) -> Result<(), String> {
    if on {
        if boot.is_empty() {
            return Err("boot_id nicht lesbar".into());
        }
        let tmp = file.with_extension("new");
        std::fs::write(&tmp, format!("{boot}\n")).and_then(|_| std::fs::rename(&tmp, file)).map_err(|e| e.to_string())
    } else {
        match std::fs::remove_file(file) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        }
    }
}

fn view(file: &Path, status: &Path, boot: &str, now: u64) -> Value {
    let st: Value = std::fs::read_to_string(status).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or(Value::Null);
    let fresh = st["t"].as_u64().is_some_and(|t| t + FRESH >= now);
    json!({
        "switch": switch_on(file, boot),
        "watcher": fresh,
        "running": fresh && st["running"] == true,
        "miner": if fresh { st["miner"].clone() } else { Value::Null },
    })
}

pub fn status(state: &Path) -> Value {
    view(&state.join("miner.on"), Path::new(STATUS), &boot_id(), crate::now())
}

pub fn set(state: &Path, on: bool) -> Result<Value, String> {
    write_switch(&state.join("miner.on"), on, &boot_id())?;
    Ok(status(state))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switch_holds_only_for_this_boot() {
        let d = std::env::temp_dir().join(format!("miner-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let (f, s) = (d.join("miner.on"), d.join("miner.json"));
        assert!(!switch_on(&f, "b1"));
        write_switch(&f, true, "b1").unwrap();
        assert!(switch_on(&f, "b1"));
        assert!(!switch_on(&f, "b2"), "after a reboot the switch is off");
        assert!(write_switch(&f, true, "").is_err());
        write_switch(&f, false, "b1").unwrap();
        write_switch(&f, false, "b1").unwrap();
        assert!(!switch_on(&f, "b1"));
        // Stand des Waechters: nur frisch gilt er
        std::fs::write(&s, r#"{"on":true,"running":true,"t":1000,"miner":{"rate":21000}}"#).unwrap();
        let v = view(&f, &s, "b1", 1010);
        assert_eq!((v["watcher"].clone(), v["running"].clone(), v["miner"]["rate"].clone()), (json!(true), json!(true), json!(21000)));
        let v = view(&f, &s, "b1", 1031);
        assert_eq!((v["watcher"].clone(), v["running"].clone(), v["miner"].clone()), (json!(false), json!(false), Value::Null));
        assert_eq!(message("n", "x", true), "arcadeos-miner\nn\nx\nminer on");
        std::fs::remove_dir_all(&d).ok();
    }
}
