//! Die Omni-Abfragen von OmniLite 0.18.1 auf dem Stand im Index (rpc.cpp, rpctxobject.cpp, rpcvalues.cpp,
//! rpcrequirements.cpp, rpcrawtx.cpp; die Nutzlasten in createpayload.rs). Vertrag mit dem Admin: Abschnitt
//! "Schnittstelle chaind -> Admin" in /state/log/omni-ui-plan-2026-12-06.md: dieselben Namen, Parameter, Fehlercodes und
//! Antworten wie OmniLite. Wo OmniLite die Wallet nimmt, steht hier eine Adresse (omni_listtransactions: die Adresse IST
//! die Wallet; "ismine" ist sonst immer false, es gibt keine Wallet).
//!
//! Das Ketten-Modul (chaind-ltc) haelt den OmniSink und gibt die Kette dazu (OmniChain): Hoehe des Index, Blockkoepfe,
//! rohe Bloecke, Mempool, Muenzen. Der Kern bleibt ohne Omni.
//!
//! Zusatz (nicht in OmniLite): omni_dryrun rawtxhex = omni_decodetransaction + "valid", "invalidreason", "code": die
//! echte Logik (OmniSink::dry_run) auf dem Block nach dem Index mit den Omni-Transaktionen desselben Absenders aus dem
//! Mempool davor (die Sicht, die OmniLite fuer eigene unbestaetigte Transaktionen hat), in einer verworfenen
//! Schreib-Transaktion.

use crate::decode::{self, Found, Parsed};
use crate::params::OmniNet;
use crate::payload::{interpret, Body, Packet};
use crate::state::{self, OmniSink, OMNI, TOMNI, TEST_ECO_FIRST};
use crate::store::Store;
use arcade_chain::params::ChainParams;
use arcade_chain::{Block, Hash256, Tx};
use chaind_core::mempool::Coin;
use chaind_core::kv::RoTxn;
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

/// (Code, Text) wie ein JSON-RPC-Fehler
pub type RpcErr = (i64, String);
type Res = Result<Value, RpcErr>;

// RPC-Fehlercodes (Bitcoin Core rpc/protocol.h)
const MISC_ERROR: i64 = -1;
const TYPE_ERROR: i64 = -3;
const INVALID_ADDRESS_OR_KEY: i64 = -5;
const INVALID_PARAMETER: i64 = -8;
const DATABASE_ERROR: i64 = -20;
const DESERIALIZATION_ERROR: i64 = -22;
const IN_WARMUP: i64 = -28;
const INTERNAL_ERROR: i64 = -32603;

// PopulateFailure-Codes (errors.h)
const MP_TX_NOT_FOUND: i32 = -3331;
const MP_TX_UNCONFIRMED: i32 = -3332;
const MP_TX_IS_NOT_OMNI_PROTOCOL: i32 = -3336;
const MP_RPC_DECODE_INPUTS_MISSING: i32 = -3338;
/// populateRPCTransactionObject: -1 = vom Filter uebergangen (oder ohne Unterlagen)
const SKIPPED: i32 = -1;

/// Was die Omni-Abfragen von der Kette brauchen (das Ketten-Modul liefert es)
pub trait OmniChain {
    /// Darf geantwortet werden (wie getaddresscoins: erst ab Stufe Live)? Sonst der Fehler.
    fn ready(&self) -> Result<(), RpcErr>;
    /// Der Block, den der Index (und damit der Omni-Stand) haelt (GetHeight)
    fn tip(&self) -> u32;
    /// Blockhash (hex) und Blockzeit an einer Hoehe der aktiven Kette
    fn block_id(&self, height: u32) -> Option<(String, u32)>;
    /// Der Block an einer Hoehe
    fn block(&self, height: u32) -> Option<Block>;
    /// Die Transaktionen im Mempool, in der Reihenfolge, in der sie kamen
    fn mempool(&self) -> Vec<Tx>;
    /// Eine Muenze: unverbraucht im Index oder ein Ausgang einer Mempool-Transaktion
    fn coin(&self, txid: &Hash256, vout: u32) -> Option<Coin>;
    /// Die Parameter der Kette (Adressen, Transaktionsformat)
    fn params(&self) -> &'static ChainParams;
}

/// Alle Methoden (fuer shared() des Ketten-Moduls: lesend, auf dem Teil-Port)
pub const METHODS: &[&str] = &[
    "omni_getinfo",
    "omni_getbalance",
    "omni_getallbalancesforaddress",
    "omni_getallbalancesforid",
    "omni_getproperty",
    "omni_listproperties",
    "omni_gettransaction",
    "omni_listtransactions",
    "omni_listblocktransactions",
    "omni_listblockstransactions",
    "omni_listpendingtransactions",
    "omni_getcrowdsale",
    "omni_getactivecrowdsales",
    "omni_getgrants",
    "omni_getsto",
    "omni_getactivedexsells",
    "omni_getnonfungibletokens",
    "omni_getnonfungibletokenranges",
    "omni_getnonfungibletokendata",
    "omni_getactivations",
    "omni_getcurrentconsensushash",
    "omni_getbalanceshash",
    "omni_decodetransaction",
    "omni_getpayload",
    "omni_dryrun",
    "omni_createpayload_simplesend",
    "omni_createpayload_sendall",
    "omni_createpayload_sendnonfungible",
    "omni_createpayload_setnonfungibledata",
    "omni_createpayload_dexsell",
    "omni_createpayload_dexaccept",
    "omni_createpayload_sto",
    "omni_createpayload_issuancefixed",
    "omni_createpayload_issuancecrowdsale",
    "omni_createpayload_issuancemanaged",
    "omni_createpayload_closecrowdsale",
    "omni_createpayload_grant",
    "omni_createpayload_revoke",
    "omni_createpayload_changeissuer",
    "omni_createpayload_enablefreezing",
    "omni_createpayload_disablefreezing",
    "omni_createpayload_freeze",
    "omni_createpayload_unfreeze",
    "omni_createpayload_anydata",
];

/// Eine Omni-Methode; None, wenn es keine ist
pub fn call(sink: &OmniSink, chain: &dyn OmniChain, method: &str, p: &[Value]) -> Option<Res> {
    if !METHODS.contains(&method) {
        return None;
    }
    Some(dispatch(sink, chain, method, p))
}

fn dispatch(sink: &OmniSink, chain: &dyn OmniChain, method: &str, p: &[Value]) -> Res {
    chain.ready()?;
    // der Stand wird neu eingelesen (Weg 2): bis dahin waere jede Antwort falsch
    let pending = sink.read(|s, r| Ok(s.get(r, b"!p")?.and_then(|v| v.try_into().ok()).map(u32::from_be_bytes).or(s.get(r, b"!r")?.map(|_| 0))));
    match pending {
        Err(e) => return Err((DATABASE_ERROR, e)),
        Ok(Some(at)) => {
            return Err((IN_WARMUP, format!("the Omni state is being read again from the Omni start block (now at block {at} of {}); try again later", chain.tip())));
        }
        Ok(None) => {}
    }
    let c = Rpc { sink, chain, net: sink.net };
    if let Some(r) = crate::createpayload::call(&c, method, p) {
        return r;
    }
    match method {
        "omni_getinfo" => c.getinfo(p),
        "omni_getbalance" => c.getbalance(p),
        "omni_getallbalancesforaddress" => c.getallbalancesforaddress(p),
        "omni_getallbalancesforid" => c.getallbalancesforid(p),
        "omni_getproperty" => c.getproperty(p),
        "omni_listproperties" => c.listproperties(p),
        "omni_gettransaction" => c.gettransaction(p),
        "omni_listtransactions" => c.listtransactions(p),
        "omni_listblocktransactions" => c.listblocktransactions(p),
        "omni_listblockstransactions" => c.listblockstransactions(p),
        "omni_listpendingtransactions" => c.listpendingtransactions(p),
        "omni_getcrowdsale" => c.getcrowdsale(p),
        "omni_getactivecrowdsales" => c.getactivecrowdsales(p),
        "omni_getgrants" => c.getgrants(p),
        "omni_getsto" => c.getsto(p),
        "omni_getactivedexsells" => c.getactivedexsells(p),
        "omni_getnonfungibletokens" => c.getnonfungibletokens(p),
        "omni_getnonfungibletokenranges" => c.getnonfungibletokenranges(p),
        "omni_getnonfungibletokendata" => c.getnonfungibletokendata(p),
        "omni_getactivations" => c.getactivations(p),
        "omni_getcurrentconsensushash" => c.getcurrentconsensushash(p),
        "omni_getbalanceshash" => c.getbalanceshash(p),
        "omni_decodetransaction" => c.decodetransaction(p),
        "omni_getpayload" => c.getpayload(p),
        "omni_dryrun" => c.dryrun(p),
        _ => Err((MISC_ERROR, format!("{method}: not implemented"))),
    }
}

// ------------------------------------------------------------------ Parameter (UniValue, rpcvalues.cpp)

pub(crate) fn arg(p: &[Value], i: usize) -> &Value {
    static NULL: Value = Value::Null;
    p.get(i).unwrap_or(&NULL)
}

/// Falsche Anzahl: im C++ der Hilfetext als RPC_MISC_ERROR
pub(crate) fn arity(method: &str, p: &[Value], min: usize, max: usize, usage: &str) -> Result<(), RpcErr> {
    if p.len() < min || p.len() > max {
        return Err((MISC_ERROR, format!("{method} {usage}")));
    }
    Ok(())
}

pub(crate) fn get_str(v: &Value) -> Result<&str, RpcErr> {
    v.as_str().ok_or((MISC_ERROR, "JSON value is not a string as expected".to_string()))
}

pub(crate) fn get_i64(v: &Value) -> Result<i64, RpcErr> {
    match v {
        Value::Number(n) => n.as_i64().ok_or((MISC_ERROR, "JSON integer out of range".to_string())),
        _ => Err((MISC_ERROR, "JSON value is not an integer as expected".to_string())),
    }
}

pub(crate) fn get_int(v: &Value) -> Result<i32, RpcErr> {
    i32::try_from(get_i64(v)?).map_err(|_| (MISC_ERROR, "JSON integer out of range".to_string()))
}

pub(crate) fn get_bool(v: &Value) -> Result<bool, RpcErr> {
    v.as_bool().ok_or((MISC_ERROR, "JSON value is not a boolean as expected".to_string()))
}

/// IsHex (util/strencodings.cpp): nicht leer, gerade Laenge, nur Hex-Ziffern
fn is_hex(s: &str) -> bool {
    !s.is_empty() && s.len() % 2 == 0 && s.bytes().all(|c| c.is_ascii_hexdigit())
}

pub(crate) fn from_hex(s: &str) -> Vec<u8> {
    (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap_or(0)).collect()
}

pub(crate) fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// ParseHashV
fn parse_hash(v: &Value, name: &str) -> Result<Hash256, RpcErr> {
    let s = get_str(v)?;
    if !is_hex(s) {
        return Err((INVALID_PARAMETER, format!("{name} must be hexadecimal string (not '{s}')")));
    }
    if s.len() != 64 {
        return Err((INVALID_PARAMETER, format!("{name} must be of length 64 (not {}, for '{s}')", s.len())));
    }
    Hash256::from_hex(s).map_err(|_| (INVALID_PARAMETER, format!("{name} must be hexadecimal string (not '{s}')")))
}

/// ParseHexV
pub(crate) fn parse_hex(v: &Value, name: &str) -> Result<Vec<u8>, RpcErr> {
    let s = get_str(v)?;
    if !is_hex(s) {
        return Err((INVALID_PARAMETER, format!("{name} must be hexadecimal string (not '{s}')")));
    }
    Ok(from_hex(s))
}

/// ParsePropertyId
pub(crate) fn parse_property_id(v: &Value) -> Result<u32, RpcErr> {
    let id = get_i64(v)?;
    if !(1..=4_294_967_295).contains(&id) {
        return Err((INVALID_PARAMETER, "Property identifier is out of range".into()));
    }
    Ok(id as u32)
}

/// ParseAddress: DecodeDestination + EncodeDestination. Litecoin schreibt P2SH mit SCRIPT_ADDRESS2 (M/Q): die alte
/// Form (3/2) wird zu dieser, wie Omni die Absender schreibt; bech32 klein.
pub(crate) fn parse_address(net: &OmniNet, params: &ChainParams, v: &Value) -> Result<String, RpcErr> {
    let s = get_str(v)?;
    let bad = || (INVALID_ADDRESS_OR_KEY, "Invalid address".to_string());
    if let Some((ver, pl)) = chaind_core::addr::base58check_decode(s) {
        if pl.len() != 20 {
            return Err(bad());
        }
        return if ver == net.p2pkh {
            Ok(crate::base58::encode_check(net.p2pkh, &pl))
        } else if ver == net.p2sh || ver == net.p2sh_payload {
            Ok(crate::base58::encode_check(net.p2sh, &pl))
        } else {
            Err(bad())
        };
    }
    let script = chaind_core::addr::script_of(params, &s.to_lowercase()).ok_or_else(bad)?;
    chaind_core::addr::address_of(params, &script).map(|(_, a)| a).ok_or_else(bad)
}

/// ParseAddressOrEmpty
fn parse_address_or_empty(net: &OmniNet, params: &ChainParams, v: &Value) -> Result<String, RpcErr> {
    if v.is_null() || get_str(v)?.is_empty() {
        return Ok(String::new());
    }
    parse_address(net, params, v)
}

// ------------------------------------------------------------------ Formate (omnicore.cpp)

/// FormatDivisibleMP: "%d.%08d" des Betrags (ohne Vorzeichen)
pub fn fmt_div(n: i64) -> String {
    if n == i64::MIN {
        return "ErrorAmount".into();
    }
    let a = n.unsigned_abs();
    format!("{}.{:08}", a / 100_000_000, a % 100_000_000)
}

/// FormatIndivisibleMP
pub fn fmt_indiv(n: i64) -> String {
    format!("{n}")
}

/// FormatByType: Typ & 1 = unteilbar
fn fmt_by_type(n: i64, prop_type: u16) -> String {
    if prop_type & 1 != 0 {
        fmt_indiv(n)
    } else {
        fmt_div(n)
    }
}

/// strPropertyType
fn str_property_type(t: u16) -> &'static str {
    match t {
        2 => "divisible",
        1 => "indivisible",
        5 => "non-fungible",
        _ => "unknown",
    }
}

/// strEcosystem
fn str_ecosystem(e: u8) -> &'static str {
    match e {
        1 => "main",
        2 => "test",
        _ => "unknown",
    }
}

/// strTransactionType (tx.cpp)
pub fn type_string(t: u16) -> &'static str {
    match t {
        0 => "Simple Send",
        2 => "Restricted Send",
        3 => "Send To Owners",
        4 => "Send All",
        5 => "Unique Send",
        10 => "Savings",
        11 => "Savings COMPROMISED",
        12 => "Rate-Limiting",
        15 => "Automatic Dispensary",
        20 => "DEx Sell Offer",
        22 => "DEx Accept Offer",
        50 => "Create Property - Fixed",
        51 => "Create Property - Variable",
        52 => "Promote Property",
        53 => "Close Crowdsale",
        54 => "Create Property - Manual",
        55 => "Grant Property Tokens",
        56 => "Revoke Property Tokens",
        70 => "Change Issuer Address",
        71 => "Enable Freezing",
        72 => "Disable Freezing",
        185 => "Freeze Property Tokens",
        186 => "Unfreeze Property Tokens",
        200 => "Embed any data",
        201 => "Set Non-Fungible Token Data",
        31 => "Notification",
        65535 => "ALERT",
        65533 => "Feature Deactivation",
        65534 => "Feature Activation",
        _ => "* unknown type *",
    }
}

/// showRefForTx
fn show_ref(t: u16) -> bool {
    !matches!(t, 3 | 20 | 50 | 51 | 54 | 53 | 56 | 71 | 72 | 65534)
}

/// error_str (errors.h), die ganze Tabelle von OmniLite; so zeigt omni_gettransaction "invalidreason"
pub fn error_str(code: i64) -> &'static str {
    const PKT: i64 = -9000;
    const SELL: i64 = -10000;
    const ACC: i64 = -20000;
    const SP: i64 = -40000;
    const STO: i64 = -50000;
    const SEND: i64 = -60000;
    const OFFER: i64 = -70000;
    const TOKENS: i64 = -82000;
    const ALL: i64 = -83000;
    const NFT: i64 = -85000;
    match code {
        -1 => "Not enough funds in user address",
        -2 => "Not enough funds in user address due to PENDING/UNCONFIRMED transactions",
        -11 => "Input value supplied larger than supported in Omni Layer Protocol",
        -212 => "Error choosing inputs for the send transaction",
        -233 => "Error with redemption address",
        -220 => "Error with redemption address key ID",
        -221 => "Error obtaining public key for redemption address",
        -222 => "Error public key for redemption address is not valid",
        -223 => "Error validating redemption address",
        -205 => "Error with wallet object",
        -206 => "Error with selected inputs for the send transaction",
        -211 => "Error creating transaction (wallet may be locked or fees may not be sufficient)",
        -213 => "Error committing transaction",
        c if c == PKT - 1 => "Attempt to execute logic in RPC mode",
        c if c == PKT - 2 => "Failed to interpret transaction",
        c if c == PKT - 3 => "Sender is frozen for the property",
        c if c == PKT - 22 => "Transaction type or version not permitted",
        c if c == PKT - 51 => "Sender is not authorized",
        c if c == PKT - 54 => "Activation failed",
        c if c == PKT - 100 => "Transaction is not a supported type",
        c if c == PKT - 500 => "Transaction version is not supported",
        c if c == PKT - 999 => "Failed to determine subaction",
        c if c == SEND - 22 => "Transaction type or version not permitted",
        c if c == SEND - 23 => "Value out of range or zero",
        c if c == SEND - 24 => "Property does not exist",
        c if c == SEND - 25 => "Sender has insufficient balance",
        c if c == STO - 22 => "Transaction type or version not permitted",
        c if c == STO - 23 => "Value out of range or zero",
        c if c == STO - 24 => "Property does not exist",
        c if c == STO - 25 => "Sender has insufficient balance",
        c if c == STO - 26 => "No other owners of the property",
        c if c == STO - 27 => "Sender has insufficient balance to pay for fee",
        c if c == STO - 28 => "Sender has insufficient balance to pay for amount + fee",
        c if c == ALL - 22 => "Transaction type or version not permitted",
        c if c == ALL - 54 => "Sender has no tokens to send",
        c if c == ALL - 55 => "Sender has no tokens to send",
        c if c == OFFER - 22 => "Transaction type or version not permitted",
        c if c == OFFER - 23 => "Value out of range or zero",
        c if c == OFFER - 47 => "Property for sale must be OMN or TOMN",
        c if c == OFFER - 49 => "Sender has no active sell offer for the property",
        c if c == OFFER - 48 => "Sender already has an active sell offer for the property",
        c if c == SELL - 101 => "Value out of range or zero",
        c if c == SELL - 10 => "Sender already has an active sell offer for the property",
        c if c == SELL - 25 => "Sender has insufficient balance",
        c if c == SELL - 11 => "Sender has no active sell offer for the property",
        c if c == SELL - 12 => "Sender has no active sell offer for the property",
        c if c == ACC - 15 => "No matching sell offer for accept order found",
        c if c == ACC - 20 => "Cannot locate accept to destroy",
        c if c == ACC - 22 => "Transaction type or version not permitted",
        c if c == ACC - 23 => "Value out of range or zero",
        c if c == ACC - 205 => "An accept from the sender to the recipient already exists",
        c if c == ACC - 105 => "Transaction fee too small",
        c if c == SP - 20 => "Block is not in the active chain",
        c if c == SP - 21 => "Ecosystem is invalid",
        c if c == SP - 22 => "Transaction type or version not permitted",
        c if c == SP - 23 => "Value out of range or zero",
        c if c == SP - 24 => "Desired property does not exist",
        c if c == SP - 36 => "Invalid property type",
        c if c == SP - 37 => "Property name is empty",
        c if c == SP - 38 => "Deadline is in the past",
        c if c == SP - 39 => "Sender has an active crowdsale",
        c if c == SP - 40 => "Sender has no active crowdsale",
        c if c == SP - 41 => "Property identifier mismatch",
        c if c == SP - 42 => "Property is not managed",
        c if c == SP - 43 => "Sender is not the issuer of the property",
        c if c == SP - 44 => "Attempt to grant more than the maximum number of tokens",
        c if c == SP - 50 => "Tokens to issue and desired property are not in the same ecosystem",
        c if c == TOKENS - 22 => "Transaction type or version not permitted",
        c if c == TOKENS - 23 => "Value out of range or zero",
        c if c == TOKENS - 24 => "Property does not exist",
        c if c == TOKENS - 25 => "Sender has insufficient balance",
        c if c == TOKENS - 39 => "Sender has an active crowdsale",
        c if c == TOKENS - 43 => "Sender is not the issuer of the property",
        c if c == TOKENS - 45 => "Receiver is empty",
        c if c == TOKENS - 46 => "Receiver has an active crowdsale",
        c if c == TOKENS - 47 => "Freezing is not enabled for the property",
        c if c == TOKENS - 48 => "Address is not frozen",
        c if c == TOKENS - 49 => "Freezing is already enabled for the property",
        c if c == TOKENS - 50 => "Address is already frozen",
        c if c == NFT - 20 => "Non-fungible tokens are not yet activated",
        c if c == NFT - 21 => "Property %d is of type non-fungible",
        c if c == NFT - 23 => "Type or version not permitted for property",
        c if c == NFT - 24 => "Property is not of type non-fungible",
        c if c == NFT - 25 => "Non-fungible token range start value out of range or zero",
        c if c == NFT - 26 => "Non-fungible token range end value out of range or zero",
        c if c == NFT - 27 => "Non-fungible token range start value is less than or equal to range end value",
        c if c == NFT - 28 => "Non-fungible token range amount out of range or zero",
        c if c == NFT - 29 => "Property does not exist",
        c if c == NFT - 30 => "Sender does not own the range data is being set on",
        c if c == NFT - 31 => "Sender is not the issuer of property",
        c if c == NFT - 32 => "Sender has insufficient balance of property",
        c if c == NFT - 33 => "Sender %s does not own the range being sent",
        _ => "Unknown error",
    }
}

/// PopulateFailure
fn populate_failure(code: i32) -> RpcErr {
    match code {
        MP_TX_NOT_FOUND => (INVALID_ADDRESS_OR_KEY, "No information available about transaction".into()),
        MP_TX_UNCONFIRMED => (INVALID_ADDRESS_OR_KEY, "Unconfirmed transactions are not supported".into()),
        MP_TX_IS_NOT_OMNI_PROTOCOL => (INVALID_ADDRESS_OR_KEY, "No Omni Layer Protocol transaction".into()),
        MP_RPC_DECODE_INPUTS_MISSING => (
            INVALID_ADDRESS_OR_KEY,
            "Transaction inputs were not found. Please provide inputs explicitly (see help description) or fully synchronize node.".into(),
        ),
        _ => (INTERNAL_ERROR, "Generic transaction population failure".into()),
    }
}

/// calculateDesiredBTC (dex.cpp 169-182): DivideAndRoundUp(desired * available, offered), 0 ohne Angebot
fn desired_btc(offered: i64, desired: i64, available: i64) -> i64 {
    if offered == 0 {
        return 0;
    }
    let n = desired as u64 as u128 * available as u64 as u128;
    let q = if n == 0 { 0 } else { 1 + (n - 1) / offered as u64 as u128 };
    q as i64
}

/// Die Reihenfolge von uint256 in std::map/std::set: memcmp der inneren Bytes (die txid rueckwaerts)
pub(crate) fn uint256_order(txid: &str) -> Vec<u8> {
    let mut b = from_hex(txid);
    b.reverse();
    b
}

fn db(e: String) -> RpcErr {
    (DATABASE_ERROR, e)
}

// ------------------------------------------------------------------ Der gelesene Stand

/// Ein Blick in den Omni-Stand (eine Lese-Transaktion)
pub(crate) struct View<'a> {
    pub(crate) net: &'static OmniNet,
    s: &'a Store,
    r: &'a RoTxn<'a>,
}

impl View<'_> {
    fn json(&self, key: &[u8]) -> Result<Option<Value>, RpcErr> {
        Ok(self.s.get(self.r, key).map_err(db)?.and_then(|v| serde_json::from_slice(&v).ok()))
    }

    fn prefix(&self, pre: &[u8]) -> Result<Vec<(Vec<u8>, Vec<u8>)>, RpcErr> {
        self.s.prefix(self.r, pre).map_err(db)
    }

    pub(crate) fn globals(&self) -> Result<state::Globals, RpcErr> {
        let g = self.json(b"g")?;
        let mut out = state::Globals::default();
        if let Some(g) = g {
            out.next_main = g["next_main"].as_u64().unwrap_or(3) as u32;
            out.next_test = g["next_test"].as_u64().unwrap_or(TEST_ECO_FIRST as u64) as u32;
        }
        Ok(out)
    }

    /// IsPropertyIdValid
    pub(crate) fn id_valid(&self, id: u32) -> Result<bool, RpcErr> {
        let g = self.globals()?;
        Ok(id != 0 && if id < TEST_ECO_FIRST { id < g.next_main } else { id < g.next_test })
    }

    /// getSP
    pub(crate) fn property(&self, id: u32) -> Result<Option<Value>, RpcErr> {
        state::property_in(self.net, self.s, self.r, id).map_err(db)
    }

    /// isPropertyDivisible: ohne Eintrag teilbar
    pub(crate) fn divisible(&self, id: u32) -> Result<bool, RpcErr> {
        Ok(match self.property(id)? {
            None => true,
            Some(p) => matches!(p["prop_type"].as_u64(), Some(2 | 66 | 130)),
        })
    }

    /// FormatMP
    pub(crate) fn fmt_mp(&self, prop: u32, n: i64) -> Result<String, RpcErr> {
        Ok(if self.divisible(prop)? { fmt_div(n) } else { fmt_indiv(n) })
    }

    fn units(&self, prop: u32) -> Result<i64, RpcErr> {
        Ok(self.s.get(self.r, &state::k_prop(b'n', prop, &[])).map_err(db)?.and_then(|v| v.try_into().ok()).map(i64::from_be_bytes).unwrap_or(0))
    }

    /// getTotalTokens
    fn total_tokens(&self, id: u32) -> Result<i64, RpcErr> {
        if id != OMNI && id != TOMNI {
            let Some(p) = self.property(id)? else { return Ok(0) };
            if p["fixed"].as_bool() == Some(true) {
                return Ok(p["num_tokens"].as_i64().unwrap_or(0));
            }
        }
        let fee = self.s.get(self.r, &state::k_prop(b'F', id, &[])).map_err(db)?.and_then(|v| v.try_into().ok()).map(i64::from_be_bytes).unwrap_or(0);
        Ok(self.units(id)? + fee)
    }

    fn tally(&self, addr: &str, prop: u32) -> Result<Option<[i64; 4]>, RpcErr> {
        Ok(self.s.get(self.r, &state::k_addr(b'b', addr, prop)).map_err(db)?.map(|v| state::tally_decode(&v)))
    }

    fn frozen(&self, addr: &str, prop: u32) -> Result<bool, RpcErr> {
        Ok(self.s.get(self.r, &state::k_addr(b'f', addr, prop)).map_err(db)?.is_some())
    }

    /// isFreezingEnabled(property, block)
    fn freezing_enabled(&self, prop: u32, block: u32) -> Result<bool, RpcErr> {
        let pre = state::k_prop(b'z', prop, &[]);
        Ok(self.prefix(&pre)?.iter().any(|(k, _)| k.len() == 9 && block >= u32::from_be_bytes(k[5..9].try_into().unwrap())))
    }

    /// Alle Eintraege `b` (Adresse, Property, Tally) in Schluessel-Reihenfolge (Adresse, dann Property)
    fn tallies(&self) -> Result<Vec<(String, u32, [i64; 4])>, RpcErr> {
        Ok(self
            .prefix(b"b")?
            .into_iter()
            .filter(|(k, _)| k.len() >= 6)
            .map(|(k, v)| {
                let z = k.len() - 5;
                (state::text(&k[1..z]), u32::from_be_bytes(k[z + 1..].try_into().unwrap()), state::tally_decode(&v))
            })
            .collect())
    }

    /// Die laufenden Crowdsales: (Herausgeber, Eintrag)
    fn crowds(&self) -> Result<Vec<(String, Value)>, RpcErr> {
        Ok(self.prefix(b"c")?.into_iter().map(|(k, v)| (state::text(&k[1..]), serde_json::from_slice(&v).unwrap_or(Value::Null))).collect())
    }

    /// isCrowdsaleActive
    fn crowd_active(&self, prop: u32) -> Result<bool, RpcErr> {
        Ok(self.crowds()?.iter().any(|(_, c)| c["property"].as_u64() == Some(prop as u64)))
    }

    /// Teilnahmen bzw. Zuteilungen einer Property (`x`): (txid, Werte)
    fn history(&self, prop: u32) -> Result<Vec<(String, Value)>, RpcErr> {
        let pre = state::k_prop(b'x', prop, &[]);
        Ok(self.prefix(&pre)?.into_iter().map(|(k, v)| (state::text(&k[pre.len()..]), serde_json::from_slice(&v).unwrap_or(Value::Null))).collect())
    }

    /// Die NFT-Bereiche einer Property und Art in Schluessel-Reihenfolge
    fn nft_ranges(&self, prop: u32, ty: u8) -> Result<Vec<(i64, i64, String)>, RpcErr> {
        Ok(self.prefix(&crate::nft::k_nft_pre(prop, ty))?.into_iter().map(|(k, v)| {
            let (a, b) = crate::nft::nft_bounds(&k);
            (a, b, state::text(&v))
        }).collect())
    }

    /// Alle Eigentuemer-Bereiche (Property, Anfang, Ende, Eigentuemer) in Schluessel-Reihenfolge
    fn nft_all_owner_ranges(&self) -> Result<Vec<(u32, i64, i64, String)>, RpcErr> {
        Ok(self
            .prefix(b"N")?
            .into_iter()
            .filter(|(k, _)| k.len() == 22 && k[5] == crate::nft::RANGE)
            .map(|(k, v)| {
                let (a, b) = crate::nft::nft_bounds(&k);
                (u32::from_be_bytes(k[1..5].try_into().unwrap()), a, b, state::text(&v))
            })
            .collect())
    }

    /// GetNonFungibleTokenData / -Owner: der erste Bereich mit dem Id
    fn nft_value(&self, prop: u32, id: i64, ty: u8) -> Result<String, RpcErr> {
        Ok(self.nft_ranges(prop, ty)?.into_iter().find(|(s, e, _)| id >= *s && id <= *e).map(|(_, _, v)| v).unwrap_or_default())
    }

    fn rec(&self, txid: &str) -> Result<Option<Value>, RpcErr> {
        self.json(&state::k_id(b't', txid.as_bytes()))
    }

    fn block_txs(&self, height: u32) -> Result<Vec<String>, RpcErr> {
        Ok(self.json(&state::k_id(b'h', &height.to_be_bytes()))?.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default())
    }

    fn act(&self) -> Result<Value, RpcErr> {
        Ok(self.json(crate::activation::K_ACT)?.unwrap_or_else(|| json!({"params": {}, "pending": [], "completed": [], "alerts": []})))
    }

    /// findSPByTX
    fn sp_by_tx(&self, txid: &str) -> Result<u32, RpcErr> {
        Ok(self.s.get(self.r, &state::k_id(b'i', txid.as_bytes())).map_err(db)?.and_then(|v| v.try_into().ok()).map(u32::from_be_bytes).unwrap_or(0))
    }

    fn stored_inputs(&self, txid: &str) -> Result<Option<Vec<(Vec<u8>, u64)>>, RpcErr> {
        Ok(self.s.get(self.r, &state::k_id(b'I', txid.as_bytes())).map_err(db)?.and_then(|v| state::decode_inputs(&v)))
    }

    /// RequireExistingProperty
    fn require_existing(&self, id: u32) -> Result<(), RpcErr> {
        if !self.id_valid(id)? {
            return Err((INVALID_PARAMETER, "Property identifier does not exist".into()));
        }
        Ok(())
    }

    fn require_sp(&self, id: u32) -> Result<Value, RpcErr> {
        self.property(id)?.ok_or((DATABASE_ERROR, "Failed to retrieve property".to_string()))
    }
}

// ------------------------------------------------------------------ Transaktionen lesen (ParseTransaction)

/// Was ParseTransaction aus einer Transaktion macht
pub(crate) enum Dec {
    Omni { f: Found, pk: Option<Packet> },
    DexPayment,
}

/// ParseTransaction (+ interpret_Transaction): ohne Marke -> kein Omni; Marke, aber Eingaenge fehlen -> -3338
pub(crate) fn parse_tx(net: &OmniNet, tx: &Tx, coins: Option<&[(Vec<u8>, u64)]>, height: u32) -> Result<Dec, i32> {
    if height < net.start || decode::class(net, tx, height).is_none() {
        return Err(MP_TX_IS_NOT_OMNI_PROTOCOL);
    }
    let Some(coins) = coins else { return Err(MP_RPC_DECODE_INPUTS_MISSING) };
    match decode::parse(net, tx, coins, height) {
        None => Err(MP_TX_IS_NOT_OMNI_PROTOCOL),
        Some(Parsed::DexPayment { .. }) => Ok(Dec::DexPayment),
        Some(Parsed::Omni(f)) => {
            let pk = interpret(net, &f.payload);
            Ok(Dec::Omni { f, pk })
        }
    }
}

/// mp_obj.getReceiver() nach interpret_*: 0, 4, 55 ohne Referenz an den Absender; 185/186 die Adresse der Nutzlast
fn receiver_of(f: &Found, pk: &Packet) -> String {
    match &pk.body {
        Body::SimpleSend { .. } | Body::SendAll { .. } | Body::Grant { .. } if f.reference.is_empty() => f.sender.clone(),
        Body::Freeze { address, .. } | Body::Unfreeze { address, .. } => address.clone(),
        _ => f.reference.clone(),
    }
}

/// Wo eine bestaetigte Transaktion steht
pub(crate) struct Conf {
    pub(crate) height: u32,
    pub(crate) hash: String,
    pub(crate) time: u32,
    pub(crate) idx: u32,
}

/// Was populateRPCTransactionObject mitbekommt
pub(crate) struct Pop<'a> {
    /// omni_listtransactions/-pending: nur Transaktionen von oder an diese Adresse
    pub(crate) filter: &'a str,
    /// omni_getsto: die Empfaenger mit Filter ("" = Wallet, "*" = alle, sonst die Adresse)
    pub(crate) extended: Option<&'a str>,
    /// die Wallet (omni_listtransactions: die Adresse)
    pub(crate) wallet: Option<&'a str>,
}

const POP: Pop<'static> = Pop { filter: "", extended: None, wallet: None };

impl View<'_> {
    fn is_mine(&self, p: &Pop, a: &str) -> bool {
        !a.is_empty() && p.wallet == Some(a)
    }

    /// populateRPCTransactionObject (rpctxobject.cpp 53-136). `conf` None = unbestaetigt (Mempool, decodetransaction):
    /// dann ohne "valid"/"block", confirmations 0. `rec` = der `t`-Eintrag (bestaetigt). Err = Code fuer PopulateFailure.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn populate(&self, tx: &Tx, coins: Option<&[(Vec<u8>, u64)]>, parse_height: u32, tip: u32, conf: Option<&Conf>, rec: Option<&Value>, p: &Pop) -> Result<Value, RpcErr> {
        let height = conf.map_or(parse_height, |c| c.height);
        let confirmations = conf.map_or(0, |c| 1 + tip as i64 - c.height as i64);
        let dec = match parse_tx(self.net, tx, coins, height) {
            Ok(d) => d,
            Err(c) => return Err(code_err(c)),
        };
        let txid = tx.txid.to_hex();
        let (f, pk) = match dec {
            Dec::DexPayment => {
                let Some(conf) = conf.filter(|_| confirmations > 0) else { return Err(code_err(MP_TX_UNCONFIRMED)) };
                return self.dex_purchase(tx, &txid, conf, confirmations, rec, p);
            }
            Dec::Omni { f, pk } => (f, pk),
        };
        // der Filter vor interpret_Transaction: Absender oder Referenz, wie sie in der Transaktion steht
        if !p.filter.is_empty() && f.sender != p.filter && f.reference != p.filter {
            return Err(code_err(SKIPPED));
        }
        let Some(pk) = pk else { return Err(code_err(MP_TX_IS_NOT_OMNI_PROTOCOL)) };
        let receiver = receiver_of(&f, &pk);
        let valid = confirmations > 0 && rec.is_some_and(|r| r["valid"].as_bool() == Some(true));
        let mut o = Map::new();
        o.insert("txid".into(), json!(txid));
        o.insert("fee".into(), json!(fmt_div(f.fee as i64)));
        o.insert("sendingaddress".into(), json!(f.sender));
        if show_ref(pk.tx_type) {
            o.insert("referenceaddress".into(), json!(receiver));
        }
        o.insert("ismine".into(), json!(self.is_mine(p, &f.sender) || self.is_mine(p, &receiver)));
        o.insert("version".into(), json!(pk.version));
        o.insert("type_int".into(), json!(pk.tx_type));
        if pk.tx_type != 0 {
            o.insert("type".into(), json!(type_string(pk.tx_type)));
        }
        let extended = if confirmations <= 0 { None } else { p.extended };
        self.type_info(&mut o, &txid, &f, &pk, &receiver, valid, confirmations, rec, extended, p)?;
        if let Some(c) = conf.filter(|_| confirmations != 0) {
            o.insert("valid".into(), json!(valid));
            if !valid {
                let code = rec.and_then(|r| r["code"].as_i64()).unwrap_or(0);
                o.insert("invalidreason".into(), json!(error_str(code)));
            }
            o.insert("blockhash".into(), json!(c.hash));
            o.insert("blocktime".into(), json!(c.time));
            o.insert("positioninblock".into(), json!(c.idx));
            o.insert("block".into(), json!(c.height));
        }
        o.insert("confirmations".into(), json!(confirmations));
        Ok(Value::Object(o))
    }

    /// Eine DEx-Zahlung (nur bestaetigt): "DEx Purchase" mit den Kaeufen aus dem `t`-Eintrag
    fn dex_purchase(&self, tx: &Tx, txid: &str, conf: &Conf, confirmations: i64, rec: Option<&Value>, p: &Pop) -> Result<Value, RpcErr> {
        let list = rec.and_then(|r| r["purchases"].as_array()).cloned().unwrap_or_default();
        if list.is_empty() {
            return Err(code_err(SKIPPED));
        }
        let buyer = list[0]["buyer"].as_str().unwrap_or_default().to_string();
        let mut purchases = Vec::new();
        for x in &list {
            let (b, s) = (x["buyer"].as_str().unwrap_or_default(), x["seller"].as_str().unwrap_or_default());
            if !p.filter.is_empty() && b != p.filter && s != p.filter {
                continue;
            }
            let vout = x["vout"].as_u64().unwrap_or(0);
            let prop = x["property"].as_u64().unwrap_or(0) as u32;
            let paid = tx.outputs.get(vout as usize).map_or(0, |o| o.value as i64);
            purchases.push(json!({
                "vout": vout, "amountpaid": fmt_div(paid), "ismine": self.is_mine(p, b) || self.is_mine(p, s),
                "referenceaddress": s, "propertyid": prop, "amountbought": self.fmt_mp(prop, x["amount"].as_i64().unwrap_or(0))?, "valid": true,
            }));
        }
        if purchases.is_empty() {
            return Err(code_err(SKIPPED));
        }
        let mut o = Map::new();
        o.insert("txid".into(), json!(txid));
        o.insert("type".into(), json!("DEx Purchase"));
        o.insert("sendingaddress".into(), json!(buyer));
        o.insert("purchases".into(), json!(purchases));
        o.insert("blockhash".into(), json!(conf.hash));
        o.insert("blocktime".into(), json!(conf.time));
        o.insert("block".into(), json!(conf.height));
        o.insert("confirmations".into(), json!(confirmations));
        Ok(Value::Object(o))
    }

    /// populateRPCTypeInfo: die Felder je Typ
    #[allow(clippy::too_many_arguments)]
    fn type_info(&self, o: &mut Map<String, Value>, txid: &str, f: &Found, pk: &Packet, receiver: &str, valid: bool, confirmations: i64, rec: Option<&Value>, extended: Option<&str>, p: &Pop) -> Result<(), RpcErr> {
        let mut put = |k: &str, v: Value| {
            o.insert(k.to_string(), v);
        };
        match &pk.body {
            Body::SimpleSend { property, amount } => {
                let crowd = rec.filter(|_| confirmations > 0).map(|r| r["crowdsale"].clone()).filter(|c| c.is_object());
                let sp = match &crowd {
                    Some(c) => self.property(c["property"].as_u64().unwrap_or(0) as u32)?,
                    None => None,
                };
                match (crowd, sp) {
                    (Some(c), Some(sp)) => {
                        let id = c["property"].as_u64().unwrap_or(0) as u32;
                        put("type", json!("Crowdsale Purchase"));
                        put("propertyid", json!(property));
                        put("divisible", json!(self.divisible(*property)?));
                        put("amount", json!(self.fmt_mp(*property, *amount as i64)?));
                        put("purchasedpropertyid", json!(id));
                        put("purchasedpropertyname", sp["name"].clone());
                        put("purchasedpropertydivisible", json!(matches!(sp["prop_type"].as_u64(), Some(2 | 66 | 130))));
                        put("purchasedtokens", json!(self.fmt_mp(id, c["user_tokens"].as_i64().unwrap_or(0))?));
                        put("issuertokens", json!(self.fmt_mp(id, c["issuer_tokens"].as_i64().unwrap_or(0))?));
                    }
                    // getSP scheitert: das C++ bricht ab, ohne die Felder
                    (Some(_), None) => {}
                    _ => {
                        put("type", json!("Simple Send"));
                        put("propertyid", json!(property));
                        put("divisible", json!(self.divisible(*property)?));
                        put("amount", json!(self.fmt_mp(*property, *amount as i64)?));
                    }
                }
            }
            Body::SendToOwners { property, amount, .. } => {
                put("propertyid", json!(property));
                put("divisible", json!(self.divisible(*property)?));
                put("amount", json!(self.fmt_mp(*property, *amount as i64)?));
                if let Some(filter) = extended {
                    // getRecipients: das STO-Verzeichnis nach Adresse; gezaehlt wird jeder Empfaenger (fuer die Gebuehr),
                    // gezeigt nur, wer zum Filter passt ("" = die Wallet)
                    let mut list: Vec<(String, i64)> = rec
                        .and_then(|r| r["sto"]["receivers"].as_array())
                        .map(|a| a.iter().map(|x| (x[0].as_str().unwrap_or_default().to_string(), x[1].as_i64().unwrap_or(0))).collect())
                        .unwrap_or_default();
                    list.sort();
                    let mut out = Vec::new();
                    for (a, amt) in &list {
                        let show = match filter {
                            "*" => true,
                            "" => self.is_mine(p, a),
                            x => x == a,
                        };
                        if show {
                            out.push(json!({"address": a, "amount": if self.divisible(*property)? { fmt_div(*amt) } else { fmt_indiv(*amt) }}));
                        }
                    }
                    let fee = list.len() as i64 * if pk.version == 0 { 1 } else { 1000 };
                    put("totalstofee", json!(fmt_div(fee)));
                    put("recipients", json!(out));
                }
            }
            Body::SendAll { ecosystem } => {
                put("ecosystem", json!(match ecosystem {
                    1 => "main",
                    2 => "test",
                    _ => "all",
                }));
                if confirmations > 0 {
                    let subs = rec.and_then(|r| r["subsends"].as_array()).cloned().unwrap_or_default();
                    if !subs.is_empty() {
                        let mut list = Vec::new();
                        for s in subs {
                            let prop = s["property"].as_u64().unwrap_or(0) as u32;
                            list.push(json!({"propertyid": prop, "divisible": self.divisible(prop)?, "amount": self.fmt_mp(prop, s["amount"].as_i64().unwrap_or(0))?}));
                        }
                        put("subsends", json!(list));
                    }
                }
            }
            Body::DexSellOffer { property, amount_for_sale, amount_desired, block_time_limit, min_fee, subaction } => {
                let mut offered = *amount_for_sale as i64;
                let mut desired = *amount_desired as i64;
                // die Unteraktion wie im C++ zurechtgerueckt (v0 hat keine)
                let mut sub = subaction.unwrap_or(0);
                if sub > 3 {
                    sub = 0;
                }
                if sub == 0 && offered > 0 {
                    sub = 1;
                }
                if sub == 0 && offered == 0 {
                    sub = 3;
                }
                // nNewValue: die angepasste Menge (der `t`-Eintrag haelt sie in "amount")
                let new = rec.filter(|_| valid).and_then(|r| r["amount"].as_i64()).unwrap_or(0);
                if valid && new > 0 {
                    desired = desired_btc(offered, desired, new);
                    offered = new;
                }
                put("propertyid", json!(property));
                put("divisible", json!(self.divisible(*property)?));
                put("amount", json!(self.fmt_mp(*property, offered)?));
                put("litecoindesired", json!(fmt_div(desired)));
                put("timelimit", json!(block_time_limit));
                put("feerequired", json!(fmt_div(*min_fee as i64)));
                match sub {
                    1 => put("action", json!("new")),
                    2 => put("action", json!("update")),
                    3 => put("action", json!("cancel")),
                    _ => {}
                }
            }
            Body::DexAccept { property, amount } => {
                let new = rec.filter(|_| valid).and_then(|r| r["amount"].as_i64()).unwrap_or(0);
                let amount = if valid && new > 0 { new } else { *amount as i64 };
                put("propertyid", json!(property));
                put("divisible", json!(self.divisible(*property)?));
                put("amount", json!(self.fmt_mp(*property, amount)?));
            }
            Body::CreateFixed { sp, amount } => {
                self.created_id(&mut put, txid, confirmations)?;
                put("ecosystem", json!(str_ecosystem(sp.ecosystem)));
                put("propertytype", json!(str_property_type(sp.prop_type)));
                self.sp_strings(&mut put, sp);
                put("amount", json!(fmt_by_type(*amount as i64, sp.prop_type)));
            }
            Body::CreateCrowdsale { sp, property_desired, tokens_per_unit, deadline, early_bird, issuer_percentage } => {
                self.created_id(&mut put, txid, confirmations)?;
                put("propertytype", json!(str_property_type(sp.prop_type)));
                put("ecosystem", json!(str_ecosystem(sp.ecosystem)));
                self.sp_strings(&mut put, sp);
                put("propertyiddesired", json!(property_desired));
                put("tokensperunit", json!(self.fmt_mp(*property_desired, *tokens_per_unit as i64)?));
                put("deadline", json!(*deadline as i64));
                put("earlybonus", json!(early_bird));
                put("percenttoissuer", json!(issuer_percentage));
                put("amount", json!(fmt_by_type(0, sp.prop_type)));
            }
            Body::CreateManaged { sp } => {
                self.created_id(&mut put, txid, confirmations)?;
                put("propertytype", json!(str_property_type(sp.prop_type)));
                put("ecosystem", json!(str_ecosystem(sp.ecosystem)));
                self.sp_strings(&mut put, sp);
                put("amount", json!(fmt_by_type(0, sp.prop_type)));
            }
            Body::CloseCrowdsale { property } | Body::ChangeIssuer { property } => {
                put("propertyid", json!(property));
                put("divisible", json!(self.divisible(*property)?));
            }
            Body::Grant { property, amount, data } => {
                put("propertyid", json!(property));
                put("divisible", json!(self.divisible(*property)?));
                put("amount", json!(self.fmt_mp(*property, *amount as i64)?));
                // getSP scheitert: ohne die NFT-Felder
                if let Some(sp) = self.property(*property)? {
                    if sp["unique"].as_bool() == Some(true) {
                        // GetNonFungibleGrant: der zugeteilte Bereich (aus dem `t`-Eintrag), sonst 0
                        let (s, e) = rec.map_or((0, 0), |r| (r["tokenstart"].as_i64().unwrap_or(0), r["tokenend"].as_i64().unwrap_or(0)));
                        put("tokenstart", json!(fmt_indiv(s)));
                        put("tokenend", json!(fmt_indiv(e)));
                        put("grantdata", json!(state::text(data)));
                    }
                }
            }
            Body::Revoke { property, amount } => {
                put("propertyid", json!(property));
                put("divisible", json!(self.divisible(*property)?));
                put("amount", json!(self.fmt_mp(*property, *amount as i64)?));
            }
            Body::SendNonFungible { property, token_start, token_end } => {
                put("propertyid", json!(property));
                put("tokenstart", json!(token_start));
                put("tokenend", json!(token_end));
                put("amount", json!((token_end.wrapping_sub(*token_start) as i64).wrapping_add(1)));
            }
            Body::SetNonFungibleData { property, token_start, token_end, issuer_data, data } => {
                put("propertyid", json!(property));
                put("tokenstart", json!(token_start));
                put("tokenend", json!(token_end));
                put("issuer", json!(if *issuer_data { "true" } else { "false" }));
                put("data", json!(state::text(data)));
            }
            Body::EnableFreezing { property } | Body::DisableFreezing { property } | Body::Freeze { property, .. } | Body::Unfreeze { property, .. } => {
                put("propertyid", json!(property));
            }
            Body::AnyData { .. } => {
                put("data", json!(hex(f.payload.get(4..).unwrap_or(&[]))));
            }
            Body::Activation { feature, activation_block, min_client_version } => {
                put("featureid", json!(feature));
                put("activationblock", json!(activation_block));
                put("minimumversion", json!(min_client_version));
            }
            // MetaDEx, Delegierte (OmniLite kennt sie nicht), 65533, 65535: ohne eigene Felder
            _ => {}
        }
        let _ = receiver;
        Ok(())
    }

    /// 50/51/54 bestaetigt: die angelegte Property (findSPByTX)
    fn created_id(&self, put: &mut impl FnMut(&str, Value), txid: &str, confirmations: i64) -> Result<(), RpcErr> {
        if confirmations > 0 {
            let id = self.sp_by_tx(txid)?;
            if id > 0 {
                put("propertyid", json!(id));
                put("divisible", json!(self.divisible(id)?));
            }
        }
        Ok(())
    }

    fn sp_strings(&self, put: &mut impl FnMut(&str, Value), sp: &crate::payload::Sp) {
        put("category", json!(state::text(&sp.category)));
        put("subcategory", json!(state::text(&sp.subcategory)));
        put("propertyname", json!(state::text(&sp.name)));
        put("data", json!(state::text(&sp.data)));
        put("url", json!(state::text(&sp.url)));
    }

    /// PropertyToJSON
    fn property_json(&self, sp: &Value, o: &mut Map<String, Value>) {
        o.insert("name".into(), sp["name"].clone());
        o.insert("category".into(), sp["category"].clone());
        o.insert("subcategory".into(), sp["subcategory"].clone());
        o.insert("data".into(), sp["data"].clone());
        o.insert("url".into(), sp["url"].clone());
        o.insert("divisible".into(), json!(matches!(sp["prop_type"].as_u64(), Some(2 | 66 | 130))));
        o.insert("issuer".into(), sp["issuer"].clone());
        o.insert("creationtxid".into(), sp["txid"].clone());
        o.insert("fixedissuance".into(), json!(sp["fixed"].as_bool() == Some(true)));
        o.insert("managedissuance".into(), json!(sp["manual"].as_bool() == Some(true)));
        o.insert("non-fungibletoken".into(), json!(sp["unique"].as_bool() == Some(true)));
    }

    /// BalanceToJSON: verfuegbar (ohne die unbestaetigten Abzuege, siehe Bericht), reserviert, eingefroren; true wenn
    /// eines davon nicht 0 ist
    fn balance_json(&self, addr: &str, prop: u32, o: &mut Map<String, Value>, divisible: bool) -> Result<bool, RpcErr> {
        let t = self.tally(addr, prop)?.unwrap_or([0; 4]);
        let available = t[state::BALANCE];
        let reserved = t[state::SELLOFFER] + t[state::ACCEPT];
        let frozen = if self.frozen(addr, prop)? { t[state::BALANCE] } else { 0 };
        let f = |n: i64| if divisible { fmt_div(n) } else { fmt_indiv(n) };
        o.insert("balance".into(), json!(f(available)));
        o.insert("reserved".into(), json!(f(reserved)));
        o.insert("frozen".into(), json!(f(frozen)));
        Ok(available != 0 || reserved != 0 || frozen != 0)
    }
}

fn code_err(c: i32) -> RpcErr {
    // -1 (uebergangen) als eigener Code, damit Listen ihn erkennen; PopulateFailure macht daraus den Sammelfehler
    if c == SKIPPED {
        return (SKIPPED as i64 * 1_000_000, "skipped".into());
    }
    populate_failure(c)
}

fn skipped(e: &RpcErr) -> bool {
    e.0 == SKIPPED as i64 * 1_000_000
}

/// Fuer einzelne Abfragen: der Sammelfehler statt "uebergangen"
fn single<T>(r: Result<T, RpcErr>) -> Result<T, RpcErr> {
    r.map_err(|e| if skipped(&e) { populate_failure(SKIPPED) } else { e })
}

// ------------------------------------------------------------------ Die Methoden

pub(crate) struct Rpc<'a> {
    pub(crate) sink: &'a OmniSink,
    pub(crate) chain: &'a dyn OmniChain,
    pub(crate) net: &'static OmniNet,
}

impl Rpc<'_> {
    /// Im gelesenen Stand arbeiten (eine Lese-Transaktion)
    pub(crate) fn view<T>(&self, f: impl FnOnce(&View) -> Result<T, RpcErr>) -> Result<T, RpcErr> {
        let net = self.net;
        self.sink.read(|s, r| Ok(f(&View { net, s, r }))).map_err(db)?
    }

    fn addr(&self, v: &Value) -> Result<String, RpcErr> {
        parse_address(self.net, self.chain.params(), v)
    }

    fn conf(&self, rec: &Value) -> Result<Conf, RpcErr> {
        let height = rec["block"].as_u64().unwrap_or(0) as u32;
        let (hash, time) = self.chain.block_id(height).ok_or((INTERNAL_ERROR, format!("block {height} is not on the active chain")))?;
        Ok(Conf { height, hash, time, idx: rec["idx"].as_u64().unwrap_or(0) as u32 })
    }

    /// Die Eingaenge einer Transaktion: erst die gegebenen (prevtxs, fruehere des Blocks), dann Mempool/Index
    pub(crate) fn resolve(&self, tx: &Tx, given: &[(Hash256, u32, Coin)]) -> Option<Vec<Coin>> {
        if tx.is_coinbase() {
            return None;
        }
        tx.inputs
            .iter()
            .map(|i| {
                given
                    .iter()
                    .find(|(t, v, _)| *t == i.prevout.txid && *v == i.prevout.vout)
                    .map(|(_, _, c)| c.clone())
                    .or_else(|| self.chain.coin(&i.prevout.txid, i.prevout.vout))
            })
            .collect()
    }

    /// Eine bestaetigte Omni-Transaktion: die Transaktion aus dem Block, die Eingaenge aus `I`
    fn confirmed(&self, v: &View, txid: &str, rec: &Value) -> Result<(Tx, Option<Vec<(Vec<u8>, u64)>>, Conf), RpcErr> {
        let conf = self.conf(rec)?;
        let b = self.chain.block(conf.height).ok_or((INTERNAL_ERROR, "Failed to read block from disk".to_string()))?;
        let tx = b
            .txs
            .get(conf.idx as usize)
            .filter(|t| t.txid.to_hex() == txid)
            .or_else(|| b.txs.iter().find(|t| t.txid.to_hex() == txid))
            .cloned()
            .ok_or((INTERNAL_ERROR, "Potential database corruption: Invalid transaction found".to_string()))?;
        Ok((tx, v.stored_inputs(txid)?, conf))
    }

    /// Die Omni-Transaktionen im Mempool (IsInMarkerCache): (Transaktion, Eingaenge) in der Reihenfolge des Mempools
    fn pending(&self) -> Vec<(Tx, Option<Vec<(Vec<u8>, u64)>>)> {
        let h = self.chain.tip();
        self.chain
            .mempool()
            .into_iter()
            .filter(|t| h >= self.net.start && decode::class(self.net, t, h).is_some())
            .map(|t| {
                let coins = self.resolve(&t, &[]).map(|v| v.into_iter().map(|c| (c.script, c.value)).collect());
                (t, coins)
            })
            .collect()
    }

    fn getinfo(&self, p: &[Value]) -> Res {
        arity("omni_getinfo", p, 0, 0, "")?;
        let block = self.chain.tip();
        let time = self.chain.block_id(block).map_or(0, |x| x.1);
        self.view(|v| {
            let alerts: Vec<Value> = v.act()?["alerts"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|a| {
                    let t = a["type"].as_u64().unwrap_or(0);
                    json!({
                        "alerttypeint": t,
                        "alerttype": match t {
                            1 => "alertexpiringbyblock",
                            2 => "alertexpiringbyblocktime",
                            3 => "alertexpiringbyclientversion",
                            _ => "error",
                        },
                        "alertexpiry": fmt_indiv(a["expiry"].as_i64().unwrap_or(0)),
                        "alertmessage": a["text"],
                    })
                })
                .collect();
            let total = v.s.count(v.r, b"t").map_err(db)?;
            Ok(json!({
                // die Stufe der Regeln: OmniLite 0.18.1 (Omni Core 0.9.1 auf Litecoin Core 0.18.1)
                "omnicoreversion_int": 90_001_000,
                "omnicoreversion": "0.9.1",
                "litecoincoreversion": "0.18.1",
                "block": block,
                "blocktime": time,
                "blocktransactions": v.block_txs(block)?.len(),
                "totaltransactions": total,
                "alerts": alerts,
            }))
        })
    }

    fn getbalance(&self, p: &[Value]) -> Res {
        arity("omni_getbalance", p, 2, 2, "\"address\" propertyid")?;
        let addr = self.addr(arg(p, 0))?;
        let prop = parse_property_id(arg(p, 1))?;
        self.view(|v| {
            v.require_existing(prop)?;
            let mut o = Map::new();
            v.balance_json(&addr, prop, &mut o, v.divisible(prop)?)?;
            Ok(Value::Object(o))
        })
    }

    fn getallbalancesforid(&self, p: &[Value]) -> Res {
        arity("omni_getallbalancesforid", p, 1, 1, "propertyid")?;
        let prop = parse_property_id(arg(p, 0))?;
        self.view(|v| {
            v.require_existing(prop)?;
            let divisible = v.divisible(prop)?;
            let mut out = Vec::new();
            // mp_tally_map ist ungeordnet; hier nach Adresse
            for (addr, id, _) in v.tallies()? {
                if id != prop {
                    continue;
                }
                let mut o = Map::new();
                o.insert("address".into(), json!(addr));
                if v.balance_json(&addr, prop, &mut o, divisible)? {
                    out.push(Value::Object(o));
                }
            }
            Ok(json!(out))
        })
    }

    fn getallbalancesforaddress(&self, p: &[Value]) -> Res {
        arity("omni_getallbalancesforaddress", p, 1, 1, "\"address\"")?;
        let addr = self.addr(arg(p, 0))?;
        self.view(|v| {
            let pre = {
                let mut k = vec![b'b'];
                k.extend_from_slice(addr.as_bytes());
                k.push(0);
                k
            };
            let entries = v.prefix(&pre)?;
            if entries.is_empty() {
                return Err((INVALID_PARAMETER, "Address not found".into()));
            }
            let mut out = Vec::new();
            for (k, _) in entries {
                let Some(id) = k.get(pre.len()..pre.len() + 4).map(|b| u32::from_be_bytes(b.try_into().unwrap())) else { continue };
                let Some(sp) = v.property(id)? else { continue };
                let mut o = Map::new();
                o.insert("propertyid".into(), json!(id));
                o.insert("name".into(), sp["name"].clone());
                if v.balance_json(&addr, id, &mut o, matches!(sp["prop_type"].as_u64(), Some(2 | 66 | 130)))? {
                    out.push(Value::Object(o));
                }
            }
            Ok(json!(out))
        })
    }

    fn getproperty(&self, p: &[Value]) -> Res {
        arity("omni_getproperty", p, 1, 1, "propertyid")?;
        let prop = parse_property_id(arg(p, 0))?;
        let tip = self.chain.tip();
        self.view(|v| {
            v.require_existing(prop)?;
            let sp = v.property(prop)?.ok_or((INVALID_PARAMETER, "Property identifier does not exist".to_string()))?;
            let total = v.fmt_mp(prop, v.total_tokens(prop)?)?;
            let mut o = Map::new();
            o.insert("propertyid".into(), json!(prop));
            v.property_json(&sp, &mut o);
            if sp["manual"].as_bool() == Some(true) {
                o.insert("freezingenabled".into(), json!(v.freezing_enabled(prop, tip)?));
            }
            o.insert("totaltokens".into(), json!(total));
            Ok(Value::Object(o))
        })
    }

    fn listproperties(&self, _p: &[Value]) -> Res {
        self.view(|v| {
            let g = v.globals()?;
            let mut out = Vec::new();
            for id in (1..g.next_main).chain(TEST_ECO_FIRST..g.next_test) {
                if let Some(sp) = v.property(id)? {
                    let mut o = Map::new();
                    o.insert("propertyid".into(), json!(id));
                    v.property_json(&sp, &mut o);
                    out.push(Value::Object(o));
                }
            }
            Ok(json!(out))
        })
    }

    fn gettransaction(&self, p: &[Value]) -> Res {
        arity("omni_gettransaction", p, 1, 1, "\"txid\"")?;
        let hash = parse_hash(arg(p, 0), "txid")?;
        single(self.transaction(&hash, &POP))
    }

    /// Eine Transaktion, bestaetigt (`t`) oder im Mempool; sonst MP_TX_NOT_FOUND (ohne Transaktions-Index kennt chaind
    /// nur seine Omni-Transaktionen)
    fn transaction(&self, hash: &Hash256, pop: &Pop) -> Result<Value, RpcErr> {
        let txid = hash.to_hex();
        let tip = self.chain.tip();
        if let Some(rec) = self.view(|v| v.rec(&txid))? {
            return self.view(|v| {
                let (tx, coins, conf) = self.confirmed(v, &txid, &rec)?;
                v.populate(&tx, coins.as_deref(), conf.height, tip, Some(&conf), Some(&rec), pop)
            });
        }
        let Some(tx) = self.chain.mempool().into_iter().find(|t| t.txid == *hash) else { return Err(code_err(MP_TX_NOT_FOUND)) };
        // die Muenzen ausserhalb der Lese-Transaktion: der Index liest in derselben LMDB-Umgebung (ohne NO_TLS)
        let coins: Option<Vec<(Vec<u8>, u64)>> = self.resolve(&tx, &[]).map(|v| v.into_iter().map(|c| (c.script, c.value)).collect());
        self.view(|v| v.populate(&tx, coins.as_deref(), tip, tip, None, None, pop))
    }

    fn getsto(&self, p: &[Value]) -> Res {
        arity("omni_getsto", p, 1, 2, "\"txid\" \"recipientfilter\"")?;
        let hash = parse_hash(arg(p, 0), "txid")?;
        let filter = if p.len() > 1 {
            let s = get_str(arg(p, 1))?;
            if s == "*" { "*".to_string() } else { self.addr(arg(p, 1))? }
        } else {
            String::new()
        };
        single(self.transaction(&hash, &Pop { filter: "", extended: Some(&filter), wallet: None }))
    }

    /// omni_listtransactions: die Adresse ist die Wallet (Absender, Empfaenger, Eingaenge/Ausgaenge, STO-Empfaenge:
    /// Schluessel `w`), dazu ihre unbestaetigten Omni-Transaktionen als Block 9999999 ganz oben
    fn listtransactions(&self, p: &[Value]) -> Res {
        arity("omni_listtransactions", p, 0, 5, "\"address\" count skip startblock endblock")?;
        // ohne Wallet ist die Adresse Pflicht (statt "*")
        let addr = self.addr(arg(p, 0))?;
        let count = if p.len() > 1 { get_i64(arg(p, 1))? } else { 10 };
        if count < 0 {
            return Err((INVALID_PARAMETER, "Negative count".into()));
        }
        let from = if p.len() > 2 { get_i64(arg(p, 2))? } else { 0 };
        if from < 0 {
            return Err((INVALID_PARAMETER, "Negative from".into()));
        }
        let start = if p.len() > 3 { get_i64(arg(p, 3))? } else { 0 };
        if start < 0 {
            return Err((INVALID_PARAMETER, "Negative start block".into()));
        }
        let end = if p.len() > 4 { get_i64(arg(p, 4))? } else { 999_999_999 };
        if end < 0 {
            return Err((INVALID_PARAMETER, "Negative end block".into()));
        }
        let tip = self.chain.tip();
        let pop = Pop { filter: "", extended: None, wallet: Some(&addr) };
        // (Block, Stelle) -> Eintrag; unbestaetigt: Block 9999999, Stelle = Platz im Mempool
        enum Item {
            Confirmed(String),
            Pending(Tx, Option<Vec<(Vec<u8>, u64)>>),
        }
        let mut items: BTreeMap<(i64, i64), Item> = BTreeMap::new();
        self.view(|v| {
            for (k, val) in v.prefix(&state::k_history_pre(&addr))? {
                let n = k.len();
                if n < 8 {
                    continue;
                }
                let h = u32::from_be_bytes(k[n - 8..n - 4].try_into().unwrap()) as i64;
                let i = u32::from_be_bytes(k[n - 4..].try_into().unwrap()) as i64;
                if h < start || h > end {
                    continue;
                }
                items.insert((h, i), Item::Confirmed(state::text(&val)));
            }
            Ok(())
        })?;
        if (start..=end).contains(&9_999_999) {
            for (pos, (tx, coins)) in self.pending().into_iter().enumerate() {
                let mine = match coins.as_deref().map(|c| parse_tx(self.net, &tx, Some(c), tip)) {
                    Some(Ok(Dec::Omni { f, .. })) => f.sender == addr,
                    _ => false,
                };
                if mine {
                    items.insert((9_999_999, pos as i64), Item::Pending(tx, coins));
                }
            }
        }
        let mut out = Vec::new();
        let (mut count, mut from) = (count, from);
        for (_, item) in items.into_iter().rev() {
            if from <= 0 && count > 0 {
                let r = match item {
                    Item::Confirmed(txid) => self.view(|v| {
                        let Some(rec) = v.rec(&txid)? else { return Err(code_err(MP_TX_NOT_FOUND)) };
                        let (tx, coins, conf) = self.confirmed(v, &txid, &rec)?;
                        v.populate(&tx, coins.as_deref(), conf.height, tip, Some(&conf), Some(&rec), &pop)
                    }),
                    Item::Pending(tx, coins) => self.view(|v| v.populate(&tx, coins.as_deref(), tip, tip, None, None, &pop)),
                };
                if let Ok(o) = r {
                    out.push(o);
                    count -= 1;
                }
            }
            from -= 1;
        }
        Ok(json!(out))
    }

    fn listblocktransactions(&self, p: &[Value]) -> Res {
        arity("omni_listblocktransactions", p, 1, 1, "index")?;
        let h = get_int(arg(p, 0))?;
        if h < 0 || self.chain.tip() < h as u32 {
            return Err((INVALID_PARAMETER, "Block height is out of range".into()));
        }
        self.view(|v| Ok(json!(v.block_txs(h as u32)?)))
    }

    fn listblockstransactions(&self, p: &[Value]) -> Res {
        arity("omni_listblockstransactions", p, 2, 2, "firstblock lastblock")?;
        let first = get_int(arg(p, 0))? as i64;
        let last = get_int(arg(p, 1))? as i64;
        self.view(|v| {
            let mut txs: Vec<String> = Vec::new();
            for (k, val) in v.prefix(b"h")? {
                let Some(h) = k.get(1..5).map(|b| u32::from_be_bytes(b.try_into().unwrap()) as i64) else { continue };
                if h >= first && h <= last {
                    txs.extend(serde_json::from_slice::<Vec<String>>(&val).unwrap_or_default());
                }
            }
            // std::set<uint256>
            txs.sort_by_key(|t| uint256_order(t));
            txs.dedup();
            Ok(json!(txs))
        })
    }

    fn listpendingtransactions(&self, p: &[Value]) -> Res {
        arity("omni_listpendingtransactions", p, 0, 1, "\"address\"")?;
        let filter = parse_address_or_empty(self.net, self.chain.params(), arg(p, 0))?;
        let tip = self.chain.tip();
        let pop = Pop { filter: &filter, extended: None, wallet: None };
        let mut out = Vec::new();
        for (tx, coins) in self.pending() {
            if let Ok(o) = self.view(|v| v.populate(&tx, coins.as_deref(), tip, tip, None, None, &pop)) {
                out.push(o);
            }
        }
        Ok(json!(out))
    }

    fn getcrowdsale(&self, p: &[Value]) -> Res {
        arity("omni_getcrowdsale", p, 1, 2, "propertyid verbose")?;
        let prop = parse_property_id(arg(p, 0))?;
        let verbose = if p.len() > 1 { get_bool(arg(p, 1))? } else { false };
        self.view(|v| {
            v.require_existing(prop)?;
            let sp = v.require_sp(prop)?;
            if sp["fixed"].as_bool() == Some(true) || sp["manual"].as_bool() == Some(true) {
                return Err((INVALID_PARAMETER, "Property identifier does not refer to a crowdsale".into()));
            }
            let active = v.crowd_active(prop)?;
            let start = self.start_time(&sp);
            let desired = sp["property_desired"].as_u64().unwrap_or(0) as u32;
            let prop_type: u16 = if v.divisible(prop)? { 2 } else { 1 };
            let desired_type: u16 = if v.divisible(desired)? { 2 } else { 1 };
            let (mut raised, mut issuer_tokens) = (0i64, 0i64);
            let mut sorted: BTreeMap<String, Value> = BTreeMap::new();
            for (txid, x) in v.history(prop)? {
                let at = |i: usize| x[i].as_i64().unwrap_or(0);
                raised = raised.wrapping_add(at(0));
                issuer_tokens = issuer_tokens.wrapping_add(at(3));
                let o = json!({"txid": txid, "amountsent": fmt_by_type(at(0), desired_type), "participanttokens": fmt_by_type(at(2), prop_type), "issuertokens": fmt_by_type(at(3), prop_type)});
                sorted.insert(format!("{}-{txid}", at(1)), o);
            }
            let close_early = sp["close_early"].as_bool() == Some(true);
            let max_tokens = sp["max_tokens"].as_bool() == Some(true);
            let mut o = Map::new();
            o.insert("propertyid".into(), json!(prop));
            o.insert("name".into(), sp["name"].clone());
            o.insert("active".into(), json!(active));
            o.insert("issuer".into(), sp["issuer"].clone());
            o.insert("propertyiddesired".into(), json!(desired));
            o.insert("tokensperunit".into(), json!(v.fmt_mp(prop, sp["num_tokens"].as_i64().unwrap_or(0))?));
            o.insert("earlybonus".into(), json!(sp["early_bird"].as_u64().unwrap_or(0)));
            o.insert("percenttoissuer".into(), json!(sp["percentage"].as_u64().unwrap_or(0)));
            o.insert("starttime".into(), json!(start));
            o.insert("deadline".into(), json!(sp["deadline"].as_i64().unwrap_or(0)));
            o.insert("amountraised".into(), json!(v.fmt_mp(desired, raised)?));
            o.insert("tokensissued".into(), json!(v.fmt_mp(prop, v.total_tokens(prop)?)?));
            o.insert("issuerbonustokens".into(), json!(v.fmt_mp(prop, issuer_tokens)?));
            o.insert("addedissuertokens".into(), json!(v.fmt_mp(prop, sp["missed_tokens"].as_i64().unwrap_or(0))?));
            if !active {
                o.insert("closedearly".into(), json!(close_early));
                o.insert("maxtokens".into(), json!(max_tokens));
            }
            if close_early {
                o.insert("endedtime".into(), json!(sp["time_closed"].as_i64().unwrap_or(0)));
            }
            if close_early && !max_tokens {
                o.insert("closetx".into(), json!(sp["txid_close"].as_str().map(String::from).unwrap_or_else(|| "0".repeat(64))));
            }
            if verbose {
                o.insert("participanttransactions".into(), json!(sorted.into_values().collect::<Vec<_>>()));
            }
            Ok(Value::Object(o))
        })
    }

    /// Die Blockzeit des Blocks mit der Anlage-Transaktion (-1, wenn es ihn nicht gibt)
    fn start_time(&self, sp: &Value) -> i64 {
        sp["creation_height"].as_u64().and_then(|h| self.chain.block_id(h as u32)).map_or(-1, |x| x.1 as i64)
    }

    fn getactivecrowdsales(&self, _p: &[Value]) -> Res {
        self.view(|v| {
            // my_crowds ist nach Herausgeber geordnet (std::map), wie `c`
            let mut out = Vec::new();
            for (_, c) in v.crowds()? {
                let prop = c["property"].as_u64().unwrap_or(0) as u32;
                let Some(sp) = v.property(prop)? else { continue };
                out.push(json!({
                    "propertyid": prop,
                    "name": sp["name"],
                    "issuer": sp["issuer"],
                    "propertyiddesired": sp["property_desired"].as_u64().unwrap_or(0),
                    "tokensperunit": v.fmt_mp(prop, sp["num_tokens"].as_i64().unwrap_or(0))?,
                    "earlybonus": sp["early_bird"].as_u64().unwrap_or(0),
                    "percenttoissuer": sp["percentage"].as_u64().unwrap_or(0),
                    "starttime": self.start_time(&sp),
                    "deadline": sp["deadline"].as_i64().unwrap_or(0),
                }));
            }
            Ok(json!(out))
        })
    }

    fn getgrants(&self, p: &[Value]) -> Res {
        arity("omni_getgrants", p, 1, 1, "propertyid")?;
        let prop = parse_property_id(arg(p, 0))?;
        self.view(|v| {
            v.require_existing(prop)?;
            let sp = v.require_sp(prop)?;
            if sp["fixed"].as_bool() == Some(true) || sp["manual"].as_bool() != Some(true) {
                return Err((INVALID_PARAMETER, "Property identifier does not refer to a managed property".into()));
            }
            let mut hist = v.history(prop)?;
            // historicalData ist eine std::map<uint256, ...>
            hist.sort_by_key(|(t, _)| uint256_order(t));
            let mut list = Vec::new();
            for (txid, x) in hist {
                let (g, r) = (x[0].as_i64().unwrap_or(0), x[1].as_i64().unwrap_or(0));
                if g > 0 {
                    list.push(json!({"txid": txid, "grant": v.fmt_mp(prop, g)?}));
                }
                if r > 0 {
                    list.push(json!({"txid": txid, "revoke": v.fmt_mp(prop, r)?}));
                }
            }
            Ok(json!({
                "propertyid": prop,
                "name": sp["name"],
                "issuer": sp["issuer"],
                "creationtxid": sp["txid"],
                "totaltokens": v.fmt_mp(prop, v.total_tokens(prop)?)?,
                "issuances": list,
            }))
        })
    }

    fn getactivedexsells(&self, p: &[Value]) -> Res {
        arity("omni_getactivedexsells", p, 0, 1, "\"address\"")?;
        let filter = parse_address_or_empty(self.net, self.chain.params(), arg(p, 0))?;
        let tip = self.chain.tip() as i64;
        self.view(|v| {
            let mut offers: Vec<(String, Value)> = Vec::new();
            for (_, val) in v.prefix(b"d")? {
                let o: Value = serde_json::from_slice(&val).unwrap_or(Value::Null);
                let seller = o["seller"].as_str().unwrap_or_default().to_string();
                // my_offers: std::map nach "Verkaeufer-Property"
                offers.push((format!("{seller}-{}", o["property"]), o));
            }
            offers.sort_by(|a, b| a.0.cmp(&b.0));
            let accepts: Vec<(String, Value)> = v
                .prefix(b"a")?
                .into_iter()
                .map(|(_, val)| serde_json::from_slice::<Value>(&val).unwrap_or(Value::Null))
                .map(|a| (format!("{}-{}+{}", a["seller"].as_str().unwrap_or_default(), a["property"], a["buyer"].as_str().unwrap_or_default()), a))
                .collect::<BTreeMap<_, _>>()
                .into_iter()
                .collect();
            let mut out = Vec::new();
            for (_, o) in offers {
                let seller = o["seller"].as_str().unwrap_or_default();
                if !filter.is_empty() && seller != filter {
                    continue;
                }
                let prop = o["property"].as_u64().unwrap_or(0) as u32;
                let txid = o["txid"].as_str().unwrap_or_default();
                let (amount, desired) = (o["amount"].as_i64().unwrap_or(0), o["desired"].as_i64().unwrap_or(0));
                let t = v.tally(seller, prop)?.unwrap_or([0; 4]);
                let (available, accepted) = (t[state::SELLOFFER], t[state::ACCEPT]);
                let mut unit = 0.0f64;
                if amount > 0 && desired > 0 {
                    unit = desired as f64 / amount as f64;
                    if !v.divisible(prop)? {
                        unit /= 100_000_000.0;
                    }
                }
                let unit_price = (unit * 100_000_000.0).abs().round() as u64 as i64;
                let time_limit = o["time_limit"].as_i64().unwrap_or(0);
                let mut matched = Vec::new();
                for (combo, a) in &accepts {
                    if a["offer_txid"].as_str() != Some(txid) {
                        continue;
                    }
                    let buyer = combo.split_once('+').map_or("", |x| x.1);
                    let block = a["block"].as_i64().unwrap_or(0);
                    let remaining = a["remaining"].as_i64().unwrap_or(0);
                    matched.push(json!({
                        "buyer": buyer,
                        "block": block,
                        "blocksleft": block + time_limit - tip,
                        "amount": v.fmt_mp(prop, remaining)?,
                        "amounttopay": fmt_div(desired_btc(a["offer_amount"].as_i64().unwrap_or(0), a["offer_desired"].as_i64().unwrap_or(0), remaining)),
                    }));
                }
                out.push(json!({
                    "txid": txid,
                    "propertyid": prop,
                    "seller": seller,
                    "amountavailable": v.fmt_mp(prop, available)?,
                    "litecoindesired": fmt_div(desired_btc(amount, desired, available)),
                    "unitprice": fmt_div(unit_price),
                    "timelimit": time_limit,
                    "minimumfee": fmt_div(o["min_fee"].as_i64().unwrap_or(0)),
                    "amountaccepted": v.fmt_mp(prop, accepted)?,
                    "accepts": matched,
                }));
            }
            Ok(json!(out))
        })
    }

    fn require_nft(v: &View, prop: u32) -> Result<(), RpcErr> {
        v.require_existing(prop)?;
        let sp = v.require_sp(prop)?;
        if sp["unique"].as_bool() != Some(true) {
            return Err((INVALID_PARAMETER, "Property identifier does not refer to a non-fungible property".into()));
        }
        Ok(())
    }

    fn getnonfungibletokens(&self, p: &[Value]) -> Res {
        arity("omni_getnonfungibletokens", p, 1, 2, "\"address\" propertyid")?;
        let addr = self.addr(arg(p, 0))?;
        self.view(|v| {
            let mut prop = 0u32;
            if !arg(p, 1).is_null() {
                prop = parse_property_id(arg(p, 1))?;
                Self::require_nft(v, prop)?;
            }
            let mut map: BTreeMap<u32, Vec<Value>> = BTreeMap::new();
            for (id, s, e, owner) in v.nft_all_owner_ranges()? {
                if owner != addr || (prop != 0 && prop != id) {
                    continue;
                }
                map.entry(id).or_default().push(json!({"tokenstart": s, "tokenend": e, "amount": e.wrapping_sub(s).wrapping_add(1)}));
            }
            Ok(json!(map.into_iter().map(|(id, t)| json!({"propertyid": id, "tokens": t})).collect::<Vec<_>>()))
        })
    }

    fn getnonfungibletokenranges(&self, p: &[Value]) -> Res {
        arity("omni_getnonfungibletokenranges", p, 1, 1, "propertyid")?;
        let prop = parse_property_id(arg(p, 0))?;
        self.view(|v| {
            Self::require_nft(v, prop)?;
            let list: Vec<Value> = v
                .nft_ranges(prop, crate::nft::RANGE)?
                .into_iter()
                .map(|(s, e, a)| json!({"address": a, "tokenstart": s, "tokenend": e, "amount": e.wrapping_sub(s).wrapping_add(1)}))
                .collect();
            Ok(json!(list))
        })
    }

    fn getnonfungibletokendata(&self, p: &[Value]) -> Res {
        arity("omni_getnonfungibletokendata", p, 1, 3, "propertyid tokenidstart tokenidend")?;
        let prop = parse_property_id(arg(p, 0))?;
        self.view(|v| {
            Self::require_nft(v, prop)?;
            let ranges = v.nft_ranges(prop, crate::nft::RANGE)?;
            let Some(last) = ranges.last().map(|x| x.1) else { return Ok(Value::Null) };
            let mut start: i64 = 1;
            let mut end = last;
            if !arg(p, 1).is_null() {
                start = get_int(arg(p, 1))? as i64;
                if start < 1 {
                    start = 1;
                } else if start > end {
                    start = end;
                }
                if arg(p, 2).is_null() {
                    end = start;
                }
            }
            if !arg(p, 2).is_null() {
                end = get_int(arg(p, 2))? as i64;
                if end < start {
                    end = start;
                } else if end > last {
                    end = last;
                }
            }
            let mut out = Vec::new();
            let mut i = start;
            while i <= end {
                out.push(json!({
                    "index": i,
                    "owner": v.nft_value(prop, i, crate::nft::RANGE)?,
                    "grantdata": v.nft_value(prop, i, crate::nft::GRANT)?,
                    "issuerdata": v.nft_value(prop, i, crate::nft::ISSUER)?,
                    "holderdata": v.nft_value(prop, i, crate::nft::HOLDER)?,
                }));
                i += 1;
            }
            Ok(json!(out))
        })
    }

    fn getactivations(&self, p: &[Value]) -> Res {
        arity("omni_getactivations", p, 0, 0, "")?;
        self.view(|v| {
            let a = v.act()?;
            let list = |k: &str| -> Vec<Value> {
                a[k].as_array()
                    .cloned()
                    .unwrap_or_default()
                    .iter()
                    .map(|x| json!({"featureid": x["feature"], "featurename": x["name"], "activationblock": x["block"], "minimumversion": x["min_version"]}))
                    .collect()
            };
            Ok(json!({"pendingactivations": list("pending"), "completedactivations": list("completed")}))
        })
    }

    fn getcurrentconsensushash(&self, p: &[Value]) -> Res {
        arity("omni_getcurrentconsensushash", p, 0, 0, "")?;
        let block = self.chain.tip();
        let hash = self.chain.block_id(block).map(|x| x.0).unwrap_or_default();
        let ch = self.sink.consensus_hash().map_err(db)?;
        Ok(json!({"block": block, "blockhash": hash, "consensushash": ch}))
    }

    fn getbalanceshash(&self, p: &[Value]) -> Res {
        arity("omni_getbalanceshash", p, 1, 1, "propertyid")?;
        let prop = parse_property_id(arg(p, 0))?;
        let block = self.chain.tip();
        let hash = self.chain.block_id(block).map(|x| x.0).unwrap_or_default();
        self.view(|v| {
            v.require_existing(prop)?;
            use sha2::{Digest, Sha256};
            let mut h = Sha256::new();
            // nach Adresse (std::map), nur diese Property, ohne leere (GenerateConsensusString)
            for (addr, id, t) in v.tallies()? {
                if id != prop || (t[0] == 0 && t[1] == 0 && t[2] == 0) {
                    continue;
                }
                h.update(format!("{addr}|{id}|{}|{}|{}", t[0], t[1], t[2]).as_bytes());
            }
            let d = h.finalize();
            let bh: String = d.iter().rev().map(|b| format!("{b:02x}")).collect();
            Ok(json!({"block": block, "blockhash": hash, "propertyid": prop, "balanceshash": bh}))
        })
    }

    fn parse_raw(&self, v: &Value) -> Result<Option<Tx>, RpcErr> {
        if v.is_null() || get_str(v)?.is_empty() {
            return Ok(None);
        }
        let s = get_str(v)?;
        let bad = || (DESERIALIZATION_ERROR, "Transaction deserialization failed".to_string());
        if !is_hex(s) {
            return Err(bad());
        }
        Tx::parse_with(&from_hex(s), &self.chain.params().format).map(Some).map_err(|_| bad())
    }

    /// ParsePrevTxs: [{txid, vout, scriptPubKey, value}]
    fn parse_prevtxs(&self, v: &Value) -> Result<Vec<(Hash256, u32, Coin)>, RpcErr> {
        let list = v.as_array().ok_or((MISC_ERROR, "JSON value is not an array as expected".to_string()))?;
        let mut out = Vec::new();
        for x in list {
            if !x.is_object() {
                return Err((DESERIALIZATION_ERROR, "expected object with {\"txid\",\"vout\",\"scriptPubKey\",\"value\":n.nnnnnnnn}".into()));
            }
            let txid = parse_hash(&x["txid"], "txid")?;
            let vout = get_int(&x["vout"])?;
            if vout < 0 {
                return Err((DESERIALIZATION_ERROR, "Vout index must be positive".into()));
            }
            let value = amount_from_value(&x["value"])?;
            let script = parse_hex(&x["scriptPubKey"], "scriptPubKey")?;
            out.push((txid, vout as u32, Coin { value, height: 0, coinbase: false, pegout: false, script }));
        }
        Ok(out)
    }

    /// omni_decodetransaction "rawtx" ( "prevtxs" height ): unbestaetigt gelesen (ohne "valid"/"block")
    fn decodetransaction(&self, p: &[Value]) -> Res {
        arity("omni_decodetransaction", p, 1, 3, "\"rawtx\" ( \"prevtxs\" height )")?;
        let tx = self.parse_raw(arg(p, 0))?;
        let given = if p.len() > 1 { self.parse_prevtxs(arg(p, 1))? } else { Vec::new() };
        let mut height = if p.len() > 2 { get_int(arg(p, 2))? } else { 0 };
        if height == 0 {
            height = self.chain.tip() as i32;
        }
        let Some(tx) = tx else { return Err(populate_failure(MP_TX_IS_NOT_OMNI_PROTOCOL)) };
        single(self.decoded(&tx, &given, height.max(0) as u32).map(|x| x.0))
    }

    /// Lesen wie omni_decodetransaction (Eingaenge: gegeben, Mempool, Index, sonst die gemerkten `I`): (Objekt, Eingaenge)
    fn decoded(&self, tx: &Tx, given: &[(Hash256, u32, Coin)], height: u32) -> Result<(Value, Option<Vec<Coin>>), RpcErr> {
        let tip = self.chain.tip();
        let coins = self.resolve(tx, given);
        self.view(|v| {
            let pairs: Option<Vec<(Vec<u8>, u64)>> = match &coins {
                Some(c) => Some(c.iter().map(|c| (c.script.clone(), c.value)).collect()),
                None => v.stored_inputs(&tx.txid.to_hex())?,
            };
            // GetNonFungibleGrant liest den zugeteilten NFT-Bereich auch hier per txid aus der Liste (rpctxobject.cpp 566-573):
            // eine schon bestaetigte Zuteilung zeigt ihren Bereich. Alles andere am Eintrag gilt nur mit Bestaetigung.
            let rec = v.rec(&tx.txid.to_hex())?;
            let o = v.populate(tx, pairs.as_deref(), height, tip, None, rec.as_ref(), &POP)?;
            Ok((o, coins))
        })
    }

    /// omni_getpayload "txid": die Nutzlast einer Omni-Transaktion (bestaetigt oder im Mempool)
    fn getpayload(&self, p: &[Value]) -> Res {
        arity("omni_getpayload", p, 1, 1, "\"txid\"")?;
        let hash = parse_hash(arg(p, 0), "txid")?;
        let txid = hash.to_hex();
        let tip = self.chain.tip();
        let (tx, coins, height) = match self.view(|v| v.rec(&txid))? {
            Some(rec) => {
                let (tx, coins, conf) = self.view(|v| self.confirmed(v, &txid, &rec))?;
                (tx, coins, conf.height)
            }
            None => {
                let Some(tx) = self.chain.mempool().into_iter().find(|t| t.txid == hash) else { return Err(populate_failure(MP_TX_NOT_FOUND)) };
                let coins = self.resolve(&tx, &[]).map(|v| v.into_iter().map(|c| (c.script, c.value)).collect());
                (tx, coins, tip)
            }
        };
        match parse_tx(self.net, &tx, coins.as_deref(), height) {
            Ok(Dec::Omni { f, .. }) => Ok(json!({"payload": hex(&f.payload), "payloadsize": f.payload.len()})),
            // eine DEx-Zahlung (Class A ohne Paket) hat keine Nutzlast
            Ok(Dec::DexPayment) => Ok(json!({"payload": "", "payloadsize": 0})),
            Err(_) => Err(populate_failure(MP_TX_IS_NOT_OMNI_PROTOCOL)),
        }
    }

    /// omni_dryrun "rawtx": omni_decodetransaction + "valid", "invalidreason", "code" aus der echten Logik (OmniSink::
    /// dry_run) auf dem Block nach dem Index; davor die Omni-Transaktionen desselben Absenders aus dem Mempool (in ihrer
    /// Reihenfolge, ohne diese selbst). Unsignierte Eingaenge sind recht: geprueft werden keine Skripte.
    fn dryrun(&self, p: &[Value]) -> Res {
        arity("omni_dryrun", p, 1, 1, "\"rawtx\"")?;
        let tx = self.parse_raw(arg(p, 0))?.ok_or_else(|| populate_failure(MP_TX_IS_NOT_OMNI_PROTOCOL))?;
        let tip = self.chain.tip();
        let (mut obj, coins) = single(self.decoded(&tx, &[], tip))?;
        let Some(coins) = coins else { return Err(populate_failure(MP_RPC_DECODE_INPUTS_MISSING)) };
        let sender = obj["sendingaddress"].as_str().unwrap_or_default().to_string();
        // die eigenen unbestaetigten davor; ihre Eingaenge aus Mempool/Index bzw. aus den fruheren der Liste
        let mut txs: Vec<Tx> = Vec::new();
        let mut spent: Vec<Vec<Coin>> = Vec::new();
        let mut given: Vec<(Hash256, u32, Coin)> = Vec::new();
        for (t, c) in self.pending() {
            if t.txid == tx.txid {
                continue;
            }
            let mine = matches!(c.as_deref().map(|c| parse_tx(self.net, &t, Some(c), tip)), Some(Ok(Dec::Omni { ref f, .. })) if f.sender == sender);
            if !mine {
                continue;
            }
            let Some(cs) = self.resolve(&t, &given) else { continue };
            for (n, o) in t.outputs.iter().enumerate() {
                given.push((t.txid, n as u32, Coin { value: o.value, height: u32::MAX, coinbase: false, pegout: false, script: o.script_pubkey.clone() }));
            }
            spent.push(cs);
            txs.push(t);
        }
        txs.push(tx.clone());
        spent.push(coins);
        let (_, tip_time) = self.chain.block_id(tip).unwrap_or_default();
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as u32);
        let block = synthetic_block(txs, tip_time.max(now));
        let recs = self.sink.dry_run(&block, tip + 1, &spent).map_err(|e| (IN_WARMUP, e))?;
        let txid = tx.txid.to_hex();
        let (valid, code) = match recs.iter().find(|(t, _)| *t == txid) {
            Some((_, r)) => (r["valid"].as_bool() == Some(true), r["code"].as_i64().unwrap_or(0)),
            // nicht verbucht (z.B. unlesbare Nutzlast, -9002 im C++)
            None => (false, -9002),
        };
        obj["valid"] = json!(valid);
        obj["invalidreason"] = json!(if valid { "" } else { error_str(code) });
        obj["code"] = json!(code);
        Ok(obj)
    }
}

/// AmountFromValue (rpc/server.cpp): eine Zahl in LTC, hoechstens 8 Stellen, im Bereich
fn amount_from_value(v: &Value) -> Result<u64, RpcErr> {
    let s = match v {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        _ => return Err((TYPE_ERROR, "Amount is not a number or string".into())),
    };
    let (int, frac) = s.split_once('.').unwrap_or((&s, ""));
    let ok = !int.is_empty() && int.bytes().all(|c| c.is_ascii_digit()) && frac.len() <= 8 && frac.bytes().all(|c| c.is_ascii_digit());
    if !ok {
        return Err((TYPE_ERROR, "Invalid amount".into()));
    }
    let n: u64 = int.parse::<u64>().ok().and_then(|i| i.checked_mul(100_000_000)).and_then(|i| i.checked_add(format!("{frac:0<8}").parse::<u64>().ok()?)).ok_or((TYPE_ERROR, "Amount out of range".to_string()))?;
    if n > 84_000_000 * 100_000_000 {
        return Err((TYPE_ERROR, "Amount out of range".into()));
    }
    Ok(n)
}

/// Ein Block nur fuer die Logik (Trockenlauf): Kopf mit dieser Zeit, ohne Coinbase
pub fn synthetic_block(txs: Vec<Tx>, time: u32) -> Block {
    let mut header = arcade_chain::Header::parse(&[0u8; 80]);
    header.time = time;
    Block { id: Hash256::ZERO, header, auxpow: None, txs, sig: None, extra: Vec::new() }
}

