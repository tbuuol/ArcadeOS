//! arcnode: der eigene ARCADE-Knoten von ArcadeOS (Plan /state/log/arcade-knoten-plan-2026-12-08.md, Stufe 1).
//!
//! Ein eigenstaendiges Programm (nicht in chaind, eigene Nutzer-ID): folgt ARCADE Testnet (arctest) ueber das Mesh wie
//! ein arcade-v1-Knoten, prueft jeden Block voll nach den Regeln aus arcade-arc (dieselben wie v1), speichert Bloecke
//! und Blobs auf der NVMe, fuehrt Index und Mempool, gibt Transaktionen weiter, beantwortet die Fragen anderer Arcades
//! und warnt vor angekuendigten, unbekannten Regel-Versionen. Schreibt keine Bloecke (Stufe 2).
//!
//! Umgebung:
//!   ARCNODE_DIR     Daten (Standard /state/arcnode/data)
//!   ARCNODE_RPC     voller lokaler Port (Standard 127.0.0.1:47710)
//!   ARCNODE_SHARE   Share-Port, nur Lesen + Weitergeben (Standard 127.0.0.1:47711)
//!   ARCNODE_MESHD   meshd ext.sock (Standard /run/meshd/ext.sock)
//! Log auf stderr (das Startskript leitet es nach /state/arcnode/arcnode.log).

mod blobs;
mod index;
mod mesh;
mod node;
mod rpc;
mod settings;
mod store;

fn env(k: &str, d: &str) -> String {
    std::env::var(k).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| d.to_string())
}

/// Nur Adressen auf dem eigenen Geraet
fn local_only(addr: &str) -> String {
    if addr.starts_with("127.0.0.1:") || addr.starts_with("[::1]:") {
        addr.to_string()
    } else {
        eprintln!("arcnode: {addr} isn't local: only 127.0.0.1 is served");
        std::process::exit(2);
    }
}

fn main() {
    let dir = env("ARCNODE_DIR", "/state/arcnode/data");
    let rpc = local_only(&env("ARCNODE_RPC", "127.0.0.1:47710"));
    let share = local_only(&env("ARCNODE_SHARE", "127.0.0.1:47711"));
    let sock = env("ARCNODE_MESHD", "/run/meshd/ext.sock");
    let d = settings::def();
    eprintln!("arcnode {} starting: {} block 0 {}, rules known up to {}, data {dir}", env!("CARGO_PKG_VERSION"), settings::NET, d.zero_hex, arcade_arc::params::RULES_KNOWN);
    if let Err(e) = node::start(std::path::Path::new(&dir)) {
        eprintln!("arcnode: {e}");
        std::process::exit(1);
    }
    std::thread::spawn(move || rpc::serve(share, true));
    std::thread::spawn(move || mesh::run(sock));
    rpc::serve(rpc, false);
}
