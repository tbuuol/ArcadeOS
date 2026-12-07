//! Schreiben auf die ARCADE-Chain fuer Apps (Arcade Git Stufe 3): Repositories wie arcade-v1 reposvc.rs.
//!
//! * Die Seite bittet: `POST /r/repo/<op>` (push, fork, maintainer, item_open, item_comment, item_state), Stand unter
//!   `GET /r/repo/req/<id>`, eigener @tag unter `GET /r/repo/me`. Eine Bitte ist nie eine Aktion.
//! * Das App-Fenster des Angemeldeten sieht die offenen Bitten (/api/repoasks), zeigt sie mit Gebuehr, und nur nach
//!   dem Ja signiert der Browser (Tresor mit Passwort, crypto.js signTx). Die Box baut nur UNSIGNIERTE
//!   Transaktionen und prueft, dass genau die zurueckkommen. Die Box hat keine Schluessel.
//! * Mehrere Schritte (wie v1): Blob-Transaktion (Packs + Index + Manifest bzw. der Text als JSON), dann der
//!   Datensatz ("arcd"), der das Wechselgeld der ersten ausgibt. Der Browser signiert der Reihe nach; die Box baut
//!   den naechsten Schritt erst, wenn sie die txid des vorigen kennt.
//! * Absender = erster Input = die ARCADE-Adresse des Kontos (gleicher Schluessel wie seine Pepecoin-Testnet-Adresse,
//!   Version 0x53) - sie muss einen @tag auf ARCADE haben.
//! * Einreichen (geliehen): die Blob-Bytes als `ac`-Rahmen `bl` an die Teiler der Kette, danach die Transaktion per
//!   `sendrawtransaction`. Ein Push-Datensatz erst, wenn die Packs in einem Block sind (der Ledger prueft das Manifest).
//! * Klassen und Gebuehren wie v1: Blobs Permanent, Gebuehr je angefangenem kB (2 x Mindestsatz) plus Blob-Gebuehr.

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use arcade_arc::blob::{self, Class, Encoding, Record};
use serde_json::{json, Value};

use crate::arcl::repos;
use crate::{now, App};

const ASK_FOR: u64 = 3600; // eine unbeantwortete Bitte verfaellt (wie /r/send)
const KEEP_FOR: u64 = 24 * 3600;
const MAX_WAITING: usize = 5;
const MAX_ROWS: usize = 2000;
/// Neue Blobs eines Pushs aus einer App hoechstens (v1 MAX_PUSH: ein Block, Platz fuer die Datensaetze)
pub const MAX_PUSH: usize = 3_800_000;
/// So lange wartet ein Push auf seinen Block, ein Schritt auf freie Coins (v1 WAIT_SECS)
const WAIT_SECS: u64 = 45 * 60;
/// Gebuehr je angefangenem kB (v1: die Wallet zahlt das Doppelte des Mindestsatzes)
const FEE_PER_KB: u64 = 2 * arcade_arc::params::MIN_FEE_PER_KB;
const DUST: u64 = arcade_arc::params::DUST;
/// Class C: "arcd" + Nutzlast hoechstens (v1 ARCADE_CLASS_C_MAX)
const CLASS_C_MAX: usize = 4 + 1024;
/// Stueckgroesse der `bl`-Rahmen
const PIECE: usize = 48_000;
const MARKER: &[u8] = b"arcd";

const PACK: &str = "application/x-git-packed-objects";
const IDX: &str = "application/x-git-packed-objects-toc";
const JSON: &str = "application/json";

// ------------------------------------------------------------------ Bitten

#[derive(Clone, Debug)]
struct Ask {
    id: String,
    account: String,
    arc: String, // ARCADE-Adresse des Kontos
    tag: String,
    card: String,
    page: String,
    op: String,
    args: Value,
    files: usize,
    what: String,
    repo: String,
    status: String, // pending | sent | denied | failed | expired
    error: String,
    progress: Value, // {state, step, txids, error}
    created: u64,
    // die Schritte: gebaut (unsigniert) und signiert
    plan: Vec<Value>,
    signed: Vec<String>,
}

impl Ask {
    fn to_json(&self) -> Value {
        json!({"id": self.id, "account": self.account, "arc": self.arc, "tag": self.tag, "card": self.card, "page": self.page,
            "op": self.op, "args": self.args, "files": self.files, "what": self.what, "repo": self.repo, "status": self.status,
            "error": self.error, "progress": self.progress, "created": self.created, "plan": self.plan, "signed": self.signed})
    }
    fn from_json(v: &Value) -> Option<Ask> {
        let s = |k: &str| v[k].as_str().map(String::from);
        Some(Ask {
            id: s("id")?, account: s("account")?, arc: s("arc")?, tag: s("tag")?, card: s("card")?, page: s("page")?, op: s("op")?,
            args: v["args"].clone(), files: v["files"].as_u64()? as usize, what: s("what")?, repo: s("repo")?, status: s("status")?,
            error: s("error")?, progress: v["progress"].clone(), created: v["created"].as_u64()?,
            plan: v["plan"].as_array().cloned().unwrap_or_default(),
            signed: v["signed"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default(),
        })
    }
    /// Wie die Seite eine Bitte sieht (v1 reposvc status)
    fn told(&self) -> Value {
        json!({"id": self.id, "status": self.status, "op": self.op, "what": self.what, "repo": self.progress,
            "error": if self.error.is_empty() { Value::Null } else { json!(self.error) }})
    }
}

struct Store {
    path: std::path::PathBuf,
    dir: std::path::PathBuf,
    rows: HashMap<String, Ask>,
}

static STORE: Mutex<Option<Store>> = Mutex::new(None);
/// Coins, die eine gebaute, noch nicht fertige Bitte ausgibt (txid:vout): keine zweite Bitte nimmt sie
static APP: std::sync::OnceLock<std::sync::Arc<App>> = std::sync::OnceLock::new();

/// Beim Start (main.rs): die App fuer das Senden im Hintergrund
pub fn init(app: std::sync::Arc<App>) {
    let _ = APP.set(app);
}

static RESERVED: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

fn with<R>(app: &App, f: impl FnOnce(&mut Store) -> R) -> R {
    let mut g = STORE.lock().unwrap();
    let s = g.get_or_insert_with(|| {
        let path = app.cfg.state.join("repoasks.json");
        let dir = app.cfg.state.join("repoasks");
        let raw: Vec<Value> = std::fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let mut rows: HashMap<String, Ask> = raw.iter().filter_map(Ask::from_json).map(|a| (a.id.clone(), a)).collect();
        // nach einem Neustart: was mitten im Senden war, ist nicht fertig geworden
        for a in rows.values_mut() {
            if a.status == "sent" && a.progress["state"] == "working" {
                a.progress["state"] = json!("failed");
                a.progress["error"] = json!("the arcade restarted while this was being sent");
            }
        }
        Store { path, dir, rows }
    });
    tidy(s, now());
    f(s)
}

fn tidy(s: &mut Store, t: u64) {
    for a in s.rows.values_mut() {
        if a.status == "pending" && t.saturating_sub(a.created) > ASK_FOR {
            a.status = "expired".into();
            unreserve(&a.id);
        }
    }
    let gone: Vec<String> = s.rows.values().filter(|a| t.saturating_sub(a.created) > KEEP_FOR).map(|a| a.id.clone()).collect();
    for id in gone {
        s.rows.remove(&id);
        let _ = std::fs::remove_dir_all(s.dir.join(&id));
    }
}

fn save(s: &Store) {
    let v: Vec<Value> = s.rows.values().map(Ask::to_json).collect();
    let tmp = s.path.with_extension("new");
    if std::fs::write(&tmp, Value::Array(v).to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &s.path);
    }
}

fn set(app: &App, id: &str, f: impl FnOnce(&mut Ask)) {
    with(app, |s| {
        if let Some(x) = s.rows.get_mut(id) {
            f(x);
        }
        save(s);
    });
}

fn get(app: &App, id: &str) -> Option<Ask> {
    with(app, |s| s.rows.get(id).cloned())
}

fn reserve(id: &str, coins: &[String]) {
    let mut g = RESERVED.lock().unwrap();
    let m = g.get_or_insert_with(HashMap::new);
    for c in coins {
        m.insert(c.clone(), id.to_string());
    }
}

fn unreserve(id: &str) {
    if let Some(m) = RESERVED.lock().unwrap().as_mut() {
        m.retain(|_, v| v != id);
    }
}

fn reserved_by_others(id: &str) -> HashSet<String> {
    RESERVED.lock().unwrap().as_ref().map(|m| m.iter().filter(|(_, v)| v.as_str() != id).map(|(k, _)| k.clone()).collect()).unwrap_or_default()
}

// ------------------------------------------------------------------ Adressen und Pruefen

/// Die ARCADE-Adresse zum Pepecoin-Testnet-Konto: derselbe Schluessel (Pfad m/44'/1'/0'/0/0), andere Versionsnummer
pub fn arc_address(pep_test: &str) -> Option<String> {
    let k = crate::utxo::key_of(pep_test).filter(|k| k[0] == 0)?;
    Some(crate::arcl::address::base58check(crate::arc::params().p2pkh_version, &k[1..21]))
}

fn p2pkh_of(address: &str) -> Option<Vec<u8>> {
    use sha2::{Digest, Sha256};
    let b = bs58::decode(address).into_vec().ok().filter(|b| b.len() == 25)?;
    let sum = Sha256::digest(Sha256::digest(&b[..21]));
    (sum[..4] == b[21..] && b[0] == crate::arc::params().p2pkh_version).then(|| [&[0x76, 0xa9, 0x14][..], &b[1..21], &[0x88, 0xac]].concat())
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or("")
}

fn full(name: &str, mine: Option<&str>) -> Result<String, String> {
    repos::full_name(name, mine).map_err(|e| format!("{name}: {e}"))
}

fn blob_id(bytes: &[u8], kind: &str) -> String {
    hex::encode(Record::of(bytes, Class::Permanent, Encoding::Plain, kind).id(crate::arc::net()))
}

/// Die Packs, die ein schon vorhandenes Manifest nennt (Blob-Kennungen), um die eines neuen zu pruefen
fn packs_of_manifest(id: &str) -> HashSet<String> {
    if id.len() != 64 {
        return HashSet::new();
    }
    let get = || crate::appnets::blob(id).map(|x| x.2);
    let Some(b) = get().or_else(|| crate::arcblob::fetch(id).ok().and_then(|_| get())) else { return HashSet::new() };
    let m: Value = serde_json::from_slice(&b).unwrap_or(Value::Null);
    m["packs"].as_array().into_iter().flatten().flat_map(|p| [s(p, "pack").to_string(), s(p, "idx").to_string()]).collect()
}

/// Eine Bitte pruefen und in Worte fassen (v1 reposvc check): (was, Repository, Argumente, Dateien)
fn check(op: &str, b: &Value, tag: &str) -> Result<(String, String, Value, Vec<(Vec<u8>, String)>), String> {
    let exists = |f: &str| crate::arcgit::repo_info(f).is_some();
    let title = |t: &str| t.chars().take(80).collect::<String>();
    match op {
        "push" => {
            let f = full(s(b, "repo"), Some(tag))?;
            let owner = f.split('/').next().unwrap_or("");
            let info = crate::arcgit::repo_info(&f);
            if owner != tag && !info.as_ref().is_some_and(|i| i.1.iter().any(|m| m == tag)) {
                return Err(format!("@{tag} can't push to @{f}: fork it first"));
            }
            let mut files = Vec::new();
            let mut total = 0;
            for x in b["files"].as_array().ok_or("files required")? {
                use base64::Engine as _;
                let bytes = base64::engine::general_purpose::STANDARD.decode(s(x, "b64")).map_err(|_| "a file isn't base64")?;
                total += bytes.len();
                let kind = match s(x, "type") {
                    t @ (PACK | IDX | JSON) => t.to_string(),
                    t => return Err(format!("a push carries git packs, their indexes and a manifest, not {t}")),
                };
                if bytes.is_empty() || bytes.len() > blob::MAX_BLOB_BYTES {
                    return Err("a file is 1 byte to 4 MB".into());
                }
                files.push((bytes, kind));
            }
            if total > MAX_PUSH {
                return Err(format!("a push from an app is at most {} MB at once", MAX_PUSH / 1_000_000));
            }
            let mut m: Value = files.last().filter(|f| f.1 == JSON).and_then(|f| serde_json::from_slice(&f.0).ok()).ok_or("the last file is the manifest")?;
            if m["git"] != "manifest" || !m["refs"].is_object() || !m["packs"].is_array() {
                return Err("the manifest isn't a git manifest".into());
            }
            // Eine Seite kann keine Blob-Kennungen bilden: das Manifest nennt neue Packs mit leeren Kennungen, die hier
            // aus Pack und Index dieses Pushs gefuellt werden (wie v1)
            let mut ids = HashMap::new();
            for w in files[..files.len() - 1].chunks(2) {
                let [(pack, pk), (idx, ik)] = w else { return Err("packs come with their indexes".into()) };
                if pk != PACK || ik != IDX || pack.len() < 32 || &pack[..4] != b"PACK" {
                    return Err("packs come with their indexes".into());
                }
                ids.insert(hex::encode(&pack[pack.len() - 20..]), (blob_id(pack, pk), blob_id(idx, ik)));
            }
            // schon auf der Chain: was das jetzige Manifest des Repositories (bzw. bei einem Fork: das der Quelle, ueber
            // "prev"/"base") nennt
            let mut known = HashSet::new();
            for mid in [info.as_ref().map(|i| i.0.clone()).unwrap_or_default(), s(b, "base").to_string(), s(&m, "prev").to_string()] {
                known.extend(packs_of_manifest(&mid.to_lowercase()));
            }
            for pk in m["packs"].as_array_mut().into_iter().flatten() {
                let name = s(pk, "name").to_string();
                if let Some((p, i)) = ids.get(&name) {
                    pk["pack"] = json!(p);
                    pk["idx"] = json!(i);
                }
                for k in ["pack", "idx"] {
                    let id = s(pk, k).to_string();
                    if !known.contains(&id) && !ids.values().any(|(p, i)| *p == id || *i == id) {
                        return Err(format!("the manifest names pack {name}, which isn't on the ARCADE chain"));
                    }
                }
            }
            let last = files.len() - 1;
            files[last].0 = serde_json::to_vec(&m).map_err(|e| e.to_string())?;
            let branch = s(b, "branch").to_string();
            let msg = title(s(b, "message"));
            if let Some(n) = b["merge"].as_u64() {
                let it = crate::arcgit::items_of(&f, Some(n as u32)).ok().and_then(|v| v["items"].get(0).cloned()).ok_or(format!("no pull request #{n} on @{f}"))?;
                if it["kind"] != "pull" || it["state"] != "open" {
                    return Err(format!("#{n} isn't an open pull request"));
                }
                let what = format!("merge pull request #{n} into @{f} ({} new KB)", total.div_ceil(1000));
                return Ok((what, f.clone(), json!({"repo": f, "branch": branch, "message": msg, "merge": n}), files));
            }
            // Regeln v4: der Push nennt das Manifest, auf dem er aufbaut (wie v1: base der Seite, sonst prev des
            // Manifests, sonst das jetzige des Repositories)
            let base = match (b["base"].as_str(), m.get("prev")) {
                (Some(x), _) => x.trim().to_lowercase(),
                (None, Some(Value::String(p))) => p.trim().to_lowercase(),
                (None, Some(Value::Null)) => String::new(),
                _ => info.as_ref().map(|i| i.0.clone()).unwrap_or_default(),
            };
            if !base.is_empty() && !(base.len() == 64 && base.bytes().all(|c| c.is_ascii_hexdigit())) {
                return Err("base is a manifest blob id (64 hex), or \"\" for a new repository".into());
            }
            let force = b["force"] == true;
            let what = format!("{}push {}{} to @{f} ({} new KB)", if force { "force-" } else { "" }, if msg.is_empty() { "a commit".into() } else { format!("“{msg}”") },
                if branch.is_empty() { String::new() } else { format!(" on {branch}") }, total.div_ceil(1000));
            Ok((what, f.clone(), json!({"repo": f, "branch": branch, "message": msg, "new": !exists(&f), "base": base, "force": force}), files))
        }
        "fork" => {
            let src = full(s(b, "from"), None)?;
            if !exists(&src) {
                return Err(format!("no repository @{src} on the ARCADE chain"));
            }
            let name = if s(b, "name").is_empty() { src.split('/').nth(1).unwrap_or("").to_string() } else { s(b, "name").to_string() };
            let f = full(&name, Some(tag))?;
            if exists(&f) {
                return Err(format!("@{f} already exists"));
            }
            Ok((format!("fork @{src} as @{f}"), f.clone(), json!({"from": src, "name": f}), vec![]))
        }
        "maintainer" => {
            let f = full(s(b, "repo"), Some(tag))?;
            let add = b["add"].as_bool().unwrap_or(true);
            let t = s(b, "tag").trim_start_matches('@').to_lowercase();
            if f.split('/').next() != Some(tag) {
                return Err("only the owner names maintainers".into());
            }
            if t.is_empty() {
                return Err("tag required".into());
            }
            Ok((format!("{} @{t} {} the maintainers of @{f}", if add { "add" } else { "remove" }, if add { "to" } else { "from" }), f.clone(), json!({"repo": f, "tag": t, "add": add}), vec![]))
        }
        "item_open" => {
            let f = full(s(b, "repo"), None)?;
            if !exists(&f) {
                return Err(format!("no repository @{f} on the ARCADE chain"));
            }
            let kind = if matches!(s(b, "kind"), "pull" | "pr") { "pull" } else { "issue" };
            if s(b, "title").trim().is_empty() {
                return Err("a title is needed".into());
            }
            if s(b, "body").len() > 60_000 {
                return Err("the text is at most 60 KB".into());
            }
            let mut a = json!({"repo": f, "kind": kind, "title": s(b, "title").chars().take(256).collect::<String>(), "body": s(b, "body")});
            for k in ["from", "manifest", "head"] {
                if !b[k].is_null() {
                    a[k] = b[k].clone();
                }
            }
            let what = format!("open {} “{}” on @{f}", if kind == "pull" { "a pull request" } else { "an issue" }, title(s(b, "title")));
            Ok((what, f, a, vec![]))
        }
        "item_comment" => {
            let f = full(s(b, "repo"), None)?;
            let n = b["number"].as_u64().ok_or("number required")?;
            if s(b, "body").len() > 60_000 {
                return Err("the text is at most 60 KB".into());
            }
            let review = match s(b, "review") {
                "" | "comment" => None,
                r @ ("approve" | "changes") => Some(r.to_string()),
                r => return Err(format!("review is approve or changes, not {r}")),
            };
            let what = match review.as_deref() {
                Some("approve") => format!("approve #{n} on @{f}"),
                Some(_) => format!("ask for changes on #{n} of @{f}"),
                None => format!("comment on #{n} of @{f}"),
            };
            Ok((what, f.clone(), json!({"repo": f, "number": n, "body": s(b, "body"), "review": review}), vec![]))
        }
        "item_state" => {
            let f = full(s(b, "repo"), None)?;
            let n = b["number"].as_u64().ok_or("number required")?;
            let st = s(b, "state");
            if !matches!(st, "open" | "closed" | "merged") {
                return Err("state is open, closed or merged".into());
            }
            if st == "merged" && s(b, "manifest").len() != 64 {
                return Err("a merge names the manifest the repository moves to".into());
            }
            let verb = match st { "open" => "reopen", "closed" => "close", _ => "merge" };
            Ok((format!("{verb} #{n} on @{f}"), f.clone(), json!({"repo": f, "number": n, "state": st, "manifest": b["manifest"]}), vec![]))
        }
        _ => Err(format!("no repository op called {op}")),
    }
}

// ------------------------------------------------------------------ die Seite bittet (r.rs)

/// GET /r/repo/me: der @tag des Betrachters auf ARCADE (der Autor dessen, was er schreibt)
pub fn me(t: &crate::viewer::Ticket) -> (u16, Value) {
    let Some(arc) = arc_address(&t.address) else { return (200, json!({"tag": null, "error": "this account has no address"})) };
    if crate::arcgit::height().is_none() {
        return (200, json!({"tag": null, "address": arc, "chain": crate::arc::NET, "error": "this arcade is still reading the ARCADE chain"}));
    }
    match crate::arcgit::tag_of_address(&arc) {
        Some(tag) => (200, json!({"tag": tag, "address": arc, "chain": crate::arc::NET})),
        None => (200, json!({"tag": null, "address": arc, "chain": crate::arc::NET, "error": "this account has no @tag on the ARCADE chain yet: claim one first"})),
    }
}

/// POST /r/repo/<op>: eine Bitte des Betrachters `t`
pub fn file(app: &App, t: &crate::viewer::Ticket, op: &str, b: &Value) -> (u16, Value) {
    if !b.is_object() {
        return (400, json!({"error": "send a JSON object"}));
    }
    if !crate::appnets::arc_on() || crate::arcgit::height().is_none() {
        return (400, json!({"error": "the ARCADE chain isn't running here"}));
    }
    let Some(arc) = arc_address(&t.address) else { return (400, json!({"error": "this account has no address"})) };
    let Some(tag) = crate::arcgit::tag_of_address(&arc) else {
        return (400, json!({"error": "this wallet has no @tag on the ARCADE chain yet: claim one first"}));
    };
    let (what, repo, args, files) = match check(op, b, &tag) {
        Ok(x) => x,
        Err(e) => return (400, json!({"error": e})),
    };
    with(app, |s| {
        let waiting = s.rows.values().filter(|a| a.account == t.account && a.status == "pending").count();
        if waiting >= MAX_WAITING {
            return (429, json!({"error": format!("{MAX_WAITING} requests are already waiting")}));
        }
        if s.rows.len() >= MAX_ROWS {
            return (503, json!({"error": "too many requests on this arcade, try again later"}));
        }
        let mut idb = [0u8; 8];
        getrandom::getrandom(&mut idb).ok();
        let id = hex::encode(idb);
        if !files.is_empty() {
            let d = s.dir.join(&id);
            if std::fs::create_dir_all(&d).is_err() {
                return (400, json!({"error": "can't keep the push"}));
            }
            for (i, (bytes, kind)) in files.iter().enumerate() {
                if std::fs::write(d.join(format!("{i}")), bytes).and_then(|_| std::fs::write(d.join(format!("{i}.type")), kind)).is_err() {
                    return (400, json!({"error": "can't keep the push"}));
                }
            }
        }
        let a = Ask {
            id: id.clone(), account: t.account.clone(), arc, tag, card: t.card.clone(), page: t.page.clone(), op: op.to_string(), args,
            files: files.len(), what, repo, status: "pending".into(), error: String::new(), progress: json!({"state": "asked"}),
            created: now(), plan: vec![], signed: vec![],
        };
        let v = a.told();
        s.rows.insert(id, a);
        save(s);
        (202, v)
    })
}

/// GET /r/repo/req/<id>: nur fuer die Seite, die gebeten hat
pub fn status(app: &App, page: Option<&str>, id: &str) -> (u16, Value) {
    match get(app, id) {
        Some(a) if page == Some(a.page.as_str()) => (200, a.told()),
        _ => (404, json!({"error": "no such request"})),
    }
}

// ------------------------------------------------------------------ Bauen (unsigniert)

fn files(app: &App, id: &str, n: usize) -> Result<Vec<(Vec<u8>, String)>, String> {
    let d = with(app, |s| s.dir.join(id));
    (0..n).map(|i| {
        let bytes = std::fs::read(d.join(format!("{i}"))).map_err(|_| "the push's files are gone".to_string())?;
        let kind = std::fs::read_to_string(d.join(format!("{i}.type"))).unwrap_or_default();
        Ok((bytes, kind))
    }).collect()
}

/// OP_RETURN mit den Daten, kuerzeste Schreibweise
fn op_return(d: &[u8]) -> Vec<u8> {
    let mut s = vec![0x6a];
    match d.len() {
        0..=75 => s.push(d.len() as u8),
        76..=255 => s.extend_from_slice(&[0x4c, d.len() as u8]),
        _ => {
            s.push(0x4d);
            s.extend_from_slice(&(d.len() as u16).to_le_bytes());
        }
    }
    s.extend_from_slice(d);
    s
}

/// Die Blobs eines Schritts: (Bytes, Typ)
fn step_blobs(app: &App, a: &Ask) -> Result<Vec<(Vec<u8>, String)>, String> {
    match a.op.as_str() {
        "push" => files(app, &a.id, a.files),
        "item_open" => {
            let mut body = json!({"title": a.args["title"], "body": a.args["body"]});
            for k in ["from", "manifest", "head", "extra"] {
                if !a.args[k].is_null() {
                    body[k] = a.args[k].clone();
                }
            }
            Ok(vec![(serde_json::to_vec(&body).map_err(|e| e.to_string())?, JSON.to_string())])
        }
        "item_comment" => Ok(vec![(serde_json::to_vec(&json!({"body": a.args["body"]})).map_err(|e| e.to_string())?, JSON.to_string())]),
        _ => Ok(vec![]),
    }
}

/// Der Datensatz (die ganze Nutzlast nach "arcd") - `blob`: Kennung des Manifests bzw. Texts aus dem Schritt davor
fn record(a: &Ask, blob: Option<[u8; 32]>) -> Result<Vec<u8>, String> {
    let x = &a.args;
    let h32 = |v: &str| hex::decode(v).ok().and_then(|b| <[u8; 32]>::try_from(b).ok());
    match a.op.as_str() {
        "push" => {
            let m = blob.ok_or("the manifest has no id")?;
            if let Some(n) = x["merge"].as_u64() {
                return Ok(repos::state_payload(s(x, "repo"), n as u32, repos::STATE_MERGED, &m));
            }
            if !arcade_arc::params::rules_v4(crate::arc::net(), crate::arcgit::height().unwrap_or(0) as u64 + 1) {
                return Ok(repos::push_payload(s(x, "repo"), &m));
            }
            let base = match s(x, "base") {
                "" => repos::NO_BASE,
                b => h32(b).ok_or("bad base")?,
            };
            Ok(repos::push_onto_payload(s(x, "repo"), &m, &base, x["force"] == true))
        }
        "fork" => Ok(repos::fork_payload(s(x, "name"), s(x, "from"))),
        "maintainer" => Ok(repos::maintainer_payload(s(x, "repo"), x["add"].as_bool().unwrap_or(true), s(x, "tag"))),
        "item_open" => {
            let kind = if s(x, "kind") == "pull" { repos::KIND_PULL } else { repos::KIND_ISSUE };
            Ok(repos::open_payload(s(x, "repo"), kind, &blob.ok_or("the text has no id")?))
        }
        "item_comment" => {
            let verdict = match s(x, "review") { "approve" => 1, "changes" => 2, _ => 0 };
            Ok(repos::comment_payload(s(x, "repo"), x["number"].as_u64().unwrap_or(0) as u32, verdict, &blob.ok_or("the text has no id")?))
        }
        "item_state" => {
            let st = match s(x, "state") { "open" => repos::STATE_OPEN, "closed" => repos::STATE_CLOSED, _ => repos::STATE_MERGED };
            let m = match s(x, "manifest") { "" => [0u8; 32], v => h32(v).ok_or("manifest is 64 hex")? };
            Ok(repos::state_payload(s(x, "repo"), x["number"].as_u64().unwrap_or(0) as u32, st, &m))
        }
        op => Err(format!("no repository op called {op}")),
    }
}

/// Wie viele Schritte eine Bitte hat: Blobs zuerst (wenn sie welche bringt), dann der Datensatz
fn steps(a: &Ask) -> usize {
    if matches!(a.op.as_str(), "push" | "item_open" | "item_comment") { 2 } else { 1 }
}

fn fee_for(n_in: usize, out_scripts: &[usize], extra: u64) -> u64 {
    // v1 estimate_size, Gebuehr je angefangenem kB
    let size = 10 + 148 * n_in + out_scripts.iter().map(|l| 9 + l).sum::<usize>();
    (size as u64 / 1000 + 1) * FEE_PER_KB + extra
}

/// Die Ausgaben eines Schritts (ohne Wechselgeld) und seine Gebuehr ohne Inputs-Anteil: (Skripte, Blob-Gebuehr)
fn outputs_of(app: &App, a: &Ask, step: usize, blob: Option<[u8; 32]>) -> Result<(Vec<Vec<u8>>, u64, Option<[u8; 32]>), String> {
    if step == 0 && steps(a) == 2 {
        let items = step_blobs(app, a)?;
        if items.is_empty() {
            return Err("nothing to publish".into());
        }
        let next = crate::arcgit::height().unwrap_or(0) as u64 + 1;
        let paid: Vec<(Class, u64)> = items.iter().map(|(b, _)| (Class::Permanent, b.len() as u64)).collect();
        let fee = blob::fee_at(crate::arc::net(), next, &paid);
        let recs: Vec<Record> = items.iter().map(|(b, k)| Record::of(b, Class::Permanent, Encoding::Plain, k)).collect();
        let last = recs.last().map(|r| r.id(crate::arc::net()));
        return Ok((recs.iter().map(Record::script).collect(), fee, last));
    }
    let p = record(a, blob)?;
    if MARKER.len() + p.len() > CLASS_C_MAX {
        return Err("this record is too long for one output".into());
    }
    Ok((vec![op_return(&[MARKER, &p].concat())], 0, None))
}

/// Was alle Schritte zusammen mindestens kosten (fuer die Auswahl der Coins im ersten Schritt)
fn total_need(app: &App, a: &Ask) -> Result<u64, String> {
    let mut need = 0;
    for step in 0..steps(a) {
        let (outs, extra, _) = outputs_of(app, a, step, Some([0u8; 32]))?;
        let mut lens: Vec<usize> = outs.iter().map(Vec::len).collect();
        lens.push(25);
        need += fee_for(if step == 0 { 3 } else { 1 }, &lens, extra);
    }
    Ok(need)
}

/// Schritt `step` unsigniert bauen: {version, locktime, inputs, outputs, fee}
fn build_step(app: &App, a: &Ask, step: usize) -> Result<Value, String> {
    let script = p2pkh_of(&a.arc).ok_or("bad ARCADE address")?;
    let mine = hex::encode(&script);
    // Kennung des Blobs aus dem Schritt davor (Manifest bzw. Text): aus den Bytes, wie die Kette sie bildet
    let blob = if step == 1 {
        let items = step_blobs(app, a)?;
        items.last().map(|(b, k)| Record::of(b, Class::Permanent, Encoding::Plain, k).id(crate::arc::net()))
    } else {
        None
    };
    let (outs, extra, _) = outputs_of(app, a, step, blob)?;
    let mut lens: Vec<usize> = outs.iter().map(Vec::len).collect();
    lens.push(script.len());
    // Coins: im ersten Schritt eigene bestaetigte (nicht von anderen Bitten belegt), danach das Wechselgeld des vorigen
    let mut coins: Vec<(String, u32, u64)> = Vec::new();
    if step == 0 {
        let busy = reserved_by_others(&a.id);
        let mut all = crate::arcgit::coins_of(&script);
        all.retain(|c| !busy.contains(&format!("{}:{}", c.0, c.1)));
        all.sort_by_key(|c| std::cmp::Reverse(c.2));
        let need = total_need(app, a)?;
        let mut have = 0;
        for c in all {
            if have >= need + DUST {
                break;
            }
            have += c.2;
            coins.push(c);
        }
        if have < need + DUST {
            let tarc = |v: u64| format!("{}.{:08}", v / 100_000_000, v % 100_000_000);
            return Err(format!("not enough tARC on {}: this costs about {} tARC, the address has {} (confirmed, not used by another request)", a.arc, tarc(need + DUST), tarc(have)));
        }
    } else {
        let prev = a.plan.get(step - 1).ok_or("the step before is missing")?;
        let txid = a.signed.get(step - 1).and_then(|h| txid_of(h).ok()).ok_or("the step before isn't signed")?;
        let last = prev["outputs"].as_array().and_then(|o| o.last().cloned()).ok_or("no change in the step before")?;
        if last["script"].as_str() != Some(mine.as_str()) {
            return Err("the step before left no change to go on with".into());
        }
        let vout = prev["outputs"].as_array().map(|o| o.len() - 1).unwrap_or(0) as u32;
        coins.push((txid, vout, last["value"].as_u64().unwrap_or(0)));
    }
    let have: u64 = coins.iter().map(|c| c.2).sum();
    let fee = fee_for(coins.len(), &lens, extra);
    if have < fee + DUST {
        return Err(format!("not enough tARC left for this step ({have} < {})", fee + DUST));
    }
    let mut outputs: Vec<Value> = outs.iter().map(|o| json!({"value": 0, "script": hex::encode(o)})).collect();
    outputs.push(json!({"value": have - fee, "script": mine}));
    let inputs: Vec<Value> = coins.iter().map(|c| json!({"txid": c.0, "vout": c.1, "script": mine, "amount": c.2})).collect();
    Ok(json!({"version": 1, "locktime": 0, "inputs": inputs, "outputs": outputs, "fee": fee}))
}

fn txid_of(hexs: &str) -> Result<String, String> {
    let raw = hex::decode(hexs).map_err(|_| "not a transaction")?;
    let t = arcade_chain::Tx::parse_with(&raw, &crate::arc::params().format).map_err(|_| "transaction unreadable")?;
    Ok(t.txid.to_hex())
}

/// Genau die gebaute Transaktion? (gleiche Inputs, gleiche Outputs)
fn same(tx: &Value, hexs: &str) -> Result<String, String> {
    let raw = hex::decode(hexs).map_err(|_| "not a transaction")?;
    let t = arcade_chain::Tx::parse_with(&raw, &crate::arc::params().format).map_err(|_| "transaction unreadable")?;
    if raw.len() > arcade_arc::coins::MAX_ONE_TX_BYTES {
        return Err("the transaction is over 100 kB".into());
    }
    let want_in = tx["inputs"].as_array().cloned().unwrap_or_default();
    let want_out = tx["outputs"].as_array().cloned().unwrap_or_default();
    let same_in = t.inputs.len() == want_in.len() && t.inputs.iter().zip(&want_in).all(|(i, w)| {
        Some(i.prevout.txid.to_hex()) == w["txid"].as_str().map(|s| s.to_ascii_lowercase()) && w["vout"].as_u64() == Some(i.prevout.vout as u64)
    });
    let same_out = t.outputs.len() == want_out.len() && t.outputs.iter().zip(&want_out).all(|(o, w)| {
        w["value"].as_u64() == Some(o.value) && w["script"].as_str() == Some(hex::encode(&o.script_pubkey).as_str())
    });
    if !same_in || !same_out || t.version != 1 || t.lock_time != 0 {
        return Err("That is not the transaction built for this request – nothing sent.".into());
    }
    Ok(t.txid.to_hex())
}

// ------------------------------------------------------------------ das Fenster antwortet (public.rs, mit Anmeldung)

fn for_window(a: &Ask) -> Value {
    json!({"id": a.id, "op": a.op, "what": a.what, "repo": a.repo, "tag": a.tag, "address": a.arc, "created": a.created, "steps": steps(a)})
}

/// Die offenen Bitten dieser App an dieses Konto
pub fn waiting(app: &App, account: &str, card: &str) -> Value {
    let mut rows: Vec<Ask> = with(app, |s| s.rows.values().filter(|a| a.account == account && a.card == card && a.status == "pending").cloned().collect());
    rows.sort_by_key(|a| a.created);
    json!({"requests": rows.iter().map(for_window).collect::<Vec<_>>()})
}

fn mine(app: &App, account: &str, id: &str) -> Result<Ask, (u16, String)> {
    let a = get(app, id).ok_or((404, "no such request".to_string()))?;
    if a.account != account {
        return Err((404, "no such request".into()));
    }
    if a.status != "pending" {
        return Err((409, format!("this request is {}", a.status)));
    }
    if crate::viewer::enabled_app(app, &a.card).is_none() {
        return Err((403, "this app is not enabled any more".into()));
    }
    Ok(a)
}

/// Bauen von vorn: der erste Schritt unsigniert, dazu was alles zusammen kostet
pub fn build(app: &App, account: &str, id: &str) -> Result<Value, (u16, String)> {
    let mut a = mine(app, account, id)?;
    // der Zustand der Chain muss frisch sein (der Datensatz prueft gegen das jetzige Manifest)
    a.plan.clear();
    a.signed.clear();
    unreserve(id);
    let tx = build_step(app, &a, 0).map_err(|e| (400, e))?;
    let total = total_need(app, &a).map_err(|e| (400, e))?;
    let coins: Vec<String> = tx["inputs"].as_array().into_iter().flatten().map(|i| format!("{}:{}", s(i, "txid"), i["vout"])).collect();
    reserve(id, &coins);
    set(app, id, |x| {
        x.plan = vec![tx.clone()];
        x.signed.clear();
    });
    Ok(json!({"request": for_window(&a), "step": 0, "steps": steps(&a), "tx": tx, "total_fee": total}))
}

/// Ein Schritt signiert zurueck: pruefen, merken; dann der naechste unsigniert oder fertig (und Senden beginnt)
pub fn next(app: &App, account: &str, id: &str, b: &Value) -> Result<Value, (u16, String)> {
    let a = mine(app, account, id)?;
    let step = b["step"].as_u64().ok_or((400, "step missing".to_string()))? as usize;
    let hexs = b["hex"].as_str().ok_or((400, "hex missing".to_string()))?;
    if step != a.signed.len() || step >= a.plan.len() {
        return Err((409, "build it again".into()));
    }
    same(&a.plan[step], hexs).map_err(|e| (400, e))?;
    let mut a2 = a.clone();
    a2.signed.push(hexs.to_string());
    if a2.signed.len() < steps(&a2) {
        let tx = build_step(app, &a2, step + 1).map_err(|e| (400, e))?;
        a2.plan.push(tx.clone());
        set(app, id, |x| {
            x.signed = a2.signed.clone();
            x.plan = a2.plan.clone();
        });
        return Ok(json!({"step": step + 1, "steps": steps(&a2), "tx": tx}));
    }
    set(app, id, |x| {
        x.signed = a2.signed.clone();
        x.status = "sent".into();
        x.progress = json!({"state": "working", "step": "sending", "txids": []});
    });
    let Some(app2) = APP.get().cloned() else { return Err((503, "the arcade is still starting".into())) };
    let id2 = id.to_string();
    std::thread::spawn(move || submit(&app2, &id2));
    Ok(json!({"done": true}))
}

/// Nein
pub fn deny(app: &App, account: &str, id: &str) -> Result<Value, (u16, String)> {
    mine(app, account, id)?;
    unreserve(id);
    set(app, id, |x| {
        x.status = "denied".into();
        x.error = "refused in the wallet".into();
    });
    let _ = std::fs::remove_dir_all(with(app, |s| s.dir.join(id)));
    Ok(json!({"ok": true}))
}

// ------------------------------------------------------------------ Einreichen (im Hintergrund)

fn note(app: &App, id: &str, state: &str, step: &str, txids: &[String], err: Option<&str>) {
    set(app, id, |x| x.progress = json!({"state": state, "step": step, "txids": txids, "error": err}));
}

/// Die Bytes der Blobs als `bl` an jeden Teiler der Kette (ein Teiler nimmt eine Transaktion nur, wenn die Bytes ihrer
/// Blobs schon bei ihm sind: arcade-v1 arcsvc take_tx, BlobMissing)
fn send_blobs(items: &[(Vec<u8>, String)]) -> Result<usize, String> {
    let peers = crate::borrow::sharers(crate::arc::NET);
    if peers.is_empty() {
        return Err("no linked arcade shares the ARCADE chain".into());
    }
    let mut reached = 0;
    for peer in &peers {
        let mut ok = true;
        for (bytes, _) in items {
            let id = hex::encode(crate::arc::blob_id(bytes));
            let pieces: Vec<&[u8]> = bytes.chunks(PIECE).collect();
            let n = pieces.len();
            for (i, c) in pieces.into_iter().enumerate() {
                let h = crate::arc::ac_head("bl", json!({"id": id, "seq": i, "end": i + 1 == n}));
                if !crate::share::send(peer, h, c) {
                    ok = false;
                    break;
                }
            }
        }
        if ok {
            reached += 1;
        }
    }
    if reached == 0 {
        return Err("meshd isn't connected".into());
    }
    Ok(reached)
}

fn broadcast(hexs: &str) -> Result<String, String> {
    let (_, a) = crate::borrow::call(crate::arc::NET, &[("sendrawtransaction".into(), json!([hexs]))])?;
    let r = a.first().ok_or("no answer")?;
    if let Some(e) = r.get("e").filter(|e| !e.is_null()) {
        return Err(e.as_str().map(String::from).unwrap_or_else(|| e.to_string()));
    }
    Ok(r["r"].as_str().unwrap_or("").to_string())
}

fn submit(app: &App, id: &str) {
    let Some(a) = get(app, id) else { return };
    let stop = Instant::now() + Duration::from_secs(WAIT_SECS);
    let mut txids: Vec<String> = Vec::new();
    let res: Result<(), String> = (|| {
        for (step, hexs) in a.signed.iter().enumerate() {
            let txid = txid_of(hexs)?;
            let blobs = if step == 0 && steps(&a) == 2 { step_blobs(app, &a)? } else { vec![] };
            if !blobs.is_empty() {
                note(app, id, "working", if a.op == "push" { "publishing the packs" } else { "publishing the text" }, &txids, None);
                send_blobs(&blobs)?;
                // die Teiler halten die Bytes einen Moment, bis die Transaktion kommt
                std::thread::sleep(Duration::from_millis(1500));
            }
            // ein Push-Datensatz erst, wenn Packs und Manifest in einem Block sind (der Ledger prueft das Manifest)
            if step == 1 && a.op == "push" {
                note(app, id, "working", "waiting for the packs to be in a block", &txids, None);
                let prev = &a.plan[0];
                let vout = prev["outputs"].as_array().map(|o| o.len() - 1).unwrap_or(0) as u32;
                let first = txids.first().cloned().unwrap_or_default();
                while !crate::arcgit::unspent(&first, vout) {
                    if Instant::now() > stop {
                        return Err("the packs weren't in a block within 45 minutes".into());
                    }
                    std::thread::sleep(Duration::from_secs(5));
                }
                note(app, id, "working", "pointing the repository at the new commit", &txids, None);
            }
            match broadcast(hexs) {
                Ok(_) => {}
                // schon da (z. B. ein zweiter Versuch): gut
                Err(e) if e.contains("already") || e.contains("known") => {}
                Err(e) => return Err(format!("the arcade lending ARCADE refused it: {e}")),
            }
            txids.push(txid);
            for (bytes, kind) in &blobs {
                let id = crate::arc::blob_id(bytes);
                let _ = crate::appnets::save_blob(&crate::arc::BlobOut { id, bytes: bytes.clone(), kind: kind.clone(), encoding: 0, class: Class::Permanent as u8 });
            }
            crate::log(&format!("arcwrite: {} Schritt {} gesendet: {}", a.op, step + 1, txids.last().unwrap()));
        }
        Ok(())
    })();
    unreserve(id);
    match res {
        Ok(()) => {
            note(app, id, "done", "sent", &txids, None);
            let _ = std::fs::remove_dir_all(with(app, |s| s.dir.join(id)));
        }
        Err(e) => {
            crate::log(&format!("arcwrite: {} fehlgeschlagen: {e}", a.op));
            note(app, id, "failed", "", &txids, Some(&e));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn op_return_pushes_the_shortest_way() {
        assert_eq!(op_return(&[1; 10])[..2], [0x6a, 10]);
        assert_eq!(op_return(&[1; 100])[..3], [0x6a, 0x4c, 100]);
        assert_eq!(op_return(&[1; 300])[..4], [0x6a, 0x4d, 0x2c, 0x01]);
        assert_eq!(op_return(&[1; 300]).len(), 304);
    }

    #[test]
    fn records_read_back_as_the_ledger_reads_them() {
        let m = [7u8; 32];
        let a = |op: &str, args: Value| Ask {
            id: "x".into(), account: String::new(), arc: String::new(), tag: "me".into(), card: String::new(), page: String::new(),
            op: op.into(), args, files: 0, what: String::new(), repo: String::new(), status: "pending".into(), error: String::new(),
            progress: Value::Null, created: 0, plan: vec![], signed: vec![],
        };
        let cases = [
            a("fork", json!({"from": "arcade/arcade-v1", "name": "me/arcade-v1"})),
            a("maintainer", json!({"repo": "me/x", "tag": "bob", "add": true})),
            a("item_open", json!({"repo": "arcade/arcade-v1", "kind": "issue", "title": "t", "body": "b"})),
            a("item_comment", json!({"repo": "arcade/arcade-v1", "number": 3, "body": "b", "review": "approve"})),
            a("item_state", json!({"repo": "me/x", "number": 3, "state": "closed", "manifest": null})),
        ];
        for c in &cases {
            let p = record(c, Some(m)).unwrap();
            // die Nutzlast liest arcl so, wie der Ledger (und arcade-v1) sie liest
            assert!(matches!(repos::parse(&p), Some(Ok(_))), "{}: not a repo op", c.op);
        }
    }

    #[test]
    fn fees_are_per_started_kb_plus_extra() {
        assert_eq!(fee_for(1, &[25], 0), FEE_PER_KB);
        assert_eq!(fee_for(7, &[25], 5), 2 * FEE_PER_KB + 5);
    }
}
