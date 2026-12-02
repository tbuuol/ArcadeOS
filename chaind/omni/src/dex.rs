//! Der klassische DEx: Verkaufsangebote (20), Annahmen (22), BTC-Zahlungen und der Ablauf der Annahmen am Blockende.
//! Schritt fuer Schritt wie dex.cpp und tx.cpp (logicMath_TradeOffer, logicMath_AcceptOffer_BTC), Spezifikation
//! /state/log/omni-state-3c-spec.md §2.
//!
//! my_offers ("Verkaeufer-Property") liegt unter `d`, my_accepts ("Verkaeufer-Property+Kaeufer") unter `a`; beide gehen
//! ueber den Rueckweg (Omni Core laedt sie bei einer Reorg aus dem Stand am Abzweig).

use crate::state::{feature, k_addr, type_allowed, Ctx, Rule, TxIn, ACCEPT, BALANCE, MAX_AMOUNT, OMNI, R, SELLOFFER, TOMNI};
use serde_json::{json, Value};

/// SetNull/Subaktionen (tx.h 185-187)
const NEW: u8 = 1;
const UPDATE: u8 = 2;
const CANCEL: u8 = 3;

pub(crate) fn k_offer(seller: &str, prop: u32) -> Vec<u8> {
    k_addr(b'd', seller, prop)
}

pub(crate) fn k_accept(seller: &str, prop: u32, buyer: &str) -> Vec<u8> {
    let mut k = k_addr(b'a', seller, prop);
    k.extend_from_slice(buyer.as_bytes());
    k
}

/// rounduint64 (convert.cpp 9-12): roundl(fabsl(x)) als uint64
fn rounduint64(x: f64) -> u64 {
    x.abs().round() as u64
}

/// legacy::calculateDesiredBTC (dex.cpp 147-160): uint64-Produkt (laeuft ueber wie im C++), dann double
fn legacy_desired_btc(offered: i64, desired: i64, available: i64) -> i64 {
    let mut btc = (desired as u64).wrapping_mul(available as u64) as f64;
    btc /= offered as u64 as f64;
    rounduint64(btc) as i64
}

/// legacy::calculateDExPurchase (dex.cpp 450-465)
fn legacy_purchase(offered: i64, desired: i64, paid: i64) -> i64 {
    let perc = paid as u64 as f64 / desired as u64 as f64;
    let purchased = offered as u64 as f64 * perc;
    rounduint64(purchased) as i64
}

/// calculateDExPurchase (dex.cpp 479-491): DivideAndRoundUp(paid * offered, desired), ConvertTo256/64 mit ihren asserts
fn dexmath_purchase(offered: i64, desired: i64, paid: i64) -> R<i64> {
    if offered < 0 || desired < 0 || paid < 0 {
        return Err("omni: negative Zahl in calculateDExPurchase".into());
    }
    let n = paid as u128 * offered as u128;
    let d = desired as u128;
    let q = if n == 0 { 0 } else { 1 + (n - 1) / d };
    i64::try_from(q).map_err(|_| "omni: calculateDExPurchase groesser als i64".into())
}

impl Ctx<'_, '_, '_> {
    pub(crate) fn offer(&self, seller: &str, prop: u32) -> R<Option<Value>> {
        Ok(self.b.get(&k_offer(seller, prop))?.and_then(|v| serde_json::from_slice(&v).ok()))
    }

    fn accept(&self, seller: &str, prop: u32, buyer: &str) -> R<Option<Value>> {
        Ok(self.b.get(&k_accept(seller, prop, buyer))?.and_then(|v| serde_json::from_slice(&v).ok()))
    }

    /// Die Schluessel von my_offers ("Verkaeufer-Property"), in der Reihenfolge der std::map (Zeichenkette)
    fn offer_keys(&self) -> R<Vec<String>> {
        let mut keys: Vec<String> = Vec::new();
        for (_, v) in self.b.prefix(b"d")? {
            let o: Value = serde_json::from_slice(&v).map_err(|e| e.to_string())?;
            keys.push(format!("{}-{}", o["seller"].as_str().unwrap_or_default(), o["property"].as_u64().unwrap_or(0)));
        }
        keys.sort();
        Ok(keys)
    }

    /// DEx_hasOffer (dex.cpp 47-56): ein Schluessel, der mit der Adresse beginnt
    fn has_offer(&self, seller: &str) -> R<bool> {
        Ok(self.offer_keys()?.iter().any(|k| k.starts_with(seller)))
    }

    /// DEx_getTokenForSale (dex.cpp 68-93)
    fn token_for_sale(&self, seller: &str) -> R<Option<u32>> {
        for k in self.offer_keys()? {
            if k.starts_with(seller) {
                // boost::split an '-' mit token_compress_on
                let parts: Vec<&str> = k.split('-').filter(|x| !x.is_empty()).collect();
                if parts.len() != 2 {
                    return Ok(None);
                }
                if let Ok(id) = parts[1].parse::<u32>() {
                    return Ok(Some(id));
                }
            }
        }
        Ok(None)
    }

    /// DEx_offerCreate (dex.cpp 190-260): Code und der angepasste Betrag (nAmended)
    #[allow(clippy::too_many_arguments)]
    fn offer_create(&mut self, seller: &str, prop: u32, mut offered: i64, mut desired: i64, min_fee: i64, window: u8, txid: &str, subaction: u8) -> R<(i32, Option<i64>)> {
        if window == 0 || desired == 0 {
            return Ok((-10101, None));
        }
        if self.offer(seller, prop)?.is_some() {
            return Ok((-10010, None));
        }
        if feature(self.net, self.height, Rule::FreeDex) && self.has_offer(seller)? {
            return Ok((-10010, None));
        }
        let available = self.balance(seller, prop)?;
        if feature(self.net, self.height, Rule::DexMath) && offered > available {
            return Ok((-10025, None));
        }
        let mut amended = None;
        if offered > available {
            desired = legacy_desired_btc(offered, desired, available);
            offered = available;
            amended = Some(offered);
        }
        if offered > 0 {
            self.add_slot(seller, prop, BALANCE, -offered)?;
            self.add_slot(seller, prop, SELLOFFER, offered)?;
            let o = json!({"seller": seller, "property": prop, "block": self.height, "amount": offered, "desired": desired,
                "min_fee": min_fee, "time_limit": window, "txid": txid, "subaction": subaction});
            self.b.put(&k_offer(seller, prop), o.to_string().as_bytes())?;
            return Ok((0, amended));
        }
        Ok((-10000, amended))
    }

    /// DEx_offerDestroy (dex.cpp 269-291): die ganze Verkaufs-Reserve zurueck, Annahmen bleiben
    fn offer_destroy(&mut self, seller: &str, prop: u32) -> R<i32> {
        if self.offer(seller, prop)?.is_none() {
            return Ok(-10011);
        }
        let reserved = self.tally(seller, prop)?[SELLOFFER];
        if reserved > 0 {
            self.add_slot(seller, prop, SELLOFFER, -reserved)?;
            self.add_slot(seller, prop, BALANCE, reserved)?;
        }
        self.b.delete(&k_offer(seller, prop))
            .map(|_| 0)
    }

    /// DEx_offerUpdate (dex.cpp 300-316): erst weg, dann neu (schlaegt das Neue fehl, bleibt das Alte weg)
    #[allow(clippy::too_many_arguments)]
    fn offer_update(&mut self, seller: &str, prop: u32, offered: i64, desired: i64, min_fee: i64, window: u8, txid: &str, subaction: u8) -> R<(i32, Option<i64>)> {
        if self.offer(seller, prop)?.is_none() {
            return Ok((-10012, None));
        }
        let rc = self.offer_destroy(seller, prop)?;
        if rc == 0 {
            return self.offer_create(seller, prop, offered, desired, min_fee, window, txid, subaction);
        }
        Ok((rc, None))
    }

    /// Typ 20 (logicMath_TradeOffer, tx.cpp 1506-1607): Code und der verbuchte Betrag (nNewValue), dazu die Aktion
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn trade_offer(&mut self, t: &TxIn, prop: u32, amount: u64, desired: u64, window: u8, min_fee: u64, subaction: u8, rec: &mut Value) -> R<i32> {
        if !type_allowed(self.net, self.height, prop, 20, t.version) {
            return Ok(-70022);
        }
        if self.is_nft(prop)? {
            return Ok(-82027);
        }
        if amount > MAX_AMOUNT {
            return Ok(-70023);
        }
        if !feature(self.net, self.height, Rule::FreeDex) && prop != OMNI && prop != TOMNI {
            return Ok(-70047);
        }
        let (seller, value) = (t.sender, amount as i64);
        let (desired, min_fee) = (desired as i64, min_fee as i64);
        let exists = self.offer(seller, prop)?.is_some();
        let (rc, amended, action) = match t.version {
            0 => {
                if value != 0 {
                    if !exists {
                        let (rc, a) = self.offer_create(seller, prop, value, desired, min_fee, window, t.txid, 0)?;
                        (rc, a, "new")
                    } else {
                        let (rc, a) = self.offer_update(seller, prop, value, desired, min_fee, window, t.txid, 0)?;
                        (rc, a, "update")
                    }
                } else if exists {
                    (self.offer_destroy(seller, prop)?, None, "cancel")
                } else {
                    (-70049, None, "cancel")
                }
            }
            1 => {
                if exists && subaction != CANCEL && subaction != UPDATE {
                    (-70048, None, "")
                } else if !exists && subaction != NEW {
                    (-70049, None, "")
                } else {
                    match subaction {
                        NEW => {
                            let (rc, a) = self.offer_create(seller, prop, value, desired, min_fee, window, t.txid, subaction)?;
                            (rc, a, "new")
                        }
                        UPDATE => {
                            let (rc, a) = self.offer_update(seller, prop, value, desired, min_fee, window, t.txid, subaction)?;
                            (rc, a, "update")
                        }
                        CANCEL => (self.offer_destroy(seller, prop)?, None, "cancel"),
                        _ => (-9999, None, ""),
                    }
                }
            }
            _ => (-9500, None, ""),
        };
        if let Some(a) = amended {
            rec["amount"] = json!(a);
        }
        if !action.is_empty() {
            rec["action"] = json!(action);
        }
        Ok(rc)
    }

    /// Typ 22 (logicMath_AcceptOffer_BTC, tx.cpp 1610-1638, DEx_acceptCreate dex.cpp 324-378). Der Verkaeufer ist die
    /// Referenz, wie sie ist (leer: kein Angebot).
    pub(crate) fn accept_offer(&mut self, t: &TxIn, prop: u32, amount: u64, fee_paid: i64, rec: &mut Value) -> R<i32> {
        if !type_allowed(self.net, self.height, prop, 22, t.version) {
            return Ok(-20022);
        }
        if self.is_nft(prop)? {
            return Ok(-82027);
        }
        if amount == 0 || amount > MAX_AMOUNT {
            return Ok(-20023);
        }
        let (buyer, seller, value) = (t.sender, t.receiver, amount as i64);
        let Some(offer) = self.offer(seller, prop)? else { return Ok(-20015) };
        if self.accept(seller, prop, buyer)?.is_some() {
            return Ok(-20205);
        }
        if fee_paid < offer["min_fee"].as_i64().unwrap_or(0) {
            return Ok(-20105);
        }
        let for_sale = self.tally(seller, prop)?[SELLOFFER];
        let reserved = if for_sale >= value { value } else { for_sale };
        rec["amount"] = json!(reserved);
        if reserved > 0 {
            self.add_slot(seller, prop, SELLOFFER, -reserved)?;
            self.add_slot(seller, prop, ACCEPT, reserved)?;
            let a = json!({"seller": seller, "property": prop, "buyer": buyer, "amount": reserved, "remaining": reserved,
                "block": self.height, "time_limit": offer["time_limit"], "offer_amount": offer["amount"],
                "offer_desired": offer["desired"], "offer_txid": offer["txid"]});
            self.b.put(&k_accept(seller, prop, buyer), a.to_string().as_bytes())?;
            return Ok(0);
        }
        Ok(-20010)
    }

    /// DEx_acceptDestroy (dex.cpp 389-440) mit Loeschen: der Rest zurueck in die Verkaufs-Reserve, wenn das Angebot noch
    /// dasselbe ist, sonst ins Guthaben
    fn accept_destroy(&mut self, buyer: &str, seller: &str, prop: u32) -> R<()> {
        let Some(a) = self.accept(seller, prop, buyer)? else { return Ok(()) };
        let to_money = match self.offer(seller, prop)? {
            None => true,
            Some(o) => o["txid"] != a["offer_txid"],
        };
        let remaining = a["remaining"].as_i64().unwrap_or(0);
        if remaining > 0 {
            self.add_slot(seller, prop, ACCEPT, -remaining)?;
            self.add_slot(seller, prop, if to_money { BALANCE } else { SELLOFFER }, remaining)?;
        }
        self.b.delete(&k_accept(seller, prop, buyer))
    }

    /// DEx_payment (dex.cpp 497-611): eine Zahlung an einen Ausgang; der Kauf, wenn etwas gekauft wurde
    fn payment(&mut self, vout: usize, seller: &str, buyer: &str, paid: i64) -> R<Option<Value>> {
        let mut found = None;
        if !feature(self.net, self.height, Rule::FreeDex) {
            for p in [OMNI, TOMNI] {
                if let Some(a) = self.accept(seller, p, buyer)? {
                    found = Some((p, a));
                    break;
                }
            }
        } else if let Some(p) = self.token_for_sale(seller)? {
            found = self.accept(seller, p, buyer)?.map(|a| (p, a));
        }
        let Some((prop, mut a)) = found else { return Ok(None) };
        let desired = a["offer_desired"].as_i64().unwrap_or(0);
        let offered = a["offer_amount"].as_i64().unwrap_or(0);
        if desired == 0 {
            return Ok(None);
        }
        let mut purchased = if feature(self.net, self.height, Rule::DexMath) { dexmath_purchase(offered, desired, paid)? } else { legacy_purchase(offered, desired, paid) };
        let remaining = a["remaining"].as_i64().unwrap_or(0);
        if remaining < purchased {
            purchased = remaining;
        }
        let mut rec = None;
        if purchased > 0 {
            self.add_slot(seller, prop, ACCEPT, -purchased)?;
            self.add_slot(buyer, prop, BALANCE, purchased)?;
            rec = Some(json!({"vout": vout, "seller": seller, "buyer": buyer, "property": prop, "amount": purchased, "valid": true}));
        }
        // reduceAcceptAmountRemaining_andIsZero
        let zero = purchased >= remaining;
        a["remaining"] = json!(remaining - purchased);
        self.b.put(&k_accept(seller, prop, buyer), a.to_string().as_bytes())?;
        if zero {
            let t = self.tally(seller, prop)?;
            let (reserve_sell, reserve_accept) = (t[SELLOFFER], t[ACCEPT]);
            self.accept_destroy(buyer, seller, prop)?;
            if reserve_sell == 0 && reserve_accept == 0 {
                self.offer_destroy(seller, prop)?;
            }
        }
        Ok(rec)
    }

    /// HandleDExPayments (omnicore.cpp 1370-1389): jeder Ausgang mit Ziel ausser dem Exodus ist eine moegliche Zahlung
    /// des Absenders (Kaeufers) an den Verkaeufer
    pub(crate) fn dex_payments(&mut self, tx: &arcade_chain::Tx, buyer: &str) -> R<Vec<Value>> {
        let mut purchases = Vec::new();
        for (n, o) in tx.outputs.iter().enumerate() {
            let Some(dest) = crate::decode::destination(self.net, &o.script_pubkey) else { continue };
            if dest == self.net.exodus {
                continue;
            }
            if let Some(p) = self.payment(n, &dest, buyer, o.value as i64)? {
                purchases.push(p);
            }
        }
        Ok(purchases)
    }

    /// eraseExpiredAccepts (dex.cpp 613-645), am Blockende vor Dev-OMNI
    pub(crate) fn expire_accepts(&mut self) -> R<()> {
        for (_, v) in self.b.prefix(b"a")? {
            let a: Value = serde_json::from_slice(&v).map_err(|e| e.to_string())?;
            let since = self.height as i64 - a["block"].as_i64().unwrap_or(0);
            if since >= a["time_limit"].as_i64().unwrap_or(0) {
                let (seller, buyer) = (a["seller"].as_str().unwrap_or_default().to_string(), a["buyer"].as_str().unwrap_or_default().to_string());
                self.accept_destroy(&buyer, &seller, a["property"].as_u64().unwrap_or(0) as u32)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_math_like_the_spec() {
        // X11: (1e9 * 1e12) mod 2^64 = 3875820019684212736, / 2e12
        assert_eq!(legacy_desired_btc(2_000_000_000_000, 1_000_000_000, 1_000_000_000_000), 1_937_910);
        // X2 S2: 102.5 fuer 50 BTC, 2.5 vorhanden
        assert_eq!(legacy_desired_btc(10_250_000_000, 5_000_000_000, 250_000_000), 121_951_220);
        // X4: 10 OMNI fuer 1 BTC, 0.2 BTC bezahlt -> 2 OMNI; 1 sat -> 10 Einheiten
        assert_eq!(legacy_purchase(1_000_000_000, 100_000_000, 20_000_000), 200_000_000);
        assert_eq!(legacy_purchase(1_000_000_000, 100_000_000, 1), 10);
        assert_eq!(dexmath_purchase(1_000_000_000, 300_000_000, 1).unwrap(), 4);
    }
}
