//! Physische Speicherform der Referenz (ord-metaprotocols 0.1.1, `open_packed` = Format normalized-v1), Zeile fuer
//! Zeile aus storage_codec.rs und normalized.rs: Schluessel-Vorsilben als 1 Byte, Werte gepackt (zstd mit dem
//! eingefrorenen Woerterbuch, `u`-Coins kompakt), JSON der Plugins binaer mit Feld-/Text-Codes und Besitzer-IDs,
//! `opi/*/event/*` als 1-Byte-Verweis auf die gleiche `activity`-Zeile. Logische Schluessel/Werte und jeder
//! Protokoll-Hash bleiben unveraendert (die Referenz sagt das selbst). redb-Tabellen `owners`/`owner_ids` sind hier
//! die Hilfstabellen AUX `o`/`i` (dieselben, die activity.rs nutzt, wie in der Referenz).
use crate::meta::{
    error::{bail, ensure, Context, Result},
    types::{Coin, Mark},
};
use serde_json::Value;
use std::{borrow::Cow, cell::RefCell, collections::BTreeMap, sync::OnceLock};

pub(crate) const MAX_VALUE_BYTES: usize = 256 * 1024 * 1024;
// Frozen dictionary bytes are part of packed-v1, independent of protocol rules.
const DICTIONARY: &[u8] = br#"inscription_id inscription_number block_height block_hash transaction action data available reserved overall_balance available_balance current_holder_pkscript current_holder_wallet genesis_height event_type mint-inscribe transfer-inscribe transfer-transfer tick original_tick amount parent_id pkscript owner script address name namespace deployment maximum minted mint_limit decimals holders settled sender receiver cursed vindicated sequence number location outpoint offset Litecoin Mainnet"#;

thread_local! {
    static COMPRESSOR: RefCell<zstd::bulk::Compressor<'static>> = RefCell::new(zstd::bulk::Compressor::with_dictionary(3, DICTIONARY).expect("initialize packed-v1 compressor"));
    static DECOMPRESSOR: RefCell<zstd::bulk::Decompressor<'static>> = RefCell::new(zstd::bulk::Decompressor::with_dictionary(DICTIONARY).expect("initialize packed-v1 decompressor"));
}

// ---------------------------------------------------------------- storage_codec.rs (Format::Packed)

pub fn packed_encode<'a>(key: &[u8], value: &'a [u8]) -> Result<Cow<'a, [u8]>> {
    ensure!(value.len() <= MAX_VALUE_BYTES, "state value exceeds storage limit");
    let coin = if key.len() == 37 && key.first() == Some(&b'u') {
        pack_coin(value)?.filter(|packed| packed.len() < value.len())
    } else {
        None
    };
    let (tag, bytes) = coin.as_deref().map(|c| (2u8, c)).unwrap_or((0, value));
    let mut result = Vec::with_capacity(bytes.len() + 1);
    if bytes.len() >= 128 {
        let compressed = COMPRESSOR.with(|c| c.borrow_mut().compress(bytes))?;
        if compressed.len() + 5 + 16 < bytes.len() + 1 {
            result.push(tag + 1);
            result.extend((bytes.len() as u32).to_le_bytes());
            result.extend(compressed);
            return Ok(Cow::Owned(result));
        }
    }
    result.push(tag);
    result.extend(bytes);
    Ok(Cow::Owned(result))
}

pub fn packed_decode<'a>(key: &[u8], value: &'a [u8]) -> Result<Cow<'a, [u8]>> {
    let (tag, unpacked) = payload(value)?;
    if tag >= 2 {
        ensure!(key.len() == 37 && key.first() == Some(&b'u'), "compact coin under a non-coin key");
        Ok(Cow::Owned(unpack_coin(&unpacked)?))
    } else {
        Ok(unpacked)
    }
}

fn payload(value: &[u8]) -> Result<(u8, Cow<'_, [u8]>)> {
    let (&tag, payload) = value.split_first().context("empty packed value")?;
    ensure!(payload.len() <= MAX_VALUE_BYTES + 4, "packed value exceeds storage limit");
    let unpacked = match tag {
        0 | 2 => Cow::Borrowed(payload),
        1 | 3 => {
            let length = u32::from_le_bytes(payload.get(..4).context("truncated compressed value")?.try_into()?) as usize;
            ensure!(length <= MAX_VALUE_BYTES, "compressed value exceeds storage limit");
            let decoded = DECOMPRESSOR.with(|d| d.borrow_mut().decompress(&payload[4..], length))?;
            ensure!(decoded.len() == length, "compressed value length mismatch");
            Cow::Owned(decoded)
        }
        _ => bail!("invalid packed value tag"),
    };
    Ok((tag, unpacked))
}

/// Format::coin (Packed), fuer `State::coin` ohne Umweg ueber die bincode-Bytes
#[allow(dead_code)]
pub fn packed_coin(key: &[u8], value: &[u8]) -> Result<Coin> {
    let (tag, payload) = payload(value)?;
    if tag >= 2 {
        ensure!(key.len() == 37 && key.first() == Some(&b'u'), "compact coin under a non-coin key");
        let (value, _, inscriptions) = unpack_coin_parts(&payload)?;
        Ok(Coin { value, inscriptions })
    } else {
        let value = u64::from_le_bytes(payload.get(..8).context("truncated coin")?.try_into()?);
        let inscriptions = if payload.len() == 8 { Vec::new() } else { bincode::deserialize(&payload[8..])? };
        Ok(Coin { value, inscriptions })
    }
}

fn varint(mut n: u64, out: &mut Vec<u8>) {
    while n >= 128 {
        out.push(n as u8 | 128);
        n >>= 7;
    }
    out.push(n as u8);
}
fn take_varint(input: &mut &[u8]) -> Result<u64> {
    let mut n = 0u64;
    for shift in (0..=63).step_by(7) {
        let (&byte, rest) = input.split_first().context("truncated compact integer")?;
        *input = rest;
        ensure!(shift != 63 || byte <= 1, "compact integer overflow");
        n |= u64::from(byte & 127) << shift;
        if byte & 128 == 0 {
            ensure!(shift == 0 || byte != 0, "noncanonical compact integer");
            return Ok(n);
        }
    }
    bail!("compact integer overflow")
}
fn pack_coin(value: &[u8]) -> Result<Option<Vec<u8>>> {
    let Some(native) = value.get(..8) else {
        return Ok(None);
    };
    let mut out = Vec::new();
    varint(u64::from_le_bytes(native.try_into()?), &mut out);
    if value.len() == 8 {
        out.push(0);
        return Ok(Some(out));
    }
    let marks: Vec<Mark> = bincode::deserialize(&value[8..])?;
    if bincode::serialized_size(&marks)? != (value.len() - 8) as u64 {
        return Ok(None);
    }
    out.push(1);
    varint(marks.len() as u64, &mut out);
    for mark in marks {
        let Some((tx, index)) = mark.id.split_once('i') else {
            return Ok(None);
        };
        let Ok(index) = index.parse::<u32>() else {
            return Ok(None);
        };
        let Ok(tx) = hex::decode(tx) else {
            return Ok(None);
        };
        if tx.len() != 32 || format!("{}i{index}", hex::encode(&tx)) != mark.id {
            return Ok(None);
        }
        out.extend(tx);
        varint(u64::from(index), &mut out);
        varint(((mark.number as u64) << 1) ^ ((mark.number >> 63) as u64), &mut out);
        varint(mark.sequence, &mut out);
        varint(mark.offset, &mut out);
        out.push(u8::from(mark.cursed) | (u8::from(mark.vindicated) << 1) | (u8::from(mark.tracked) << 2));
    }
    Ok(Some(out))
}
fn unpack_coin(input: &[u8]) -> Result<Vec<u8>> {
    let (value, header, marks) = unpack_coin_parts(input)?;
    let mut result = value.to_le_bytes().to_vec();
    if header {
        result.extend(bincode::serialize(&marks)?);
    }
    Ok(result)
}
fn unpack_coin_parts(mut input: &[u8]) -> Result<(u64, bool, Vec<Mark>)> {
    let value = take_varint(&mut input)?;
    let (&header, rest) = input.split_first().context("missing compact coin header")?;
    input = rest;
    if header == 0 {
        ensure!(input.is_empty(), "trailing compact coin bytes");
        return Ok((value, false, Vec::new()));
    }
    ensure!(header == 1, "invalid compact coin header");
    let count = usize::try_from(take_varint(&mut input)?)?;
    ensure!(count <= input.len() / 37, "compact coin count exceeds payload");
    let mut marks = Vec::with_capacity(count);
    for _ in 0..count {
        let tx = input.get(..32).context("truncated compact inscription id")?;
        let tx = hex::encode(tx);
        input = &input[32..];
        let index = u32::try_from(take_varint(&mut input)?)?;
        let number = take_varint(&mut input)?;
        let number = ((number >> 1) as i64) ^ -((number & 1) as i64);
        let sequence = take_varint(&mut input)?;
        let offset = take_varint(&mut input)?;
        let (&flags, rest) = input.split_first().context("missing compact flags")?;
        ensure!(flags <= 7, "invalid compact flags");
        input = rest;
        marks.push(Mark {
            id: format!("{tx}i{index}"),
            number,
            sequence,
            offset,
            cursed: flags & 1 != 0,
            vindicated: flags & 2 != 0,
            tracked: flags & 4 != 0,
        });
    }
    ensure!(input.is_empty(), "trailing compact coin bytes");
    ensure!(bincode::serialized_size(&marks)? <= (MAX_VALUE_BYTES - 8) as u64, "decoded coin exceeds storage limit");
    Ok((value, true, marks))
}

// ---------------------------------------------------------------- normalized.rs

const JSON: u8 = 4;
const EVENT_REF: u8 = 5;
const REGISTRATION_REF: u8 = 6;
// These dictionaries, code assignments and key prefixes are frozen. Future
// additions require a new physical format; unknown strings remain lossless.
const FIELDS: &str = "action address amount asset available available_balance block_hash block_height burned claimed_height content_type cursed current_holder_pkscript current_holder_wallet data decimals deployer_pkScript deployer_wallet deployment destination envelope_index event_type genesis_height hash height holders id inscription inscription_id inscription_number is_self_mint limit_per_mint location lost maximum max_supply mint_limit minted minted_pkScript minted_wallet name namespace number offset original_tick outpoint overall_balance owner parent_id pkscript receiver reserved script self_mint sender sent_as_fee sequence settled source_pkScript source_wallet spent_pkScript spent_wallet tick ticker track transaction transaction_index transfer_id unattributed unbound using_tx_id value vindicated";
const STRINGS: &[&str] = &[
    "deploy-inscribe",
    "mint-inscribe",
    "transfer-inscribe",
    "transfer-transfer",
    "deploy",
    "mint",
    "transfer",
    "settle-transfer",
    "register",
    "move",
    "namespace",
    "duplicate-registration",
    "true",
    "false",
    "Output",
    "Burned",
    "Lost",
    "Unbound",
    "Untrackable",
];

/// Besitzer-Eintrag (normalized.rs OwnerRecord = activity.rs OwnerRecord)
pub use crate::meta::activity::OwnerRecord;

fn prefixes() -> &'static [Vec<u8>] {
    static PREFIXES: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    PREFIXES.get_or_init(|| {
        let mut p: Vec<Vec<u8>> =
            [b"counters".as_slice(), b"inscription/", b"opi_ordinal/", b"u"].into_iter().map(Vec::from).collect();
        for (ids, api, native) in [
            (
                "brc20 ltc20 drc20",
                "activity balance event hash holder ledger notes",
                "balance event_count history token transfer",
            ),
            (
                "bns ltc_names",
                "activity event hash ledger namespace registration",
                "asset event_count history name namespace",
            ),
            ("bitmaps litemaps dogemaps", "activity claim event hash ledger registration", "asset claim event_count history"),
        ] {
            for id in ids.split_whitespace() {
                for group in api.split_whitespace() {
                    p.push(format!("opi/{id}/{group}/").into_bytes());
                }
                for group in native.split_whitespace() {
                    p.push(format!("plugin/{id}/{group}/").into_bytes());
                }
            }
        }
        p.sort();
        assert!(p.len() < 128);
        assert!(p.windows(2).all(|w| !w[1].starts_with(&w[0])));
        p
    })
}

/// Alphabetic prefix intervals preserve byte ordering for every possible key,
/// including unknown plugin keys and range bounds inside a known prefix.
pub fn key(logical: &[u8]) -> Vec<u8> {
    let p = prefixes();
    let after = p.partition_point(|p| p.as_slice() <= logical);
    let matched = after.checked_sub(1).filter(|&i| logical.starts_with(&p[i]));
    let (tag, tail) = if let Some(i) = matched {
        ((2 * i + 1) as u8, &logical[p[i].len()..])
    } else {
        ((2 * after) as u8, logical)
    };
    let mut out = Vec::with_capacity(tail.len() + 1);
    out.push(tag);
    out.extend(tail);
    out
}
pub fn logical_key(physical: &[u8]) -> Result<Cow<'_, [u8]>> {
    let (&tag, tail) = physical.split_first().context("empty normalized key")?;
    let index = usize::from(tag / 2);
    if tag & 1 == 0 {
        ensure!(index <= prefixes().len(), "invalid key interval");
        ensure!(key(tail) == physical, "noncanonical key interval");
        Ok(Cow::Borrowed(tail))
    } else {
        let prefix = prefixes().get(index).context("invalid key prefix")?;
        Ok(Cow::Owned([prefix.as_slice(), tail].concat()))
    }
}

fn protocol_key(k: &[u8]) -> Option<(&str, &str)> {
    let rest = std::str::from_utf8(k).ok()?.strip_prefix("opi/")?;
    rest.split_once('/')
}
pub fn alias_target(k: &[u8], value: &[u8]) -> Option<Vec<u8>> {
    let (plugin, rest) = protocol_key(k)?;
    if let Some(event) = rest.strip_prefix("event/") {
        let (_, location) = event.split_once('/')?;
        let (height, index) = location.split_once('/')?;
        if height.len() == 10
            && index.len() == 10
            && height.bytes().all(|b| b.is_ascii_digit())
            && index.bytes().all(|b| b.is_ascii_digit())
        {
            return Some(format!("opi/{plugin}/activity/{location}").into_bytes());
        }
    } else if rest.starts_with("activity/") || rest.starts_with("claim/") {
        let json: Value = serde_json::from_slice(value).ok()?;
        let name = json.get("name")?.as_str()?;
        return Some(format!("opi/{plugin}/registration/{name}").into_bytes());
    }
    None
}
pub fn alias(k: &[u8], target: &[u8]) -> Result<Vec<u8>> {
    let (_, rest) = protocol_key(k).context("invalid alias key")?;
    if rest.starts_with("event/") {
        return Ok(vec![EVENT_REF]);
    }
    let (_, target) = protocol_key(target).context("invalid alias target")?;
    let name = target.strip_prefix("registration/").context("invalid registration target")?;
    let mut out = vec![REGISTRATION_REF];
    out.extend(name.as_bytes());
    Ok(out)
}
fn reference(k: &[u8], value: &[u8]) -> Result<Option<Vec<u8>>> {
    match value.first() {
        Some(&EVENT_REF) => {
            ensure!(value.len() == 1, "invalid event reference");
            Ok(Some(alias_target(k, b"").context("invalid event reference key")?))
        }
        Some(&REGISTRATION_REF) => {
            let (plugin, rest) = protocol_key(k).context("invalid registration reference key")?;
            ensure!(rest.starts_with("activity/") || rest.starts_with("claim/"), "invalid registration reference key");
            let name = std::str::from_utf8(&value[1..])?;
            Ok(Some(format!("opi/{plugin}/registration/{name}").into_bytes()))
        }
        _ => Ok(None),
    }
}

/// normalized::decode (Format::Normalized): `lookup` liefert den gespeicherten (gepackten) Wert eines logischen
/// Schluessels, `owner` einen Besitzer-Eintrag
pub fn decode<'a>(
    k: &[u8],
    value: &'a [u8],
    owner: &mut impl FnMut(u64) -> Result<OwnerRecord>,
    lookup: &mut impl FnMut(&[u8]) -> Result<Option<Vec<u8>>>,
) -> Result<Cow<'a, [u8]>> {
    let mut target = k.to_vec();
    let mut stored = Cow::Borrowed(value);
    for _ in 0..3 {
        if let Some(next) = reference(&target, &stored)? {
            stored = Cow::Owned(lookup(&next)?.context("dangling protocol reference")?);
            target = next;
            continue;
        }
        if stored.first() == Some(&JSON) {
            let binary = packed_decode(b"", &stored[1..])?;
            let mut decoder = Decoder { input: &binary, owner, cache: BTreeMap::new(), budget: MAX_VALUE_BYTES };
            let json = decoder.value(0)?;
            ensure!(decoder.input.is_empty(), "trailing normalized JSON data");
            let out = serde_json::to_vec(&json)?;
            ensure!(out.len() <= MAX_VALUE_BYTES, "decoded value exceeds limit");
            return Ok(Cow::Owned(out));
        }
        return Ok(Cow::Owned(packed_decode(&target, &stored)?.into_owned()));
    }
    bail!("protocol reference chain exceeds limit")
}

fn fields() -> &'static [&'static str] {
    static F: OnceLock<Vec<&'static str>> = OnceLock::new();
    F.get_or_init(|| FIELDS.split_whitespace().collect())
}
fn script_field(k: &str) -> bool {
    matches!(k, "script" | "pkscript" | "sender_script") || k.ends_with("_pkScript") || k.ends_with("_pkscript")
}
fn script(value: &str) -> Option<Vec<u8>> {
    if value.len() > 20000
        || !value.len().is_multiple_of(2)
        || !value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    hex::decode(value).ok()
}
fn ledger(s: &str) -> Option<(Vec<u8>, &str, u128, u128)> {
    let mut parts = s.split(';');
    let script = script(parts.next()?)?;
    let token = parts.next()?;
    let overall = parts.next()?;
    let available = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    let total = overall.parse::<u128>().ok()?;
    let spendable = available.parse::<u128>().ok()?;
    if total.to_string() != overall || spendable.to_string() != available {
        return None;
    }
    Some((script, token, total, spendable))
}
fn prepare(k: &[u8], raw: &[u8]) -> Option<Value> {
    if !(k.starts_with(b"opi/") || k.starts_with(b"plugin/")) {
        return None;
    }
    let v = serde_json::from_slice(raw).ok()?;
    if serde_json::to_vec(&v).ok()?.as_slice() == raw {
        Some(v)
    } else {
        None
    }
}
fn var(mut n: u128, out: &mut Vec<u8>) {
    while n >= 128 {
        out.push(n as u8 | 128);
        n >>= 7;
    }
    out.push(n as u8);
}
fn bytes(b: &[u8], out: &mut Vec<u8>) {
    var(b.len() as u128, out);
    out.extend(b);
}
/// normalized::encode: `intern` gibt zu einem Skript (Besitzer-ID, gespeicherte Adresse)
pub fn encode(k: &[u8], raw: &[u8], intern: &mut impl FnMut(&[u8]) -> Result<(u64, String)>) -> Result<Vec<u8>> {
    ensure!(raw.len() <= MAX_VALUE_BYTES, "state value exceeds limit");
    let Some(v) = prepare(k, raw) else {
        return Ok(packed_encode(k, raw)?.into_owned());
    };
    encode_json(k, raw, &v, intern)
}
fn encode_json(
    k: &[u8],
    raw: &[u8],
    v: &Value,
    intern: &mut impl FnMut(&[u8]) -> Result<(u64, String)>,
) -> Result<Vec<u8>> {
    let mut b = Vec::new();
    encode_value(v, None, intern, &mut b)?;
    let packed = packed_encode(b"", &b)?;
    let mut result = vec![JSON];
    result.extend(packed.as_ref());
    // Binary structure removes field names and encodes owners, IDs and amounts.
    // Keep the old codec for unusual records that do not become smaller.
    if result.len() > raw.len() {
        return Ok(packed_encode(k, raw)?.into_owned());
    }
    Ok(result)
}
fn encode_value(
    v: &Value,
    field: Option<&str>,
    intern: &mut impl FnMut(&[u8]) -> Result<(u64, String)>,
    out: &mut Vec<u8>,
) -> Result<()> {
    match v {
        Value::Null => out.push(0),
        Value::Bool(false) => out.push(1),
        Value::Bool(true) => out.push(2),
        Value::Number(n) => {
            if let Some(n) = n.as_u64() {
                out.push(3);
                var(n.into(), out);
            } else if let Some(n) = n.as_i64() {
                out.push(4);
                var(((n as u64) << 1 ^ ((n >> 63) as u64)).into(), out);
            } else {
                out.push(5);
                bytes(n.to_string().as_bytes(), out);
            }
        }
        Value::String(s) => {
            if field.is_some_and(script_field) {
                if let Some(script) = script(s) {
                    out.push(11);
                    var(intern(&script)?.0.into(), out);
                    return Ok(());
                }
            }
            if let Some((script, token, overall, available)) = ledger(s) {
                out.push(15);
                var(intern(&script)?.0.into(), out);
                bytes(token.as_bytes(), out);
                var(overall, out);
                var(available, out);
                return Ok(());
            }
            if let Some(i) = STRINGS.iter().position(|&x| x == s) {
                out.push(10);
                out.push(i as u8);
            } else if let Some((tx, index)) = s.split_once('i').filter(|(tx, _)| tx.len() == 64) {
                if let (Some(tx), Ok(index)) = (script(tx), index.parse::<u32>()) {
                    if format!("{}i{index}", hex::encode(&tx)) == *s {
                        out.push(8);
                        out.extend(tx);
                        var(index.into(), out);
                        return Ok(());
                    }
                }
                out.push(6);
                bytes(s.as_bytes(), out);
            } else if let Ok(n) = s.parse::<u128>() {
                if n.to_string() == *s {
                    out.push(9);
                    var(n, out);
                } else {
                    out.push(6);
                    bytes(s.as_bytes(), out);
                }
            } else if s.len() >= 16 {
                if let Some(b) = script(s) {
                    out.push(7);
                    bytes(&b, out);
                } else {
                    out.push(6);
                    bytes(s.as_bytes(), out);
                }
            } else {
                out.push(6);
                bytes(s.as_bytes(), out);
            }
        }
        Value::Array(a) => {
            out.push(13);
            var(a.len() as u128, out);
            for v in a {
                encode_value(v, None, intern, out)?;
            }
        }
        Value::Object(m) => {
            out.push(14);
            var(m.len() as u128, out);
            for (k, v) in m {
                if let Some(i) = fields().iter().position(|&f| f == k) {
                    out.push(i as u8 + 1);
                } else {
                    out.push(0);
                    bytes(k.as_bytes(), out);
                }
                let paired =
                    if k == "address" { Some("script".to_string()) } else { k.strip_suffix("_wallet").map(|p| format!("{p}_pkScript")) };
                if let (Some(pair), Some(address)) = (paired, v.as_str()) {
                    let s = m
                        .get(&pair)
                        .or_else(|| m.get(&pair.replace("pkScript", "pkscript")))
                        .and_then(Value::as_str)
                        .and_then(script);
                    if let Some(s) = s {
                        let (id, stored_address) = intern(&s)?;
                        if stored_address == address {
                            out.push(12);
                            var(id.into(), out);
                            continue;
                        }
                    }
                }
                encode_value(v, Some(k), intern, out)?;
            }
        }
    }
    Ok(())
}
struct Decoder<'a, F> {
    input: &'a [u8],
    owner: F,
    cache: BTreeMap<u64, OwnerRecord>,
    budget: usize,
}
impl<F: FnMut(u64) -> Result<OwnerRecord>> Decoder<'_, F> {
    fn byte(&mut self) -> Result<u8> {
        let (&b, rest) = self.input.split_first().context("truncated normalized JSON")?;
        self.input = rest;
        Ok(b)
    }
    fn var(&mut self) -> Result<u128> {
        let mut n = 0;
        for shift in (0..=126).step_by(7) {
            let b = self.byte()?;
            ensure!(shift != 126 || b <= 3, "integer overflow");
            n |= u128::from(b & 127) << shift;
            if b & 128 == 0 {
                ensure!(shift == 0 || b != 0, "noncanonical integer");
                return Ok(n);
            }
        }
        bail!("integer overflow")
    }
    fn reserve(&mut self, n: usize) -> Result<()> {
        self.budget = self.budget.checked_sub(n).context("decoded JSON exceeds limit")?;
        Ok(())
    }
    fn take(&mut self, n: usize) -> Result<Vec<u8>> {
        let b = self.input.get(..n).context("truncated normalized bytes")?.to_vec();
        self.input = &self.input[n..];
        self.reserve(n)?;
        Ok(b)
    }
    fn bytes(&mut self) -> Result<Vec<u8>> {
        let n = usize::try_from(self.var()?)?;
        self.take(n)
    }
    fn text(&mut self) -> Result<String> {
        Ok(String::from_utf8(self.bytes()?)?)
    }
    fn value(&mut self, depth: usize) -> Result<Value> {
        ensure!(depth <= 128, "normalized JSON nesting exceeds limit");
        self.reserve(1)?;
        Ok(match self.byte()? {
            0 => Value::Null,
            1 => Value::Bool(false),
            2 => Value::Bool(true),
            3 => Value::from(u64::try_from(self.var()?)?),
            4 => {
                let n = u64::try_from(self.var()?)?;
                Value::from(((n >> 1) as i64) ^ -((n & 1) as i64))
            }
            5 => Value::Number(self.text()?.parse()?),
            6 => Value::String(self.text()?),
            7 => {
                let b = self.bytes()?;
                self.reserve(b.len())?;
                Value::String(hex::encode(b))
            }
            8 => {
                let tx = self.take(32)?;
                let i = u32::try_from(self.var()?)?;
                self.reserve(44)?;
                Value::String(format!("{}i{i}", hex::encode(tx)))
            }
            9 => {
                let s = self.var()?.to_string();
                self.reserve(s.len())?;
                Value::String(s)
            }
            10 => {
                let i = usize::from(self.byte()?);
                let s = STRINGS.get(i).context("unknown event/string code")?;
                self.reserve(s.len())?;
                Value::String((*s).into())
            }
            tag @ (11 | 12) => {
                let id = u64::try_from(self.var()?)?;
                if !self.cache.contains_key(&id) {
                    self.cache.insert(id, (self.owner)(id)?);
                }
                let owner = &self.cache[&id];
                ensure!(owner.script.len() <= 10000, "owner script exceeds limit");
                let s = if tag == 11 { hex::encode(&owner.script) } else { owner.address.clone() };
                self.reserve(s.len())?;
                Value::String(s)
            }
            13 => {
                let n = usize::try_from(self.var()?)?;
                ensure!(n <= self.input.len(), "invalid array length");
                let mut a = Vec::new();
                for _ in 0..n {
                    a.push(self.value(depth + 1)?);
                }
                Value::Array(a)
            }
            14 => {
                let n = usize::try_from(self.var()?)?;
                ensure!(n <= self.input.len() / 2, "invalid object length");
                let mut m = serde_json::Map::new();
                for _ in 0..n {
                    let code = self.byte()?;
                    let k = if code == 0 {
                        self.text()?
                    } else {
                        let s = *fields().get(usize::from(code - 1)).context("unknown field code")?;
                        self.reserve(s.len())?;
                        s.into()
                    };
                    ensure!(!m.contains_key(&k), "duplicate normalized field");
                    m.insert(k, self.value(depth + 1)?);
                }
                Value::Object(m)
            }
            15 => {
                let id = u64::try_from(self.var()?)?;
                let token = self.text()?;
                let overall = self.var()?;
                let available = self.var()?;
                let owner = (self.owner)(id)?;
                ensure!(owner.script.len() <= 10000, "owner script exceeds limit");
                let row = format!("{};{token};{overall};{available}", hex::encode(owner.script));
                self.reserve(row.len())?;
                Value::String(row)
            }
            _ => bail!("unknown normalized JSON tag"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn packed_v1_dictionary_and_binary_layout_are_frozen() {
        assert_eq!(hex::encode(Sha256::digest(DICTIONARY)), "759ee0307055cf7e8d2a94746783f571b5b2aa04dbe197284fbcd8538e441b99");
        let mark = Mark {
            id: format!("{}i7", "ab".repeat(32)),
            number: -2,
            sequence: 300,
            offset: 0,
            cursed: true,
            vindicated: false,
            tracked: true,
        };
        let mut original = 500u64.to_le_bytes().to_vec();
        original.extend(bincode::serialize(&vec![mark]).unwrap());
        let mut expected = vec![2, 244, 3, 1, 1];
        expected.extend([0xab; 32]);
        expected.extend([7, 3, 172, 2, 0, 5]);
        let key = [b'u'; 37];
        assert_eq!(packed_encode(&key, &original).unwrap().as_ref(), expected);
        assert_eq!(packed_coin(&key, &expected).unwrap().value, 500);
        assert_eq!(packed_coin(&key, &expected).unwrap().inscriptions[0].number, -2);
        assert_eq!(packed_decode(&key, &expected).unwrap().as_ref(), original);
    }

    #[test]
    fn packed_values_roundtrip_binary_json_and_extreme_coin_fields() {
        let key = [b'u'; 37];
        for number in [i64::MIN, -1, 0, i64::MAX] {
            let marks = vec![Mark {
                id: format!("{}i{}", "ab".repeat(32), u32::MAX),
                number,
                sequence: u64::MAX,
                offset: u64::MAX,
                cursed: true,
                vindicated: true,
                tracked: true,
            }];
            let mut original = u64::MAX.to_le_bytes().to_vec();
            original.extend(bincode::serialize(&marks).unwrap());
            let packed = packed_encode(&key, &original).unwrap();
            assert!(packed.len() < original.len());
            assert_eq!(packed_decode(&key, &packed).unwrap().as_ref(), original);
        }
        for value in [
            Vec::new(),
            vec![0, 1, 2, 3],
            br#"{"overall_balance":"123","available_balance":"123"}"#.repeat(100),
            42u64.to_le_bytes().to_vec(),
        ] {
            let key = if value.len() == 8 { key.as_slice() } else { b"json" };
            let packed = packed_encode(key, &value).unwrap();
            assert_eq!(packed_decode(key, &packed).unwrap().as_ref(), value);
        }
    }

    #[test]
    fn malformed_packed_data_fails_closed() {
        for bytes in [vec![], vec![4], vec![1, 255, 255, 255, 255], vec![2, 128], vec![2, 0, 1, 255], vec![2, 0, 0, 1]] {
            assert!(packed_decode(&[b'u'; 37], &bytes).is_err());
        }
    }

    #[test]
    fn key_intervals_preserve_order_and_roundtrip_arbitrary_bounds() {
        let mut keys = vec![vec![], vec![0], vec![255], b"opi/".to_vec(), b"opi/ltc20/".to_vec(), b"plugin/new/whatever".to_vec()];
        for prefix in prefixes() {
            for i in 0..=prefix.len() {
                keys.push(prefix[..i].to_vec());
            }
            for suffix in [b"".as_slice(), b"/", b"0", b"\0\xff", b"a/0014"] {
                keys.push([prefix.as_slice(), suffix].concat());
            }
        }
        let mut seed = 9u64;
        for _ in 0..10000 {
            let mut k = Vec::new();
            for _ in 0..(seed as usize % 80) {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                k.push((seed >> 32) as u8);
            }
            keys.push(k);
            seed = seed.wrapping_add(1);
        }
        keys.sort();
        keys.dedup();
        let encoded: Vec<_> = keys.iter().map(|k| key(k)).collect();
        assert!(encoded.windows(2).all(|w| w[0] < w[1]));
        for (raw, encoded) in keys.iter().zip(encoded) {
            assert_eq!(logical_key(&encoded).unwrap().as_ref(), raw);
        }
        assert!(logical_key(&[]).is_err());
        assert!(logical_key(&[255]).is_err());
    }

    #[test]
    fn typed_records_preserve_json_and_owner_identity() {
        use crate::meta::config::{Chain, Network};
        let params = Chain::Litecoin.params(Network::Mainnet);
        let script = [vec![0, 20], vec![7; 20]].concat();
        let owner = crate::meta::chain::owner(&script, params);
        let value = serde_json::json!({"event_type":"mint-inscribe","amount":u128::MAX.to_string(),"minted_pkScript":owner.script,"minted_wallet":owner.address,"inscription_id":format!("{}i17","cd".repeat(32)),"data":{"owner":owner,"signed":-17,"float":1.25,"number":18446744073709551616u128,"literal":"000123","null":null,"array":[true,false,"🔑"],"original_tick":"TeSt"}});
        let raw = serde_json::to_vec(&value).unwrap();
        let mut ids = BTreeMap::new();
        let mut owners = BTreeMap::new();
        let encoded = encode(b"opi/test/activity/0000000001/0000000000", &raw, &mut |s| {
            let next = ids.len() as u64 + 1;
            let id = *ids.entry(s.to_vec()).or_insert(next);
            let owner = OwnerRecord { script: s.to_vec(), address: crate::meta::chain::address(s, params).unwrap_or_default() };
            let address = owner.address.clone();
            owners.insert(id, owner);
            Ok((id, address))
        })
        .unwrap();
        assert_eq!(owners.len(), 1);
        assert_eq!(encoded[0], JSON);
        assert!(encoded.len() < raw.len());
        let decoded =
            decode(b"opi/test/activity/0000000001/0000000000", &encoded, &mut |id| Ok(owners[&id].clone()), &mut |_| Ok(None))
                .unwrap();
        assert_eq!(decoded.as_ref(), raw);
    }

    #[test]
    fn corrupt_refs_unknown_codes_and_trailing_bytes_fail_closed() {
        let empty = || OwnerRecord { script: vec![], address: String::new() };
        for bytes in [vec![4, 0, 255], vec![4, 0, 0, 1], vec![5], vec![6, b'a'], vec![4, 0, 9, 128], vec![4, 0, 14, 255]] {
            assert!(decode(b"opi/brc20/activity/0000000001/0000000000", &bytes, &mut |_| Ok(empty()), &mut |_| Ok(None)).is_err());
        }
        let key = b"opi/brc20/event/id/0000000001/0000000000";
        assert!(decode(key, &[5], &mut |_| Ok(empty()), &mut |_| Ok(Some(vec![5]))).is_err());
    }
}
