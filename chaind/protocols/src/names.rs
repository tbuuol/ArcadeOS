//! .ltc names and SNS namespaces (spec 4): first registration wins, ownership follows the inscription. On Bitcoin
//! SNS as OPI reads it (brc20-spec S1-S14, `opi_sns::parse`): every suffix, namespaces as one token, Unicode 17.

use crate::addr::{hex, unhex, wallet};
use crate::engine::{text_or_json, Created, Ctx, Moved};
use crate::json::{json5, J5};
use crate::store::{be32, k, ktext, Insc, Plugin, R};
use crate::unicode::lower;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

const P: Plugin = Plugin::Names;
pub const SUFFIX: &str = ".ltc";
pub const MAX_WORD: usize = 2048;

/// A registration (names and maps): the key text, the claimed height (maps), the inscription's sequence number;
/// its current place is the tracked record (`K`)
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Registration {
  pub name: String,
  pub claimed_height: Option<u32>,
  pub seq: u32,
  pub id: String,
  pub number: i32,
  pub height: u32,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Namespace {
  pub namespace: String,
  pub id: String,
  pub number: i32,
}

pub fn key_name(name: &str) -> Vec<u8> {
  k(&[b"nR", &ktext(name)])
}
pub fn key_asset(seq: u32) -> Vec<u8> {
  k(&[b"nI", &be32(seq)])
}
pub fn key_namespace(ns: &str) -> Vec<u8> {
  k(&[b"nS", &ktext(ns)])
}

/// Name splitting characters: White_Space and U+001C..U+001F (spec 4.2, 9.4)
pub fn splits(c: char) -> bool {
  matches!(c as u32, 0x09..=0x0d | 0x20 | 0x85 | 0xa0 | 0x1680 | 0x2000..=0x200a | 0x2028 | 0x2029 | 0x202f | 0x205f | 0x3000 | 0x1c..=0x1f)
}

/// The first non-empty piece of the lowercased text, at most 2048 bytes and without NUL
pub fn first_word(text: &str) -> Option<String> {
  let low = lower(text);
  let w = low.split(splits).find(|p| !p.is_empty())?;
  (w.len() <= MAX_WORD && !w.contains('\0')).then(|| w.to_string())
}

/// A name "<label>.ltc": exactly one '.', ending in ".ltc"
pub fn valid_name(w: &str) -> bool {
  w.matches('.').count() == 1 && w.ends_with(SUFFIX)
}

/// The name a body claims (spec 4.2)
pub fn name_of(body: &str) -> Option<String> {
  let candidate = match json5(body) {
    Some(o @ J5::Obj(_)) => {
      if o.str_of("p") != Some("sns") || o.str_of("op") != Some("reg") {
        return None;
      }
      o.str_of("name")?.to_string()
    }
    Some(J5::Str(s)) => {
      if !(s.contains('p') && s.contains("op") && s.contains("name")) {
        return None;
      }
      body.to_string()
    }
    Some(J5::Arr(a)) => {
      let has = |x: &str| a.iter().any(|e| *e == J5::Str(x.to_string()));
      if !(has("p") && has("op") && has("name")) {
        return None;
      }
      body.to_string()
    }
    Some(J5::Number | J5::Bool | J5::Null) | None => body.to_string(),
  };
  first_word(&candidate).filter(|w| valid_name(w))
}

/// The namespace a body registers (spec 4.4)
pub fn namespace_of(body: &str) -> Option<String> {
  let o = json5(body)?;
  if !matches!(o, J5::Obj(_)) || o.str_of("p") != Some("sns") || o.str_of("op") != Some("ns") {
    return None;
  }
  first_word(o.str_of("ns")?).filter(|w| !w.contains('.'))
}

/// The domain of a name: the text after the first '.'
pub fn domain(name: &str) -> &str {
  name.split_once('.').map(|(_, d)| d).unwrap_or("")
}

/// The registration record (spec 6.1): name, claimed height, current inscription record
pub fn record(reg: &Registration, insc: &Insc) -> Value {
  json!({"name": reg.name, "claimed_height": reg.claimed_height, "inscription": insc.json()})
}

/// Participants of a names/maps activity entry
pub fn parts(list: &[(&Option<String>, &str)]) -> (Vec<Value>, Vec<Vec<u8>>) {
  let mut v: Vec<(String, Vec<&str>)> = Vec::new();
  for (script, role) in list {
    let Some(s) = script else { continue };
    match v.iter_mut().find(|(x, _)| x == s) {
      Some((_, roles)) => roles.push(role),
      None => v.push((s.clone(), vec![role])),
    }
  }
  v.sort_by(|a, b| a.0.cmp(&b.0));
  let scripts = v.iter().filter_map(|(s, _)| unhex(s)).collect();
  let parts = v
    .into_iter()
    .map(|(s, roles)| {
      let address = unhex(&s).map(|b| wallet(&b)).unwrap_or_default();
      json!({"pkscript": s, "address": address, "roles": roles, "available_delta": "0", "reserved_delta": "0"})
    })
    .collect();
  (parts, scripts)
}

/// An activity entry of names or maps
pub fn activity(ctx: &mut Ctx, p: Plugin, txid: &str, id: &str, action: &str, list: &[(&Option<String>, &str)], data: Value) -> R<()> {
  let (parts, scripts) = parts(list);
  let entry = json!({"protocol": p.id(), "transaction": txid, "inscription_id": id, "action": action,
    "ticker": null, "amount": null, "decimals": null, "fee_refund": false, "participants": parts, "data": data});
  ctx.activity(p, entry, &scripts, None)
}

pub fn created(ctx: &mut Ctx, ev: &Created) -> R<()> {
  if ev.cursed() || ev.unbound || !text_or_json(ev.content_type.as_deref()) {
    return Ok(());
  }
  let Some(body) = ev.body.as_deref().and_then(|b| std::str::from_utf8(b).ok()) else { return Ok(()) };
  let (name, ns) = match crate::chain() {
    crate::Chain::Litecoin => match name_of(body) {
      Some(n) => (Some(n), None),
      None => (None, namespace_of(body)),
    },
    crate::Chain::Bitcoin => match crate::opi_sns::parse(body.as_bytes()) {
      Some(crate::opi_sns::SnsOp::Name { name, .. }) => (Some(name), None),
      Some(crate::opi_sns::SnsOp::Namespace(ns)) => (None, Some(ns)),
      None => (None, None),
    },
  };
  if let Some(name) = name {
    let key = key_name(&name);
    if ctx.db.has(ctx.w, &key)? {
      return Ok(());
    }
    let reg = Registration { name: name.clone(), claimed_height: None, seq: ev.insc.seq, id: ev.insc.id.clone(), number: ev.insc.number, height: ev.insc.height };
    ctx.db.put_json(ctx.w, &key, &reg)?;
    ctx.db.put(ctx.w, &key_asset(ev.insc.seq), name.as_bytes())?;
    ctx.track(&ev.insc)?;
    let row = format!("register;{};{name};{}", ev.insc.id, domain(&name));
    let event = json!({"inscription_id": ev.insc.id, "inscription_number": ev.insc.number, "name": name, "claimed_height": null});
    ctx.emit(P, row, &event, ev.insc.seq)?;
    return activity(ctx, P, &ev.txid, &ev.insc.id, "register", &[(&ev.insc.owner, "receiver")], record(&reg, &ev.insc));
  }
  if let Some(ns) = ns {
    let key = key_namespace(&ns);
    if ctx.db.has(ctx.w, &key)? {
      return Ok(());
    }
    ctx.db.put_json(ctx.w, &key, &Namespace { namespace: ns.clone(), id: ev.insc.id.clone(), number: ev.insc.number })?;
    let row = format!("ns_register;{};{ns}", ev.insc.id);
    let event = json!({"namespace": ns, "inscription_id": ev.insc.id, "inscription_number": ev.insc.number});
    ctx.emit(P, row, &event, ev.insc.seq)?;
    let actor = ev.owner_or_destination().map(|s| hex(&s));
    return activity(ctx, P, &ev.txid, &ev.insc.id, "namespace-register", &[(&actor, "actor")], event);
  }
  Ok(())
}

/// A later event of a registered name inscription: the owner follows (no row; an activity "move")
pub fn moved(ctx: &mut Ctx, ev: &Moved) -> R<()> {
  let Some(name) = ctx.db.get(ctx.w, &key_asset(ev.before.seq))? else { return Ok(()) };
  let name = String::from_utf8(name).map_err(|_| "names: name unreadable")?;
  let reg: Registration = ctx.db.get_json(ctx.w, &key_name(&name))?.ok_or("names: registration missing")?;
  let list = [(&ev.before.owner, "sender"), (&ev.after.owner, "receiver")];
  activity(ctx, P, &ev.txid, &ev.before.id, "move", &list, record(&reg, &ev.after))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn n2_to_n7_n11_name_rules() {
    assert_eq!(name_of("Alice.LTC").as_deref(), Some("alice.ltc"));
    assert_eq!(name_of("{p:'sns',op:'reg',name:'alice.ltc',}").as_deref(), Some("alice.ltc"));
    assert_eq!(name_of("{p:'sns',op:'reg',name:'alice.ltc',name:'other.ltc'}").as_deref(), Some("other.ltc"));
    assert_eq!(name_of(".ltc").as_deref(), Some(".ltc"));
    assert_eq!(name_of("a.b.ltc"), None);
    assert_eq!(name_of("alice.btc"), None);
    assert_eq!(name_of("alice.ltc trailing words").as_deref(), Some("alice.ltc"));
    assert_eq!(name_of("\talice.ltc\tignored").as_deref(), Some("alice.ltc"));
    assert_eq!(name_of("a\u{1c}b.ltc"), None);
    // N4
    assert_eq!(name_of("\"alice.ltc\""), None);
    assert_eq!(name_of("[\"p\",\"op\",\"name\",\"alice.ltc\"]"), None);
    assert_eq!(name_of("{}"), None);
    assert_eq!(name_of("{p:'SNS',op:'reg',name:'x.ltc'}"), None);
    assert_eq!(name_of("{p:'sns',op:'reg',name:42}"), None);
    assert_eq!(name_of("/* c */ {p:'sns',op:'reg',name:'x.ltc'}").as_deref(), Some("x.ltc"));
    assert_eq!(name_of("{p:'sns',op:'reg',name:'x.ltc',extra:NaN}").as_deref(), Some("x.ltc"));
    // N5
    assert_eq!(name_of("ΑΒΣ.ltc").as_deref(), Some("αβσ.ltc"));
    assert_eq!(name_of("İ.ltc").as_deref(), Some("i\u{307}.ltc"));
    assert_eq!(name_of("名.ltc").as_deref(), Some("名.ltc"));
    // N6: the BOM is not whitespace
    assert_eq!(name_of("\u{feff}alice.ltc").as_deref(), Some("\u{feff}alice.ltc"));
    assert_eq!(name_of("\u{feff}alice.ltcx"), None);
    // N7
    assert_eq!(namespace_of("{p:'sns',op:'ns',ns:'DEMO trailing'}").as_deref(), Some("demo"));
    assert_eq!(namespace_of("{p:'sns',op:'ns',ns:'x.y'}"), None);
    assert_eq!(namespace_of("{p:'sns',op:'ns',ns:'a\\u0000b'}"), None);
    assert_eq!(namespace_of("{\"p\":\"sns\",\"op\":\"ns\",\"ns\":\"LTC\"}").as_deref(), Some("ltc"));
    // N11
    let ok = format!("{}.ltc", "a".repeat(2044));
    assert_eq!(name_of(&ok).as_deref(), Some(ok.as_str()));
    let long = format!("{}.ltc", "a".repeat(2045));
    assert_eq!(name_of(&long), None);
  }
}
