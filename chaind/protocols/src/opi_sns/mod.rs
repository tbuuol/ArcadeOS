//! SNS on Bitcoin as OPI indexes it (brc20-spec S1-S14): the registration an inscription's content makes. OPI's
//! rules.rs `parse` and its helpers (the written SNS spec with OPI's decisions, rules 2-9; rule 1 the content type),
//! JSON5 like Python json5 0.12.0, Unicode 17.0.0.
//!
// From OPI (github.com/bestinslot-xyz/OPI, crates/opi-sns, main 91e1123), Copyright 2023 Best in Slot LLC FZ,
// Apache License 2.0 (see protocols/NOTICE). Only the parts of rules.rs that read content; the block and hash
// helpers are chaind's own.

pub mod json5;
pub mod unicode;
#[rustfmt::skip]
mod unicode_tables;

use json5::Value;
use unicode::{first_token, is_white_space, lowercase_cps};

const TEXT_PLAIN: &[u8] = b"text/plain";
const APPLICATION_JSON: &[u8] = b"application/json";
const MAX_UTF8_LEN: usize = 2048;
const DOT: u32 = '.' as u32;
const NUL: u32 = 0;

/// A registration an inscription makes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnsOp {
    Name { name: String, domain: String },
    Namespace(String),
}

/// The registration `content` makes, if any (rules 2-9).
pub fn parse(content: &[u8]) -> Option<SnsOp> {
    let text = std::str::from_utf8(content).ok()?;
    let value = json5::parse(text);
    name(text, value.as_ref()).or_else(|| namespace(value.as_ref()))
}

/// Rule 3: the name and its namespace.
fn name(text: &str, value: Option<&Value>) -> Option<SnsOp> {
    let candidate = match value {
        Some(value) => match sns_field(value, "reg", "name")? {
            Value::Str(name) => lowercase_cps(name),
            _ => return None,
        },
        None => lowercase_cps(&text.chars().map(u32::from).collect::<Vec<_>>()),
    };
    let name = first_token(&candidate);
    if name.iter().filter(|&&cp| cp == DOT).count() != 1 {
        return None;
    }
    let dot = name.iter().position(|&cp| cp == DOT)?;
    if dot == 0 || dot == name.len() - 1 {
        return None;
    }
    let name = storable(name)?;
    let domain = name[name.find('.')? + 1..].to_string();
    Some(SnsOp::Name { name, domain })
}

/// Rule 4: the namespace.
fn namespace(value: Option<&Value>) -> Option<SnsOp> {
    let Value::Str(namespace) = sns_field(value?, "ns", "ns")? else {
        return None;
    };
    let namespace = lowercase_cps(namespace);
    if namespace.is_empty()
        || namespace.contains(&DOT)
        || namespace.iter().any(|&cp| is_white_space(cp))
    {
        return None;
    }
    storable(&namespace).map(SnsOp::Namespace)
}

/// The field `key` of an object with `p == "sns"` and `op == op`.
fn sns_field<'v>(value: &'v Value, op: &str, key: &str) -> Option<&'v Value> {
    let is_sns = value.get("p")?.is_str("sns") && value.get("op")?.is_str(op);
    is_sns.then(|| value.get(key)).flatten()
}

/// Rules 8 and 9: the text of `cps` when it has no lone surrogate, no NUL
/// and at most 2048 UTF-8 bytes.
fn storable(cps: &[u32]) -> Option<String> {
    if cps.contains(&NUL) {
        return None;
    }
    let text: String = cps
        .iter()
        .map(|&cp| char::from_u32(cp))
        .collect::<Option<_>>()?;
    (text.len() <= MAX_UTF8_LEN).then_some(text)
}

/// Rule 1's content type: exactly `text/plain` or `application/json`, or
/// either followed by `;`.
pub fn content_type_accepted(content_type: &[u8]) -> bool {
    [TEXT_PLAIN, APPLICATION_JSON].iter().any(|base| {
        content_type
            .strip_prefix(*base)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(b";"))
    })
}

#[cfg(test)]
mod tests;
