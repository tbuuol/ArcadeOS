//! Etappe 3d: Feature-Aktivierung (65534), Deaktivierung (65533), Hinweise (65535) und die Hoehen, die sie aendern
//! (rules.cpp ActivateFeature/DeactivateFeature/IsFeatureActivated/IsTransactionTypeAllowed, activation.cpp,
//! notifications.cpp; Spezifikation /state/log/omni-state-3d-spec.md §0, §5).
//!
//! Omni Core haelt die Parameter, die ausstehenden/erledigten Aktivierungen und die Hinweise nur im Speicher: eine
//! normale Reorg setzt sie nicht zurueck, eine Reorg ueber 71/72/185/186 (volles Neu-Einlesen) baut sie aus der aktiven
//! Kette neu (Weg 2, state.rs pending_work). Hier: ein Schluessel `A` (JSON) live ohne Rueckweg; Entscheidung des
//! Nutzers 2026-12-02 ("genau wie Omni Core", ein Knoten, der nie neu startet).
//! OMNICORE_VERSION und min_client_version werden vermerkt, halten den Index aber nie an (Entscheidung 4).

use crate::params::{OmniNet, Rules};
use crate::state::{is_test_eco, Ctx, Rule, TxIn, R};
use serde_json::{json, Value};

/// OMNICORE_VERSION auf master (0.11.0.0, version.h)
pub const OMNICORE_VERSION: u32 = 110_000_000;
/// OMNICORE_VERSION von OmniLite 0.18.1 (0.9.1.0, version.h; Spezifikation omni-omnilite-spec.md D5)
pub const OMNILITE_VERSION: u32 = 90_001_000;

/// Die Versionsnummer, mit der ein Regelsatz rechnet
fn version(net: &OmniNet) -> u32 {
    match net.rules {
        Rules::OmniCore => OMNICORE_VERSION,
        Rules::OmniLite => OMNILITE_VERSION,
    }
}

/// Der Schluessel des Aktivierungs-Stands
pub(crate) const K_ACT: &[u8] = b"A";

/// Die Feature-Nummer eines Parameters (rules.h FEATURE_*); ohne Nummer: fest. OmniLite kennt nur 10, 14, 15, 16 und
/// 18 (D2).
fn feature_id(rules: Rules, r: Rule) -> Option<u16> {
    if rules == Rules::OmniLite {
        return Some(match r {
            Rule::StoV1 => 10,
            Rule::FreezeNotice => 14,
            Rule::FreeDex => 15,
            Rule::NonFungible => 16,
            Rule::NftIssuer => 18,
            _ => return None,
        });
    }
    Some(match r {
        Rule::ClassC => 1,
        Rule::MetaDex => 2,
        Rule::Bet => 3,
        Rule::GrantEffects => 4,
        Rule::DexMath => 5,
        Rule::SendAll => 6,
        Rule::Crossover => 7,
        Rule::TradeAllPairs => 8,
        Rule::Fees => 9,
        Rule::StoV1 => 10,
        Rule::FreezeNotice => 14,
        Rule::FreeDex => 15,
        Rule::NonFungible => 16,
        Rule::Delegated => 17,
        _ => return None,
    })
}

fn rule_of(rules: Rules, id: u16) -> Option<Rule> {
    if rules == Rules::OmniLite {
        return Some(match id {
            10 => Rule::StoV1,
            14 => Rule::FreezeNotice,
            15 => Rule::FreeDex,
            16 => Rule::NonFungible,
            18 => Rule::NftIssuer,
            _ => return None,
        });
    }
    Some(match id {
        1 => Rule::ClassC,
        2 => Rule::MetaDex,
        3 => Rule::Bet,
        4 => Rule::GrantEffects,
        5 => Rule::DexMath,
        6 => Rule::SendAll,
        7 => Rule::Crossover,
        8 => Rule::TradeAllPairs,
        9 => Rule::Fees,
        10 => Rule::StoV1,
        14 => Rule::FreezeNotice,
        15 => Rule::FreeDex,
        16 => Rule::NonFungible,
        17 => Rule::Delegated,
        _ => return None,
    })
}

/// GetFeatureName
pub fn feature_name(rules: Rules, id: u16) -> &'static str {
    if rules == Rules::OmniLite {
        return match id {
            10 => "Cross-property Send To Owners",
            14 => "Activate the waiting period for enabling freezing",
            15 => "Activate trading of any token on the distributed exchange",
            16 => "Uniquely identifiable tokens",
            18 => "NFT issuer data update by issuers only",
            _ => "Unknown feature",
        };
    }
    match id {
        1 => "Class C transaction encoding",
        2 => "Distributed Meta Token Exchange",
        3 => "Bet transactions",
        4 => "Remove grant side effects",
        5 => "DEx integer math update",
        6 => "Send All transactions",
        7 => "Disable crowdsale ecosystem crossovers",
        8 => "Allow trading all pairs on the Distributed Exchange",
        9 => "Fee system (inc 0.05% fee from trades of non-Omni pairs)",
        10 => "Cross-property Send To Owners",
        14 => "Activate the waiting period for enabling freezing",
        15 => "Activate trading of any token on the distributed exchange",
        16 => "Uniquely identifiable tokens",
        17 => "Activate delegated issuance of tokens",
        _ => "Unknown feature",
    }
}

/// Die Hoehe, die ein Netz mitbringt (rules.cpp C*ConsensusParams), C++ int. Regtest und unser testnet4: Omni Core
/// regtest. Bitcoin: Omni Core mainnet. Litecoin: erst mit dem Diff in Etappe 4 (bis dahin nie).
fn default_param(net: &crate::params::OmniNet, r: Rule) -> i64 {
    if r == Rule::ClassC {
        return net.nulldata_block as i64;
    }
    if net.rules == Rules::OmniLite {
        return omnilite_param(net, r);
    }
    if r == Rule::NftIssuer {
        return i32::MAX as i64;
    }
    if net.test {
        return match r {
            Rule::Bet | Rule::StoV1 | Rule::GrantEffects | Rule::Crossover | Rule::DexMath | Rule::TradeAllPairs | Rule::Fees | Rule::FreezeNotice | Rule::FreeDex => 999_999,
            _ => 0,
        };
    }
    match (net.chain, r) {
        ("btc", Rule::Alert | Rule::AnyData) => 0,
        ("btc", Rule::Send) => 249_498,
        ("btc", Rule::Dex) => 290_630,
        ("btc", Rule::Sp) => 297_110,
        ("btc", Rule::ManualSp) => 323_230,
        ("btc", Rule::Sto) => 342_650,
        ("btc", Rule::MetaDex) => 400_000,
        ("btc", Rule::SendAll) => 395_000,
        ("btc", Rule::GrantEffects) => 394_500,
        ("btc", Rule::DexMath) => 395_000,
        ("btc", Rule::Crossover) => 395_000,
        ("btc", Rule::TradeAllPairs) => 438_500,
        ("btc", Rule::Bet | Rule::StoV1 | Rule::NonFungible | Rule::Delegated | Rule::Fees | Rule::FreezeNotice | Rule::FreeDex) => 999_999,
        _ => i32::MAX as i64,
    }
}

/// Wert eines Features, das in OmniLite "nicht aktiv" ist (rules.cpp 117-215, 397-414)
pub(crate) const OMNILITE_OFF: i64 = 100_000_000;

/// OmniLite 0.18.1 (rules.cpp C*ConsensusParams, Spezifikation omni-omnilite-spec.md §3). Was OmniLite nicht mehr als
/// Hoehe kennt, rechnet es wie Omni Core danach (DEXMATH, SPCROWDCROSSOVER, GRANTEFFECTS: 0, D2a) oder gar nicht
/// (MetaDEx, Wetten, Delegierte, Gebuehren, alle Paare: nie).
fn omnilite_param(net: &crate::params::OmniNet, r: Rule) -> i64 {
    match r {
        Rule::DexMath | Rule::Crossover | Rule::GrantEffects => return 0,
        Rule::MetaDex | Rule::Bet | Rule::Delegated | Rule::Fees | Rule::TradeAllPairs => return i32::MAX as i64,
        _ => {}
    }
    match (net.chain, r) {
        (_, Rule::Alert | Rule::AnyData) => 0,
        ("ltc", Rule::Send | Rule::Dex | Rule::Sp | Rule::ManualSp | Rule::Sto | Rule::SendAll | Rule::FreeDex) => net.start as i64,
        ("ltc", Rule::NonFungible) => 2_262_000,
        ("ltc", Rule::StoV1 | Rule::FreezeNotice | Rule::NftIssuer) => OMNILITE_OFF,
        ("ltcregtest", Rule::StoV1 | Rule::FreezeNotice | Rule::FreeDex | Rule::NftIssuer) => OMNILITE_OFF,
        ("ltctest" | "ltcregtest", _) => 0,
        _ => i32::MAX as i64,
    }
}

/// Die Zeilen von GetRestrictions (rules.cpp 34-88): (Typ, Version, Property 0 erlaubt, Parameter)
const RESTRICTIONS: &[(u16, u16, bool, Rule)] = &[
    (65535, 0xFFFF, true, Rule::Alert),
    (65534, 0xFFFF, true, Rule::Alert),
    (65533, 0xFFFF, true, Rule::Alert),
    (0, 0, false, Rule::Send),
    (20, 0, false, Rule::Dex),
    (20, 1, false, Rule::Dex),
    (22, 0, false, Rule::Dex),
    (50, 0, false, Rule::Sp),
    (51, 0, false, Rule::Sp),
    (51, 1, false, Rule::Sp),
    (53, 0, false, Rule::Sp),
    (54, 0, false, Rule::ManualSp),
    (55, 0, false, Rule::ManualSp),
    (56, 0, false, Rule::ManualSp),
    (70, 0, false, Rule::ManualSp),
    (71, 0, false, Rule::ManualSp),
    (72, 0, false, Rule::ManualSp),
    (185, 0, false, Rule::ManualSp),
    (186, 0, false, Rule::ManualSp),
    (73, 0, false, Rule::Delegated),
    (74, 0, false, Rule::Delegated),
    (3, 0, false, Rule::Sto),
    (3, 1, false, Rule::StoV1),
    (25, 0, false, Rule::MetaDex),
    (26, 0, false, Rule::MetaDex),
    (27, 0, false, Rule::MetaDex),
    (28, 0, false, Rule::MetaDex),
    (4, 0, false, Rule::SendAll),
    (200, 0, true, Rule::AnyData),
    (40, 0, false, Rule::Bet),
    (5, 0, false, Rule::NonFungible),
    (201, 0, false, Rule::NonFungible),
];

/// CheckActivationAuthorization / CheckDeactivationAuthorization / CheckAlertAuthorization
fn authorized(list: &[&str], sender: &str) -> bool {
    list.iter().any(|a| *a == "any" || *a == sender)
}

fn empty_act() -> Value {
    json!({"params": {}, "pending": [], "completed": [], "alerts": []})
}

impl Ctx<'_, '_, '_> {
    /// Der Aktivierungs-Stand (live)
    pub(crate) fn act(&self) -> R<Value> {
        Ok(self.b.get(K_ACT)?.and_then(|v| serde_json::from_slice(&v).ok()).unwrap_or_else(empty_act))
    }

    fn put_act(&mut self, a: &Value) -> R<()> {
        self.b.put_raw(K_ACT, a.to_string().as_bytes())
    }

    /// Ein Parameter, wie er gerade gilt (C++ int)
    pub(crate) fn param(&self, r: Rule) -> R<i64> {
        if let Some(id) = feature_id(self.net.rules, r) {
            // without a stored state (no activation yet) nothing is built just to find it empty
            if self.b.get(K_ACT)?.is_some() {
                if let Some(v) = self.act()?["params"][id.to_string()].as_i64() {
                    return Ok(v);
                }
            }
        }
        Ok(default_param(self.net, r))
    }

    /// height >= Parameter
    pub(crate) fn feature(&self, r: Rule, height: u32) -> R<bool> {
        Ok(height as i64 >= self.param(r)?)
    }

    /// IsFeatureActivated(id, block): eine unbekannte Nummer ist nie aktiv
    fn feature_id_active(&self, id: u16, height: u32) -> R<bool> {
        match rule_of(self.net.rules, id) {
            Some(r) => self.feature(r, height),
            None => Ok(false),
        }
    }

    /// IsTransactionTypeAllowed (rules.cpp 716-740): Zeile fuer Zeile; Property 0 nur, wo die Zeile es erlaubt; im
    /// Test-Oekosystem ohne Hoehe
    pub(crate) fn type_allowed(&self, height: u32, property: u32, tx_type: u16, version: u16) -> R<bool> {
        for (ty, ver, wildcard, rule) in RESTRICTIONS {
            if *ty != tx_type || *ver != version {
                continue;
            }
            // OmniLite: diese Zeilen gibt es nicht (rules.cpp, D1)
            if self.net.rules == Rules::OmniLite && matches!(rule, Rule::MetaDex | Rule::Delegated | Rule::Bet) {
                continue;
            }
            if property == 0 && !wildcard {
                continue;
            }
            if is_test_eco(property) {
                return Ok(true);
            }
            if self.feature(*rule, height)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// AddAlert (notifications.cpp 68-81): ein Typ ausser 1-3 wird verworfen (ausser von "omnicore")
    fn add_alert(a: &mut Value, sender: &str, alert_type: u16, expiry: u32, text: &str) {
        if sender != "omnicore" && !(1..=3).contains(&alert_type) {
            return;
        }
        let list = a["alerts"].as_array_mut().expect("alerts");
        list.push(json!({"sender": sender, "type": alert_type, "expiry": expiry, "text": text}));
    }

    /// Typ 65534 (logicMath_Activation, ActivateFeature)
    pub(crate) fn activation(&mut self, t: &TxIn, feature: u16, activation_block: u32, min_version: u32, rec: &mut Value) -> R<i32> {
        if !self.type_allowed(self.height, 0, 65534, t.version)? {
            return Ok(-9022);
        }
        if !authorized(self.net.activation_senders, t.sender) {
            return Ok(-9051);
        }
        // activationBlock ist im C++ int
        let ab = activation_block as i32 as i64;
        let h = self.height as i64;
        if ab < h + self.net.min_activation as i64 || ab > h + self.net.max_activation as i64 {
            return Ok(-9054);
        }
        if self.feature_id_active(feature, self.height)? {
            return Ok(-9054);
        }
        let name = feature_name(self.net.rules, feature);
        let mut a = self.act()?;
        let mut supported = version(self.net) >= min_version;
        if rule_of(self.net.rules, feature).is_some() {
            a["params"][feature.to_string()] = json!(ab);
        } else {
            supported = false;
        }
        // AddPendingActivation: eine aeltere ausstehende derselben Nummer faellt weg
        let pending = a["pending"].as_array_mut().expect("pending");
        pending.retain(|p| p["feature"].as_u64() != Some(feature as u64));
        pending.push(json!({"feature": feature, "name": name, "block": ab, "min_version": min_version}));
        if !supported {
            let text = format!("Your client must be updated and will shutdown at block {ab} (unsupported feature {feature} ('{name}') activated)\n");
            Self::add_alert(&mut a, "omnicore", 1, ab as u32, &text);
            rec["unsupported"] = json!(true);
        }
        self.put_act(&a)?;
        Ok(0)
    }

    /// Typ 65533 (logicMath_Deactivation, DeactivateFeature): sofort 999999; MetaDEx bzw. alle Paare werden geschlossen.
    /// OmniLite: 100000000, fuer Feature 18 aber 999999 (rules.cpp 397-414, D3)
    pub(crate) fn deactivation(&mut self, t: &TxIn, feature: u16) -> R<i32> {
        if !self.type_allowed(self.height, 0, 65533, t.version)? {
            return Ok(-9022);
        }
        if !authorized(self.net.deactivation_senders, t.sender) {
            return Ok(-9051);
        }
        if !self.feature_id_active(feature, self.height)? || rule_of(self.net.rules, feature).is_none() {
            return Ok(-9054);
        }
        let mut a = self.act()?;
        let off = match (self.net.rules, feature) {
            (Rules::OmniCore, _) | (Rules::OmniLite, 18) => 999_999,
            (Rules::OmniLite, _) => OMNILITE_OFF,
        };
        a["params"][feature.to_string()] = json!(off);
        let text = format!("An emergency deactivation of feature ID {feature} ({}) has occurred.", feature_name(self.net.rules, feature));
        Self::add_alert(&mut a, "omnicore", 1, self.height + 1024, &text);
        self.put_act(&a)?;
        if feature == 2 {
            self.metadex_shutdown(false)?;
        }
        if feature == 8 {
            self.metadex_shutdown(true)?;
        }
        Ok(0)
    }

    /// Typ 65535 (logicMath_Alert): ein Hinweis; 65535 loescht die Hinweise des Absenders. Typ 3 mit einer Version
    /// ueber OMNICORE_VERSION haelt Omni Core an: hier nur vermerkt (Entscheidung 4).
    pub(crate) fn alert(&mut self, t: &TxIn, alert_type: u16, expiry: u32, text: &str, rec: &mut Value) -> R<i32> {
        if !self.type_allowed(self.height, 0, 65535, t.version)? {
            return Ok(-9022);
        }
        if !authorized(self.net.alert_senders, t.sender) {
            return Ok(-9051);
        }
        if alert_type == 3 && version(self.net) < expiry && (t.sender == "34kwkVRSvFVEoUwcQSgpQ4ZUasuZ54DJLD" || self.net.test) {
            rec["omnicore_would_stop"] = json!(true);
        }
        let mut a = self.act()?;
        if alert_type == 65535 {
            a["alerts"].as_array_mut().expect("alerts").retain(|x| x["sender"].as_str() != Some(t.sender));
        } else {
            Self::add_alert(&mut a, t.sender, alert_type, expiry, text);
        }
        self.put_act(&a)?;
        Ok(0)
    }

    /// CheckLiveActivations am Blockbeginn: ausstehende mit Block <= Hoehe werden erledigt (eine zu neue
    /// min_client_version haelt Omni Core an: hier nur vermerkt, Entscheidung 4)
    pub(crate) fn check_live_activations(&mut self) -> R<()> {
        let mut a = self.act()?;
        let pending = a["pending"].as_array().cloned().unwrap_or_default();
        let mut changed = false;
        for p in pending {
            if p["block"].as_i64().unwrap_or(i64::MAX) > self.height as i64 {
                continue;
            }
            let mut done = p.clone();
            if (version(self.net) as u64) < p["min_version"].as_u64().unwrap_or(0) {
                done["omnicore_would_stop"] = json!(true);
            }
            let id = p["feature"].as_u64();
            a["pending"].as_array_mut().expect("pending").retain(|x| x["feature"].as_u64() != id);
            a["completed"].as_array_mut().expect("completed").push(done);
            changed = true;
        }
        if changed {
            self.put_act(&a)?;
        }
        Ok(())
    }

    /// CheckExpiredAlerts am Blockende
    pub(crate) fn expire_alerts(&mut self) -> R<()> {
        let mut a = self.act()?;
        let (height, time) = (self.height as u64, self.time as u64);
        let list = a["alerts"].as_array().cloned().unwrap_or_default();
        let keep: Vec<Value> = list
            .iter()
            .filter(|x| {
                let expiry = x["expiry"].as_u64().unwrap_or(0);
                match x["type"].as_u64() {
                    Some(1) => height < expiry,
                    Some(2) => time <= expiry,
                    Some(3) => (version(self.net) as u64) <= expiry,
                    _ => false,
                }
            })
            .cloned()
            .collect();
        if keep.len() != list.len() {
            a["alerts"] = json!(keep);
            self.put_act(&a)?;
        }
        Ok(())
    }
}
