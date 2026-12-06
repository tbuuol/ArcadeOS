//! Die Nutzlasten wie OmniLite 0.18.1 sie baut (createpayload.cpp, die Methoden aus rpcpayload.cpp): omni_createpayload_*
//! geben die Nutzlast als Hex zurueck und aendern nichts. Teilbarkeit (isPropertyDivisible) und Adressen wie im C++
//! (ParseAmount mit StrToInt64, ParseAddress); alle Zahlen big-endian.

use crate::rpc::{arg, arity, get_bool, get_i64, get_int, get_str, hex, parse_address, parse_hex, parse_property_id, Rpc, RpcErr};
use crate::state::is_test_eco;
use serde_json::{json, Value};

const TYPE_ERROR: i64 = -3;
const INVALID_PARAMETER: i64 = -8;

type Res = Result<Value, RpcErr>;

// ------------------------------------------------------------------ Bausteine (createpayload.cpp)

fn head(version: u16, tx_type: u16) -> Vec<u8> {
    let mut p = version.to_be_bytes().to_vec();
    p.extend(tx_type.to_be_bytes());
    p
}

/// Ein Text mit 0 dahinter, hoechstens 255 Bytes (substr(0,255))
fn cstr(p: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    p.extend(&b[..b.len().min(255)]);
    p.push(0);
}

pub fn simple_send(property: u32, amount: u64) -> Vec<u8> {
    let mut p = head(0, 0);
    p.extend(property.to_be_bytes());
    p.extend(amount.to_be_bytes());
    p
}

pub fn send_all(ecosystem: u8) -> Vec<u8> {
    let mut p = head(0, 4);
    p.push(ecosystem);
    p
}

pub fn send_nonfungible(property: u32, start: u64, end: u64) -> Vec<u8> {
    let mut p = head(0, 5);
    p.extend(property.to_be_bytes());
    p.extend(start.to_be_bytes());
    p.extend(end.to_be_bytes());
    p
}

pub fn set_nonfungible_data(property: u32, start: u64, end: u64, issuer: bool, data: &str) -> Vec<u8> {
    let mut p = head(0, 201);
    p.extend(property.to_be_bytes());
    p.extend(start.to_be_bytes());
    p.extend(end.to_be_bytes());
    p.push(issuer as u8);
    cstr(&mut p, data);
    p
}

pub fn dex_sell(property: u32, amount: u64, desired: u64, time_limit: u8, min_fee: u64, subaction: u8) -> Vec<u8> {
    let mut p = head(1, 20);
    p.extend(property.to_be_bytes());
    p.extend(amount.to_be_bytes());
    p.extend(desired.to_be_bytes());
    p.push(time_limit);
    p.extend(min_fee.to_be_bytes());
    p.push(subaction);
    p
}

pub fn dex_accept(property: u32, amount: u64) -> Vec<u8> {
    let mut p = head(0, 22);
    p.extend(property.to_be_bytes());
    p.extend(amount.to_be_bytes());
    p
}

/// v0, wenn die Ausschuettung an die Eigentuemer derselben Property geht, sonst v1 mit der Property dahinter
pub fn send_to_owners(property: u32, amount: u64, distribution: u32) -> Vec<u8> {
    let v0 = property == distribution;
    let mut p = head(if v0 { 0 } else { 1 }, 3);
    p.extend(property.to_be_bytes());
    p.extend(amount.to_be_bytes());
    if !v0 {
        p.extend(distribution.to_be_bytes());
    }
    p
}

/// Die gemeinsamen Felder von 50, 51, 54
pub struct SpText<'a> {
    pub category: &'a str,
    pub subcategory: &'a str,
    pub name: &'a str,
    pub url: &'a str,
    pub data: &'a str,
}

fn sp_head(tx_type: u16, ecosystem: u8, prop_type: u16, previous: u32, t: &SpText) -> Vec<u8> {
    let mut p = head(0, tx_type);
    p.push(ecosystem);
    p.extend(prop_type.to_be_bytes());
    p.extend(previous.to_be_bytes());
    for s in [t.category, t.subcategory, t.name, t.url, t.data] {
        cstr(&mut p, s);
    }
    p
}

pub fn issuance_fixed(ecosystem: u8, prop_type: u16, previous: u32, t: &SpText, amount: u64) -> Vec<u8> {
    let mut p = sp_head(50, ecosystem, prop_type, previous, t);
    p.extend(amount.to_be_bytes());
    p
}

#[allow(clippy::too_many_arguments)]
pub fn issuance_variable(ecosystem: u8, prop_type: u16, previous: u32, t: &SpText, desired: u32, per_unit: u64, deadline: u64, early_bonus: u8, issuer_percentage: u8) -> Vec<u8> {
    let mut p = sp_head(51, ecosystem, prop_type, previous, t);
    p.extend(desired.to_be_bytes());
    p.extend(per_unit.to_be_bytes());
    p.extend(deadline.to_be_bytes());
    p.push(early_bonus);
    p.push(issuer_percentage);
    p
}

pub fn issuance_managed(ecosystem: u8, prop_type: u16, previous: u32, t: &SpText) -> Vec<u8> {
    sp_head(54, ecosystem, prop_type, previous, t)
}

fn prop_only(tx_type: u16, property: u32) -> Vec<u8> {
    let mut p = head(0, tx_type);
    p.extend(property.to_be_bytes());
    p
}

pub fn close_crowdsale(property: u32) -> Vec<u8> {
    prop_only(53, property)
}

pub fn grant(property: u32, amount: u64, info: &str) -> Vec<u8> {
    let mut p = head(0, 55);
    p.extend(property.to_be_bytes());
    p.extend(amount.to_be_bytes());
    cstr(&mut p, info);
    p
}

pub fn revoke(property: u32, amount: u64, memo: &str) -> Vec<u8> {
    let mut p = head(0, 56);
    p.extend(property.to_be_bytes());
    p.extend(amount.to_be_bytes());
    cstr(&mut p, memo);
    p
}

pub fn change_issuer(property: u32) -> Vec<u8> {
    prop_only(70, property)
}

pub fn enable_freezing(property: u32) -> Vec<u8> {
    prop_only(71, property)
}

pub fn disable_freezing(property: u32) -> Vec<u8> {
    prop_only(72, property)
}

/// AddressToBytes: Base58 dekodiert, die Pruefsumme ab (21 Bytes); bei einer anderen Laenge (bech32 laesst sich nicht
/// Base58-dekodieren) so, wie es herauskam
fn address_bytes(address: &str) -> Vec<u8> {
    let mut b = chaind_core::addr::base58_decode(address).unwrap_or_default();
    if b.len() == 25 {
        b.truncate(21);
    }
    b
}

fn freeze_like(tx_type: u16, property: u32, amount: u64, address: &str) -> Vec<u8> {
    let mut p = head(0, tx_type);
    p.extend(property.to_be_bytes());
    p.extend(amount.to_be_bytes());
    p.extend(address_bytes(address));
    p
}

pub fn freeze(property: u32, amount: u64, address: &str) -> Vec<u8> {
    freeze_like(185, property, amount, address)
}

pub fn unfreeze(property: u32, amount: u64, address: &str) -> Vec<u8> {
    freeze_like(186, property, amount, address)
}

pub fn any_data(data: &[u8]) -> Vec<u8> {
    let mut p = head(0, 200);
    p.extend(data);
    p
}

// ------------------------------------------------------------------ Eingaben (rpcvalues.cpp, parse_string.cpp)

/// StrToInt64: kein "-"; teilbar mit genau 8 Nachkommastellen (aufgefuellt bzw. abgeschnitten, ein zweiter Punkt ist 0),
/// unteilbar nur der Teil vor dem Punkt; was boost::lexical_cast nicht liest, ist 0
pub fn str_to_int64(s: &str, divisible: bool) -> i64 {
    if s.contains('-') {
        return 0;
    }
    let digits = if divisible {
        match s.find('.') {
            None => format!("{s}00000000"),
            Some(pos) => {
                if s[pos + 1..].contains('.') {
                    return 0;
                }
                let mut a = s.to_string();
                if a.len() - pos < 9 {
                    let right = a.len() - pos - 1;
                    a.extend(std::iter::repeat_n('0', 8 - right));
                } else {
                    a.truncate(pos + 9);
                }
                a.replace('.', "")
            }
        }
    } else {
        s.split('.').next().unwrap_or("").to_string()
    };
    lexical_i64(&digits)
}

/// boost::lexical_cast<int64_t>: ein Vorzeichen "+" darf vorne stehen, sonst nur Ziffern, im Bereich
fn lexical_i64(s: &str) -> i64 {
    let body = s.strip_prefix('+').unwrap_or(s);
    if body.is_empty() || !body.bytes().all(|c| c.is_ascii_digit()) {
        return 0;
    }
    body.parse::<i64>().unwrap_or(0)
}

/// ParseAmount
fn parse_amount(v: &Value, divisible: bool) -> Result<i64, RpcErr> {
    let n = str_to_int64(get_str(v)?, divisible);
    if n < 1 {
        return Err((TYPE_ERROR, "Invalid amount".into()));
    }
    Ok(n)
}

fn parse_ecosystem(v: &Value) -> Result<u8, RpcErr> {
    let e = get_i64(v)?;
    if !(1..=2).contains(&e) {
        return Err((INVALID_PARAMETER, "Invalid ecosystem (1 = main, 2 = test only)".into()));
    }
    Ok(e as u8)
}

fn parse_property_type(v: &Value) -> Result<u16, RpcErr> {
    let t = get_i64(v)?;
    if !(1..=2).contains(&t) {
        return Err((INVALID_PARAMETER, "Invalid property type (1 = indivisible, 2 = divisible only)".into()));
    }
    Ok(t as u16)
}

fn parse_managed_property_type(v: &Value) -> Result<u16, RpcErr> {
    let t = get_i64(v)?;
    if t != 1 && t != 2 && t != 5 {
        return Err((INVALID_PARAMETER, "Invalid property type (1 = indivisible, 2 = divisible, 5 = non-fungible only)".into()));
    }
    Ok(t as u16)
}

fn parse_previous_property_id(v: &Value) -> Result<u32, RpcErr> {
    if get_i64(v)? != 0 {
        return Err((TYPE_ERROR, "Property appends/replaces are not yet supported".into()));
    }
    Ok(0)
}

fn parse_text(v: &Value) -> Result<String, RpcErr> {
    let s = get_str(v)?;
    if s.len() > 255 {
        return Err((INVALID_PARAMETER, "Text must not be longer than 255 characters".into()));
    }
    Ok(s.to_string())
}

fn parse_deadline(v: &Value) -> Result<i64, RpcErr> {
    let d = get_i64(v)?;
    if d < 0 {
        return Err((TYPE_ERROR, "Deadline must be positive".into()));
    }
    Ok(d)
}

fn parse_percent(v: &Value, what: &str) -> Result<u8, RpcErr> {
    let n = get_i64(v)?;
    if !(0..=255).contains(&n) {
        return Err((TYPE_ERROR, what.into()));
    }
    Ok(n as u8)
}

fn parse_dex_window(v: &Value) -> Result<u8, RpcErr> {
    let n = get_i64(v)?;
    if !(1..=255).contains(&n) {
        return Err((TYPE_ERROR, "Payment window must be within 1-255 blocks".into()));
    }
    Ok(n as u8)
}

fn parse_dex_fee(v: &Value) -> Result<i64, RpcErr> {
    let n = str_to_int64(get_str(v)?, true);
    if n < 0 {
        return Err((TYPE_ERROR, "Mininmum accept fee must be positive".into()));
    }
    Ok(n)
}

fn parse_dex_action(v: &Value) -> Result<u8, RpcErr> {
    let n = get_i64(v)?;
    if n <= 0 || n > 3 {
        return Err((TYPE_ERROR, "Invalid action (1 = new, 2 = update, 3 = cancel only)".into()));
    }
    Ok(n as u8)
}

fn require_name(name: &str) -> Result<(), RpcErr> {
    if name.is_empty() {
        return Err((TYPE_ERROR, "Property name must not be empty".into()));
    }
    Ok(())
}

/// RequireSaneNonFungibleRange
fn require_sane_range(start: i64, end: i64) -> Result<(), RpcErr> {
    if start <= 0 {
        return Err((INVALID_PARAMETER, "Unique range start value must not be zero or negative".into()));
    }
    if end <= 0 {
        return Err((INVALID_PARAMETER, "Unique range end value must not be zero or negative".into()));
    }
    if start > end {
        return Err((INVALID_PARAMETER, "Unique range start value must be higher than non-fungible range end value".into()));
    }
    Ok(())
}

fn out(p: Vec<u8>) -> Res {
    Ok(json!(hex(&p)))
}

/// Eine omni_createpayload_*-Methode; None, wenn es keine ist
pub(crate) fn call(c: &Rpc, method: &str, p: &[Value]) -> Option<Res> {
    let Some(name) = method.strip_prefix("omni_createpayload_") else { return None };
    Some(create(c, name, method, p))
}

fn create(c: &Rpc, name: &str, method: &str, p: &[Value]) -> Res {
    let divisible = |id: u32| c.view(|v| v.divisible(id));
    match name {
        "simplesend" => {
            arity(method, p, 2, 2, "propertyid \"amount\"")?;
            let prop = parse_property_id(arg(p, 0))?;
            let amount = parse_amount(arg(p, 1), divisible(prop)?)?;
            out(simple_send(prop, amount as u64))
        }
        "sendall" => {
            arity(method, p, 1, 1, "ecosystem")?;
            out(send_all(parse_ecosystem(arg(p, 0))?))
        }
        "sendnonfungible" => {
            arity(method, p, 3, 3, "propertyid tokenstart tokenend")?;
            let prop = parse_property_id(arg(p, 0))?;
            let (s, e) = (get_i64(arg(p, 1))?, get_i64(arg(p, 2))?);
            require_sane_range(s, e)?;
            out(send_nonfungible(prop, s as u64, e as u64))
        }
        "setnonfungibledata" => {
            arity(method, p, 5, 5, "propertyid tokenstart tokenend issuer \"data\"")?;
            let prop = parse_property_id(arg(p, 0))?;
            let (s, e) = (get_i64(arg(p, 1))?, get_i64(arg(p, 2))?);
            let issuer = if arg(p, 3).is_number() { get_int(arg(p, 3))? != 0 } else { get_bool(arg(p, 3))? };
            let data = parse_text(arg(p, 4))?;
            require_sane_range(s, e)?;
            out(set_nonfungible_data(prop, s as u64, e as u64, issuer, &data))
        }
        "dexsell" => {
            arity(method, p, 6, 6, "propertyidforsale \"amountforsale\" \"amountdesired\" paymentwindow \"minacceptfee\" action")?;
            let prop = parse_property_id(arg(p, 0))?;
            let action = parse_dex_action(arg(p, 5))?;
            let (mut amount, mut desired, mut window, mut fee) = (0i64, 0i64, 0u8, 0i64);
            // nur neu (1) und aendern (2) lesen die Werte; Abbruch (3) darf Nullen haben
            if action <= 2 {
                amount = parse_amount(arg(p, 1), divisible(prop)?)?;
                desired = parse_amount(arg(p, 2), true)?;
                window = parse_dex_window(arg(p, 3))?;
                fee = parse_dex_fee(arg(p, 4))?;
            }
            out(dex_sell(prop, amount as u64, desired as u64, window, fee as u64, action))
        }
        "dexaccept" => {
            arity(method, p, 2, 2, "propertyid \"amount\"")?;
            let prop = parse_property_id(arg(p, 0))?;
            let amount = parse_amount(arg(p, 1), divisible(prop)?)?;
            out(dex_accept(prop, amount as u64))
        }
        "sto" => {
            arity(method, p, 2, 3, "propertyid \"amount\" ( distributionproperty )")?;
            let prop = parse_property_id(arg(p, 0))?;
            let amount = parse_amount(arg(p, 1), divisible(prop)?)?;
            let dist = if p.len() > 2 { parse_property_id(arg(p, 2))? } else { prop };
            out(send_to_owners(prop, amount as u64, dist))
        }
        "issuancefixed" => {
            arity(method, p, 9, 9, "ecosystem type previousid \"category\" \"subcategory\" \"name\" \"url\" \"data\" \"amount\"")?;
            let eco = parse_ecosystem(arg(p, 0))?;
            let ty = parse_property_type(arg(p, 1))?;
            let prev = parse_previous_property_id(arg(p, 2))?;
            let t: Vec<String> = (3..8).map(|i| parse_text(arg(p, i))).collect::<Result<_, _>>()?;
            let amount = parse_amount(arg(p, 8), ty == 2)?;
            require_name(&t[2])?;
            out(issuance_fixed(eco, ty, prev, &sp_text(&t), amount as u64))
        }
        "issuancecrowdsale" => {
            arity(method, p, 13, 13, "ecosystem type previousid \"category\" \"subcategory\" \"name\" \"url\" \"data\" propertyiddesired \"tokensperunit\" deadline earlybonus issuerpercentage")?;
            let eco = parse_ecosystem(arg(p, 0))?;
            let ty = parse_property_type(arg(p, 1))?;
            let prev = parse_previous_property_id(arg(p, 2))?;
            let t: Vec<String> = (3..8).map(|i| parse_text(arg(p, i))).collect::<Result<_, _>>()?;
            let desired = parse_property_id(arg(p, 8))?;
            let per_unit = parse_amount(arg(p, 9), ty == 2)?;
            let deadline = parse_deadline(arg(p, 10))?;
            let early = parse_percent(arg(p, 11), "Early bird bonus must be in the range of 0-255 percent per week")?;
            let issuer = parse_percent(arg(p, 12), "Bonus for issuer must be in the range of 0-255 percent")?;
            require_name(&t[2])?;
            // RequireSameEcosystem(ecosystem, desired): das Oekosystem als Property gelesen (1 main, 2 test)
            if is_test_eco(eco as u32) != is_test_eco(desired) {
                return Err((INVALID_PARAMETER, "Properties must be in the same ecosystem".into()));
            }
            out(issuance_variable(eco, ty, prev, &sp_text(&t), desired, per_unit as u64, deadline as u64, early, issuer))
        }
        "issuancemanaged" => {
            arity(method, p, 8, 8, "ecosystem type previousid \"category\" \"subcategory\" \"name\" \"url\" \"data\"")?;
            let eco = parse_ecosystem(arg(p, 0))?;
            let ty = parse_managed_property_type(arg(p, 1))?;
            let prev = parse_previous_property_id(arg(p, 2))?;
            let t: Vec<String> = (3..8).map(|i| parse_text(arg(p, i))).collect::<Result<_, _>>()?;
            require_name(&t[2])?;
            out(issuance_managed(eco, ty, prev, &sp_text(&t)))
        }
        "closecrowdsale" => {
            arity(method, p, 1, 1, "propertyid")?;
            out(close_crowdsale(parse_property_id(arg(p, 0))?))
        }
        "grant" => {
            arity(method, p, 3, 3, "propertyid \"amount\" \"memo\"")?;
            let prop = parse_property_id(arg(p, 0))?;
            let amount = parse_amount(arg(p, 1), divisible(prop)?)?;
            let info = parse_text(arg(p, 2))?;
            out(grant(prop, amount as u64, &info))
        }
        "revoke" => {
            arity(method, p, 2, 3, "propertyid \"amount\" ( \"memo\" )")?;
            let prop = parse_property_id(arg(p, 0))?;
            let amount = parse_amount(arg(p, 1), divisible(prop)?)?;
            let memo = if p.len() > 2 { parse_text(arg(p, 2))? } else { String::new() };
            out(revoke(prop, amount as u64, &memo))
        }
        "changeissuer" => {
            arity(method, p, 1, 1, "propertyid")?;
            out(change_issuer(parse_property_id(arg(p, 0))?))
        }
        "enablefreezing" => {
            arity(method, p, 1, 1, "propertyid")?;
            out(enable_freezing(parse_property_id(arg(p, 0))?))
        }
        "disablefreezing" => {
            arity(method, p, 1, 1, "propertyid")?;
            out(disable_freezing(parse_property_id(arg(p, 0))?))
        }
        "freeze" | "unfreeze" => {
            arity(method, p, 3, 3, "\"toaddress\" propertyid \"amount\"")?;
            let addr = parse_address(c.net, c.chain.params(), arg(p, 0))?;
            let prop = parse_property_id(arg(p, 1))?;
            let amount = parse_amount(arg(p, 2), divisible(prop)?)?;
            out(if name == "freeze" { freeze(prop, amount as u64, &addr) } else { unfreeze(prop, amount as u64, &addr) })
        }
        "anydata" => {
            arity(method, p, 1, 1, "\"data\"")?;
            out(any_data(&parse_hex(arg(p, 0), "data")?))
        }
        _ => Err((-32601, "Method not found".into())),
    }
}

fn sp_text(t: &[String]) -> SpText<'_> {
    SpText { category: &t[0], subcategory: &t[1], name: &t[2], url: &t[3], data: &t[4] }
}

#[cfg(test)]
mod tests {
    use super::*;

    const Q: SpText = SpText { category: "Companies", subcategory: "Bitcoin Mining", name: "Quantum Miner", url: "builder.bitwatch.co", data: "" };
    const QHEX: &str = "01000100000000436f6d70616e69657300426974636f696e204d696e696e67005175616e74756d204d696e6572006275696c6465722e62697477617463682e636f00";

    fn h(p: Vec<u8>) -> String {
        hex(&p)
    }

    /// Die Vektoren aus OmniLite test/omnicore/create_payload_tests.cpp
    #[test]
    fn the_vectors_of_create_payload_tests_cpp() {
        assert_eq!(h(simple_send(1, 100000000)), "00000000000000010000000005f5e100");
        assert_eq!(h(send_to_owners(1, 100000000, 1)), "00000003000000010000000005f5e100");
        assert_eq!(h(send_to_owners(1, 100000000, 3)), "00010003000000010000000005f5e10000000003");
        assert_eq!(h(send_all(2)), "0000000402");
        assert_eq!(h(dex_sell(1, 100000000, 20000000, 10, 10000, 1)), "00010014000000010000000005f5e1000000000001312d000a000000000000271001");
        assert_eq!(h(dex_accept(1, 130000000)), "00000016000000010000000007bfa480");
        assert_eq!(h(issuance_fixed(1, 1, 0, &Q, 1000000)), format!("00000032{QHEX}0000000000000f4240"));
        assert_eq!(h(issuance_variable(1, 1, 0, &Q, 1, 100, 7731414000, 10, 12)), format!("00000033{QHEX}0000000001000000000000006400000001ccd403f00a0c"));
        assert_eq!(h(issuance_managed(1, 1, 0, &Q)), format!("00000036{QHEX}00"));
        assert_eq!(h(close_crowdsale(9)), "0000003500000009");
        assert_eq!(h(grant(8, 1000, "First Milestone Reached!")), "000000370000000800000000000003e84669727374204d696c6573746f6e6520526561636865642100");
        assert_eq!(h(revoke(8, 1000, "Redemption of tokens for Bob, Thanks Bob!")), "000000380000000800000000000003e8526564656d7074696f6e206f6620746f6b656e7320666f7220426f622c205468616e6b7320426f622100");
        assert_eq!(h(change_issuer(13)), "000000460000000d");
        assert_eq!(h(enable_freezing(4)), "0000004700000004");
        assert_eq!(h(disable_freezing(4)), "0000004800000004");
        assert_eq!(h(freeze(4, 1000, "LTceXoduS2cetpWJSe47M25i5oKjEccN1h")), "000000b90000000400000000000003e8305c0bc5abc545e8c7387934507bcd20ea0fcb2ff2");
        assert_eq!(h(unfreeze(4, 1000, "LTceXoduS2cetpWJSe47M25i5oKjEccN1h")), "000000ba0000000400000000000003e8305c0bc5abc545e8c7387934507bcd20ea0fcb2ff2");
        assert_eq!(h(any_data(&[0x64, 0x65, 0x78, 0x78, 0x20, 0x32, 0x30, 0x32, 0x30])), "000000c8646578782032303230");
    }

    /// Die Laengen mit leeren und mit 700 Zeichen langen Texten (abgeschnitten auf 255)
    #[test]
    fn the_sizes_with_empty_and_full_texts() {
        let e = SpText { category: "", subcategory: "", name: "", url: "", data: "" };
        let x = "x".repeat(700);
        let f = SpText { category: &x, subcategory: &x, name: &x, url: &x, data: &x };
        assert_eq!((issuance_fixed(1, 1, 0, &e, 1).len(), issuance_fixed(1, 1, 0, &f, 1).len()), (24, 1299));
        assert_eq!((issuance_variable(1, 1, 0, &e, 1, 1, 1, 1, 1).len(), issuance_variable(1, 1, 0, &f, 1, 1, 1, 1, 1).len()), (38, 1313));
        assert_eq!((issuance_managed(1, 1, 0, &e).len(), issuance_managed(1, 1, 0, &f).len()), (16, 1291));
        assert_eq!((grant(8, 1000, "").len(), grant(8, 1000, &x).len()), (17, 272));
        assert_eq!((revoke(8, 1000, "").len(), revoke(8, 1000, &x).len()), (17, 272));
    }

    /// Die NFT-Nutzlasten (CreatePayload_SendNonFungible, CreatePayload_SetNonFungibleData)
    #[test]
    fn the_nonfungible_payloads() {
        assert_eq!(h(send_nonfungible(2147483651, 1, 10)), concat!("00000005", "80000003", "0000000000000001", "000000000000000a"));
        assert_eq!(h(set_nonfungible_data(2147483651, 1, 1, true, "ab")), concat!("000000c9", "80000003", "0000000000000001", "0000000000000001", "01", "616200"));
    }

    /// StrToInt64 aus OmniLite (parse_string.cpp)
    #[test]
    fn str_to_int64_like_the_cpp() {
        assert_eq!(str_to_int64("1", true), 100000000);
        assert_eq!(str_to_int64("1.5", true), 150000000);
        assert_eq!(str_to_int64("0.00000001", true), 1);
        assert_eq!(str_to_int64("0.000000019", true), 1);
        assert_eq!(str_to_int64("1.2.3", true), 0);
        assert_eq!(str_to_int64("-1", true), 0);
        assert_eq!(str_to_int64("abc", true), 0);
        assert_eq!(str_to_int64("+5", false), 5);
        assert_eq!(str_to_int64("7.9", false), 7);
        assert_eq!(str_to_int64("92233720368.54775807", true), i64::MAX);
        assert_eq!(str_to_int64("92233720368.54775808", true), 0);
    }
}
