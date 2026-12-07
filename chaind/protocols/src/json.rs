//! The two JSON dialects (spec 3.2 strict JSON for LTC-20 and the transfer-id test; JSON5 for names) and the
//! canonical value encoding of the logical state hashes (spec 7.3).

use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use serde_json::Value;
use std::fmt;

/// Strict JSON (RFC 8259, no BOM, nesting <= 128, unpaired surrogates rejected, duplicate keys: the last wins) whose
/// every number converts to a finite double
pub fn strict(body: &[u8]) -> Option<Value> {
  let v: Value = serde_json::from_slice(body).ok()?;
  finite(&v).then_some(v)
}

fn finite(v: &Value) -> bool {
  match v {
    Value::Number(n) => n.to_string().parse::<f64>().is_ok_and(|f| f.is_finite()),
    Value::Array(a) => a.iter().all(finite),
    Value::Object(o) => o.values().all(finite),
    _ => true,
  }
}

/// A JSON5 value, as far as the name rules look at it
#[derive(Debug, Clone, PartialEq)]
pub enum J5 {
  Null,
  Bool,
  Number,
  Str(String),
  Arr(Vec<J5>),
  /// in document order; lookups take the last occurrence of a key
  Obj(Vec<(String, J5)>),
}

impl J5 {
  pub fn get(&self, key: &str) -> Option<&J5> {
    match self {
      J5::Obj(fields) => fields.iter().rev().find(|(k, _)| k == key).map(|(_, v)| v),
      _ => None,
    }
  }

  pub fn str_of(&self, key: &str) -> Option<&str> {
    match self.get(key)? {
      J5::Str(s) => Some(s),
      _ => None,
    }
  }
}

impl<'de> Deserialize<'de> for J5 {
  fn deserialize<D: Deserializer<'de>>(d: D) -> Result<J5, D::Error> {
    struct V;
    impl<'de> Visitor<'de> for V {
      type Value = J5;
      fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON5 value")
      }
      fn visit_unit<E: de::Error>(self) -> Result<J5, E> {
        Ok(J5::Null)
      }
      fn visit_none<E: de::Error>(self) -> Result<J5, E> {
        Ok(J5::Null)
      }
      fn visit_some<D2: Deserializer<'de>>(self, d: D2) -> Result<J5, D2::Error> {
        J5::deserialize(d)
      }
      fn visit_bool<E: de::Error>(self, _: bool) -> Result<J5, E> {
        Ok(J5::Bool)
      }
      fn visit_i64<E: de::Error>(self, _: i64) -> Result<J5, E> {
        Ok(J5::Number)
      }
      fn visit_u64<E: de::Error>(self, _: u64) -> Result<J5, E> {
        Ok(J5::Number)
      }
      fn visit_f64<E: de::Error>(self, _: f64) -> Result<J5, E> {
        Ok(J5::Number)
      }
      fn visit_str<E: de::Error>(self, s: &str) -> Result<J5, E> {
        Ok(J5::Str(s.to_string()))
      }
      fn visit_string<E: de::Error>(self, s: String) -> Result<J5, E> {
        Ok(J5::Str(s))
      }
      fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<J5, A::Error> {
        let mut v = Vec::new();
        while let Some(x) = a.next_element()? {
          v.push(x);
        }
        Ok(J5::Arr(v))
      }
      fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<J5, A::Error> {
        let mut v = Vec::new();
        while let Some((k, x)) = a.next_entry::<String, J5>()? {
          v.push((k, x));
        }
        Ok(J5::Obj(v))
      }
    }
    d.deserialize_any(V)
  }
}

/// The body as JSON5 (comments, unquoted keys, single quotes, trailing commas, hex, NaN/Infinity, Unicode
/// whitespace incl. BOM); None = not valid JSON5
pub fn json5(text: &str) -> Option<J5> {
  json5::from_str::<J5>(text).ok()
}

/// Canonical value encoding (spec 7.3): null 0, false 1, true 2, integer 3, string 4, array 5, object 6 (fields in the
/// order of the keys' UTF-8 bytes); lengths and counts u64 LE. Non-integer numbers are an error.
pub fn canonical(v: &Value, out: &mut Vec<u8>) -> Result<(), String> {
  let len = |out: &mut Vec<u8>, n: usize| out.extend((n as u64).to_le_bytes());
  match v {
    Value::Null => out.push(0),
    Value::Bool(false) => out.push(1),
    Value::Bool(true) => out.push(2),
    Value::Number(n) => {
      let t = n.to_string();
      let digits = t.strip_prefix('-').unwrap_or(&t);
      if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("canonical encoding: {t} is not an integer"));
      }
      out.push(3);
      len(out, t.len());
      out.extend(t.as_bytes());
    }
    Value::String(s) => {
      out.push(4);
      len(out, s.len());
      out.extend(s.as_bytes());
    }
    Value::Array(a) => {
      out.push(5);
      len(out, a.len());
      for x in a {
        canonical(x, out)?;
      }
    }
    Value::Object(o) => {
      out.push(6);
      len(out, o.len());
      let mut keys: Vec<&String> = o.keys().collect();
      keys.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
      for k in keys {
        len(out, k.len());
        out.extend(k.as_bytes());
        canonical(&o[k], out)?;
      }
    }
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn strict_rules() {
    assert!(strict(br#"{"p":"x","p":"ltc-20"}"#).unwrap()["p"] == "ltc-20");
    assert!(strict(br#"{"a":1e999}"#).is_none());
    assert!(strict(br#"{"a":[[-1e999]]}"#).is_none());
    assert!(strict(br#"{"a":1e100,"b":0.00000000000000000001}"#).is_some());
    assert!(strict(b"\xef\xbb\xbf{}").is_none());
    assert!(strict(br#"{"a":01}"#).is_none());
    assert!(strict(br#"{"a":1,}"#).is_none());
    assert!(strict(br#"{'a':1}"#).is_none());
    assert!(strict(br#"{"a":NaN}"#).is_none());
    assert!(strict(br#"{"a":+1}"#).is_none());
    assert!(strict(br#""\ud800""#).is_none());
    assert!(strict(b"{}x").is_none());
    assert!(strict(b" \t\r\n{} \n").is_some());
    assert!(strict(b"\x0c{}").is_none());
    assert!(strict(b"5").is_some());
    let deep = format!("{}{}", "[".repeat(129), "]".repeat(129));
    assert!(strict(deep.as_bytes()).is_none());
    let ok = format!("{}{}", "[".repeat(127), "]".repeat(127));
    assert!(strict(ok.as_bytes()).is_some());
  }

  #[test]
  fn json5_rules() {
    let v = json5("{p:'sns',op:'reg',name:'alice.ltc',name:'other.ltc',}").unwrap();
    assert_eq!(v.str_of("name"), Some("other.ltc"));
    assert!(json5("/* c */ {p:'sns',op:'reg',name:'x.ltc'}").is_some());
    assert!(json5("{p:'sns',op:'reg',name:'x.ltc',extra:NaN}").is_some());
    assert!(json5("\u{feff}{a:0x10}").is_some());
    assert_eq!(json5("\"alice.ltc\""), Some(J5::Str("alice.ltc".into())));
    assert!(json5("alice.ltc").is_none());
  }
}
