//! OmniLite auf der Arcade-Seite, NUR Litecoin-Testnet (tLTC). Plan /state/log/omni-ui-plan-2026-12-06.md (v3,
//! freigegeben 2026-12-06: "alle OmniLite-Funktionen auf der Website").
//!
//! chaind (ltc-Modul) beantwortet am Share-Port von ltctest die Lese-Methoden von OmniLite (gleiche Namen, Parameter und
//! Antworten), alle omni_createpayload_* (-> Nutzlast hex) und dazu `omni_dryrun rawtxhex` (wie omni_decodetransaction
//! plus "valid", "invalidreason", "code": die Index-Logik auf einer Kopie des aktuellen Stands, nichts gespeichert).
//!
//! Hier:
//!   * `/api/omni/q`      duenne Weiterleitung der Lese-Methoden (nur die aus der Liste READ)
//!   * `/api/omni/wallet` Token der Wallet-Adressen: Guthaben, reserviert, eingefroren und - wie OmniLite (PendingAdd,
//!                        GetAvailableTokenBalance) - die eigenen unbestaetigten Ausgaenge vom Verfuegbaren abgezogen
//!   * `/api/omni/offer`  ein Angebot fuer JEDE Sende-Funktion von OmniLite 0.18.1 (rpctx.cpp): zuerst die Pruefungen
//!                        von OmniLite (rpcvalues.cpp/rpcrequirements.cpp, gleiche englische Meldungen), dann die Nutzlast
//!                        von chaind (omni_createpayload_*), dann die Transaktion wie OmniLite sie baut, dann omni_dryrun:
//!                        ungueltig -> kein Angebot, mit dem Grund. Das Angebot liegt wie bei /api/chainpay in app.offers;
//!                        der Browser signiert, gesendet wird ueber /api/chainsend (prueft: genau dieses Angebot).
//!
//! Aufbau der Transaktion (Class C) wie OmniLite:
//!   * WalletTxBuilder (omni_send und alle anderen): [OP_RETURN "omni"+Nutzlast (0), Referenz an den Empfaenger
//!     (referenceamount oder OmniGetDustThreshold), Wechselgeld an den Absender]. Core setzt das Wechselgeld an eine
//!     ZUFAELLIGE Stelle (nChangePosInOut = -1); hier steht es immer zuletzt (eine der moeglichen Formen, fuer die
//!     Referenz-Regel gleich: die erste Ausgabe an den Absender zaehlt als Wechselgeld).
//!   * CreateFundedTransaction (omni_funded_send/_sendall): ALLE Muenzen des Absenders zuerst, dann Muenzen der
//!     Gebuehren-Adresse, bis es reicht; Ausgaenge [Wechselgeld an die Gebuehren-Adresse (zuerst), OP_RETURN, Referenz
//!     (nur wenn Empfaenger != Gebuehren-Adresse)]. So hat es omnilite-standalone/src/nodewallet.cpp nachgebaut.
//!   * omni_senddexpay: [Exodus (OmniGetDustThreshold), Verkaeufer (Betrag), Wechselgeld an den Kaeufer]. Auf tLTC ist
//!     Exodus eine P2SH-Adresse, Class A (und damit DEx-Zahlungen) sieht OmniLite dort NIE - der Trockenlauf lehnt ab.
//!   * Nutzlast > Class-C-Grenze: OmniLite nimmt dann Class B (Multisig), die auf tLTC nie gesehen wird -> hier abgelehnt.
//!   * Staub: OmniGetDustThreshold = GetDustThreshold(minRelayTxFee 1000 sat/kB) x 30 (P2PKH 5460, P2SH 5400).
//!   * Gebuehr: wie /api/chainpay (der Browser baut mit 0, signiert, misst vByte und baut mit vByte x Satz + 1 neu);
//!     omni_senddexaccept: mindestens die "minimumfee" des Angebots (WalletTxBuilder min_fee).

use super::*;
use arcade_chain::params::{ChainParams, BITCOIN_TEST4, LITECOIN_TEST};

/// One Omni network the page serves (user 2026-12-11: Omnilayer also on tBTC)
pub struct Site {
    pub net: &'static str,
    /// unit of the chain's coin in texts ("tLTC") and its plain name ("LTC")
    pub unit: &'static str,
    pub coin: &'static str,
    /// the Omni implementation whose rules chaind follows there (in messages)
    pub engine: &'static str,
    /// Exodus address (chaind omni/src/params.rs)
    pub exodus: &'static str,
    /// FEATURE_FREEDEX active (RequirePrimaryToken off)
    pub freedex: bool,
    /// Class B possible (Exodus P2PKH); the page builds Class C only either way
    pub exodus_p2pkh: bool,
    pub hrp: &'static str,
    pub params: &'static ChainParams,
}

/// OmniLite on Litecoin testnet (Exodus P2SH: Class C only; FREEDEX_FEATURE_BLOCK = 0)
pub const LTCTEST: Site = Site { net: "ltctest", unit: "tLTC", coin: "LTC", engine: "OmniLite", exodus: "QeVAq4mudsSSvyM6mBkd7cUuPsgBBrLq83",
    freedex: true, exodus_p2pkh: false, hrp: "tltc1", params: &LITECOIN_TEST };
/// Our open Omni on Bitcoin testnet4 (chaind OMNI_BTCTEST4: Omni Core rules, from block 164,000; FreeDex at 999,999)
pub const BTCTEST: Site = Site { net: "btctest", unit: "tBTC", coin: "BTC", engine: "Omni Core", exodus: "msAELzWWnMGAAJ5PKuoYwTjyBZt4rmD7pT",
    freedex: false, exodus_p2pkh: true, hrp: "tb1", params: &BITCOIN_TEST4 };
pub const SITES: &[&Site] = &[&LTCTEST, &BTCTEST];

thread_local! {
    static SITE: std::cell::Cell<&'static Site> = const { std::cell::Cell::new(&LTCTEST) };
}
/// The site of this request
pub fn site() -> &'static Site {
    SITE.with(|s| s.get())
}
/// Run `f` for the site of `net`
pub fn with_site<T>(net: &str, f: impl FnOnce() -> T) -> Option<T> {
    let s = SITES.iter().find(|s| s.net == net)?;
    let old = SITE.with(|c| c.replace(s));
    let r = f();
    SITE.with(|c| c.set(old));
    Some(r)
}

const OMNI_MARKER: &[u8] = b"omni";
/// nMaxDatacarrierBytes = MAX_OP_RETURN_RELAY (script/standard.h)
const MAX_DATACARRIER: usize = 83;
/// RequireSaneReferenceAmount: hoechstens 0.01 LTC
const MAX_REFERENCE: i64 = (COIN / 100) as i64;

/// Lese-Methoden, die die Seite durchreichen darf (Schnittstelle chaind -> Admin, Plan v3)
const READ: &[&str] = &[
    "omni_getinfo", "omni_getbalance", "omni_getallbalancesforaddress", "omni_getallbalancesforid", "omni_getproperty",
    "omni_listproperties", "omni_gettransaction", "omni_listtransactions", "omni_listblocktransactions",
    "omni_listblockstransactions", "omni_listpendingtransactions", "omni_getcrowdsale", "omni_getactivecrowdsales",
    "omni_getgrants", "omni_getsto", "omni_getactivedexsells", "omni_getnonfungibletokens", "omni_getnonfungibletokenranges",
    "omni_getnonfungibletokendata", "omni_getactivations", "omni_getcurrentconsensushash", "omni_getbalanceshash",
    "omni_decodetransaction", "omni_getpayload",
];

/// Die Sende-Funktionen (Name ohne "omni_send"/"omni_") -> Transaktionstyp (type_int)
pub const FUNCTIONS: &[(&str, u64)] = &[
    ("send", 0), ("funded_send", 0), ("sendall", 4), ("funded_sendall", 4), ("sendnonfungible", 5),
    ("setnonfungibledata", 201), ("sto", 3), ("issuancefixed", 50), ("issuancemanaged", 54), ("issuancecrowdsale", 51),
    ("closecrowdsale", 53), ("grant", 55), ("revoke", 56), ("changeissuer", 70), ("enablefreezing", 71),
    ("disablefreezing", 72), ("freeze", 185), ("unfreeze", 186), ("anydata", 200), ("dexsell", 20), ("newdexorder", 20),
    ("updatedexorder", 20), ("canceldexorder", 20), ("dexaccept", 22), ("dexpay", u64::MAX),
];

// ------------------------------------------------------------------ Zugang zu chaind (in Tests ein Stellvertreter)

pub trait Node {
    /// JSON-RPC am Share-Port von ltctest
    fn call(&self, method: &str, params: Value) -> Result<Value, String>;
    /// unverbrauchte Muenzen einer Adresse (wie /api/coins: txid, vout, sats, confirmations, height, coinbase)
    fn coins(&self, address: &str) -> Result<Vec<Value>, String>;
}

struct Live<'a> {
    app: &'a App,
    port: &'static str,
}

impl Node for Live<'_> {
    fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        crate::wallets::share_rpc(self.port, method, params)
    }
    fn coins(&self, address: &str) -> Result<Vec<Value>, String> {
        crate::wallets::coins_on(self.app, site().net, address)
    }
}

fn live(app: &App) -> Result<Live<'_>, String> {
    Ok(Live { app, port: crate::wallets::own_port(site().net).ok_or("this chain is not an own node here")? })
}

// ------------------------------------------------------------------ Werte wie OmniLite (rpcvalues.cpp, parse_string.cpp)

/// mastercore::StrToInt64 (parse_string.cpp): "-" -> 0; teilbar: 8 Nachkommastellen (mehr abgeschnitten); unteilbar: nur
/// der Teil vor dem Punkt; nicht lesbar -> 0
pub fn str_to_int64(s: &str, divisible: bool) -> i64 {
    if s.contains('-') {
        return 0;
    }
    let lexical = |t: &str| -> i64 {
        let t = t.strip_prefix('+').unwrap_or(t);
        if t.is_empty() || !t.bytes().all(|c| c.is_ascii_digit()) {
            return 0;
        }
        t.parse::<i64>().unwrap_or(0)
    };
    if divisible {
        let mut a = s.to_string();
        match a.find('.') {
            None => a.push_str("00000000"),
            Some(pos) => {
                if a[pos + 1..].contains('.') {
                    return 0;
                }
                if a.len() - pos < 9 {
                    let pad = 8 - (a.len() - pos - 1);
                    a.push_str(&"0".repeat(pad));
                } else {
                    a.truncate(pos + 9);
                }
            }
        }
        lexical(&a.replace('.', ""))
    } else {
        lexical(s.split('.').next().unwrap_or(""))
    }
}

/// FormatMP: teilbar "x.xxxxxxxx", unteilbar ganzzahlig
pub fn format_mp(n: i64, divisible: bool) -> String {
    if divisible {
        let (sign, a) = if n < 0 { ("-", n.unsigned_abs()) } else { ("", n as u64) };
        format!("{sign}{}.{:08}", a / COIN, a % COIN)
    } else {
        n.to_string()
    }
}

/// Core FormatMoney: 8 Stellen, Nullen rechts weg, aber mindestens 2 Nachkommastellen
fn format_money(n: i64) -> String {
    let mut s = format_mp(n, true);
    while s.ends_with('0') && s.len() >= 3 && s.as_bytes()[s.len() - 3].is_ascii_digit() {
        s.pop();
    }
    s
}

/// Ein Betrag aus einer Antwort von chaind (FormatMP/FormatDivisibleMP) in kleinsten Einheiten
pub fn units(v: &Value) -> i64 {
    let s = match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => return 0,
    };
    let (neg, t) = match s.strip_prefix('-') {
        Some(t) => (true, t.to_string()),
        None => (false, s),
    };
    let n = if t.contains('.') { str_to_int64(&t, true) } else { t.parse().unwrap_or(0) };
    if neg { -n } else { n }
}

struct P<'a>(&'a Value);

impl P<'_> {
    fn has(&self, k: &str) -> bool {
        !self.0[k].is_null()
    }
    /// ein Text-Parameter (OmniLite: get_str)
    fn s(&self, k: &str) -> Result<String, String> {
        match &self.0[k] {
            Value::String(s) => Ok(s.clone()),
            Value::Number(n) => Ok(n.to_string()),
            Value::Null => Err(format!("Missing parameter: {k}")),
            _ => Err(format!("{k}: expected a text")),
        }
    }
    fn opt_s(&self, k: &str) -> Result<String, String> {
        if self.has(k) { self.s(k) } else { Ok(String::new()) }
    }
    /// eine Zahl (OmniLite: get_int64); aus der Seite auch als Text
    fn i(&self, k: &str) -> Result<i64, String> {
        match &self.0[k] {
            Value::Number(n) => n.as_i64().ok_or(format!("{k}: expected an integer")),
            Value::String(s) if !s.trim().is_empty() => s.trim().parse().map_err(|_| format!("{k}: expected an integer")),
            Value::Null => Err(format!("Missing parameter: {k}")),
            _ => Err(format!("{k}: expected an integer")),
        }
    }
    fn b(&self, k: &str) -> Result<bool, String> {
        match &self.0[k] {
            Value::Bool(b) => Ok(*b),
            Value::Number(n) => Ok(n.as_i64().unwrap_or(0) != 0),
            Value::String(s) => Ok(s == "true" || s == "1"),
            _ => Ok(false),
        }
    }
}

fn chain() -> &'static ChainParams {
    site().params
}

/// ParseAddress: eine gueltige Adresse auf tLTC (jeder Typ, wie DecodeDestination) -> (Adresse, Skript)
fn parse_address(s: &str) -> Result<(String, Vec<u8>), String> {
    let s = s.trim();
    let script = crate::wallets::script_to(chain(), s).map_err(|_| "Invalid address".to_string())?;
    let a = if s.chars().any(|c| c.is_ascii_lowercase()) && s.to_ascii_lowercase().starts_with(site().hrp) { s.to_ascii_lowercase() } else { s.to_string() };
    Ok((a, hex::decode(script).unwrap_or_default()))
}

/// ParsePropertyId
fn parse_property_id(v: i64) -> Result<u32, String> {
    if !(1..=4_294_967_295).contains(&v) {
        return Err("Property identifier is out of range".into());
    }
    Ok(v as u32)
}

/// ParseAmount: < 1 -> "Invalid amount"
fn parse_amount(s: &str, divisible: bool) -> Result<i64, String> {
    let a = str_to_int64(s, divisible);
    if a < 1 {
        return Err("Invalid amount".into());
    }
    Ok(a)
}

fn parse_ecosystem(v: i64) -> Result<u8, String> {
    if !(1..=2).contains(&v) {
        return Err("Invalid ecosystem (1 = main, 2 = test only)".into());
    }
    Ok(v as u8)
}

fn parse_property_type(v: i64) -> Result<u16, String> {
    if !(1..=2).contains(&v) {
        return Err("Invalid property type (1 = indivisible, 2 = divisible only)".into());
    }
    Ok(v as u16)
}

fn parse_managed_property_type(v: i64) -> Result<u16, String> {
    if v != 1 && v != 2 && v != 5 {
        return Err("Invalid property type (1 = indivisible, 2 = divisible, 5 = non-fungible only)".into());
    }
    Ok(v as u16)
}

fn parse_previous_property_id(v: i64) -> Result<u32, String> {
    if v != 0 {
        return Err("Property appends/replaces are not yet supported".into());
    }
    Ok(0)
}

/// ParseText: hoechstens 255 Zeichen (Bytes, std::string::size)
fn parse_text(s: String) -> Result<String, String> {
    if s.len() > 255 {
        return Err("Text must not be longer than 255 characters".into());
    }
    Ok(s)
}

fn parse_dex_payment_window(v: i64) -> Result<u8, String> {
    if !(1..=255).contains(&v) {
        return Err("Payment window must be within 1-255 blocks".into());
    }
    Ok(v as u8)
}

fn parse_dex_fee(s: &str) -> Result<i64, String> {
    let fee = str_to_int64(s, true);
    if fee < 0 {
        return Err("Mininmum accept fee must be positive".into());
    }
    Ok(fee)
}

fn parse_dex_action(v: i64) -> Result<u8, String> {
    if v <= 0 || 3 < v {
        return Err("Invalid action (1 = new, 2 = update, 3 = cancel only)".into());
    }
    Ok(v as u8)
}

fn parse_deadline(v: i64) -> Result<i64, String> {
    if v < 0 {
        return Err("Deadline must be positive".into());
    }
    Ok(v)
}

fn parse_early_bird_bonus(v: i64) -> Result<u8, String> {
    if !(0..=255).contains(&v) {
        return Err("Early bird bonus must be in the range of 0-255 percent per week".into());
    }
    Ok(v as u8)
}

fn parse_issuer_bonus(v: i64) -> Result<u8, String> {
    if !(0..=255).contains(&v) {
        return Err("Bonus for issuer must be in the range of 0-255 percent".into());
    }
    Ok(v as u8)
}

fn is_test_ecosystem_property(id: u32) -> bool {
    id == 2 || id >= 0x8000_0003
}

// ------------------------------------------------------------------ Pruefungen wie OmniLite (rpcrequirements.cpp)

struct Ctx<'a> {
    node: &'a dyn Node,
}

impl Ctx<'_> {
    /// getSP: die Property, oder None
    fn property(&self, id: u32) -> Option<Value> {
        self.node.call("omni_getproperty", json!([id])).ok().filter(|v| v.is_object())
    }
    /// isPropertyDivisible: unbekannt -> true (sp.cpp)
    fn divisible(&self, id: u32) -> bool {
        self.property(id).map(|p| p["divisible"] != false).unwrap_or(true)
    }
    fn require_existing_property(&self, id: u32) -> Result<Value, String> {
        self.property(id).ok_or_else(|| "Property identifier does not exist".to_string())
    }
    fn sp(&self, id: u32) -> Result<Value, String> {
        self.property(id).ok_or_else(|| "Failed to retrieve property".to_string())
    }
    /// die eigenen unbestaetigten Ausgaenge einer Adresse je Property (PendingAdd: Typen 0, 5, 3 und 20 ausser "cancel")
    fn pending_out(&self, address: &str) -> HashMap<u32, i64> {
        let list = self.node.call("omni_listpendingtransactions", json!([address])).unwrap_or(Value::Null);
        pending_from(&list, address)
    }
    /// RequireBalance: Guthaben (BALANCE) und verfuegbar nach den eigenen unbestaetigten (GetAvailableTokenBalance)
    fn require_balance(&self, address: &str, id: u32, amount: i64) -> Result<(), String> {
        let b = self.node.call("omni_getbalance", json!([address, id])).unwrap_or(Value::Null);
        let balance = units(&b["balance"]);
        if balance < amount {
            return Err("Sender has insufficient balance".into());
        }
        let pending = self.pending_out(address).get(&id).copied().unwrap_or(0);
        if balance - pending < amount {
            return Err("Sender has insufficient balance (due to pending transactions)".into());
        }
        Ok(())
    }
    fn require_primary_token(&self, id: u32) -> Result<(), String> {
        if !site().freedex && !(1..=2).contains(&id) {
            return Err("Property identifier must be 1 (OMN) or 2 (TOMN)".into());
        }
        Ok(())
    }
    fn require_crowdsale(&self, id: u32) -> Result<(), String> {
        let sp = self.sp(id)?;
        if sp["fixedissuance"] == true || sp["managedissuance"] == true {
            return Err("Property identifier does not refer to a crowdsale".into());
        }
        Ok(())
    }
    fn require_active_crowdsale(&self, id: u32) -> Result<(), String> {
        let c = self.node.call("omni_getcrowdsale", json!([id])).unwrap_or(Value::Null);
        if c["active"] != true {
            return Err("Property identifier does not refer to an active crowdsale".into());
        }
        Ok(())
    }
    fn require_managed_property(&self, id: u32) -> Result<(), String> {
        let sp = self.sp(id)?;
        if sp["fixedissuance"] == true || sp["managedissuance"] != true {
            return Err("Property identifier does not refer to a managed property".into());
        }
        Ok(())
    }
    fn require_non_fungible_property(&self, id: u32) -> Result<(), String> {
        let sp = self.sp(id)?;
        if sp["non-fungibletoken"] != true {
            return Err("Property identifier does not refer to a non-fungible property".into());
        }
        Ok(())
    }
    fn require_token_issuer(&self, address: &str, id: u32) -> Result<(), String> {
        let sp = self.sp(id)?;
        if sp["issuer"].as_str() != Some(address) {
            return Err("Sender is not authorized to manage the property".into());
        }
        Ok(())
    }
    fn dex_sells(&self, seller: &str) -> Vec<Value> {
        self.node.call("omni_getactivedexsells", json!([seller])).ok().and_then(|v| v.as_array().cloned()).unwrap_or_default()
            .into_iter().filter(|s| s["seller"].as_str() == Some(seller)).collect()
    }
    fn dex_offer(&self, seller: &str, id: u32) -> Option<Value> {
        self.dex_sells(seller).into_iter().find(|s| s["propertyid"].as_u64() == Some(id as u64))
    }
    fn require_matching_dex_offer(&self, address: &str, id: u32) -> Result<Value, String> {
        self.dex_offer(address, id).ok_or_else(|| "No matching sell offer on the distributed exchange".to_string())
    }
    fn require_no_other_dex_offer(&self, address: &str) -> Result<(), String> {
        if !self.dex_sells(address).is_empty() {
            return Err("Another active sell offer from the given address already exists on the distributed exchange".into());
        }
        Ok(())
    }
    fn require_matching_dex_accept(&self, seller: &str, id: u32, buyer: &str) -> Result<Value, String> {
        self.dex_offer(seller, id)
            .and_then(|o| o["accepts"].as_array()?.iter().find(|a| a["buyer"].as_str() == Some(buyer)).cloned())
            .ok_or_else(|| "No matching accept order on the distributed exchange".to_string())
    }
    /// RequireNonFungibleTokenOwner: Anfang und Ende gehoeren `address` und liegen in EINEM gespeicherten Bereich
    fn require_non_fungible_token_owner(&self, address: &str, id: u32, start: i64, end: i64) -> Result<(), String> {
        let ranges = self.node.call("omni_getnonfungibletokenranges", json!([id])).ok().and_then(|v| v.as_array().cloned()).unwrap_or_default();
        let (owner_start, contiguous) = nft_range_owner(&ranges, start, end);
        let owner_end = nft_range_owner(&ranges, end, end).0;
        if owner_start.as_deref() != Some(address) || owner_end.as_deref() != Some(address) || !contiguous {
            return Err("Sender does not own the range".into());
        }
        Ok(())
    }
}

/// Der gespeicherte Bereich, in dem `start` liegt: (Besitzer, liegt auch `end` darin) - GetNonFungibleTokenOwner +
/// IsRangeContiguous (nftdb.cpp)
fn nft_range_owner(ranges: &[Value], start: i64, end: i64) -> (Option<String>, bool) {
    for r in ranges {
        let (a, b) = (r["tokenstart"].as_i64().unwrap_or(0), r["tokenend"].as_i64().unwrap_or(-1));
        if start >= a && start <= b {
            return (r["address"].as_str().map(String::from), end >= start && end <= b);
        }
    }
    (None, false)
}

fn require_sane_reference_amount(amount: i64) -> Result<(), String> {
    if MAX_REFERENCE < amount {
        return Err(format!("Reference amount higher is than 0.01 {}", site().coin));
    }
    Ok(())
}

fn require_property_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("Property name must not be empty".into());
    }
    Ok(())
}

fn require_same_ecosystem(a: u32, b: u32) -> Result<(), String> {
    if is_test_ecosystem_property(a) != is_test_ecosystem_property(b) {
        return Err("Properties must be in the same ecosystem".into());
    }
    Ok(())
}

fn require_sane_non_fungible_range(start: i64, end: i64) -> Result<(), String> {
    if start <= 0 {
        return Err("Unique range start value must not be zero or negative".into());
    }
    if end <= 0 {
        return Err("Unique range end value must not be zero or negative".into());
    }
    if start > end {
        return Err("Unique range start value must be higher than non-fungible range end value".into());
    }
    Ok(())
}

/// Die eigenen unbestaetigten Ausgaenge einer Adresse je Property, wie OmniLite sie per PendingAdd abzieht: Simple Send (0),
/// Send Non-Fungible (5, die Zahl der Token), Send To Owners (3), DEx-Verkauf (20) bei "new"/"update" (nicht "cancel").
/// (OmniLite zieht nur ab, was SEINE Wallet gesendet hat; hier sind es alle Sendungen dieser Adresse im Mempool - die
/// Adresse gehoert dem Nutzer. omni_funded_send ruft in OmniLite kein PendingAdd; hier ist es nicht zu unterscheiden.)
pub fn pending_from(list: &Value, address: &str) -> HashMap<u32, i64> {
    let mut out: HashMap<u32, i64> = HashMap::new();
    for t in list.as_array().map(|a| a.as_slice()).unwrap_or(&[]) {
        if t["sendingaddress"].as_str() != Some(address) {
            continue;
        }
        let Some(id) = t["propertyid"].as_u64() else { continue };
        let take = match t["type_int"].as_u64() {
            Some(0) | Some(3) | Some(5) => true,
            Some(20) => t["action"] != "cancel",
            _ => false,
        };
        if take {
            *out.entry(id as u32).or_default() += units(&t["amount"]);
        }
    }
    out
}

// ------------------------------------------------------------------ Skripte, Staub, Ausgaenge

/// GetSerializeSize(CTxOut)
fn txout_size(script: &[u8]) -> u64 {
    let l = script.len();
    8 + if l < 0xfd { 1 } else if l <= 0xffff { 3 } else { 5 } + l as u64
}

fn is_witness_program(s: &[u8]) -> bool {
    (4..=42).contains(&s.len()) && (s[0] == 0 || (0x51..=0x60).contains(&s[0])) && s[1] as usize + 2 == s.len()
}

/// OmniGetDustThreshold (omnicore/script.cpp): GetDustThreshold(txout, minRelayTxFee = 1000 sat/kB) x 30
pub fn omni_dust(script: &[u8]) -> u64 {
    if script.first() == Some(&0x6a) {
        return 0;
    }
    let size = txout_size(script) + if is_witness_program(script) { 32 + 4 + 1 + 107 / 4 + 4 } else { 32 + 4 + 1 + 107 + 4 };
    // CFeeRate(1000).GetFee(size) = size
    size * 30
}

/// CScript() << OP_RETURN << ("omni" + Nutzlast)  (OmniCore_Encode_ClassC)
pub fn class_c_script(payload: &[u8]) -> Vec<u8> {
    let mut data = OMNI_MARKER.to_vec();
    data.extend_from_slice(payload);
    let mut s = vec![0x6a];
    if data.len() < 0x4c {
        s.push(data.len() as u8);
    } else if data.len() <= 0xff {
        s.extend([0x4c, data.len() as u8]);
    } else {
        s.extend([0x4d, (data.len() & 0xff) as u8, (data.len() >> 8) as u8]);
    }
    s.extend(data);
    s
}

fn kind_of(s: &[u8]) -> Option<&'static str> {
    if s.len() == 25 && s[0] == 0x76 {
        Some("legacy")
    } else if s.len() == 23 && s[0] == 0xa9 {
        Some("nested")
    } else if s.len() == 22 && s[0] == 0 && s[1] == 20 {
        Some("native")
    } else {
        None
    }
}

#[derive(Clone, Debug)]
pub struct Coin {
    pub txid: String,
    pub vout: u32,
    pub sats: u64,
    pub script: Vec<u8>,
    pub address: String,
    pub kind: &'static str,
}

/// Die Muenzen einer Adresse, die gesendet werden koennen (wie /api/chainpay: bestaetigt, reife Coinbase), groesste zuerst
fn spendable(node: &dyn Node, address: &str, script: &[u8]) -> Result<Vec<Coin>, String> {
    let kind = kind_of(script).ok_or("This address type cannot be spent from here.")?;
    let mut list: Vec<Coin> = node.coins(address)?.into_iter()
        .filter(|c| c["confirmations"].as_u64().map_or(c["height"].is_u64(), |n| n > 0)
            && !(c["coinbase"] == true && c["confirmations"].as_u64().unwrap_or(0) < 100))
        .filter_map(|c| Some(Coin { txid: c["txid"].as_str()?.to_ascii_lowercase(), vout: c["vout"].as_u64()? as u32, sats: c["sats"].as_u64()?,
            script: script.to_vec(), address: address.to_string(), kind }))
        .collect();
    list.sort_by(|a, b| b.sats.cmp(&a.sats).then(a.txid.cmp(&b.txid)).then(a.vout.cmp(&b.vout)));
    Ok(list)
}

// ------------------------------------------------------------------ der Plan einer Sendung und ihr Aufbau

#[derive(Clone, Debug, PartialEq)]
pub enum Layout {
    /// WalletTxBuilder
    Builder,
    /// CreateFundedTransaction: Gebuehren-Adresse und ihr Skript
    Funded { fee_address: String, fee_script: Vec<u8> },
    /// omni_senddexpay: an den Verkaeufer (Skript), Betrag in sat
    DexPay { seller_script: Vec<u8>, amount: u64 },
}

#[derive(Clone, Debug)]
pub struct Spec {
    pub function: String,
    pub from: String,
    pub from_script: Vec<u8>,
    pub payload: Vec<u8>,
    pub layout: Layout,
    /// Referenz-Ausgang: (Adresse, Skript) des Empfaengers
    pub receiver: Option<(String, Vec<u8>)>,
    /// referenceamount (0 = OmniGetDustThreshold)
    pub reference_amount: u64,
    /// WalletTxBuilder min_fee (omni_senddexaccept: minimumfee des Angebots)
    pub min_fee: u64,
    /// was der Trockenlauf als referenceaddress zeigen muss (wo die Seite einen Empfaenger nennt)
    pub expect_reference: Option<String>,
    pub type_int: u64,
    /// fuer die Bestaetigungskarte
    pub lines: Vec<(String, String)>,
}

/// Eine fertige (unsignierte) Transaktion
#[derive(Clone, Debug)]
pub struct Draft {
    pub inputs: Vec<Coin>,
    pub outputs: Vec<(u64, Vec<u8>)>,
    pub fee: u64,
}

fn funds_error(address: &str, have: u64, need: u64) -> String {
    format!("Insufficient funds: {address} holds {} {u}, outputs and fee need {} {u}", format_money(have as i64), format_money(need as i64), u = site().unit)
}

/// Die Transaktion wie OmniLite (Reihenfolge der Ausgaenge siehe Kopf), mit genau `fee` sat Gebuehr (mindestens min_fee)
pub fn assemble(spec: &Spec, sender_coins: &[Coin], fee_coins: &[Coin], fee: u64) -> Result<Draft, String> {
    let fee = fee.max(spec.min_fee);
    match &spec.layout {
        Layout::Builder | Layout::DexPay { .. } => {
            let mut outputs: Vec<(u64, Vec<u8>)> = Vec::new();
            if let Layout::DexPay { seller_script, amount } = &spec.layout {
                let exodus = hex::decode(crate::wallets::script_to(chain(), site().exodus)?).unwrap_or_default();
                outputs.push((omni_dust(&exodus), exodus));
                outputs.push((*amount, seller_script.clone()));
            } else {
                let class_c = class_c_script(&spec.payload);
                if class_c.len() - 2 - usize::from(class_c[1] == 0x4c) > MAX_DATACARRIER {
                    return Err("Error with the encoding of the transaction".into());
                }
                outputs.push((0, class_c));
                if let Some((_, s)) = &spec.receiver {
                    outputs.push((if spec.reference_amount > 0 { spec.reference_amount } else { omni_dust(s) }, s.clone()));
                }
            }
            if sender_coins.is_empty() {
                return Err(format!("Error with selected inputs for the send transaction ({} has no confirmed {} to pay the fee)", spec.from, site().unit));
            }
            let need: u64 = outputs.iter().map(|o| o.0).sum::<u64>() + fee;
            let dust = omni_dust(&spec.from_script);
            let (mut inputs, mut total) = (Vec::new(), 0u64);
            for c in sender_coins {
                inputs.push(c.clone());
                total += c.sats;
                if total >= need + dust || total == need {
                    break;
                }
            }
            if total < need {
                return Err(funds_error(&spec.from, total, need));
            }
            let change = total - need;
            if change >= dust {
                outputs.push((change, spec.from_script.clone()));
            }
            let fee = total - outputs.iter().map(|o| o.0).sum::<u64>();
            Ok(Draft { inputs, outputs, fee })
        }
        Layout::Funded { fee_address, fee_script } => {
            // UseEncodingClassC(payload.size()) - ohne die 3 Bytes, die WalletTxBuilder dazurechnet
            if spec.payload.len() + OMNI_MARKER.len() > MAX_DATACARRIER {
                return Err("Error with the encoding of the transaction".into());
            }
            if sender_coins.is_empty() {
                return Err(format!("Error choosing inputs for the send transaction ({} has no coins; {} spends all of them)", spec.from, site().engine));
            }
            let mut inputs: Vec<Coin> = sender_coins.to_vec();
            let mut total: u64 = inputs.iter().map(|c| c.sats).sum();
            let mut outputs: Vec<(u64, Vec<u8>)> = vec![(0, fee_script.clone()), (0, class_c_script(&spec.payload))];
            if let Some((a, s)) = &spec.receiver {
                if a != fee_address {
                    outputs.push((omni_dust(s), s.clone()));
                }
            }
            let out_total: u64 = outputs.iter().map(|o| o.0).sum();
            let extra: Vec<Coin> = fee_coins.iter().filter(|c| !sender_coins.iter().any(|i| i.txid == c.txid && i.vout == c.vout)).cloned().collect();
            let mut next = extra.iter();
            loop {
                if total >= out_total + fee {
                    let change = total - out_total - fee;
                    if change < omni_dust(fee_script) {
                        if spec.receiver.as_ref().is_some_and(|(a, _)| a == fee_address) {
                            return Err("send to self without change".into());
                        }
                        outputs.remove(0);
                    } else {
                        outputs[0].0 = change;
                    }
                    break;
                }
                match next.next() {
                    Some(c) => {
                        inputs.push(c.clone());
                        total += c.sats;
                    }
                    None => return Err(format!("Insufficient funds: {fee_address} holds too little to pay the fee of {} {}", format_money(fee as i64), site().coin)),
                }
            }
            let fee = total - outputs.iter().map(|o| o.0).sum::<u64>();
            Ok(Draft { inputs, outputs, fee })
        }
    }
}

/// Die unsignierte Transaktion (ohne Witness, leere scriptSigs) fuer den Trockenlauf
pub fn unsigned_raw(d: &Draft) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend(2u32.to_le_bytes());
    v.extend(varint(d.inputs.len()));
    for i in &d.inputs {
        let mut t = hex::decode(&i.txid).unwrap_or_default();
        t.reverse();
        v.extend(t);
        v.extend(i.vout.to_le_bytes());
        v.push(0);
        v.extend(0xffff_ffffu32.to_le_bytes());
    }
    v.extend(varint(d.outputs.len()));
    for (value, s) in &d.outputs {
        v.extend(value.to_le_bytes());
        v.extend(varint(s.len()));
        v.extend(s);
    }
    v.extend(0u32.to_le_bytes());
    v
}

/// Das Angebot fuer den Browser (Form wie /api/chainpay: version, locktime, inputs [txid, vout, script, amount] + kind und
/// address je Eingang, outputs [value, script], fee, chain)
pub fn tx_json(d: &Draft, spec: &Spec) -> Value {
    json!({"version": 2, "locktime": 0,
        "inputs": d.inputs.iter().map(|c| json!({"txid": c.txid, "vout": c.vout, "script": hex::encode(&c.script), "amount": c.sats, "kind": c.kind, "address": c.address})).collect::<Vec<_>>(),
        "outputs": d.outputs.iter().map(|(v, s)| json!({"value": v, "script": hex::encode(s)})).collect::<Vec<_>>(),
        "fee": d.fee, "chain": site().net, "kind": kind_of(&spec.from_script).unwrap_or("legacy"), "omni": spec.function})
}

/// omni_dryrun: gueltig, vom Absender, an den genannten Empfaenger, vom erwarteten Typ - sonst kein Angebot
fn dry_run(node: &dyn Node, spec: &Spec, raw: &[u8]) -> Result<Value, String> {
    let dex = matches!(spec.layout, Layout::DexPay { .. });
    let (engine, unit) = (site().engine, site().unit);
    let r = match node.call("omni_dryrun", json!([hex::encode(raw)])) {
        Ok(r) => r,
        Err(e) if dex => return Err(format!("{engine} would not see this transaction as a DEx payment ({e}) – the {unit} would be lost. Not built.{}", if site().exodus_p2pkh { "" } else { " \
On Litecoin testnet OmniLite never sees DEx payments: its Exodus address is a P2SH address, and a payment needs a P2PKH Exodus output (Class A)." })),
        Err(e) => return Err(format!("Dry run: {e}")),
    };
    if r["valid"] != true {
        let why = r["invalidreason"].as_str().filter(|s| !s.is_empty()).unwrap_or("not valid");
        let code = r["code"].as_i64().map(|c| format!(" (code {c})")).unwrap_or_default();
        return Err(if dex { format!("{engine} would not book this DEx payment: {why}{code} – not built.") } else { format!("{engine} would mark this transaction invalid: {why}{code} – not built.") });
    }
    if r["sendingaddress"].as_str().is_some_and(|s| s != spec.from) {
        return Err(format!("{engine} would see {} as the sender, not {} – not built.", r["sendingaddress"].as_str().unwrap_or(""), spec.from));
    }
    if let (Some(want), Some(got)) = (&spec.expect_reference, r["referenceaddress"].as_str()) {
        if got != want {
            return Err(format!("{engine} would see {got} as the receiver, not {want} – not built."));
        }
    }
    if spec.type_int != u64::MAX {
        if let Some(t) = r["type_int"].as_u64() {
            if t != spec.type_int {
                return Err(format!("{engine} would read this as type {t}, not {} – not built.", spec.type_int));
            }
        }
    }
    Ok(r)
}

/// Nutzlast von chaind (omni_createpayload_*)
fn payload(node: &dyn Node, method: &str, params: Value) -> Result<Vec<u8>, String> {
    let r = node.call(&format!("omni_createpayload_{method}"), params)?;
    let h = r.as_str().or_else(|| r["payload"].as_str()).ok_or("no payload from the node")?;
    hex::decode(h).map_err(|_| "payload not hex".to_string())
}

/// Absender: gueltig, und nur P2PKH oder P2SH (Omni kennt keine anderen Absender)
fn sender(s: &str) -> Result<(String, Vec<u8>), String> {
    let (a, script) = parse_address(s)?;
    if kind_of(&script) == Some("native") || !matches!(kind_of(&script), Some("legacy") | Some("nested")) {
        return Err("Omni only knows legacy (P2PKH) and P2SH senders – a native SegWit address cannot send tokens. Pick the Nested SegWit or Legacy address.".into());
    }
    Ok((a, script))
}

/// Empfaenger mit Referenz-Ausgang: nur P2PKH/P2SH zaehlen bei Omni als Empfaenger
fn receiver(s: &str) -> Result<(String, Vec<u8>), String> {
    let (a, script) = parse_address(s)?;
    if !matches!(kind_of(&script), Some("legacy") | Some("nested")) {
        return Err("Omni only sees legacy (P2PKH) and P2SH receivers – tokens sent to a native SegWit address would not arrive there.".into());
    }
    Ok((a, script))
}

fn pid_line(ctx: &Ctx, id: u32) -> String {
    match ctx.property(id) {
        Some(p) => format!("{} (#{id})", p["name"].as_str().unwrap_or("")),
        None => format!("#{id}"),
    }
}

/// Die Pruefungen und die Nutzlast einer Sende-Funktion, Parameter mit den Namen von OmniLite (rpctx.cpp)
pub fn plan(node: &dyn Node, b: &Value) -> Result<Spec, String> {
    let p = P(b);
    let ctx = Ctx { node };
    let f = b["fn"].as_str().unwrap_or("").to_string();
    let type_int = FUNCTIONS.iter().find(|x| x.0 == f).map(|x| x.1).ok_or_else(|| format!("unknown function {f}"))?;
    let mut spec = Spec { function: f.clone(), from: String::new(), from_script: Vec::new(), payload: Vec::new(), layout: Layout::Builder,
        receiver: None, reference_amount: 0, min_fee: 0, expect_reference: None, type_int, lines: Vec::new() };
    let set_from = |spec: &mut Spec, s: &str| -> Result<(), String> {
        let (a, sc) = sender(s)?;
        spec.from = a;
        spec.from_script = sc;
        Ok(())
    };
    // redeemaddress (nur Class B; hier nie gebaut) und referenceamount wie omni_send
    let redeem_and_reference = |spec: &mut Spec, p: &P| -> Result<(), String> {
        let redeem = p.opt_s("redeemaddress")?;
        if !redeem.is_empty() {
            parse_text(redeem.clone())?;
            parse_address(&redeem)?;
        }
        if p.has("referenceamount") && !p.s("referenceamount")?.trim().is_empty() {
            spec.reference_amount = parse_amount(&p.s("referenceamount")?, true)? as u64;
        }
        Ok(())
    };
    match f.as_str() {
        "send" | "funded_send" => {
            set_from(&mut spec, &p.s("fromaddress")?)?;
            let to = receiver(&p.s("toaddress")?)?;
            let id = parse_property_id(p.i("propertyid")?)?;
            let div = ctx.divisible(id);
            let amount = parse_amount(&p.s("amount")?, div)?;
            if f == "funded_send" {
                let (fa, fs) = parse_address(&p.s("feeaddress")?)?;
                kind_of(&fs).ok_or("The fee address must be one of your addresses.")?;
                spec.layout = Layout::Funded { fee_address: fa.clone(), fee_script: fs };
                spec.lines.push(("Fee paid by".into(), fa));
            } else {
                redeem_and_reference(&mut spec, &p)?;
            }
            ctx.require_existing_property(id)?;
            ctx.require_balance(&spec.from, id, amount)?;
            if f == "send" {
                require_sane_reference_amount(spec.reference_amount as i64)?;
            }
            spec.payload = payload(node, "simplesend", json!([id, format_mp(amount, div)]))?;
            spec.lines.splice(0..0, [("Property".to_string(), pid_line(&ctx, id)), ("Amount".into(), format_mp(amount, div)), ("To".into(), to.0.clone())]);
            spec.expect_reference = Some(to.0.clone());
            spec.receiver = Some(to);
        }
        "sendall" | "funded_sendall" => {
            set_from(&mut spec, &p.s("fromaddress")?)?;
            let to = receiver(&p.s("toaddress")?)?;
            let eco = parse_ecosystem(p.i("ecosystem")?)?;
            if f == "funded_sendall" {
                let (fa, fs) = parse_address(&p.s("feeaddress")?)?;
                kind_of(&fs).ok_or("The fee address must be one of your addresses.")?;
                spec.layout = Layout::Funded { fee_address: fa.clone(), fee_script: fs };
                spec.lines.push(("Fee paid by".into(), fa));
            } else {
                redeem_and_reference(&mut spec, &p)?;
                require_sane_reference_amount(spec.reference_amount as i64)?;
            }
            spec.payload = payload(node, "sendall", json!([eco]))?;
            spec.lines.splice(0..0, [("Ecosystem".to_string(), if eco == 1 { "main".into() } else { "test".into() }), ("What".into(), "all available tokens of this ecosystem".into()), ("To".into(), to.0.clone())]);
            spec.expect_reference = Some(to.0.clone());
            spec.receiver = Some(to);
        }
        "sendnonfungible" => {
            set_from(&mut spec, &p.s("fromaddress")?)?;
            let to = receiver(&p.s("toaddress")?)?;
            let id = parse_property_id(p.i("propertyid")?)?;
            let (start, end) = (p.i("tokenstart")?, p.i("tokenend")?);
            let count = end - start + 1;
            redeem_and_reference(&mut spec, &p)?;
            ctx.require_existing_property(id)?;
            ctx.require_balance(&spec.from, id, count)?;
            ctx.require_non_fungible_token_owner(&spec.from, id, start, end)?;
            require_sane_non_fungible_range(start, end)?;
            require_sane_reference_amount(spec.reference_amount as i64)?;
            spec.payload = payload(node, "sendnonfungible", json!([id, start, end]))?;
            spec.lines = vec![("Property".into(), pid_line(&ctx, id)), ("Tokens".into(), format!("#{start} – #{end} ({count})")), ("To".into(), to.0.clone())];
            spec.expect_reference = Some(to.0.clone());
            spec.receiver = Some(to);
        }
        "setnonfungibledata" => {
            let id = parse_property_id(p.i("propertyid")?)?;
            let (start, end) = (p.i("tokenstart")?, p.i("tokenend")?);
            let issuer = p.b("issuer")?;
            let data = parse_text(p.s("data")?)?;
            ctx.require_existing_property(id)?;
            ctx.require_non_fungible_property(id)?;
            require_sane_non_fungible_range(start, end)?;
            let ranges = node.call("omni_getnonfungibletokenranges", json!([id])).ok().and_then(|v| v.as_array().cloned()).unwrap_or_default();
            let (owner, contiguous) = nft_range_owner(&ranges, start, end);
            if !issuer && !contiguous {
                return Err("Range set owned by multiple addresses, set data one owner a time".into());
            }
            // OmniLite nimmt keinen Absender an: der Besitzer von tokenstart (Halter-Daten) bzw. der Herausgeber
            let derived = if issuer {
                ctx.property(id).and_then(|sp| sp["issuer"].as_str().map(String::from)).ok_or("Property identifier does not exist")?
            } else {
                owner.unwrap_or_default()
            };
            let chosen = p.opt_s("fromaddress")?;
            if !chosen.is_empty() && chosen.trim() != derived {
                return Err(format!("{} sends this from {} ({}), not from the selected address – select that address (it must be yours).",
                    site().engine, if derived.is_empty() { "nobody" } else { &derived }, if issuer { "the issuer" } else { "the owner of the first token" }));
            }
            set_from(&mut spec, &derived)?;
            spec.payload = payload(node, "setnonfungibledata", json!([id, start, end, issuer, data]))?;
            spec.lines = vec![("Property".into(), pid_line(&ctx, id)), ("Tokens".into(), format!("#{start} – #{end}")),
                ("Field".into(), if issuer { "issuer data".into() } else { "holder data".into() }), ("Data".into(), data)];
        }
        "sto" => {
            set_from(&mut spec, &p.s("fromaddress")?)?;
            let id = parse_property_id(p.i("propertyid")?)?;
            let div = ctx.divisible(id);
            let amount = parse_amount(&p.s("amount")?, div)?;
            let redeem = p.opt_s("redeemaddress")?;
            if !redeem.is_empty() {
                parse_text(redeem.clone())?;
                parse_address(&redeem)?;
            }
            let dist = if p.has("distributionproperty") && !p.s("distributionproperty")?.trim().is_empty() { parse_property_id(p.i("distributionproperty")?)? } else { id };
            ctx.require_balance(&spec.from, id, amount)?;
            spec.payload = payload(node, "sto", json!([id, format_mp(amount, div), dist]))?;
            spec.lines = vec![("Property".into(), pid_line(&ctx, id)), ("Amount".into(), format_mp(amount, div)), ("To the holders of".into(), pid_line(&ctx, dist))];
        }
        "issuancefixed" | "issuancemanaged" | "issuancecrowdsale" => {
            set_from(&mut spec, &p.s("fromaddress")?)?;
            let eco = parse_ecosystem(p.i("ecosystem")?)?;
            let ty = if f == "issuancemanaged" { parse_managed_property_type(p.i("type")?)? } else { parse_property_type(p.i("type")?)? };
            let prev = parse_previous_property_id(p.i("previousid")?)?;
            let category = parse_text(p.s("category")?)?;
            let subcategory = parse_text(p.s("subcategory")?)?;
            let name = parse_text(p.s("name")?)?;
            let url = parse_text(p.s("url")?)?;
            let data = parse_text(p.s("data")?)?;
            let tyname = match ty { 1 => "indivisible", 2 => "divisible", _ => "non-fungible" };
            spec.lines = vec![("Name".into(), name.clone()), ("Ecosystem".into(), if eco == 1 { "main".into() } else { "test".into() }), ("Type".into(), tyname.into()),
                ("Category".into(), format!("{category} / {subcategory}")), ("URL".into(), url.clone()), ("Data".into(), data.clone())];
            match f.as_str() {
                "issuancefixed" => {
                    let amount = parse_amount(&p.s("amount")?, ty == 2)?;
                    require_property_name(&name)?;
                    spec.payload = payload(node, "issuancefixed", json!([eco, ty, prev, category, subcategory, name, url, data, format_mp(amount, ty == 2)]))?;
                    spec.lines.push(("Amount".into(), format_mp(amount, ty == 2)));
                }
                "issuancemanaged" => {
                    require_property_name(&name)?;
                    spec.payload = payload(node, "issuancemanaged", json!([eco, ty, prev, category, subcategory, name, url, data]))?;
                }
                _ => {
                    let desired = parse_property_id(p.i("propertyiddesired")?)?;
                    let per_unit = parse_amount(&p.s("tokensperunit")?, ty == 2)?;
                    let deadline = parse_deadline(p.i("deadline")?)?;
                    let early = parse_early_bird_bonus(p.i("earlybonus")?)?;
                    let issuer_pct = parse_issuer_bonus(p.i("issuerpercentage")?)?;
                    require_property_name(&name)?;
                    ctx.require_existing_property(desired)?;
                    // (OmniLite ruft RequireSameEcosystem(ecosystem, propertyIdDesired): die 1/2 der Oekosystem-Nummer zaehlen
                    // dabei als Property-Nummer, 2 = TOMN -> Test-Oekosystem; das Ergebnis ist dasselbe)
                    require_same_ecosystem(eco as u32, desired)?;
                    spec.payload = payload(node, "issuancecrowdsale", json!([eco, ty, prev, category, subcategory, name, url, data, desired,
                        format_mp(per_unit, ty == 2), deadline, early, issuer_pct]))?;
                    spec.lines.extend([("Desired property".to_string(), pid_line(&ctx, desired)), ("Tokens per unit".into(), format_mp(per_unit, ty == 2)),
                        ("Deadline".into(), deadline.to_string()), ("Early bird bonus".into(), format!("{early} % per week")), ("Issuer percentage".into(), format!("{issuer_pct} %"))]);
                }
            }
        }
        "closecrowdsale" => {
            set_from(&mut spec, &p.s("fromaddress")?)?;
            let id = parse_property_id(p.i("propertyid")?)?;
            ctx.require_existing_property(id)?;
            ctx.require_crowdsale(id)?;
            ctx.require_active_crowdsale(id)?;
            ctx.require_token_issuer(&spec.from, id)?;
            spec.payload = payload(node, "closecrowdsale", json!([id]))?;
            spec.lines = vec![("Crowdsale".into(), pid_line(&ctx, id))];
        }
        "grant" => {
            set_from(&mut spec, &p.s("fromaddress")?)?;
            let to_s = parse_text(p.opt_s("toaddress")?)?;
            let to = if to_s.trim().is_empty() { None } else { Some(receiver(&to_s)?) };
            let id = parse_property_id(p.i("propertyid")?)?;
            let div = ctx.divisible(id);
            let amount = parse_amount(&p.s("amount")?, div)?;
            let info = parse_text(p.opt_s("grantdata")?)?;
            ctx.require_existing_property(id)?;
            ctx.require_managed_property(id)?;
            ctx.require_token_issuer(&spec.from, id)?;
            spec.payload = payload(node, "grant", json!([id, format_mp(amount, div), info]))?;
            spec.lines = vec![("Property".into(), pid_line(&ctx, id)), ("Amount".into(), format_mp(amount, div)),
                ("To".into(), to.as_ref().map(|t| t.0.clone()).unwrap_or_else(|| format!("{} (yourself)", spec.from)))];
            if !info.is_empty() {
                spec.lines.push(("Grant data".into(), info));
            }
            spec.expect_reference = to.as_ref().map(|t| t.0.clone());
            spec.receiver = to;
        }
        "revoke" => {
            set_from(&mut spec, &p.s("fromaddress")?)?;
            let id = parse_property_id(p.i("propertyid")?)?;
            let div = ctx.divisible(id);
            let amount = parse_amount(&p.s("amount")?, div)?;
            let memo = parse_text(p.opt_s("memo")?)?;
            ctx.require_existing_property(id)?;
            ctx.require_managed_property(id)?;
            ctx.require_token_issuer(&spec.from, id)?;
            ctx.require_balance(&spec.from, id, amount)?;
            spec.payload = payload(node, "revoke", json!([id, format_mp(amount, div), memo]))?;
            spec.lines = vec![("Property".into(), pid_line(&ctx, id)), ("Amount (burned)".into(), format_mp(amount, div))];
            if !memo.is_empty() {
                spec.lines.push(("Memo".into(), memo));
            }
        }
        "changeissuer" => {
            set_from(&mut spec, &p.s("fromaddress")?)?;
            let to = receiver(&p.s("toaddress")?)?;
            let id = parse_property_id(p.i("propertyid")?)?;
            ctx.require_existing_property(id)?;
            ctx.require_token_issuer(&spec.from, id)?;
            spec.payload = payload(node, "changeissuer", json!([id]))?;
            spec.lines = vec![("Property".into(), pid_line(&ctx, id)), ("New issuer".into(), to.0.clone())];
            spec.expect_reference = Some(to.0.clone());
            spec.receiver = Some(to);
        }
        "enablefreezing" | "disablefreezing" => {
            set_from(&mut spec, &p.s("fromaddress")?)?;
            let id = parse_property_id(p.i("propertyid")?)?;
            ctx.require_existing_property(id)?;
            ctx.require_managed_property(id)?;
            ctx.require_token_issuer(&spec.from, id)?;
            spec.payload = payload(node, &f, json!([id]))?;
            spec.lines = vec![("Property".into(), pid_line(&ctx, id)), ("Freezing".into(), if f == "enablefreezing" { "enable".into() } else { "disable".into() })];
        }
        "freeze" | "unfreeze" => {
            set_from(&mut spec, &p.s("fromaddress")?)?;
            let (target, _) = parse_address(&p.s("toaddress")?)?;
            let id = parse_property_id(p.i("propertyid")?)?;
            let div = ctx.divisible(id);
            let amount = parse_amount(&p.s("amount")?, div)?;
            ctx.require_existing_property(id)?;
            ctx.require_managed_property(id)?;
            ctx.require_token_issuer(&spec.from, id)?;
            // die Adresse steht in der Nutzlast, kein Referenz-Ausgang (rpctx.cpp: "no ref address is sent to WalletTxBuilder")
            spec.payload = payload(node, &f, json!([target, id, format_mp(amount, div)]))?;
            spec.lines = vec![("Property".into(), pid_line(&ctx, id)), ("Address".into(), target.clone()), ("Amount".into(), format_mp(amount, div))];
            spec.expect_reference = Some(target);
        }
        "anydata" => {
            set_from(&mut spec, &p.s("fromaddress")?)?;
            let data = p.s("data")?;
            let bytes = hex::decode(data.trim()).map_err(|_| "data must be hexadecimal".to_string())?;
            let to_s = p.opt_s("toaddress")?;
            let to = if to_s.trim().is_empty() { None } else { Some(receiver(&to_s)?) };
            spec.payload = payload(node, "anydata", json!([hex::encode(&bytes)]))?;
            spec.lines = vec![("Data".into(), format!("{} bytes", bytes.len())),
                ("Receiver".into(), to.as_ref().map(|t| t.0.clone()).unwrap_or_else(|| format!("{} (the sender, no receiver given)", spec.from)))];
            spec.expect_reference = to.as_ref().map(|t| t.0.clone());
            spec.receiver = to;
        }
        "dexsell" | "newdexorder" | "updatedexorder" | "canceldexorder" => {
            set_from(&mut spec, &p.s("fromaddress")?)?;
            let id = parse_property_id(p.i("propertyidforsale")?)?;
            let action = match f.as_str() {
                "newdexorder" => 1,
                "updatedexorder" => 2,
                "canceldexorder" => 3,
                _ => parse_dex_action(p.i("action")?)?,
            };
            let (mut for_sale, mut desired, mut window, mut min_fee) = (0i64, 0i64, 0u8, 0i64);
            let div = ctx.divisible(id);
            if action <= 2 {
                for_sale = parse_amount(&p.s("amountforsale")?, div)?;
                desired = parse_amount(&p.s("amountdesired")?, true)?;
                window = parse_dex_payment_window(p.i("paymentwindow")?)?;
                min_fee = parse_dex_fee(&p.s("minacceptfee")?)?;
            }
            ctx.require_primary_token(id)?;
            match action {
                1 => {
                    ctx.require_balance(&spec.from, id, for_sale)?;
                    ctx.require_no_other_dex_offer(&spec.from)?;
                }
                2 => {
                    ctx.require_balance(&spec.from, id, for_sale)?;
                    ctx.require_matching_dex_offer(&spec.from, id)?;
                }
                _ => {
                    ctx.require_matching_dex_offer(&spec.from, id)?;
                }
            }
            spec.payload = payload(node, "dexsell", json!([id, format_mp(for_sale, div), format_mp(desired, true), window, format_mp(min_fee, true), action]))?;
            spec.lines = vec![("Action".into(), ["", "new offer", "update offer", "cancel offer"][action as usize].into()), ("Property".into(), pid_line(&ctx, id))];
            if action <= 2 {
                spec.lines.extend([("For sale".to_string(), format_mp(for_sale, div)), ("Desired".into(), format!("{} {}", format_mp(desired, true), site().unit)),
                    ("Payment window".into(), format!("{window} blocks")), ("Minimum accept fee".into(), format!("{} tLTC", format_mp(min_fee, true)))]);
            }
        }
        "dexaccept" => {
            set_from(&mut spec, &p.s("fromaddress")?)?;
            let to = receiver(&p.s("toaddress")?)?;
            let id = parse_property_id(p.i("propertyid")?)?;
            let div = ctx.divisible(id);
            let amount = parse_amount(&p.s("amount")?, div)?;
            let over = p.b("override")?;
            ctx.require_primary_token(id)?;
            let offer = ctx.require_matching_dex_offer(&to.0, id)?;
            if !over {
                if units(&offer["minimumfee"]) > 1_000_000 {
                    return Err(format!("Minimum accept fee is higher than 0.02 {} (use override = true to continue)", site().coin));
                }
                if offer["timelimit"].as_i64().unwrap_or(0) < 10 {
                    return Err("Payment window is less than 10 blocks (use override = true to continue)".into());
                }
            }
            spec.min_fee = units(&offer["minimumfee"]).max(0) as u64;
            spec.payload = payload(node, "dexaccept", json!([id, format_mp(amount, div)]))?;
            spec.lines = vec![("Seller".into(), to.0.clone()), ("Property".into(), pid_line(&ctx, id)), ("Amount".into(), format_mp(amount, div)),
                ("Price of the offer".into(), format!("{} {} for {}", offer["litecoindesired"].as_str().or(offer["bitcoindesired"].as_str()).unwrap_or("?"), site().unit, offer["amountavailable"].as_str().unwrap_or("?"))),
                ("Payment window".into(), format!("{} blocks after the accept", offer["timelimit"])), ("Minimum fee".into(), format!("{} {}", format_mp(spec.min_fee as i64, true), site().unit))];
            spec.expect_reference = Some(to.0.clone());
            spec.receiver = Some(to);
        }
        "dexpay" => {
            let buyer = parse_text(p.s("fromaddress")?)?;
            let seller = parse_text(p.s("toaddress")?)?;
            let id = parse_property_id(p.i("propertyid")?)?;
            let amount = parse_amount(&p.s("amount")?, true)?;
            if amount <= 0 {
                return Err("Invalid amount for send".into());
            }
            parse_address(&buyer).map_err(|_| "Invalid buyer address".to_string())?;
            let (seller, seller_script) = parse_address(&seller).map_err(|_| "Invalid seller address".to_string())?;
            set_from(&mut spec, &buyer)?;
            ctx.require_primary_token(id)?;
            let accept = ctx.require_matching_dex_accept(&seller, id, &spec.from)?;
            let to_pay = units(&accept["amounttopay"]);
            let tokens = accept["amount"].as_str().unwrap_or("?").to_string();
            if amount > to_pay {
                return Err(format!("Paying more than required: {} {} to pay for {tokens} tokens", format_money(to_pay), site().coin));
            }
            if !ctx.divisible(id) && amount < to_pay {
                return Err(format!("Paying less than required: {} {} to pay for {tokens} tokens", format_money(to_pay), site().coin));
            }
            spec.layout = Layout::DexPay { seller_script, amount: amount as u64 };
            spec.lines = vec![("Seller".into(), seller), ("Property".into(), pid_line(&ctx, id)), ("Pays".into(), format!("{} {}", format_mp(amount, true), site().unit)),
                ("For".into(), format!("{tokens} tokens (accepted, {} blocks left)", accept["blocksleft"]))];
        }
        _ => return Err(format!("unknown function {f}")),
    }
    if matches!(spec.layout, Layout::Builder) && spec.payload.len() + 1 + 2 + OMNI_MARKER.len() > MAX_DATACARRIER {
        return Err(format!("The payload is {} bytes – too large for Class C (at most {}). {} would send it as Class B (multisig){}. Not built – shorten the texts.", spec.payload.len(), MAX_DATACARRIER - 3 - OMNI_MARKER.len(), site().engine,
        if site().exodus_p2pkh { ", which this page does not build" } else { ", which Omni never sees on Litecoin testnet (its Exodus address is P2SH)" }));
    }
    Ok(spec)
}

/// Plan, Aufbau und Trockenlauf: das fertige Angebot (noch nicht gespeichert)
pub fn build(node: &dyn Node, b: &Value) -> Result<(Spec, Draft, Value), String> {
    let spec = plan(node, b)?;
    let fee = b["fee"].as_u64().unwrap_or(0);
    let mine = spendable(node, &spec.from, &spec.from_script)?;
    let fee_coins = match &spec.layout {
        Layout::Funded { fee_address, fee_script } => spendable(node, fee_address, fee_script)?,
        _ => Vec::new(),
    };
    // CreateFundedTransaction: ALLE Muenzen des Absenders (SelectAllCoins)
    let draft = assemble(&spec, &mine, &fee_coins, fee)?;
    let decoded = dry_run(node, &spec, &unsigned_raw(&draft))?;
    Ok((spec, draft, decoded))
}

// ------------------------------------------------------------------ Seite (/api/omni/...)

fn info(node: &dyn Node) -> Value {
    json!({"chain": site().net, "unit": site().unit, "engine": site().engine, "info": node.call("omni_getinfo", json!([])).unwrap_or_else(|e| json!({"error": e})),
        "functions": FUNCTIONS.iter().map(|f| f.0).collect::<Vec<_>>(), "exodus": site().exodus})
}

/// Token der genannten Adressen (hoechstens 4): je Property Guthaben, reserviert, eingefroren, eigene unbestaetigte
/// Ausgaenge und das Verfuegbare (wie OmniLite: Guthaben minus eigene unbestaetigte)
pub fn wallet(node: &dyn Node, b: &Value) -> Result<Value, String> {
    let list: Vec<String> = b["addresses"].as_array().map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
    if list.is_empty() || list.len() > 4 {
        return Err("addresses: 1 to 4 addresses".into());
    }
    let mut out = Vec::new();
    for a in list {
        let (a, script) = parse_address(&a)?;
        if !matches!(kind_of(&script), Some("legacy") | Some("nested")) {
            out.push(json!({"address": a, "kind": kind_of(&script), "omni": false,
                "note": "Omni only knows legacy (P2PKH) and P2SH addresses – use the Nested SegWit or Legacy address for tokens."}));
            continue;
        }
        let bal = match node.call("omni_getallbalancesforaddress", json!([a])) {
            Ok(v) => v.as_array().cloned().unwrap_or_default(),
            Err(e) if e.contains("not found") => Vec::new(),
            Err(e) => return Err(e),
        };
        let pend_list = node.call("omni_listpendingtransactions", json!([a])).unwrap_or(json!([]));
        let pend = pending_from(&pend_list, &a);
        let mut items = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for x in &bal {
            let id = x["propertyid"].as_u64().unwrap_or(0) as u32;
            seen.insert(id);
            let balance = units(&x["balance"]);
            let p_out = pend.get(&id).copied().unwrap_or(0);
            let divisible = x["balance"].as_str().is_some_and(|s| s.contains('.'));
            items.push(json!({"propertyid": id, "name": x["name"], "balance": x["balance"], "reserved": x["reserved"], "frozen": x["frozen"],
                "pending_out": format_mp(p_out, divisible), "available": format_mp(balance - p_out, divisible), "divisible": divisible}));
        }
        // eigene unbestaetigte Ausgaenge einer Property ohne Guthaben-Zeile (sollte nicht vorkommen) nicht verschweigen
        for (id, v) in &pend {
            if !seen.contains(id) {
                items.push(json!({"propertyid": id, "name": "", "balance": "0", "reserved": "0", "frozen": "0", "pending_out": v.to_string(), "available": (-v).to_string()}));
            }
        }
        out.push(json!({"address": a, "kind": kind_of(&script), "omni": true, "tokens": items, "pending": pend_list}));
    }
    Ok(json!({"chain": site().net, "addresses": out}))
}

/// Eine Lese-Methode durchreichen (nur READ)
pub fn query(node: &dyn Node, b: &Value) -> Result<Value, String> {
    let m = b["method"].as_str().unwrap_or("");
    if !READ.contains(&m) {
        return Err(format!("{m} is not a read method offered here"));
    }
    let params = if b["params"].is_null() { json!([]) } else { b["params"].clone() };
    if !params.as_array().is_some_and(|a| a.len() <= 6) {
        return Err("params: an array (at most 6)".into());
    }
    node.call(m, params)
}

/// /api/omni/<op> (angemeldet; `account` = Pepecoin-Testnet-Adresse des Kontos, Besitzer des Angebots)
pub fn api(app: &App, account: &str, method: &str, op: &str, body: &Value) -> Result<Value, (u16, String)> {
    // the chain: body "chain" (user 2026-12-11: also btctest); without it tLTC as before
    let net = body["chain"].as_str().unwrap_or(LTCTEST.net);
    with_site(net, || api_on(app, account, method, op, body)).unwrap_or_else(|| Err((400, format!("no Omni on {net}"))))
}

fn api_on(app: &App, account: &str, method: &str, op: &str, body: &Value) -> Result<Value, (u16, String)> {
    let node = live(app).map_err(|e| (409, e))?;
    match (method, op) {
        ("GET", "status") => Ok(info(&node)),
        ("POST", "wallet") => wallet(&node, body).map_err(|e| (400, e)),
        ("POST", "q") => query(&node, body).map_err(|e| (400, e)),
        ("POST", "offer") => {
            let (spec, draft, decoded) = build(&node, body).map_err(|e| (400, e))?;
            let tx = tx_json(&draft, &spec);
            let id = crate::wallets::store_offer(app, site().net, &tx, account);
            Ok(json!({"offer": id, "tx": tx, "fn": spec.function, "from": spec.from, "kind": tx["kind"], "unit": site().unit, "testnet": true,
                "decoded": decoded, "payload": hex::encode(&spec.payload), "lines": spec.lines.iter().map(|(k, v)| json!([k, v])).collect::<Vec<_>>(),
                "min_fee": spec.min_fee, "min_rate": crate::wallets::min_rate(site().net)}))
        }
        _ => Err((404, "unknown".into())),
    }
}

// ------------------------------------------------------------------ Tests

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    // Testadressen auf tLTC (Hash160 frei gewaehlt)
    fn p2pkh(h: u8) -> (String, Vec<u8>) {
        let hash = [h; 20];
        let a = b58check(111, &hash);
        (a, [vec![0x76, 0xa9, 0x14], hash.to_vec(), vec![0x88, 0xac]].concat())
    }
    fn p2sh(h: u8) -> (String, Vec<u8>) {
        let hash = [h; 20];
        let a = b58check(58, &hash);
        (a, [vec![0xa9, 0x14], hash.to_vec(), vec![0x87]].concat())
    }
    fn p2wpkh(h: u8) -> (String, Vec<u8>) {
        let prog = [h; 20];
        // bech32 mit hrp tltc: ueber script_to zurueck pruefen ist umstaendlich; die Adresse wird hier nur als Text gebraucht
        (format!("native-{h}"), [vec![0x00, 0x14], prog.to_vec()].concat())
    }

    /// Stellvertreter fuer chaind: Antworten je Methode, Muenzen je Adresse; merkt sich die Aufrufe
    struct Mock {
        answers: HashMap<String, Value>,
        coins: HashMap<String, Vec<Value>>,
        calls: RefCell<Vec<(String, Value)>>,
        dryrun: Box<dyn Fn(&[u8]) -> Result<Value, String>>,
    }
    impl Mock {
        fn new() -> Mock {
            Mock { answers: HashMap::new(), coins: HashMap::new(), calls: RefCell::new(Vec::new()), dryrun: Box::new(|_| Err("no dryrun".into())) }
        }
        fn on(mut self, m: &str, v: Value) -> Mock {
            self.answers.insert(m.to_string(), v);
            self
        }
        fn coins(mut self, a: &str, list: &[u64]) -> Mock {
            self.coins.insert(a.to_string(), list.iter().enumerate().map(|(i, s)| json!({"txid": hex::encode(sha256(format!("{a}:{i}").as_bytes())), "vout": i, "sats": s, "confirmations": 6, "height": 100, "coinbase": false})).collect());
            self
        }
        fn called(&self, m: &str) -> Option<Value> {
            self.calls.borrow().iter().rev().find(|c| c.0 == m).map(|c| c.1.clone())
        }
    }
    impl Node for Mock {
        fn call(&self, method: &str, params: Value) -> Result<Value, String> {
            self.calls.borrow_mut().push((method.to_string(), params.clone()));
            if method == "omni_dryrun" {
                let raw = hex::decode(params[0].as_str().unwrap()).unwrap();
                return (self.dryrun)(&raw);
            }
            if let Some(m) = method.strip_prefix("omni_createpayload_") {
                // eine erkennbare Nutzlast: der Name der Methode
                return Ok(json!(hex::encode(m.as_bytes())));
            }
            match self.answers.get(method) {
                Some(Value::Object(o)) if o.contains_key("__error") => Err(o["__error"].as_str().unwrap().to_string()),
                Some(v) => Ok(v.clone()),
                None => Err(format!("{method}: no answer")),
            }
        }
        fn coins(&self, address: &str) -> Result<Vec<Value>, String> {
            Ok(self.coins.get(address).cloned().unwrap_or_default())
        }
    }

    /// Ein Omni-Leser nach den Regeln von chaind/omni/src/decode.rs (Class C): Absender = Adresse des ersten Eingangs
    /// (P2PKH/P2SH); Referenz-Kandidaten = P2PKH/P2SH-Ausgaenge (nicht Exodus) in Reihenfolge; einer -> dieser; sonst die
    /// erste Ausgabe an den Absender uebersprungen und der LETZTE der uebrigen; Nutzlast = alle OP_RETURN mit "omni"
    fn decode(tx: &arcade_chain::Tx, first_input_script: &[u8]) -> Option<(String, String, Vec<u8>)> {
        let addr = |s: &[u8]| -> Option<String> {
            match kind_of(s) {
                Some("legacy") => Some(b58check(111, &s[3..23])),
                Some("nested") => Some(b58check(58, &s[2..22])),
                _ => None,
            }
        };
        let mut payload = Vec::new();
        let mut class_c = false;
        for o in &tx.outputs {
            let s = &o.script_pubkey;
            if s.first() == Some(&0x6a) && s.len() > 1 {
                let (len, at) = if s[1] < 0x4c { (s[1] as usize, 2) } else if s[1] == 0x4c { (s[2] as usize, 3) } else { continue };
                let d = &s[at..at + len];
                if d.len() >= 4 && &d[..4] == b"omni" {
                    class_c = true;
                    payload.extend_from_slice(&d[4..]);
                }
            }
        }
        if !class_c {
            return None;
        }
        let sender = addr(first_input_script)?;
        let cand: Vec<String> = tx.outputs.iter().filter_map(|o| addr(&o.script_pubkey)).filter(|a| a != site().exodus).collect();
        let mut reference = String::new();
        if cand.len() == 1 {
            reference = cand[0].clone();
        } else {
            let mut change_seen = false;
            for a in &cand {
                if *a == sender && !change_seen {
                    change_seen = true;
                    continue;
                }
                reference = a.clone();
            }
        }
        Some((sender, reference, payload))
    }

    /// Dryrun des Stellvertreters: liest wie decode() und meldet gueltig
    fn reading_dryrun(spent: HashMap<String, Vec<u8>>) -> Box<dyn Fn(&[u8]) -> Result<Value, String>> {
        Box::new(move |raw| {
            let tx = arcade_chain::Tx::parse_with(raw, &LITECOIN_TEST.format).map_err(|_| "unreadable")?;
            let first = tx.inputs.first().ok_or("no input")?;
            let script = spent.get(&first.prevout.txid.to_hex()).cloned().ok_or("input unknown")?;
            let (s, r, p) = decode(&tx, &script).ok_or("Not a Master Protocol transaction")?;
            Ok(json!({"valid": true, "sendingaddress": s, "referenceaddress": r, "payloadhex": hex::encode(p)}))
        })
    }

    /// Ein Stellvertreter mit Muenzen fuer Absender und Gebuehren-Adresse und einem lesenden Trockenlauf
    fn mock_with(coins: &[(&(String, Vec<u8>), &[u64])]) -> Mock {
        let mut m = Mock::new();
        let mut spent = HashMap::new();
        for (a, list) in coins {
            m = m.coins(&a.0, list);
            for c in &m.coins[&a.0] {
                spent.insert(c["txid"].as_str().unwrap().to_string(), a.1.clone());
            }
        }
        m.dryrun = reading_dryrun(spent);
        m
    }

    fn property(div: bool, fixed: bool, managed: bool, issuer: &str) -> Value {
        json!({"propertyid": 2147483651u32, "name": "Quantum", "divisible": div, "fixedissuance": fixed, "managedissuance": managed, "issuer": issuer, "non-fungibletoken": false})
    }

    fn parse(d: &Draft) -> arcade_chain::Tx {
        arcade_chain::Tx::parse_with(&unsigned_raw(d), &LITECOIN_TEST.format).unwrap()
    }

    #[test]
    fn amounts_like_strtoint64() {
        assert_eq!(str_to_int64("1", true), 100_000_000);
        assert_eq!(str_to_int64("1.5", true), 150_000_000);
        assert_eq!(str_to_int64(".5", true), 50_000_000);
        assert_eq!(str_to_int64("5.", true), 500_000_000);
        assert_eq!(str_to_int64("0.123456789", true), 12_345_678); // abgeschnitten
        assert_eq!(str_to_int64("1.2.3", true), 0);
        assert_eq!(str_to_int64("-1", true), 0);
        assert_eq!(str_to_int64("abc", true), 0);
        assert_eq!(str_to_int64("7.9", false), 7);
        assert_eq!(str_to_int64("", false), 0);
        assert_eq!(parse_amount("0", true), Err("Invalid amount".into()));
        assert_eq!(parse_amount("0.000000001", true), Err("Invalid amount".into()));
        assert_eq!(format_mp(150_000_000, true), "1.50000000");
        assert_eq!(format_mp(7, false), "7");
        assert_eq!(format_money(1_000_000), "0.01");
        assert_eq!(format_money(100_000_000), "1.00");
        assert_eq!(format_money(123_456_789), "1.23456789");
        assert_eq!(units(&json!("1.50000000")), 150_000_000);
        assert_eq!(units(&json!("-0.00000001")), -1);
        assert_eq!(units(&json!("12")), 12);
        assert_eq!(units(&json!(12)), 12);
    }

    #[test]
    fn value_checks_have_omnilite_messages() {
        assert_eq!(parse_property_id(0), Err("Property identifier is out of range".into()));
        assert!(parse_property_id(4_294_967_295).is_ok());
        assert_eq!(parse_ecosystem(3), Err("Invalid ecosystem (1 = main, 2 = test only)".into()));
        assert_eq!(parse_property_type(5), Err("Invalid property type (1 = indivisible, 2 = divisible only)".into()));
        assert_eq!(parse_managed_property_type(5), Ok(5));
        assert!(parse_managed_property_type(3).is_err());
        assert_eq!(parse_previous_property_id(1), Err("Property appends/replaces are not yet supported".into()));
        assert_eq!(parse_text("x".repeat(256)), Err("Text must not be longer than 255 characters".into()));
        assert!(parse_text("x".repeat(255)).is_ok());
        assert_eq!(parse_dex_payment_window(0), Err("Payment window must be within 1-255 blocks".into()));
        assert_eq!(parse_dex_action(4), Err("Invalid action (1 = new, 2 = update, 3 = cancel only)".into()));
        assert_eq!(parse_deadline(-1), Err("Deadline must be positive".into()));
        assert!(parse_early_bird_bonus(256).is_err());
        assert!(parse_issuer_bonus(-1).is_err());
        assert_eq!(require_sane_reference_amount(1_000_001), Err("Reference amount higher is than 0.01 LTC".into()));
        assert!(require_sane_reference_amount(1_000_000).is_ok());
        assert_eq!(require_property_name(""), Err("Property name must not be empty".into()));
        assert_eq!(require_sane_non_fungible_range(0, 5), Err("Unique range start value must not be zero or negative".into()));
        assert_eq!(require_sane_non_fungible_range(5, 0), Err("Unique range end value must not be zero or negative".into()));
        assert_eq!(require_sane_non_fungible_range(6, 5), Err("Unique range start value must be higher than non-fungible range end value".into()));
        assert!(require_same_ecosystem(2, 2147483651).is_ok());
        assert_eq!(require_same_ecosystem(1, 2147483651), Err("Properties must be in the same ecosystem".into()));
        assert!(require_same_ecosystem(1, 3).is_ok());
        assert_eq!(parse_address("nonsense"), Err("Invalid address".into()));
    }

    #[test]
    fn dust_and_class_c_script_like_omnilite() {
        assert_eq!(omni_dust(&p2pkh(1).1), 5460);
        assert_eq!(omni_dust(&p2sh(1).1), 5400);
        assert_eq!(omni_dust(&p2wpkh(1).1), 2940);
        assert_eq!(omni_dust(&class_c_script(b"x")), 0);
        let s = class_c_script(&[0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 1]);
        assert_eq!(hex::encode(&s), "6a146f6d6e6900000000000000030000000000000001");
        // 76 Bytes Nutzlast + Marke = 80 -> OP_PUSHDATA1
        let s = class_c_script(&[7u8; 76]);
        assert_eq!(&s[..3], &[0x6a, 0x4c, 80]);
        assert_eq!(s.len(), 83);
        // Exodus auf tLTC ist P2SH
        assert_eq!(kind_of(&hex::decode(crate::wallets::script_to(chain(), site().exodus).unwrap()).unwrap()), Some("nested"));
    }

    #[test]
    fn send_layout_reference_change_and_decode() {
        let (from, to) = (p2sh(1), p2pkh(2));
        let m = mock_with(&[(&from, &[30_000, 1_000_000])])
            .on("omni_getproperty", property(true, true, false, "x"))
            .on("omni_getbalance", json!({"balance": "10.00000000", "reserved": "0.00000000", "frozen": "0.00000000"}))
            .on("omni_listpendingtransactions", json!([]));
        let b = json!({"fn": "send", "fromaddress": from.0, "toaddress": to.0, "propertyid": 2147483651u32, "amount": "1.5", "fee": 300});
        let (spec, d, dec) = build(&m, &b).unwrap();
        assert_eq!(m.called("omni_createpayload_simplesend"), Some(json!([2147483651u32, "1.50000000"])));
        assert_eq!(spec.type_int, 0);
        // [OP_RETURN 0, Referenz 5460 an den Empfaenger, Wechselgeld an den Absender]
        assert_eq!(d.outputs.len(), 3);
        assert_eq!(d.outputs[0], (0, class_c_script(b"simplesend")));
        assert_eq!(d.outputs[1], (5460, to.1.clone()));
        assert_eq!(d.outputs[2].1, from.1);
        assert_eq!(d.inputs.len(), 1);
        assert_eq!(d.inputs[0].sats, 1_000_000); // groesste zuerst, reicht allein
        assert_eq!(d.outputs[2].0, 1_000_000 - 5460 - 300);
        assert_eq!(d.fee, 300);
        let (s, r, p) = decode(&parse(&d), &from.1).unwrap();
        assert_eq!((s.as_str(), r.as_str(), p.as_slice()), (from.0.as_str(), to.0.as_str(), &b"simplesend"[..]));
        assert_eq!(dec["referenceaddress"], json!(to.0));
        let tx = tx_json(&d, &spec);
        assert_eq!(tx["kind"], "nested");
        assert_eq!(tx["inputs"][0]["kind"], "nested");
        assert_eq!(tx["outputs"][0]["script"], json!(hex::encode(class_c_script(b"simplesend"))));
    }

    #[test]
    fn send_with_reference_amount_to_self_and_small_change() {
        let from = p2pkh(3);
        let m = mock_with(&[(&from, &[20_000])])
            .on("omni_getproperty", property(false, true, false, "x"))
            .on("omni_getbalance", json!({"balance": "5"}))
            .on("omni_listpendingtransactions", json!([]));
        // an sich selbst, Referenz 0.0001 LTC; Rest 20000-10000-9000 = 1000 < Staub -> in die Gebuehr
        let b = json!({"fn": "send", "fromaddress": from.0, "toaddress": from.0, "propertyid": 3, "amount": "2.9", "referenceamount": "0.0001", "fee": 9000});
        let (_, d, _) = build(&m, &b).unwrap();
        assert_eq!(m.called("omni_createpayload_simplesend"), Some(json!([3, "2"])));
        assert_eq!(d.outputs, vec![(0, class_c_script(b"simplesend")), (10_000, from.1.clone())]);
        assert_eq!(d.fee, 10_000);
        let (s, r, _) = decode(&parse(&d), &from.1).unwrap();
        assert_eq!((s, r), (from.0.clone(), from.0.clone()));
        // zu hohe Referenz
        let b = json!({"fn": "send", "fromaddress": from.0, "toaddress": from.0, "propertyid": 3, "amount": "1", "referenceamount": "0.02"});
        assert_eq!(build(&m, &b).unwrap_err(), "Reference amount higher is than 0.01 LTC");
    }

    #[test]
    fn send_checks_in_omnilite_order() {
        let (from, to) = (p2pkh(4), p2pkh(5));
        let base = || mock_with(&[(&from, &[100_000])]).on("omni_listpendingtransactions", json!([]));
        let b = json!({"fn": "send", "fromaddress": from.0, "toaddress": to.0, "propertyid": 9, "amount": "1"});
        // Property fehlt
        let m = base().on("omni_getproperty", json!({"__error": "Property identifier does not exist"})).on("omni_getbalance", json!({"balance": "0"}));
        assert_eq!(build(&m, &b).unwrap_err(), "Property identifier does not exist");
        // zu wenig
        let m = base().on("omni_getproperty", property(true, true, false, "x")).on("omni_getbalance", json!({"balance": "0.50000000"}));
        assert_eq!(build(&m, &b).unwrap_err(), "Sender has insufficient balance");
        // genug, aber eigene unbestaetigte Sendungen ziehen ab (PendingAdd)
        let m = mock_with(&[(&from, &[100_000])]).on("omni_getproperty", property(true, true, false, "x")).on("omni_getbalance", json!({"balance": "1.50000000"}))
            .on("omni_listpendingtransactions", json!([{"sendingaddress": from.0, "type_int": 0, "propertyid": 9, "amount": "0.60000000"}]));
        assert_eq!(build(&m, &b).unwrap_err(), "Sender has insufficient balance (due to pending transactions)");
        // native SegWit als Absender
        let mut nb = b.clone();
        nb["fromaddress"] = json!("tltc1qcr8te4kr609gcawutmrza0j4xv80jy8z4tygkh");
        assert!(build(&base(), &nb).is_err());
        // ungueltige Menge
        let mut ab = b.clone();
        ab["amount"] = json!("0");
        let m = base().on("omni_getproperty", property(true, true, false, "x"));
        assert_eq!(build(&m, &ab).unwrap_err(), "Invalid amount");
    }

    #[test]
    fn dry_run_refusals() {
        let (from, to, other) = (p2pkh(6), p2pkh(7), p2pkh(8));
        let mut m = mock_with(&[(&from, &[100_000])])
            .on("omni_getproperty", property(false, true, false, "x"))
            .on("omni_getbalance", json!({"balance": "5"}))
            .on("omni_listpendingtransactions", json!([]));
        let b = json!({"fn": "send", "fromaddress": from.0, "toaddress": to.0, "propertyid": 3, "amount": "1"});
        m.dryrun = Box::new(|_| Ok(json!({"valid": false, "invalidreason": "Sender has insufficient balance", "code": -25})));
        assert_eq!(build(&m, &b).unwrap_err(), "OmniLite would mark this transaction invalid: Sender has insufficient balance (code -25) – not built.");
        let o = other.0.clone();
        m.dryrun = Box::new(move |_| Ok(json!({"valid": true, "sendingaddress": "x", "referenceaddress": o})));
        assert!(build(&m, &b).unwrap_err().contains("as the sender"));
        let (f, o) = (from.0.clone(), other.0.clone());
        m.dryrun = Box::new(move |_| Ok(json!({"valid": true, "sendingaddress": f, "referenceaddress": o})));
        assert!(build(&m, &b).unwrap_err().contains("as the receiver"));
        let (f, t) = (from.0.clone(), to.0.clone());
        m.dryrun = Box::new(move |_| Ok(json!({"valid": true, "sendingaddress": f, "referenceaddress": t, "type_int": 4})));
        assert!(build(&m, &b).unwrap_err().contains("type 4"));
        m.dryrun = Box::new(|_| Err("node off".into()));
        assert_eq!(build(&m, &b).unwrap_err(), "Dry run: node off");
    }

    #[test]
    fn funded_send_layout_like_create_funded_transaction() {
        let (from, to, feeaddr) = (p2pkh(9), p2sh(10), p2pkh(11));
        let m = mock_with(&[(&from, &[1_000, 2_000]), (&feeaddr, &[50_000, 400_000])])
            .on("omni_getproperty", property(true, true, false, "x"))
            .on("omni_getbalance", json!({"balance": "3.00000000"}))
            .on("omni_listpendingtransactions", json!([]));
        let b = json!({"fn": "funded_send", "fromaddress": from.0, "toaddress": to.0, "propertyid": 2147483651u32, "amount": "3", "feeaddress": feeaddr.0, "fee": 10_000});
        let (spec, d, _) = build(&m, &b).unwrap();
        assert!(matches!(spec.layout, Layout::Funded { .. }));
        // alle Muenzen des Absenders zuerst, dann so viele der Gebuehren-Adresse wie noetig (groesste zuerst)
        assert_eq!(d.inputs.iter().map(|c| (c.address.clone(), c.sats)).collect::<Vec<_>>(),
            vec![(from.0.clone(), 2_000), (from.0.clone(), 1_000), (feeaddr.0.clone(), 400_000)]);
        // [Wechselgeld an die Gebuehren-Adresse, OP_RETURN, Referenz 5400 (P2SH)]
        assert_eq!(d.outputs[0], (403_000 - 5_400 - 10_000, feeaddr.1.clone()));
        assert_eq!(d.outputs[1], (0, class_c_script(b"simplesend")));
        assert_eq!(d.outputs[2], (5_400, to.1.clone()));
        assert_eq!(d.fee, 10_000);
        let (s, r, _) = decode(&parse(&d), &from.1).unwrap();
        assert_eq!((s, r), (from.0.clone(), to.0.clone()));
        // Empfaenger = Gebuehren-Adresse: kein Referenz-Ausgang, das Wechselgeld ist die Referenz
        let b2 = json!({"fn": "funded_send", "fromaddress": from.0, "toaddress": feeaddr.0, "propertyid": 2147483651u32, "amount": "1", "feeaddress": feeaddr.0, "fee": 10_000});
        let (_, d, _) = build(&m, &b2).unwrap();
        assert_eq!(d.outputs.len(), 2);
        assert_eq!(d.outputs[0].1, feeaddr.1);
        let (_, r, _) = decode(&parse(&d), &from.1).unwrap();
        assert_eq!(r, feeaddr.0);
        // Gebuehren-Adresse zu arm
        let m2 = mock_with(&[(&from, &[1_000]), (&feeaddr, &[2_000])])
            .on("omni_getproperty", property(true, true, false, "x")).on("omni_getbalance", json!({"balance": "3.00000000"})).on("omni_listpendingtransactions", json!([]));
        assert!(build(&m2, &b).unwrap_err().contains("holds too little to pay the fee"));
        // Absender ohne Muenzen
        let m3 = mock_with(&[(&feeaddr, &[400_000])])
            .on("omni_getproperty", property(true, true, false, "x")).on("omni_getbalance", json!({"balance": "3.00000000"})).on("omni_listpendingtransactions", json!([]));
        assert!(build(&m3, &b).unwrap_err().starts_with("Error choosing inputs"));
    }

    #[test]
    fn funded_sendall_and_sendall() {
        let (from, to, feeaddr) = (p2sh(12), p2pkh(13), p2pkh(14));
        let m = mock_with(&[(&from, &[100_000]), (&feeaddr, &[100_000])]);
        let b = json!({"fn": "funded_sendall", "fromaddress": from.0, "toaddress": to.0, "ecosystem": 2, "feeaddress": feeaddr.0, "fee": 500});
        let (spec, d, _) = build(&m, &b).unwrap();
        assert_eq!(spec.type_int, 4);
        assert_eq!(m.called("omni_createpayload_sendall"), Some(json!([2])));
        assert_eq!(d.inputs.len(), 1); // die Muenze des Absenders reicht
        assert_eq!(d.outputs, vec![(100_000 - 5_460 - 500, feeaddr.1.clone()), (0, class_c_script(b"sendall")), (5_460, to.1.clone())]);
        let b = json!({"fn": "sendall", "fromaddress": from.0, "toaddress": to.0, "ecosystem": 1, "fee": 500});
        let (_, d, _) = build(&m, &b).unwrap();
        assert_eq!(d.outputs, vec![(0, class_c_script(b"sendall")), (5_460, to.1.clone()), (100_000 - 5_460 - 500, from.1.clone())]);
        let (s, r, _) = decode(&parse(&d), &from.1).unwrap();
        assert_eq!((s, r), (from.0.clone(), to.0.clone()));
        assert_eq!(build(&m, &json!({"fn": "sendall", "fromaddress": from.0, "toaddress": to.0, "ecosystem": 3})).unwrap_err(), "Invalid ecosystem (1 = main, 2 = test only)");
    }

    fn nft_mock(owner: &str, coins_for: &(String, Vec<u8>)) -> Mock {
        let mut p = property(false, false, true, owner);
        p["non-fungibletoken"] = json!(true);
        mock_with(&[(coins_for, &[100_000])])
            .on("omni_getproperty", p)
            .on("omni_getbalance", json!({"balance": "10"}))
            .on("omni_listpendingtransactions", json!([]))
            .on("omni_getnonfungibletokenranges", json!([{"address": owner, "tokenstart": 1, "tokenend": 10, "amount": 10}, {"address": "other", "tokenstart": 11, "tokenend": 20, "amount": 10}]))
    }

    #[test]
    fn sendnonfungible_checks_and_layout() {
        let (from, to) = (p2pkh(15), p2pkh(16));
        let m = nft_mock(&from.0, &from);
        let b = json!({"fn": "sendnonfungible", "fromaddress": from.0, "toaddress": to.0, "propertyid": 2147483651u32, "tokenstart": 3, "tokenend": 7, "fee": 400});
        let (spec, d, _) = build(&m, &b).unwrap();
        assert_eq!(spec.type_int, 5);
        assert_eq!(m.called("omni_createpayload_sendnonfungible"), Some(json!([2147483651u32, 3, 7])));
        assert_eq!(d.outputs[1], (5_460, to.1.clone()));
        let (_, r, _) = decode(&parse(&d), &from.1).unwrap();
        assert_eq!(r, to.0);
        // Bereich ueber zwei Besitzer
        let mut b2 = b.clone();
        b2["tokenend"] = json!(12);
        assert_eq!(build(&m, &b2).unwrap_err(), "Sender does not own the range");
        // fremder Bereich
        let mut b3 = b.clone();
        b3["tokenstart"] = json!(11);
        b3["tokenend"] = json!(11);
        assert_eq!(build(&m, &b3).unwrap_err(), "Sender does not own the range");
    }

    #[test]
    fn setnonfungibledata_sender_is_derived() {
        let (issuer, holder) = (p2pkh(17), p2pkh(18));
        // Halter-Daten: Absender = Besitzer von tokenstart
        let m = nft_mock(&holder.0, &holder);
        let b = json!({"fn": "setnonfungibledata", "fromaddress": holder.0, "propertyid": 2147483651u32, "tokenstart": 2, "tokenend": 4, "issuer": false, "data": "hello", "fee": 300});
        let (spec, d, _) = build(&m, &b).unwrap();
        assert_eq!(spec.from, holder.0);
        assert_eq!(spec.type_int, 201);
        assert_eq!(m.called("omni_createpayload_setnonfungibledata"), Some(json!([2147483651u32, 2, 4, false, "hello"])));
        assert_eq!(d.outputs.len(), 2); // OP_RETURN + Wechselgeld
        // ueber zwei Besitzer
        let mut b2 = b.clone();
        b2["tokenend"] = json!(15);
        assert_eq!(build(&m, &b2).unwrap_err(), "Range set owned by multiple addresses, set data one owner a time");
        // Herausgeber-Daten: Absender = Herausgeber; die gewaehlte Adresse muss es sein
        let m = nft_mock(&issuer.0, &issuer);
        let b3 = json!({"fn": "setnonfungibledata", "fromaddress": holder.0, "propertyid": 2147483651u32, "tokenstart": 2, "tokenend": 15, "issuer": true, "data": "x"});
        assert!(build(&m, &b3).unwrap_err().contains("the issuer"));
        let mut b4 = b3.clone();
        b4["fromaddress"] = json!(issuer.0);
        assert_eq!(build(&m, &b4).unwrap().0.from, issuer.0);
    }

    #[test]
    fn issuances_have_no_reference_and_check_like_omnilite() {
        let from = p2sh(19);
        let m = mock_with(&[(&from, &[100_000])])
            .on("omni_getproperty", property(true, true, false, "x"));
        let base = json!({"fromaddress": from.0, "ecosystem": 2, "type": 2, "previousid": 0, "category": "Cat", "subcategory": "Sub", "name": "Quantum", "url": "u", "data": "d", "fee": 300});
        let mut b = base.clone();
        b["fn"] = json!("issuancefixed");
        b["amount"] = json!("1000");
        let (spec, d, _) = build(&m, &b).unwrap();
        assert_eq!(spec.type_int, 50);
        assert_eq!(m.called("omni_createpayload_issuancefixed"), Some(json!([2, 2, 0, "Cat", "Sub", "Quantum", "u", "d", "1000.00000000"])));
        assert_eq!(d.outputs, vec![(0, class_c_script(b"issuancefixed")), (100_000 - 300, from.1.clone())]);
        let (_, r, _) = decode(&parse(&d), &from.1).unwrap();
        assert_eq!(r, from.0); // einziger Kandidat: das Wechselgeld
        // NFT nur bei managed
        let mut bt = b.clone();
        bt["type"] = json!(5);
        assert_eq!(build(&m, &bt).unwrap_err(), "Invalid property type (1 = indivisible, 2 = divisible only)");
        let mut bm = base.clone();
        bm["fn"] = json!("issuancemanaged");
        bm["type"] = json!(5);
        let (spec, _, _) = build(&m, &bm).unwrap();
        assert_eq!(spec.type_int, 54);
        assert_eq!(m.called("omni_createpayload_issuancemanaged"), Some(json!([2, 5, 0, "Cat", "Sub", "Quantum", "u", "d"])));
        let mut bn = bm.clone();
        bn["name"] = json!("");
        assert_eq!(build(&m, &bn).unwrap_err(), "Property name must not be empty");
        let mut bp = bm.clone();
        bp["previousid"] = json!(7);
        assert_eq!(build(&m, &bp).unwrap_err(), "Property appends/replaces are not yet supported");
        // Crowdsale
        let mut bc = base.clone();
        bc["fn"] = json!("issuancecrowdsale");
        bc["type"] = json!(1);
        bc["propertyiddesired"] = json!(2147483651u32);
        bc["tokensperunit"] = json!("100");
        bc["deadline"] = json!(1_900_000_000i64);
        bc["earlybonus"] = json!(10);
        bc["issuerpercentage"] = json!(5);
        let (spec, _, _) = build(&m, &bc).unwrap();
        assert_eq!(spec.type_int, 51);
        assert_eq!(m.called("omni_createpayload_issuancecrowdsale"), Some(json!([2, 1, 0, "Cat", "Sub", "Quantum", "u", "d", 2147483651u32, "100", 1_900_000_000i64, 10, 5])));
        let mut be = bc.clone();
        be["ecosystem"] = json!(1);
        assert_eq!(build(&m, &be).unwrap_err(), "Properties must be in the same ecosystem");
        // zu grosse Nutzlast: Class B waere noetig
        let m2 = Mock { answers: m.answers.clone(), coins: m.coins.clone(), calls: RefCell::new(Vec::new()), dryrun: Box::new(|_| Ok(json!({"valid": true}))) };
        struct Big(Mock);
        impl Node for Big {
            fn call(&self, method: &str, params: Value) -> Result<Value, String> {
                if method.starts_with("omni_createpayload_") { return Ok(json!("00".repeat(77))); }
                self.0.call(method, params)
            }
            fn coins(&self, a: &str) -> Result<Vec<Value>, String> { Node::coins(&self.0, a) }
        }
        assert!(build(&Big(m2), &b).unwrap_err().contains("Class B"));
    }

    #[test]
    fn issuer_functions() {
        let (issuer, other, to) = (p2pkh(20), p2pkh(21), p2pkh(22));
        let managed = || mock_with(&[(&issuer, &[100_000]), (&other, &[100_000])])
            .on("omni_getproperty", property(true, false, true, &issuer.0))
            .on("omni_getbalance", json!({"balance": "5.00000000"}))
            .on("omni_listpendingtransactions", json!([]));
        let m = managed();
        // grant an einen Empfaenger, mit grantdata
        let b = json!({"fn": "grant", "fromaddress": issuer.0, "toaddress": to.0, "propertyid": 2147483651u32, "amount": "7", "grantdata": "nft-data", "fee": 300});
        let (spec, d, _) = build(&m, &b).unwrap();
        assert_eq!(spec.type_int, 55);
        assert_eq!(m.called("omni_createpayload_grant"), Some(json!([2147483651u32, "7.00000000", "nft-data"])));
        assert_eq!(d.outputs[1], (5_460, to.1.clone()));
        assert_eq!(decode(&parse(&d), &issuer.1).unwrap().1, to.0);
        // grant ohne Empfaenger: an sich selbst, kein Referenz-Ausgang
        let b = json!({"fn": "grant", "fromaddress": issuer.0, "toaddress": "", "propertyid": 2147483651u32, "amount": "7", "fee": 300});
        let (_, d, _) = build(&m, &b).unwrap();
        assert_eq!(d.outputs.len(), 2);
        assert_eq!(decode(&parse(&d), &issuer.1).unwrap().1, issuer.0);
        // nicht der Herausgeber
        let b = json!({"fn": "grant", "fromaddress": other.0, "toaddress": "", "propertyid": 2147483651u32, "amount": "7"});
        assert_eq!(build(&m, &b).unwrap_err(), "Sender is not authorized to manage the property");
        // revoke
        let b = json!({"fn": "revoke", "fromaddress": issuer.0, "propertyid": 2147483651u32, "amount": "2", "memo": "burn", "fee": 300});
        let (spec, d, _) = build(&m, &b).unwrap();
        assert_eq!(spec.type_int, 56);
        assert_eq!(m.called("omni_createpayload_revoke"), Some(json!([2147483651u32, "2.00000000", "burn"])));
        assert_eq!(d.outputs.len(), 2);
        let b = json!({"fn": "revoke", "fromaddress": issuer.0, "propertyid": 2147483651u32, "amount": "6"});
        assert_eq!(build(&m, &b).unwrap_err(), "Sender has insufficient balance");
        // changeissuer: Referenz an den neuen Herausgeber
        let b = json!({"fn": "changeissuer", "fromaddress": issuer.0, "toaddress": to.0, "propertyid": 2147483651u32, "fee": 300});
        let (spec, d, _) = build(&m, &b).unwrap();
        assert_eq!(spec.type_int, 70);
        assert_eq!(decode(&parse(&d), &issuer.1).unwrap().1, to.0);
        // freezing an/aus, freeze/unfreeze (Adresse in der Nutzlast, kein Referenz-Ausgang)
        for (f, t) in [("enablefreezing", 71), ("disablefreezing", 72)] {
            let (spec, d, _) = build(&m, &json!({"fn": f, "fromaddress": issuer.0, "propertyid": 2147483651u32})).unwrap();
            assert_eq!(spec.type_int, t);
            assert_eq!(m.called(&format!("omni_createpayload_{f}")), Some(json!([2147483651u32])));
            assert_eq!(d.outputs.len(), 2);
        }
        let mut m2 = managed();
        let (i, t) = (issuer.0.clone(), to.0.clone());
        m2.dryrun = Box::new(move |_| Ok(json!({"valid": true, "sendingaddress": i, "referenceaddress": t})));
        for (f, ty) in [("freeze", 185), ("unfreeze", 186)] {
            let (spec, d, _) = build(&m2, &json!({"fn": f, "fromaddress": issuer.0, "toaddress": to.0, "propertyid": 2147483651u32, "amount": "1"})).unwrap();
            assert_eq!(spec.type_int, ty);
            assert_eq!(m2.called(&format!("omni_createpayload_{f}")), Some(json!([to.0, 2147483651u32, "1.00000000"])));
            assert_eq!(d.outputs.len(), 2);
            assert!(d.outputs.iter().all(|o| o.1 != to.1));
        }
        // nicht managed
        let fixed = mock_with(&[(&issuer, &[100_000])]).on("omni_getproperty", property(true, true, false, &issuer.0));
        assert_eq!(build(&fixed, &json!({"fn": "enablefreezing", "fromaddress": issuer.0, "propertyid": 2147483651u32})).unwrap_err(),
            "Property identifier does not refer to a managed property");
    }

    #[test]
    fn crowdsale_close_and_sto_and_anydata() {
        let issuer = p2pkh(23);
        let m = mock_with(&[(&issuer, &[100_000])])
            .on("omni_getproperty", property(false, false, false, &issuer.0))
            .on("omni_getcrowdsale", json!({"active": true}))
            .on("omni_getbalance", json!({"balance": "50"}))
            .on("omni_listpendingtransactions", json!([]));
        let (spec, d, _) = build(&m, &json!({"fn": "closecrowdsale", "fromaddress": issuer.0, "propertyid": 2147483651u32, "fee": 300})).unwrap();
        assert_eq!(spec.type_int, 53);
        assert_eq!(d.outputs.len(), 2);
        let closed = mock_with(&[(&issuer, &[100_000])]).on("omni_getproperty", property(false, false, false, &issuer.0)).on("omni_getcrowdsale", json!({"active": false}));
        assert_eq!(build(&closed, &json!({"fn": "closecrowdsale", "fromaddress": issuer.0, "propertyid": 2147483651u32})).unwrap_err(),
            "Property identifier does not refer to an active crowdsale");
        let fixed = mock_with(&[(&issuer, &[100_000])]).on("omni_getproperty", property(false, true, false, &issuer.0));
        assert_eq!(build(&fixed, &json!({"fn": "closecrowdsale", "fromaddress": issuer.0, "propertyid": 2147483651u32})).unwrap_err(),
            "Property identifier does not refer to a crowdsale");
        // STO: Verteilung an die Halter einer anderen Property
        let (spec, d, _) = build(&m, &json!({"fn": "sto", "fromaddress": issuer.0, "propertyid": 2147483651u32, "amount": "10", "distributionproperty": 2147483652u32, "fee": 300})).unwrap();
        assert_eq!(spec.type_int, 3);
        assert_eq!(m.called("omni_createpayload_sto"), Some(json!([2147483651u32, "10", 2147483652u32])));
        assert_eq!(d.outputs.len(), 2);
        build(&m, &json!({"fn": "sto", "fromaddress": issuer.0, "propertyid": 2147483651u32, "amount": "10"})).unwrap();
        assert_eq!(m.called("omni_createpayload_sto"), Some(json!([2147483651u32, "10", 2147483651u32])));
        // anydata ohne und mit Empfaenger
        let to = p2pkh(24);
        let (spec, d, _) = build(&m, &json!({"fn": "anydata", "fromaddress": issuer.0, "data": "DEADbeef", "fee": 300})).unwrap();
        assert_eq!(spec.type_int, 200);
        assert_eq!(m.called("omni_createpayload_anydata"), Some(json!(["deadbeef"])));
        assert_eq!(d.outputs.len(), 2);
        let (_, d, _) = build(&m, &json!({"fn": "anydata", "fromaddress": issuer.0, "data": "00", "toaddress": to.0})).unwrap();
        assert_eq!(decode(&parse(&d), &issuer.1).unwrap().1, to.0);
        assert_eq!(build(&m, &json!({"fn": "anydata", "fromaddress": issuer.0, "data": "zz"})).unwrap_err(), "data must be hexadecimal");
    }

    #[test]
    fn dex_sell_accept_and_pay() {
        let (seller, buyer) = (p2pkh(25), p2sh(26));
        let offer = json!({"txid": "aa", "propertyid": 2147483651u32, "seller": seller.0, "amountavailable": "10.00000000", "litecoindesired": "0.10000000",
            "timelimit": 20, "minimumfee": "0.00010000", "accepts": [{"buyer": buyer.0, "block": 100, "blocksleft": 15, "amount": "5.00000000", "amounttopay": "0.05000000"}]});
        let mk = |sells: Value| mock_with(&[(&seller, &[100_000]), (&buyer, &[9_000_000])])
            .on("omni_getproperty", property(true, true, false, "x"))
            .on("omni_getbalance", json!({"balance": "10.00000000"}))
            .on("omni_listpendingtransactions", json!([]))
            .on("omni_getactivedexsells", sells);
        // neues Angebot
        let m = mk(json!([]));
        let b = json!({"fn": "newdexorder", "fromaddress": seller.0, "propertyidforsale": 2147483651u32, "amountforsale": "10", "amountdesired": "0.1", "paymentwindow": 20, "minacceptfee": "0.0001", "fee": 300});
        let (spec, d, _) = build(&m, &b).unwrap();
        assert_eq!(spec.type_int, 20);
        assert_eq!(m.called("omni_createpayload_dexsell"), Some(json!([2147483651u32, "10.00000000", "0.10000000", 20, "0.00010000", 1])));
        assert_eq!(d.outputs.len(), 2);
        // dexsell mit action, und schon ein Angebot da
        let m = mk(json!([offer]));
        let mut b2 = b.clone();
        b2["fn"] = json!("dexsell");
        b2["action"] = json!(1);
        assert_eq!(build(&m, &b2).unwrap_err(), "Another active sell offer from the given address already exists on the distributed exchange");
        b2["action"] = json!(2);
        build(&m, &b2).unwrap();
        // cancel: Mengen werden nicht gelesen (0)
        let (_, _, _) = build(&m, &json!({"fn": "canceldexorder", "fromaddress": seller.0, "propertyidforsale": 2147483651u32})).unwrap();
        assert_eq!(m.called("omni_createpayload_dexsell"), Some(json!([2147483651u32, "0.00000000", "0.00000000", 0, "0.00000000", 3])));
        let m0 = mk(json!([]));
        assert_eq!(build(&m0, &json!({"fn": "updatedexorder", "fromaddress": seller.0, "propertyidforsale": 2147483651u32, "amountforsale": "1", "amountdesired": "1", "paymentwindow": 5, "minacceptfee": "0"})).unwrap_err(),
            "No matching sell offer on the distributed exchange");
        // accept: Referenz an den Verkaeufer, Gebuehr mindestens minimumfee
        let b = json!({"fn": "dexaccept", "fromaddress": buyer.0, "toaddress": seller.0, "propertyid": 2147483651u32, "amount": "5", "fee": 100});
        let (spec, d, _) = build(&m, &b).unwrap();
        assert_eq!(spec.type_int, 22);
        assert_eq!(spec.min_fee, 10_000);
        assert_eq!(d.fee, 10_000);
        assert_eq!(d.outputs[1], (5_460, seller.1.clone()));
        assert_eq!(decode(&parse(&d), &buyer.1).unwrap().1, seller.0);
        // unsichere Angebote nur mit override
        let mut risky = offer.clone();
        risky["timelimit"] = json!(5);
        let m = mk(json!([risky]));
        assert_eq!(build(&m, &b).unwrap_err(), "Payment window is less than 10 blocks (use override = true to continue)");
        let mut bo = b.clone();
        bo["override"] = json!(true);
        build(&m, &bo).unwrap();
        // pay: [Exodus 5400 (P2SH), Verkaeufer, Wechselgeld an den Kaeufer]; der Trockenlauf sieht nichts -> abgelehnt
        let m = mk(json!([offer]));
        let b = json!({"fn": "dexpay", "fromaddress": buyer.0, "toaddress": seller.0, "propertyid": 2147483651u32, "amount": "0.05", "fee": 500});
        let err = build(&m, &b).unwrap_err();
        assert!(err.contains("never sees DEx payments"), "{err}");
        // der Kaeufer haelt zu wenig fuer 0.05 tLTC + Exodus + Gebuehr
        let poor = mk(json!([offer])).coins(&buyer.0, &[2_000_000]);
        assert!(build(&poor, &b).unwrap_err().starts_with("Insufficient funds"));
        // ueberzahlen / bei unteilbaren unterzahlen
        let mut bh = b.clone();
        bh["amount"] = json!("0.06");
        assert_eq!(build(&m, &bh).unwrap_err(), "Paying more than required: 0.05 LTC to pay for 5.00000000 tokens");
        let mi = mock_with(&[(&buyer, &[9_000_000])]).on("omni_getproperty", property(false, true, false, "x")).on("omni_getactivedexsells", json!([offer]));
        let mut bl = b.clone();
        bl["amount"] = json!("0.01");
        assert_eq!(build(&mi, &bl).unwrap_err(), "Paying less than required: 0.05 LTC to pay for 5.00000000 tokens");
        // kein Accept
        let mut bn = b.clone();
        bn["fromaddress"] = json!(p2pkh(27).0);
        assert_eq!(build(&m, &bn).unwrap_err(), "No matching accept order on the distributed exchange");
    }

    #[test]
    fn dexpay_layout_with_enough_coins() {
        let (seller, buyer) = (p2pkh(28), p2pkh(29));
        let offer = json!({"propertyid": 5, "seller": seller.0, "accepts": [{"buyer": buyer.0, "amount": "3", "amounttopay": "0.03000000", "blocksleft": 9}]});
        let m = mock_with(&[(&buyer, &[1_000_000, 5_000_000])]).on("omni_getproperty", property(false, true, false, "x")).on("omni_getactivedexsells", json!([offer]));
        let b = json!({"fn": "dexpay", "fromaddress": buyer.0, "toaddress": seller.0, "propertyid": 5, "amount": "0.03", "fee": 700});
        let spec = plan(&m, &b).unwrap();
        let d = assemble(&spec, &spendable(&m, &buyer.0, &buyer.1).unwrap(), &[], 700).unwrap();
        let exodus = hex::decode(crate::wallets::script_to(chain(), site().exodus).unwrap()).unwrap();
        assert_eq!(d.outputs, vec![(5_400, exodus), (3_000_000, seller.1.clone()), (5_000_000 - 5_400 - 3_000_000 - 700, buyer.1.clone())]);
        assert_eq!(d.inputs.len(), 1);
        // als Omni nicht lesbar (kein OP_RETURN mit "omni")
        assert!(decode(&parse(&d), &buyer.1).is_none());
    }

    #[test]
    fn pending_like_pendingadd() {
        let a = "A";
        let list = json!([
            {"sendingaddress": a, "type_int": 0, "propertyid": 7, "amount": "1.00000000"},
            {"sendingaddress": a, "type_int": 5, "propertyid": 8, "amount": "3"},
            {"sendingaddress": a, "type_int": 3, "propertyid": 7, "amount": "0.50000000"},
            {"sendingaddress": a, "type_int": 20, "propertyid": 9, "amount": "2", "action": "new"},
            {"sendingaddress": a, "type_int": 20, "propertyid": 9, "amount": "4", "action": "cancel"},
            {"sendingaddress": a, "type_int": 55, "propertyid": 7, "amount": "9.00000000"},
            {"sendingaddress": "B", "type_int": 0, "propertyid": 7, "amount": "1.00000000"},
        ]);
        let p = pending_from(&list, a);
        assert_eq!(p.get(&7), Some(&150_000_000));
        assert_eq!(p.get(&8), Some(&3));
        assert_eq!(p.get(&9), Some(&2));
    }

    #[test]
    fn wallet_view_deducts_own_pending() {
        let (a, n) = (p2sh(30), p2pkh(31));
        let m = Mock::new()
            .on("omni_getallbalancesforaddress", json!([{"propertyid": 2147483651u32, "name": "Quantum", "balance": "5.00000000", "reserved": "1.00000000", "frozen": "0.00000000"}]))
            .on("omni_listpendingtransactions", json!([{"sendingaddress": a.0, "type_int": 0, "propertyid": 2147483651u32, "amount": "2.00000000"}]));
        let v = wallet(&m, &json!({"addresses": [a.0, n.0]})).unwrap();
        let t = &v["addresses"][0]["tokens"][0];
        assert_eq!(t["available"], "3.00000000");
        assert_eq!(t["pending_out"], "2.00000000");
        assert_eq!(t["reserved"], "1.00000000");
        assert!(wallet(&m, &json!({"addresses": []})).is_err());
        let m = Mock::new().on("omni_getallbalancesforaddress", json!({"__error": "Address not found"})).on("omni_listpendingtransactions", json!([]));
        let v = wallet(&m, &json!({"addresses": [a.0]})).unwrap();
        assert_eq!(v["addresses"][0]["tokens"], json!([]));
    }

    #[test]
    fn only_read_methods_pass() {
        let m = Mock::new().on("omni_getinfo", json!({"block": 5}));
        assert_eq!(query(&m, &json!({"method": "omni_getinfo"})).unwrap(), json!({"block": 5}));
        assert!(query(&m, &json!({"method": "sendrawtransaction", "params": ["00"]})).is_err());
        assert!(query(&m, &json!({"method": "omni_dryrun", "params": ["00"]})).is_err());
        assert!(query(&m, &json!({"method": "omni_getinfo", "params": {"a": 1}})).is_err());
        for f in FUNCTIONS {
            assert!(!f.0.is_empty());
        }
        assert_eq!(FUNCTIONS.len(), 25);
    }

    #[test]
    fn offer_passes_the_chainsend_equality_check() {
        // dieselbe Pruefung wie wallets::pay_send: die signierte Transaktion hat genau die Ein- und Ausgaenge des Angebots
        let (from, to) = (p2pkh(32), p2pkh(33));
        let m = mock_with(&[(&from, &[100_000])])
            .on("omni_getproperty", property(true, true, false, "x"))
            .on("omni_getbalance", json!({"balance": "10.00000000"}))
            .on("omni_listpendingtransactions", json!([]));
        let (spec, d, _) = build(&m, &json!({"fn": "send", "fromaddress": from.0, "toaddress": to.0, "propertyid": 3, "amount": "1", "fee": 250})).unwrap();
        let tx = tx_json(&d, &spec);
        let t = parse(&d);
        let want_out = tx["outputs"].as_array().unwrap();
        assert!(t.outputs.len() == want_out.len() && t.outputs.iter().zip(want_out).all(|(o, w)| w["value"].as_u64() == Some(o.value) && w["script"].as_str() == Some(hex::encode(&o.script_pubkey).as_str())));
        let want_in = tx["inputs"].as_array().unwrap();
        assert!(t.inputs.iter().zip(want_in).all(|(i, w)| Some(i.prevout.txid.to_hex()) == w["txid"].as_str().map(String::from) && w["vout"].as_u64() == Some(i.prevout.vout as u64)));
    }
}

#[cfg(test)]
mod site_tests {
    use super::*;

    /// tBTC (user 2026-12-11): its own Exodus, unit and addresses; tLTC stays the default
    #[test]
    fn btctest_site() {
        assert_eq!(site().net, "ltctest");
        let (a, s) = with_site("btctest", || {
            assert_eq!((site().unit, site().exodus, site().freedex), ("tBTC", "msAELzWWnMGAAJ5PKuoYwTjyBZt4rmD7pT", false));
            parse_address(" tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx ").unwrap()
        })
        .unwrap();
        assert_eq!((a.as_str(), hex::encode(s)), ("tb1qw508d6qejxtdg4y5r3zarvary0c5xw7kxpjzsx", "0014751e76e8199196d454941c45d1b3a323f1433bd6".to_string()));
        assert!(with_site("btctest", || parse_address("QeVAq4mudsSSvyM6mBkd7cUuPsgBBrLq83")).unwrap().is_err(), "a tLTC address is no tBTC address");
        assert_eq!(site().net, "ltctest");
        assert!(with_site("kot", || ()).is_none());
    }
}
