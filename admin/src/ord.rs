//! Ordinals in the Arcade wallet (plan /state/log/ord-tool-plan-2026-12-11.md, user 2026-12-11 "Ja, so bauen"):
//! the tab "Ordinals" on tLTC and tBTC. This file: what the page shows (own inscriptions, tokens, runes, names) and
//! the content of one inscription for its preview. Everything is read from chaind's share port of the chain
//! (ord_*, ltc20_/brc20_, ltcnames_/sns_, litemaps_/bitmap_).
//!
//! Ord works on the native SegWit address only (user 2026-12-11); the page sends that one. The content is never served
//! as a page of its own: the browser gets text or base64 inside JSON and shows images only as <img> (no scripts run there).

use serde_json::{json, Value};

/// One chain with Ordinals (its protocols' RPC prefixes on chaind)
pub struct Net {
    pub net: &'static str,
    pub unit: &'static str,
    pub tokens: &'static str,
    pub names: &'static str,
    pub maps: &'static str,
    pub token_name: &'static str,
    pub map_suffix: &'static str,
}

pub const NETS: &[Net] = &[
    Net { net: "ltctest", unit: "tLTC", tokens: "ltc20_", names: "ltcnames_", maps: "litemaps_", token_name: "LTC-20", map_suffix: ".litemap" },
    Net { net: "btctest", unit: "tBTC", tokens: "brc20_", names: "sns_", maps: "bitmap_", token_name: "BRC-20", map_suffix: ".bitmap" },
];

/// Largest content the preview loads (a standard reveal holds at most about 397,000 bytes)
pub const MAX_PREVIEW: usize = 400_000;
/// Inscriptions shown per address
const MAX_LIST: usize = 200;

/// The chain node (in tests a stand-in)
pub trait Node {
    fn call(&self, method: &str, params: Value) -> Result<Value, String>;
}

struct Live {
    port: &'static str,
}

impl Node for Live {
    fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        crate::wallets::share_rpc(self.port, method, params)
    }
}

pub fn net(name: &str) -> Option<&'static Net> {
    NETS.iter().find(|n| n.net == name)
}

fn live(n: &Net) -> Result<Live, String> {
    Ok(Live { port: crate::wallets::own_port(n.net).ok_or("this chain is not an own node here")? })
}

/// A native SegWit address (witness v0, 20 bytes) of this chain
fn segwit_address(n: &Net, a: &str) -> Result<String, String> {
    let p = crate::wallets::params(n.net).ok_or("unknown chain")?;
    let script = crate::wallets::script_to(p, a.trim()).map_err(|_| "Invalid address".to_string())?;
    if script.len() != 44 || !script.starts_with("0014") {
        return Err("Ordinals use the Native SegWit address only".into());
    }
    Ok(a.trim().to_ascii_lowercase())
}

/// Everything the tab shows for one address
pub fn view(node: &dyn Node, n: &Net, address: &str) -> Result<Value, String> {
    let address = segwit_address(n, address)?;
    let status = node.call("ord_status", json!([]))?;
    let a = node.call("ord_address", json!([address]))?;
    let ids: Vec<String> = a["inscriptions"].as_array().map(|l| l.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
    let total = ids.len();
    // names of this chain's name system, in one call
    let mut names = std::collections::HashMap::new();
    for chunk in ids.chunks(500) {
        if let Ok(r) = node.call(&format!("{}by_inscriptions", n.names), json!([{"inscription_ids": chunk}])) {
            for x in r["names"].as_array().cloned().unwrap_or_default() {
                if let (Some(id), false) = (x["inscription_id"].as_str(), x["name"].is_null()) {
                    names.insert(id.to_string(), x["name"].clone());
                }
            }
        }
    }
    let mut list = Vec::new();
    let mut maps = Vec::new();
    for id in ids.iter().take(MAX_LIST) {
        let i = node.call("ord_inscription", json!([id]))?;
        if i.is_null() {
            continue;
        }
        let text = i["content_type"].as_str().is_some_and(|c| c.starts_with("text/plain"));
        // a block claim (.litemap / .bitmap): only text inscriptions can be one
        let map = if text { node.call(&format!("{}by_inscription", n.maps), json!([{"inscription_id": id}])).ok().filter(|m| !m.is_null()) } else { None };
        if let Some(m) = &map {
            maps.push(json!({"inscription_id": id, "claim": m}));
        }
        list.push(json!({"id": id, "number": i["number"], "height": i["height"], "content_type": i["content_type"],
            "content_length": i["content_length"], "satpoint": i["satpoint"], "value": i["value"], "charms": i["charms"],
            "name": names.get(id), "map": map.is_some()}));
    }
    let tokens = node.call(&format!("{}address_balances", n.tokens), json!([{"address": address}])).map(|r| r["balances"].clone()).unwrap_or(json!([]));
    Ok(json!({"chain": n.net, "address": address, "tip": status["height"], "inscriptions": list, "total": total,
        "more": total > MAX_LIST, "tokens": tokens, "token_name": n.token_name, "runes": a["runes_balances"],
        "names": names.iter().map(|(id, v)| json!({"inscription_id": id, "name": v})).collect::<Vec<_>>(), "maps": maps,
        "map_suffix": n.map_suffix, "unit": n.unit}))
}

/// The content of one inscription for the preview: text as text, anything else base64 (shown only as an image or offered
/// as a download)
pub fn content(node: &dyn Node, id: &str) -> Result<Value, String> {
    if id.len() > 80 || !id.chars().all(|c| c.is_ascii_hexdigit() || c == 'i') {
        return Err("invalid inscription id".into());
    }
    let c = node.call("ord_content", json!([id]))?;
    if c.is_null() {
        return Err("no such inscription".into());
    }
    let body = hex::decode(c["body"].as_str().unwrap_or("")).map_err(|_| "content unreadable".to_string())?;
    if body.len() > MAX_PREVIEW {
        return Ok(json!({"content_type": c["content_type"], "size": body.len(), "too_large": true}));
    }
    let ct = c["content_type"].as_str().unwrap_or("");
    let encoded = !c["content_encoding"].is_null();
    let text = if !encoded && (ct.starts_with("text/") || ct.starts_with("application/json")) { String::from_utf8(body.clone()).ok() } else { None };
    Ok(match text {
        Some(t) => json!({"content_type": ct, "size": body.len(), "text": t}),
        None => json!({"content_type": ct, "content_encoding": c["content_encoding"], "size": body.len(), "base64": b64(&body)}),
    })
}

fn b64(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            s.push(if i <= c.len() { T[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    s
}

// ------------------------------------------------------------------ Inscribe (commit + reveal)
//
// The box builds both transactions, the browser recomputes the commit address from its own key and the content (ordtx.js
// commitFor), checks that it is the one offered, and signs. Taproot stays in the background: the commit output is the
// only Taproot output, the reveal spends it at once to the SegWit address.

use k256::elliptic_curve::sec1::{FromEncodedPoint, ToEncodedPoint};
use k256::elliptic_curve::PrimeField;
use sha2::{Digest, Sha256};

/// ord's TARGET_POSTAGE: the inscribed output holds 10,000 sat (as ord and ord-litecoin)
pub const POSTAGE: u64 = 10_000;
/// Bitcoin Core / Litecoin Core MAX_STANDARD_TX_WEIGHT: larger transactions are not relayed
pub const MAX_STANDARD_TX_WEIGHT: u64 = 400_000;
/// Sequence of every input here (RBF signalled, as ord)
const SEQ: u64 = 0xffff_fffd;

fn sha(parts: &[&[u8]]) -> [u8; 32] {
    let mut h = Sha256::new();
    for p in parts {
        h.update(p);
    }
    h.finalize().into()
}

fn tagged(tag: &str, parts: &[&[u8]]) -> [u8; 32] {
    let t = sha(&[tag.as_bytes()]);
    let mut all: Vec<&[u8]> = vec![&t, &t];
    all.extend_from_slice(parts);
    sha(&all)
}

pub fn varint(n: u64) -> Vec<u8> {
    match n {
        0..=0xfc => vec![n as u8],
        0xfd..=0xffff => [&[0xfd][..], &(n as u16).to_le_bytes()].concat(),
        0x1_0000..=0xffff_ffff => [&[0xfe][..], &(n as u32).to_le_bytes()].concat(),
        _ => [&[0xff][..], &n.to_le_bytes()].concat(),
    }
}

/// Minimal script push
fn push(d: &[u8]) -> Vec<u8> {
    let mut o = Vec::with_capacity(d.len() + 5);
    match d.len() {
        0 => o.push(0),
        1..=75 => o.push(d.len() as u8),
        76..=0xff => o.extend_from_slice(&[0x4c, d.len() as u8]),
        0x100..=0xffff => {
            o.push(0x4d);
            o.extend_from_slice(&(d.len() as u16).to_le_bytes());
        }
        _ => {
            o.push(0x4e);
            o.extend_from_slice(&(d.len() as u32).to_le_bytes());
        }
    }
    o.extend_from_slice(d);
    o
}

/// The reveal script (as ordtx.js envelope): <x> OP_CHECKSIG OP_FALSE OP_IF "ord" 01 <type> 00 <body in 520 pieces> OP_ENDIF
pub fn envelope(x: &[u8; 32], content_type: &str, body: &[u8]) -> Vec<u8> {
    let mut s = push(x);
    s.push(0xac);
    s.extend_from_slice(&[0x00, 0x63]);
    s.extend(push(b"ord"));
    if !content_type.is_empty() {
        s.extend(push(&[1]));
        s.extend(push(content_type.as_bytes()));
    }
    if !body.is_empty() {
        s.push(0);
        for c in body.chunks(520) {
            s.extend(push(c));
        }
    }
    s.push(0x68);
    s
}

pub fn tap_leaf(script: &[u8]) -> [u8; 32] {
    tagged("TapLeaf", &[&[0xc0], &varint(script.len() as u64), script])
}

/// Q = lift_x(x) + hashTapTweak(x || root)·G -> (x(Q), parity of Q)
pub fn tweak(x: &[u8; 32], root: Option<&[u8; 32]>) -> Result<([u8; 32], u8), String> {
    let mut enc = [0u8; 33];
    enc[0] = 2;
    enc[1..].copy_from_slice(x);
    let ep = k256::EncodedPoint::from_bytes(enc).map_err(|_| "not a key")?;
    let p: Option<k256::AffinePoint> = k256::AffinePoint::from_encoded_point(&ep).into();
    let p = p.ok_or("not a key on the curve")?;
    let t = match root {
        Some(r) => tagged("TapTweak", &[x, r]),
        None => tagged("TapTweak", &[x]),
    };
    let t: Option<k256::Scalar> = k256::Scalar::from_repr(t.into()).into();
    let t = t.ok_or("tweak out of range")?;
    let q = (k256::ProjectivePoint::from(p) + k256::ProjectivePoint::GENERATOR * t).to_affine().to_encoded_point(true);
    let b = q.as_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&b[1..33]);
    Ok((out, b[0] & 1))
}

/// Commit output of an envelope: (scriptPubKey, control block)
pub fn commit_of(x: &[u8; 32], script: &[u8]) -> Result<(Vec<u8>, Vec<u8>), String> {
    let (q, parity) = tweak(x, Some(&tap_leaf(script)))?;
    let spk = [&[0x51, 0x20][..], &q].concat();
    let control = [&[0xc0 | parity][..], x].concat();
    Ok((spk, control))
}

/// Weight of the reveal: one input (witness = 64-byte signature, script, control block), one P2WPKH output
pub fn reveal_weight(script: &[u8], control: &[u8]) -> u64 {
    // base: version 4, 1 input (36 + 1 + 4), 1 output (8 + 1 + 22), locktime 4
    let base = 4 + 1 + 41 + 1 + 31 + 4;
    let wit = 1 + 1 + 64 + varint(script.len() as u64).len() + script.len() + 1 + control.len();
    (base * 4 + 2 + wit) as u64
}

/// Txid of a transaction in offer form (without witness: the commit's txid is known before signing)
pub fn txid_of(tx: &Value) -> Result<String, String> {
    let mut b = Vec::new();
    b.extend_from_slice(&(tx["version"].as_u64().unwrap_or(2) as u32).to_le_bytes());
    let ins = tx["inputs"].as_array().ok_or("inputs")?;
    b.extend(varint(ins.len() as u64));
    for i in ins {
        let mut t = hex::decode(i["txid"].as_str().unwrap_or("")).map_err(|_| "txid")?;
        if t.len() != 32 {
            return Err("txid".into());
        }
        t.reverse();
        b.extend(t);
        b.extend_from_slice(&(i["vout"].as_u64().ok_or("vout")? as u32).to_le_bytes());
        b.push(0);
        b.extend_from_slice(&(i["sequence"].as_u64().unwrap_or(0xffff_ffff) as u32).to_le_bytes());
    }
    let outs = tx["outputs"].as_array().ok_or("outputs")?;
    b.extend(varint(outs.len() as u64));
    for o in outs {
        b.extend_from_slice(&o["value"].as_u64().ok_or("value")?.to_le_bytes());
        let s = hex::decode(o["script"].as_str().unwrap_or("")).map_err(|_| "script")?;
        b.extend(varint(s.len() as u64));
        b.extend(s);
    }
    b.extend_from_slice(&(tx["locktime"].as_u64().unwrap_or(0) as u32).to_le_bytes());
    let mut h = sha(&[&sha(&[&b])]);
    h.reverse();
    Ok(hex::encode(h))
}

/// Coins of the address that carry neither inscriptions nor runes, confirmed and indexed by Ord: only these pay fees
pub fn clean_coins(node: &dyn Node, address: &str) -> Result<Vec<Value>, String> {
    let mut out = Vec::new();
    let mut after = Value::Null;
    for _ in 0..50 {
        let r = node.call("ord_outputs_address", json!([address, "cardinal", after]))?;
        for o in r["outputs"].as_array().cloned().unwrap_or_default() {
            let clean = o["indexed"] == true && o["spent"] == false && o["confirmations"].as_u64().unwrap_or(0) > 0
                && o["inscriptions"].as_array().is_none_or(|a| a.is_empty()) && o["runes"].as_object().is_none_or(|m| m.is_empty());
            if !clean {
                continue;
            }
            let (txid, vout) = o["outpoint"].as_str().and_then(|s| s.split_once(':')).ok_or("outpoint")?;
            out.push(json!({"txid": txid, "vout": vout.parse::<u64>().map_err(|_| "vout")?, "amount": o["value"], "script": o["script_pubkey"], "sequence": SEQ}));
        }
        if r["more"] != true {
            break;
        }
        after = r["next"].clone();
    }
    Ok(out)
}

fn vsize(weight: u64) -> u64 {
    weight.div_ceil(4)
}
/// Fee for `vbytes` at `rate` sat/vByte, as the page computes for coins (vByte x rate, rounded up, + 1)
fn fee_at(vbytes: u64, rate: f64) -> u64 {
    (vbytes as f64 * rate).ceil() as u64 + 1
}

/// Offer to inscribe: commit (clean SegWit coins -> Taproot commit + change) and reveal (commit -> SegWit address).
/// x: the account's BIP86 x-only key (hex, from the browser). Returns both transactions; the reveal's input is the
/// commit's txid (SegWit: known before signing).
pub fn inscribe_offer(node: &dyn Node, n: &Net, address: &str, x: &str, content_type: &str, body: &[u8], rate: f64) -> Result<Value, String> {
    let address = segwit_address(n, address)?;
    let p = crate::wallets::params(n.net).ok_or("unknown chain")?;
    let mine = crate::wallets::script_to(p, &address)?;
    let xb: [u8; 32] = hex::decode(x).ok().and_then(|v| v.try_into().ok()).ok_or("x-only key: 32 bytes hex")?;
    if content_type.is_empty() || content_type.len() > 255 || content_type.chars().any(|c| c.is_control()) {
        return Err("Content type missing or invalid".into());
    }
    if body.is_empty() {
        return Err("Nothing to inscribe".into());
    }
    let min = crate::wallets::min_rate(n.net);
    if !(rate.is_finite() && rate >= min && rate <= 10_000.0) {
        return Err(format!("The fee must be at least {min} sat/vByte."));
    }
    let script = envelope(&xb, content_type, body);
    let (spk, control) = commit_of(&xb, &script)?;
    let rw = reveal_weight(&script, &control);
    if rw > MAX_STANDARD_TX_WEIGHT {
        return Err(format!("Too large: the reveal would weigh {rw} WU, the limit is {MAX_STANDARD_TX_WEIGHT} WU (about {} bytes too many).", rw - MAX_STANDARD_TX_WEIGHT));
    }
    let reveal_fee = fee_at(vsize(rw), rate);
    let commit_value = POSTAGE + reveal_fee;
    // commit: P2WPKH inputs (272 WU each with a 72-byte signature), outputs P2TR (43 bytes) + change P2WPKH (31 bytes)
    let mut coins = clean_coins(node, &address)?;
    coins.sort_by_key(|c| std::cmp::Reverse(c["amount"].as_u64().unwrap_or(0)));
    let (_, dust) = crate::wallets::fee_policy(n.net);
    let (mut inputs, mut total) = (Vec::new(), 0u64);
    let mut fee = 0;
    let mut change = 0;
    let mut done = false;
    for c in coins.iter().take(200) {
        inputs.push(c.clone());
        total += c["amount"].as_u64().unwrap_or(0);
        let weight = |outs: u64| 42 + 272 * inputs.len() as u64 + 172 + 124 * outs;
        let with_change = fee_at(vsize(weight(1)), rate);
        if total >= commit_value + with_change + dust {
            fee = with_change;
            change = total - commit_value - with_change;
            done = true;
            break;
        }
        let without = fee_at(vsize(weight(0)), rate);
        if total >= commit_value + without {
            // the rest under the dust limit goes to the fee
            fee = total - commit_value;
            done = true;
            break;
        }
    }
    if !done {
        let have: u64 = coins.iter().map(|c| c["amount"].as_u64().unwrap_or(0)).sum();
        return Err(format!("Not enough free {} on {address}: about {} sat needed, {have} sat free (coins with inscriptions or runes are never spent for fees).", n.unit, commit_value + fee_at(vsize(42 + 272 + 172 + 124), rate)));
    }
    let mut outputs = vec![json!({"value": commit_value, "script": hex::encode(&spk)})];
    if change > 0 {
        outputs.push(json!({"value": change, "script": mine}));
    }
    let commit = json!({"version": 2, "locktime": 0, "inputs": inputs, "outputs": outputs, "fee": fee, "chain": n.net, "kind": "native"});
    let ctxid = txid_of(&commit)?;
    let reveal = json!({"version": 2, "locktime": 0,
        "inputs": [{"txid": ctxid, "vout": 0, "amount": commit_value, "script": hex::encode(&spk), "sequence": SEQ}],
        "outputs": [{"value": POSTAGE, "script": mine}], "fee": reveal_fee, "chain": n.net, "kind": "taproot-script"});
    Ok(json!({"commit": commit, "reveal": reveal, "commit_txid": ctxid, "reveal_weight": rw, "reveal_vsize": vsize(rw),
        "postage": POSTAGE, "address": address, "unit": n.unit, "max_weight": MAX_STANDARD_TX_WEIGHT,
        "inscription_id": format!("{}i0", txid_of(&reveal)?)}))
}

// ------------------------------------------------------------------ Send an inscription
//
// Spends only the output that carries the inscription (input 0) plus clean coins for the fee. Output 0 goes to the
// recipient with exactly the value of that output, so every sat keeps its offset and the inscription goes along
// (ord: first in, first out). The rest of the clean coins comes back to the SegWit address. Only addresses, no @name
// (user 2026-12-11). An output that also holds runes is not sent here (the runes would go along without a runestone).

/// Weight of a P2WPKH spend (72-byte signature) and of an output with this script
const IN_WU: u64 = 272;
fn out_wu(script_len: usize) -> u64 {
    (8 + varint(script_len as u64).len() + script_len) as u64 * 4
}

pub fn send_offer(node: &dyn Node, n: &Net, address: &str, id: &str, to: &str, rate: f64) -> Result<Value, String> {
    let address = segwit_address(n, address)?;
    let p = crate::wallets::params(n.net).ok_or("unknown chain")?;
    let mine = crate::wallets::script_to(p, &address)?;
    let to = to.trim();
    if to.starts_with('@') {
        return Err("Inscriptions go to addresses only (no @name).".into());
    }
    let to_script = crate::wallets::script_to(p, to).map_err(|_| "Invalid recipient address".to_string())?;
    let min = crate::wallets::min_rate(n.net);
    if !(rate.is_finite() && rate >= min && rate <= 10_000.0) {
        return Err(format!("The fee must be at least {min} sat/vByte."));
    }
    let i = node.call("ord_inscription", json!([id]))?;
    if i.is_null() {
        return Err("No such inscription".into());
    }
    let sp = i["satpoint"].as_str().unwrap_or("");
    let mut parts = sp.split(':');
    let (txid, vout) = (parts.next().unwrap_or(""), parts.next().and_then(|v| v.parse::<u64>().ok()).ok_or("satpoint")?);
    let o = node.call("ord_output", json!([format!("{txid}:{vout}")]))?;
    if o["script_pubkey"].as_str() != Some(mine.as_str()) || o["spent"] != false {
        return Err("This inscription is not on your SegWit address (or is being sent already).".into());
    }
    if o["indexed"] != true || o["confirmations"].as_u64().unwrap_or(0) == 0 {
        return Err("This inscription waits for its block – send it after the next block.".into());
    }
    if o["runes"].as_object().is_some_and(|m| !m.is_empty()) {
        return Err("This output also holds runes – they would go along. Not sent.".into());
    }
    let value = o["value"].as_u64().ok_or("value")?;
    let along: Vec<Value> = o["inscriptions"].as_array().cloned().unwrap_or_default();
    let (_, dust) = crate::wallets::fee_policy(n.net);
    let to_len = to_script.len() / 2;
    let mut inputs = vec![json!({"txid": txid, "vout": vout, "amount": value, "script": mine, "sequence": SEQ})];
    let mut coins = clean_coins(node, &address)?;
    coins.sort_by_key(|c| std::cmp::Reverse(c["amount"].as_u64().unwrap_or(0)));
    let mut total = 0u64;
    let (mut fee, mut change, mut done) = (0, 0, false);
    for c in coins.iter().take(200) {
        inputs.push(c.clone());
        total += c["amount"].as_u64().unwrap_or(0);
        let weight = |with_change: bool| 42 + IN_WU * inputs.len() as u64 + out_wu(to_len) + if with_change { out_wu(22) } else { 0 };
        let f1 = fee_at(vsize(weight(true)), rate);
        if total >= f1 + dust {
            (fee, change, done) = (f1, total - f1, true);
            break;
        }
        let f0 = fee_at(vsize(weight(false)), rate);
        if total >= f0 {
            (fee, done) = (total, true);
            break;
        }
    }
    if !done {
        return Err(format!("Not enough free {} on {address} for the fee (coins with inscriptions or runes are never spent for fees).", n.unit));
    }
    let mut outputs = vec![json!({"value": value, "script": to_script})];
    if change > 0 {
        outputs.push(json!({"value": change, "script": mine}));
    }
    let tx = json!({"version": 2, "locktime": 0, "inputs": inputs, "outputs": outputs, "fee": fee, "chain": n.net, "kind": "native"});
    Ok(json!({"tx": tx, "to": to, "to_script": to_script, "inscriptions": along, "value": value, "address": address, "unit": n.unit}))
}

// ------------------------------------------------------------------ Checks before an inscription (tokens, names, blocks)
//
// Tokens, names and block claims are text inscriptions; the page builds the text and inscribes it with the offer above.
// Before that it asks here what the index says: is the ticker there (and how much is left to mint), is the name or the
// block still free. The index decides only when the inscription is in a block (first one wins).

pub fn check(node: &dyn Node, n: &Net, kind: &str, key: &str) -> Result<Value, String> {
    let key = key.trim();
    if key.is_empty() || key.len() > 2048 {
        return Err("Please fill in.".into());
    }
    let free = |method: String, q: Value, invalid: &str| -> Result<Value, String> {
        match node.call(&method, json!([q])) {
            Ok(r) => Ok(json!({"free": false, "record": r["data"]})),
            Err(e) if e.contains("record not found") => Ok(json!({"free": true})),
            Err(e) if e.contains("invalid") => Err(invalid.to_string()),
            Err(e) => Err(e),
        }
    };
    match kind {
        "ticker" => match node.call(&format!("{}ticker", n.tokens), json!([{"ticker": key}])) {
            Ok(t) => Ok(json!({"exists": true, "ticker": t})),
            Err(e) if e.contains("not found") => Ok(json!({"exists": false})),
            Err(e) => Err(e),
        },
        "name" => free(format!("{}claim", n.names), json!({"key": key}), "Not a valid name here."),
        "map" => {
            let h: u32 = key.parse().map_err(|_| "A block height (digits only).".to_string())?;
            let tip = node.call("ord_status", json!([]))?["height"].as_u64().unwrap_or(0);
            if u64::from(h) > tip {
                return Err(format!("Block {h} does not exist yet (the chain is at {tip})."));
            }
            free(format!("{}claim", n.maps), json!({"key": h.to_string()}), "Not a valid block height.")
        }
        _ => Err("unknown check".into()),
    }
}

/// /api/ord/<op> (signed in, account `pk`). Body "chain": ltctest or btctest.
pub fn api(app: &crate::App, pk: &str, method: &str, op: &str, body: &Value) -> Result<Value, (u16, String)> {
    if (method, op) == ("POST", "send") {
        // commit or reveal of an offer (same check as /api/chainsend: exactly the offered transaction)
        return crate::wallets::pay_send(app, pk, body).map_err(|e| (400, e));
    }
    let n = net(body["chain"].as_str().unwrap_or("")).ok_or((400, "no Ordinals on this chain".to_string()))?;
    let node = live(n).map_err(|e| (409, e))?;
    match (method, op) {
        ("POST", "view") => view(&node, n, body["address"].as_str().unwrap_or("")).map_err(|e| (400, e)),
        ("POST", "content") => content(&node, body["id"].as_str().unwrap_or("")).map_err(|e| (400, e)),
        ("POST", "check") => check(&node, n, body["kind"].as_str().unwrap_or(""), body["key"].as_str().unwrap_or("")).map_err(|e| (400, e)),
        ("POST", "send_offer") => {
            let mut v = send_offer(&node, n, body["address"].as_str().unwrap_or(""), body["id"].as_str().unwrap_or(""), body["to"].as_str().unwrap_or(""), body["rate"].as_f64().unwrap_or(0.0)).map_err(|e| (400, e))?;
            v["offer"] = json!(crate::wallets::store_offer(app, n.net, &v["tx"], pk));
            Ok(v)
        }
        ("POST", "inscribe") => {
            use base64::Engine;
            let data = base64::engine::general_purpose::STANDARD.decode(body["body"].as_str().unwrap_or("")).map_err(|_| (400, "content: base64 expected".to_string()))?;
            let rate = body["rate"].as_f64().unwrap_or(0.0);
            let mut v = inscribe_offer(&node, n, body["address"].as_str().unwrap_or(""), body["x"].as_str().unwrap_or(""), body["content_type"].as_str().unwrap_or(""), &data, rate).map_err(|e| (400, e))?;
            v["commit_offer"] = json!(crate::wallets::store_offer(app, n.net, &v["commit"], pk));
            v["reveal_offer"] = json!(crate::wallets::store_offer(app, n.net, &v["reveal"], pk));
            Ok(v)
        }
        _ => Err((404, "unknown".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct Fake(HashMap<String, Value>);
    impl Node for Fake {
        fn call(&self, method: &str, params: Value) -> Result<Value, String> {
            let key = format!("{method} {params}");
            self.0.get(&key).or_else(|| self.0.get(method)).cloned().ok_or(format!("no answer for {key}"))
        }
    }

    #[test]
    fn base64_as_rfc4648() {
        assert_eq!(b64(b""), "");
        assert_eq!(b64(b"f"), "Zg==");
        assert_eq!(b64(b"fo"), "Zm8=");
        assert_eq!(b64(b"foo"), "Zm9v");
        assert_eq!(b64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn view_of_a_segwit_address() {
        let n = net("btctest").unwrap();
        let a = "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx";
        let id = format!("{}i0", "ab".repeat(32));
        let mut m = HashMap::new();
        m.insert("ord_status".into(), json!({"height": 100}));
        m.insert(format!("ord_address [\"{a}\"]"), json!({"inscriptions": [id], "runes_balances": [["RUNE", 5, "$"]], "outputs": []}));
        m.insert("sns_by_inscriptions".into(), json!({"names": [{"inscription_id": id, "name": "x.btc"}]}));
        m.insert("ord_inscription".into(), json!({"number": 7, "height": 90, "content_type": "text/plain", "content_length": 5}));
        m.insert("bitmap_by_inscription".into(), Value::Null);
        m.insert("brc20_address_balances".into(), json!({"balances": [{"tick": "ordi"}]}));
        let v = view(&Fake(m), n, &a.to_ascii_uppercase()).unwrap();
        assert_eq!(v["address"], a);
        assert_eq!(v["inscriptions"][0]["number"], 7);
        assert_eq!(v["inscriptions"][0]["name"], "x.btc");
        assert_eq!(v["tokens"][0]["tick"], "ordi");
        assert_eq!(v["runes"][0][0], "RUNE");
        assert_eq!(v["token_name"], "BRC-20");
        // Ord works on native SegWit only
        let legacy = "mipcBbFg9gMiCh81Kj8tqqdgoZub1ZJRfn";
        assert_eq!(view(&Fake(HashMap::new()), n, legacy).unwrap_err(), "Ordinals use the Native SegWit address only");
    }

    #[test]
    fn taproot_as_bip341_vectors() {
        let x: [u8; 32] = hex::decode("d6889cb081036e0faefa3a35157ad71086b123b2b144b649798b494c300a961d").unwrap().try_into().unwrap();
        assert_eq!(hex::encode(tweak(&x, None).unwrap().0), "53a1f6e454df1aa2776a2814a721372d6258050de330b3c6d10ee8f4e0dda343");
        let x: [u8; 32] = hex::decode("187791b6f712a8ea41c8ecdd0ee77fab3e85263b37e1ec18a3651926b3a6cf27").unwrap().try_into().unwrap();
        let s = hex::decode("20d85a959b0290bf19bb89ed43c916be835475d013da4b362117393e25a48229b8ac").unwrap();
        let (spk, control) = commit_of(&x, &s).unwrap();
        assert_eq!(hex::encode(&spk[2..]), "147c9c57132f6e7ecddba9800bb0c4449251c92a1e60371ee77557b6620f3ea3");
        assert_eq!(hex::encode(control), "c1187791b6f712a8ea41c8ecdd0ee77fab3e85263b37e1ec18a3651926b3a6cf27");
        let x: [u8; 32] = hex::decode("93478e9488f956df2396be2ce6c5cced75f900dfa18e7dabd2428aae78451820").unwrap().try_into().unwrap();
        let s = hex::decode("20b617298552a72ade070667e86ca63b8f5789a9fe8731ef91202a91c9f3459007ac").unwrap();
        let (spk, control) = commit_of(&x, &s).unwrap();
        assert_eq!(hex::encode(&spk[2..]), "e4d810fd50586274face62b8a807eb9719cef49c04177cc6b76a9a4251d5450e");
        assert_eq!(control[0], 0xc0);
    }

    /// The box and the browser (ordtx.js, fixture from node) build the same envelope, commit and reveal weight
    #[test]
    fn same_envelope_as_the_browser() {
        let x: [u8; 32] = hex::decode("187791b6f712a8ea41c8ecdd0ee77fab3e85263b37e1ec18a3651926b3a6cf27").unwrap().try_into().unwrap();
        let s = envelope(&x, "text/plain;charset=utf-8", "a".repeat(1100).as_bytes());
        assert_eq!(s.len(), 1176);
        assert_eq!(hex::encode(sha(&[&s])), "2be82f7a52cd273bf89bb80e14f2e2c22f172ef9fd04077a91b2473fb0edf35b");
        let (spk, control) = commit_of(&x, &s).unwrap();
        assert_eq!(hex::encode(&spk[2..]), "c7f0530e614a331baae6a253c9e322cb8eb6663d119993c93b24f1aef049d9a3");
        assert_eq!(reveal_weight(&s, &control), 1609);
    }

    #[test]
    fn inscribe_spends_only_clean_coins() {
        let n = net("btctest").unwrap();
        let a = "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx";
        let mine = "0014751e76e8199196d454941c45d1b3a323f1433bd6";
        let t = |c: char| c.to_string().repeat(64);
        let mut m = HashMap::new();
        m.insert("ord_outputs_address".into(), json!({"more": false, "outputs": [
            {"outpoint": format!("{}:0", t('a')), "value": 50_000, "indexed": true, "spent": false, "confirmations": 3, "inscriptions": [], "runes": {}, "script_pubkey": mine},
            {"outpoint": format!("{}:1", t('b')), "value": 900_000, "indexed": true, "spent": false, "confirmations": 3, "inscriptions": [format!("{}i0", t('c'))], "runes": {}, "script_pubkey": mine},
            {"outpoint": format!("{}:2", t('d')), "value": 800_000, "indexed": false, "spent": false, "confirmations": 0, "inscriptions": [], "runes": {}, "script_pubkey": mine}]}));
        let x = "187791b6f712a8ea41c8ecdd0ee77fab3e85263b37e1ec18a3651926b3a6cf27";
        let v = inscribe_offer(&Fake(m.clone()), n, a, x, "text/plain;charset=utf-8", b"hello", 2.0).unwrap();
        let c = &v["commit"];
        assert_eq!(c["inputs"].as_array().unwrap().len(), 1);
        assert_eq!(c["inputs"][0]["txid"], t('a'));
        let reveal_fee = v["reveal"]["fee"].as_u64().unwrap();
        assert_eq!(c["outputs"][0]["value"].as_u64().unwrap(), POSTAGE + reveal_fee);
        assert_eq!(v["reveal"]["outputs"][0]["script"], mine);
        assert_eq!(v["reveal"]["inputs"][0]["txid"], v["commit_txid"]);
        let outs: u64 = c["outputs"].as_array().unwrap().iter().map(|o| o["value"].as_u64().unwrap()).sum();
        assert_eq!(50_000 - outs, c["fee"].as_u64().unwrap());
        // a reveal above 400,000 WU is refused
        let big = vec![0u8; 400_000];
        assert!(inscribe_offer(&Fake(m.clone()), n, a, x, "image/png", &big, 2.0).unwrap_err().contains("Too large"));
        // too little clean money (the inscribed 900,000 do not count)
        assert!(inscribe_offer(&Fake(m), n, a, x, "text/plain", &[1; 150_000], 2.0).unwrap_err().contains("Not enough free"));
    }

    /// End to end with the page (ordtx-test/sign.mjs): 1. this probe writes an offer for the test words,
    /// 2. node signs it as ord.js does, 3. ord_probe_verify checks both with Bitcoin Core's script check (taproot on).
    /// ORD_PROBE_DIR=/root/ordtx-test cargo test ord_probe -- --ignored --test-threads 1
    #[test]
    #[ignore]
    fn ord_probe_1_offer() {
        let dir = std::env::var("ORD_PROBE_DIR").unwrap();
        let n = net("btctest").unwrap();
        let a = "tb1q6rz28mcfaxtmd6v789l9rrlrusdprr9pqcpvkl";
        let mine = "0014d0c4a3ef09e997b6e99e397e518fe3e41a118ca1";
        let mut m = HashMap::new();
        m.insert("ord_outputs_address".into(), json!({"more": false, "outputs": [
            {"outpoint": format!("{}:1", "5e".repeat(32)), "value": 30_000, "indexed": true, "spent": false, "confirmations": 9, "inscriptions": [], "runes": {}, "script_pubkey": mine},
            {"outpoint": format!("{}:0", "7a".repeat(32)), "value": 25_000, "indexed": true, "spent": false, "confirmations": 9, "inscriptions": [], "runes": {}, "script_pubkey": mine}]}));
        let body = "Hello from the Arcade – ".repeat(1200);
        let mut v = inscribe_offer(&Fake(m), n, a, "55355ca83c973f1d97ce0e3843c85d78905af16b4dc531bc488e57212d230116", "text/plain;charset=utf-8", body.as_bytes(), 3.5).unwrap();
        assert_eq!(v["commit"]["inputs"].as_array().unwrap().len(), 2);
        v["test_body"] = json!(body);
        v["test_ctype"] = json!("text/plain;charset=utf-8");
        std::fs::write(format!("{dir}/offer.json"), v.to_string()).unwrap();
        // and a send of an inscription sitting on the test address to the BIP84 address of "zoo … wrong" (any address)
        let mut m = HashMap::new();
        let id = format!("{}i0", "c4".repeat(32));
        m.insert("ord_inscription".into(), json!({"satpoint": format!("{}:0:0", "c4".repeat(32))}));
        m.insert("ord_output".into(), json!({"outpoint": format!("{}:0", "c4".repeat(32)), "value": 10_000, "indexed": true, "spent": false, "confirmations": 2,
            "inscriptions": [id.clone()], "runes": {}, "script_pubkey": mine}));
        m.insert("ord_outputs_address".into(), json!({"more": false, "outputs": [
            {"outpoint": format!("{}:3", "5e".repeat(32)), "value": 30_000, "indexed": true, "spent": false, "confirmations": 9, "inscriptions": [], "runes": {}, "script_pubkey": mine}]}));
        let mut s = send_offer(&Fake(m), n, a, &id, "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx", 2.0).unwrap();
        s["test_satpoint"] = json!(format!("{}:0:0", "c4".repeat(32)));
        std::fs::write(format!("{dir}/send.json"), s.to_string()).unwrap();
    }

    #[test]
    #[ignore]
    fn ord_probe_2_verify() {
        let dir = std::env::var("ORD_PROBE_DIR").unwrap();
        let o: Value = serde_json::from_str(&std::fs::read_to_string(format!("{dir}/offer.json")).unwrap()).unwrap();
        let s: Value = serde_json::from_str(&std::fs::read_to_string(format!("{dir}/signed.json")).unwrap()).unwrap();
        let check = |raw: &[u8], prev: &[Value]| {
            let scripts: Vec<Vec<u8>> = prev.iter().map(|i| hex::decode(i["script"].as_str().unwrap()).unwrap()).collect();
            let utxos: Vec<bitcoinconsensus::Utxo> = prev.iter().zip(&scripts).map(|(i, sc)| bitcoinconsensus::Utxo {
                script_pubkey: sc.as_ptr(), script_pubkey_len: sc.len() as u32, value: i["amount"].as_i64().unwrap() }).collect();
            for (k, i) in prev.iter().enumerate() {
                let flags = bitcoinconsensus::VERIFY_ALL_PRE_TAPROOT | bitcoinconsensus::VERIFY_TAPROOT;
                let r = bitcoinconsensus::verify_with_flags(&scripts[k], i["amount"].as_u64().unwrap(), raw, Some(&utxos), k, flags);
                assert!(r.is_ok(), "input {k}: {r:?}");
            }
        };
        let commit = hex::decode(s["commit"].as_str().unwrap()).unwrap();
        check(&commit, o["commit"]["inputs"].as_array().unwrap());
        let reveal = hex::decode(s["reveal"].as_str().unwrap()).unwrap();
        check(&reveal, o["reveal"]["inputs"].as_array().unwrap());
        // the signed commit has the txid the box gave the reveal (SegWit: witness not in the txid)
        let t = arcade_chain::Tx::parse_with(&commit, &crate::wallets::params("btctest").unwrap().format).unwrap();
        assert_eq!(t.txid.to_hex(), o["commit_txid"].as_str().unwrap());
        let r = arcade_chain::Tx::parse_with(&reveal, &crate::wallets::params("btctest").unwrap().format).unwrap();
        assert_eq!(format!("{}i0", r.txid.to_hex()), o["inscription_id"].as_str().unwrap());
        let so: Value = serde_json::from_str(&std::fs::read_to_string(format!("{dir}/send.json")).unwrap()).unwrap();
        let sent = hex::decode(s["send"].as_str().unwrap()).unwrap();
        check(&sent, so["tx"]["inputs"].as_array().unwrap());
        // the weight the box computed in advance is the real one
        let base = r.encode_legacy().len() as u64;
        assert_eq!(base * 3 + reveal.len() as u64, o["reveal_weight"].as_u64().unwrap());
    }

    #[test]
    fn send_moves_only_that_output_and_pays_from_clean_coins() {
        let n = net("btctest").unwrap();
        let a = "tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx";
        let mine = "0014751e76e8199196d454941c45d1b3a323f1433bd6";
        let to = "tb1q6rz28mcfaxtmd6v789l9rrlrusdprr9pqcpvkl";
        let t = |c: char| c.to_string().repeat(64);
        let id = format!("{}i0", t('e'));
        let out = |runes: Value, script: &str| json!({"outpoint": format!("{}:0", t('e')), "value": 10_000, "indexed": true, "spent": false, "confirmations": 2,
            "inscriptions": [id.clone()], "runes": runes, "script_pubkey": script});
        let mut m = HashMap::new();
        m.insert("ord_inscription".into(), json!({"satpoint": format!("{}:0:0", t('e'))}));
        m.insert("ord_output".into(), out(json!({}), mine));
        m.insert("ord_outputs_address".into(), json!({"more": false, "outputs": [
            {"outpoint": format!("{}:1", t('a')), "value": 40_000, "indexed": true, "spent": false, "confirmations": 3, "inscriptions": [], "runes": {}, "script_pubkey": mine}]}));
        let v = send_offer(&Fake(m.clone()), n, a, &id, to, 2.0).unwrap();
        let tx = &v["tx"];
        assert_eq!(tx["inputs"][0]["txid"], t('e'));
        assert_eq!(tx["inputs"][1]["txid"], t('a'));
        assert_eq!(tx["outputs"][0]["value"], 10_000);
        assert_eq!(tx["outputs"][0]["script"], "0014d0c4a3ef09e997b6e99e397e518fe3e41a118ca1");
        assert_eq!(tx["outputs"][1]["script"], mine);
        let outs: u64 = tx["outputs"].as_array().unwrap().iter().map(|o| o["value"].as_u64().unwrap()).sum();
        assert_eq!(50_000 - outs, tx["fee"].as_u64().unwrap());
        assert!(send_offer(&Fake(m.clone()), n, a, &id, "@tbuuol", 2.0).unwrap_err().contains("addresses only"));
        let mut r = m.clone();
        r.insert("ord_output".into(), out(json!({"RUNE": 5}), mine));
        assert!(send_offer(&Fake(r), n, a, &id, to, 2.0).unwrap_err().contains("runes"));
        let mut f = m;
        f.insert("ord_output".into(), out(json!({}), "0014d0c4a3ef09e997b6e99e397e518fe3e41a118ca1"));
        assert!(send_offer(&Fake(f), n, a, &id, to, 2.0).unwrap_err().contains("not on your SegWit"));
    }

    /// A node that answers with errors as chaind does (message only, as share_rpc returns it)
    struct Errs(HashMap<String, Result<Value, String>>);
    impl Node for Errs {
        fn call(&self, method: &str, _: Value) -> Result<Value, String> {
            self.0.get(method).cloned().unwrap_or(Err("no answer".into()))
        }
    }

    #[test]
    fn checks_before_tokens_names_and_blocks() {
        let n = net("ltctest").unwrap();
        let mut m: HashMap<String, Result<Value, String>> = HashMap::new();
        m.insert("ltcnames_claim".into(), Err("record not found at the indexed tip".into()));
        m.insert("litemaps_claim".into(), Ok(json!({"data": {"name": "5.litemap"}})));
        m.insert("ord_status".into(), Ok(json!({"height": 100})));
        m.insert("ltc20_ticker".into(), Err("ticker not found".into()));
        let node = Errs(m);
        assert_eq!(check(&node, n, "name", "abc.ltc").unwrap()["free"], true);
        assert_eq!(check(&node, n, "map", "5").unwrap()["free"], false);
        assert!(check(&node, n, "map", "101").unwrap_err().contains("does not exist yet"));
        assert!(check(&node, n, "map", "x5").is_err());
        assert_eq!(check(&node, n, "ticker", "zzqq").unwrap()["exists"], false);
        let mut m: HashMap<String, Result<Value, String>> = HashMap::new();
        m.insert("ltcnames_claim".into(), Err("invalid .ltc name".into()));
        assert_eq!(check(&Errs(m), n, "name", "bad name").unwrap_err(), "Not a valid name here.");
    }

    #[test]
    fn content_text_and_binary() {
        let mut m = HashMap::new();
        m.insert("ord_content".into(), json!({"content_type": "text/plain;charset=utf-8", "content_encoding": null, "body": hex::encode("hi <b>")}));
        let id = format!("{}i0", "ab".repeat(32));
        assert_eq!(content(&Fake(m), &id).unwrap()["text"], "hi <b>");
        let mut m = HashMap::new();
        m.insert("ord_content".into(), json!({"content_type": "image/png", "content_encoding": null, "body": "89504e47"}));
        assert_eq!(content(&Fake(m), &id).unwrap()["base64"], "iVBORw==");
        assert!(content(&Fake(HashMap::new()), "x<script>").is_err());
    }
}
