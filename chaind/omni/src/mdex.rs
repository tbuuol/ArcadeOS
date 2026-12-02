//! Der MetaDEx: Handel (25) und die drei Stornos (26, 27, 28), Schritt fuer Schritt wie mdex.cpp (x_Trade, MetaDEx_ADD,
//! MetaDEx_CANCEL_*) und tx.cpp (logicMath_MetaDEx*), Spezifikation /state/log/omni-state-3c-spec.md §3.
//!
//! Das Buch liegt unter `m` + Property (zum Verkauf) + Preis + Block + idx. Der Preis ist floor(gewuenscht * 2^128 /
//! angeboten) als 24 Bytes: zwei verschiedene Brueche mit Nennern < 2^63 liegen mehr als 2^-126 auseinander, also ordnet
//! dieser Schluessel genau wie std::map<rational_t> und gleiche Preise fallen auf denselben Schluessel (§3.4). Ein
//! Schluessel-Scan gibt damit die Reihenfolge des C++ (Preis aufsteigend, dann Block, dann idx).
//!
//! `E` + Property merkt, dass es fuer die Property einen Eintrag im Buch gibt (Omni Core loescht leere Eintraege nie, nur
//! eine Reorg laedt das Buch neu; das unterscheidet -81021/-81031 von -81020/-81030). Ohne Rueckweg, nach einer Reorg
//! neu aus den offenen Orders (OmniSink::disconnect).

use crate::state::{is_main_eco, is_test_eco, k_prop, Ctx, Rule, TxIn, BALANCE, MAX_AMOUNT, METADEX, OMNI, R, TOMNI};
use crate::u256::U256;
use serde_json::{json, Value};

/// Der Preisteil des Schluessels: floor(desired * 2^128 / forsale), 24 Bytes
pub(crate) fn price_key(desired: i64, forsale: i64) -> [u8; 24] {
    let q = U256::from_u64_shl128(desired as u64).div(U256::from_u64(forsale as u64));
    q.to_be_bytes()[8..].try_into().unwrap()
}

fn k_order(prop: u32, desired: i64, forsale: i64, block: u32, idx: u32) -> Vec<u8> {
    let mut rest = price_key(desired, forsale).to_vec();
    rest.extend_from_slice(&block.to_be_bytes());
    rest.extend_from_slice(&idx.to_be_bytes());
    k_prop(b'm', prop, &rest)
}

/// Eine Order im Buch
#[derive(Clone, Debug)]
struct Order {
    key: Vec<u8>,
    txid: String,
    addr: String,
    property: u32,
    forsale: i64,
    desired_property: u32,
    desired: i64,
    remaining: i64,
    block: u32,
    idx: u32,
}

impl Order {
    fn from(key: Vec<u8>, v: &[u8]) -> R<Order> {
        let j: Value = serde_json::from_slice(v).map_err(|e| e.to_string())?;
        Ok(Order {
            key,
            txid: j["txid"].as_str().unwrap_or_default().into(),
            addr: j["address"].as_str().unwrap_or_default().into(),
            property: j["property"].as_u64().unwrap_or(0) as u32,
            forsale: j["amount_forsale"].as_i64().unwrap_or(0),
            desired_property: j["desired_property"].as_u64().unwrap_or(0) as u32,
            desired: j["amount_desired"].as_i64().unwrap_or(0),
            remaining: j["remaining"].as_i64().unwrap_or(0),
            block: j["block"].as_u64().unwrap_or(0) as u32,
            idx: j["idx"].as_u64().unwrap_or(0) as u32,
        })
    }

    fn json(&self) -> Value {
        json!({"txid": self.txid, "address": self.addr, "property": self.property, "amount_forsale": self.forsale,
            "desired_property": self.desired_property, "amount_desired": self.desired, "remaining": self.remaining,
            "block": self.block, "idx": self.idx})
    }
}

/// DivideAndRoundUp
fn ceil_div(n: u128, d: u128) -> u128 {
    if n == 0 {
        0
    } else {
        1 + (n - 1) / d
    }
}

impl Ctx<'_, '_, '_> {
    fn book(&self, prop: u32) -> R<Vec<Order>> {
        self.b.prefix(&k_prop(b'm', prop, &[]))?.into_iter().map(|(k, v)| Order::from(k, &v)).collect()
    }

    fn has_book(&self, prop: u32) -> R<bool> {
        Ok(self.b.get(&k_prop(b'E', prop, &[]))?.is_some())
    }

    fn put_order(&mut self, o: &Order) -> R<()> {
        self.b.put(&o.key, o.json().to_string().as_bytes())
    }

    /// Die Pruefungen 1-8 von 25/26 und 1-6 von 27 (tx.cpp 1641-1831): Code oder 0
    fn metadex_checks(&self, t: &TxIn, tx_type: u16, prop: u32, desired_prop: u32, amounts: Option<(u64, u64)>) -> R<i32> {
        if !self.type_allowed(self.height, prop, tx_type, t.version)? {
            return Ok(-80022);
        }
        if self.is_nft(prop)? || self.is_nft(desired_prop)? {
            return Ok(-82027);
        }
        if prop == desired_prop {
            return Ok(-80029);
        }
        if is_test_eco(prop) != is_test_eco(desired_prop) {
            return Ok(-80030);
        }
        if !self.id_valid(prop) {
            return Ok(-80031);
        }
        if !self.id_valid(desired_prop) {
            return Ok(-80032);
        }
        if let Some((value, desired_value)) = amounts {
            if value == 0 || value > MAX_AMOUNT {
                return Ok(-80033);
            }
            if desired_value == 0 || desired_value > MAX_AMOUNT {
                return Ok(-80034);
            }
        }
        Ok(0)
    }

    /// Typ 25 (logicMath_MetaDExTrade, tx.cpp 1641-1719) und MetaDEx_ADD (mdex.cpp 491-524)
    pub(crate) fn metadex_trade(&mut self, t: &TxIn, prop: u32, amount: u64, desired_prop: u32, desired_amount: u64, rec: &mut Value) -> R<i32> {
        let rc = self.metadex_checks(t, 25, prop, desired_prop, Some((amount, desired_amount)))?;
        if rc != 0 {
            return Ok(rc);
        }
        if !self.feature(Rule::TradeAllPairs, self.height)? && prop != OMNI && desired_prop != OMNI && prop != TOMNI && desired_prop != TOMNI {
            return Ok(-80035);
        }
        if self.balance(t.sender, prop)? < amount as i64 {
            return Ok(-80025);
        }
        let (block, idx) = (self.height, t.idx as u32);
        let mut new = Order {
            key: k_order(prop, desired_amount as i64, amount as i64, block, idx),
            txid: t.txid.to_string(),
            addr: t.sender.to_string(),
            property: prop,
            forsale: amount as i64,
            desired_property: desired_prop,
            desired: desired_amount as i64,
            remaining: amount as i64,
            block,
            idx,
        };
        let matches = self.x_trade(&mut new)?;
        if !matches.is_empty() {
            rec["matches"] = json!(matches);
        }
        if new.remaining > 0 {
            // MetaDEx_INSERT: der Eintrag im Buch (live ohne Rueckweg)
            self.b.put_raw(&k_prop(b'E', prop, &[]), &[])?;
            self.put_order(&new)?;
            self.add_slot(&new.addr, prop, BALANCE, -new.remaining)?;
            self.add_slot(&new.addr, prop, METADEX, new.remaining)?;
        }
        Ok(0)
    }

    /// x_Trade (mdex.cpp 133-336): die neue Order gegen das Buch ihrer gewuenschten Property
    fn x_trade(&mut self, new: &mut Order) -> R<Vec<Value>> {
        let mut matches = Vec::new();
        if !self.has_book(new.desired_property)? {
            return Ok(matches);
        }
        // inversePrice der neuen: forsale/desired; Preis einer alten: desired/forsale (beide aus den Ursprungsbetraegen)
        let (nf, nd) = (new.forsale as u128, new.desired as u128);
        for old in self.book(new.desired_property)? {
            // pnew->inversePrice() < sellersPrice: weiter
            if nf * (old.forsale as u128) < (old.desired as u128) * nd {
                continue;
            }
            if old.desired_property != new.property {
                continue;
            }
            let mut old = old;
            let could = (new.remaining as u128) * (old.forsale as u128) / (old.desired as u128);
            let could_buy = if could < old.remaining as u128 { could as i64 } else { old.remaining };
            if could_buy == 0 {
                continue;
            }
            let would = ceil_div(could_buy as u128 * old.desired as u128, old.forsale as u128);
            let would_pay = i64::try_from(would).map_err(|_| "omni: MetaDEx nWouldPay groesser als i64".to_string())?;
            // xEffectivePrice (would/could) > inversePrice (nf/nd): weiter
            if (would_pay as u128) * nd > nf * (could_buy as u128) {
                continue;
            }
            let (buyer_got, seller_got) = (could_buy, would_pay);
            let buyer_left = new.remaining - seller_got;
            let seller_left = old.remaining - buyer_got;
            if buyer_left < 0 || seller_left < 0 {
                return Err("omni: MetaDEx-Rest negativ".into());
            }
            let mut got_after_fee = buyer_got;
            let mut fee = 0i64;
            let mut fee_distribution = Value::Null;
            if self.feature(Rule::Fees, new.block)? && old.property > TOMNI && old.desired_property > TOMNI {
                fee = buyer_got / 2000;
                got_after_fee = buyer_got - fee;
                if let Some(d) = self.add_fee(new.desired_property, fee)? {
                    fee_distribution = d;
                }
            }
            self.add_slot(&new.addr, new.property, BALANCE, -seller_got)?;
            self.add_slot(&old.addr, old.desired_property, BALANCE, seller_got)?;
            self.add_slot(&old.addr, old.property, METADEX, -buyer_got)?;
            self.add_slot(&new.addr, new.desired_property, BALANCE, got_after_fee)?;
            let mut m = json!({"maker_txid": old.txid, "maker": old.addr, "paid": seller_got, "received": got_after_fee, "fee": fee});
            if !fee_distribution.is_null() {
                m["fee_distribution"] = fee_distribution;
            }
            matches.push(m);
            new.remaining = buyer_left;
            old.remaining = seller_left;
            if seller_left > 0 {
                self.put_order(&old)?;
            } else {
                self.b.delete(&old.key)?;
            }
            if buyer_left == 0 {
                break;
            }
        }
        Ok(matches)
    }

    /// Eine Order aus dem Buch nehmen, Reserve zurueck ins Guthaben
    fn cancel_order(&mut self, o: &Order) -> R<Value> {
        self.add_slot(&o.addr, o.property, METADEX, -o.remaining)?;
        self.add_slot(&o.addr, o.property, BALANCE, o.remaining)?;
        self.b.delete(&o.key)?;
        Ok(json!([o.txid, o.property, o.remaining]))
    }

    /// Typ 26 (logicMath_MetaDExCancelPrice, MetaDEx_CANCEL_AT_PRICE mdex.cpp 526-578)
    pub(crate) fn metadex_cancel_price(&mut self, t: &TxIn, prop: u32, amount: u64, desired_prop: u32, desired_amount: u64, rec: &mut Value) -> R<i32> {
        let rc = self.metadex_checks(t, 26, prop, desired_prop, Some((amount, desired_amount)))?;
        if rc != 0 {
            return Ok(rc);
        }
        if !self.has_book(prop)? {
            return Ok(-81021);
        }
        let mut pre = price_key(desired_amount as i64, amount as i64).to_vec();
        pre.splice(0..0, k_prop(b'm', prop, &[]));
        let mut cancelled = Vec::new();
        for (k, v) in self.b.prefix(&pre)? {
            let o = Order::from(k, &v)?;
            if o.desired_property != desired_prop || o.addr != t.sender {
                continue;
            }
            cancelled.push(self.cancel_order(&o)?);
        }
        Ok(self.cancelled(rec, cancelled, -81020))
    }

    /// Typ 27 (logicMath_MetaDExCancelPair, MetaDEx_CANCEL_ALL_FOR_PAIR mdex.cpp 580-627)
    pub(crate) fn metadex_cancel_pair(&mut self, t: &TxIn, prop: u32, desired_prop: u32, rec: &mut Value) -> R<i32> {
        let rc = self.metadex_checks(t, 27, prop, desired_prop, None)?;
        if rc != 0 {
            return Ok(rc);
        }
        if !self.has_book(prop)? {
            return Ok(-81031);
        }
        let mut cancelled = Vec::new();
        for o in self.book(prop)? {
            if o.desired_property != desired_prop || o.addr != t.sender {
                continue;
            }
            cancelled.push(self.cancel_order(&o)?);
        }
        Ok(self.cancelled(rec, cancelled, -81030))
    }

    /// Typ 28 (logicMath_MetaDExCancelEcosystem, MetaDEx_CANCEL_EVERYTHING mdex.cpp 632-686)
    pub(crate) fn metadex_cancel_all(&mut self, t: &TxIn, ecosystem: u8, rec: &mut Value) -> R<i32> {
        let eco = ecosystem as u32;
        if !self.type_allowed(self.height, eco, 28, t.version)? {
            return Ok(-80022);
        }
        if eco != OMNI && eco != TOMNI {
            return Ok(-80021);
        }
        let mut cancelled = Vec::new();
        for (k, v) in self.b.prefix(b"m")? {
            let o = Order::from(k, &v)?;
            if (is_main_eco(eco) && !is_main_eco(o.property)) || (is_test_eco(eco) && !is_test_eco(o.property)) || o.addr != t.sender {
                continue;
            }
            cancelled.push(self.cancel_order(&o)?);
        }
        Ok(self.cancelled(rec, cancelled, -81040))
    }

    /// MetaDEx_SHUTDOWN (mdex.cpp 716-734) bzw. MetaDEx_SHUTDOWN_ALLPAIR (691-711), bei Deaktivierung von Feature 2 bzw. 8:
    /// Orders in Buch-Reihenfolge zurueck ins Guthaben, ohne Storno-Eintrag; die Buch-Eintraege (E) bleiben. ALLPAIR
    /// nimmt nur Orders ohne OMNI/TOMNI-Seite; bei einer anderen bleibt die C++-Schleife fuer immer stehen (der Iterator
    /// wird nie weitergesetzt): hier haelt der Index an.
    pub(crate) fn metadex_shutdown(&mut self, all_pairs_only: bool) -> R<()> {
        for (k, v) in self.b.prefix(b"m")? {
            let o = Order::from(k, &v)?;
            if all_pairs_only && !(o.desired_property > TOMNI && o.property > TOMNI) {
                return Err(format!("omni: MetaDEx_SHUTDOWN_ALLPAIR bleibt in Omni Core fuer immer haengen (Order {} #{} fuer #{})", o.txid, o.property, o.desired_property));
            }
            self.cancel_order(&o)?;
        }
        Ok(())
    }

    fn cancelled(&self, rec: &mut Value, list: Vec<Value>, none: i32) -> i32 {
        if list.is_empty() {
            return none;
        }
        rec["cancelled"] = json!(list);
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn price_key_orders_like_rationals() {
        // 10 fuer 20 == 1 fuer 2; 1/3 < 1/2 < 2/3; nahe Brueche mit grossen Nennern bleiben getrennt
        assert_eq!(price_key(10, 20), price_key(1, 2));
        assert!(price_key(1, 3) < price_key(1, 2));
        assert!(price_key(1, 2) < price_key(2, 3));
        let m = i64::MAX;
        // (m-1)/m > (m-2)/(m-1), weil (m-1)^2 > (m-2)*m
        let (a, b) = ((m - 1) as i128 * (m - 1) as i128, (m - 2) as i128 * (m as i128));
        assert!(a > b);
        assert!(price_key(m - 1, m) > price_key(m - 2, m - 1));
        assert_ne!(price_key(m - 1, m), price_key(m - 2, m - 1));
        assert!(price_key(m, 1) > price_key(m - 1, 1));
    }
}
