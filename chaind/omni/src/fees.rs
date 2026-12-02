//! Der Gebuehren-Topf (dbfees.cpp) und die Ausschuettungs-Schwellen, Spezifikation /state/log/omni-state-3c-spec.md §4.
//!
//! Der Topf (`F`) geht ueber den Rueckweg wie Omni Cores RollBackCache (die Geschichte wird ohne Debug nie beschnitten).
//! Die Schwellen (`T`) haelt Omni Core nur im Speicher: hier gespeichert, aber OHNE Rueckweg, wie ein Omni Core, das nie
//! neu startet (Entscheidung des Nutzers, Spezifikation §11).

use crate::state::{is_test_eco, k_prop, Ctx, Rule, BALANCE, OMNI, R, TOMNI};
use serde_json::{json, Value};

/// OMNI_FEE_THRESHOLD (rules.h)
const FEE_THRESHOLD: i64 = 100_000;

fn read_i64(v: Option<Vec<u8>>) -> i64 {
    v.and_then(|v| v.try_into().ok()).map(i64::from_be_bytes).unwrap_or(0)
}

impl Ctx<'_, '_, '_> {
    /// GetCachedAmount
    pub(crate) fn fee_cache(&self, prop: u32) -> R<i64> {
        Ok(read_i64(self.b.get(&k_prop(b'F', prop, &[]))?))
    }

    fn set_fee_cache(&mut self, prop: u32, amount: i64) -> R<()> {
        let key = k_prop(b'F', prop, &[]);
        if amount == 0 {
            if self.b.get(&key)?.is_some() {
                self.b.delete(&key)?;
            }
            Ok(())
        } else {
            self.b.put(&key, &amount.to_be_bytes())
        }
    }

    /// distributionThresholds[p] (ohne Eintrag 0, wie std::map::operator[])
    pub(crate) fn threshold(&self, prop: u32) -> R<i64> {
        Ok(read_i64(self.b.get(&k_prop(b'T', prop, &[]))?))
    }

    /// NotifyTotalTokensChanged (omnicore.cpp 591-597): UpdateDistributionThresholds, dann EvalCache nur mit FEES
    pub(crate) fn notify(&mut self, prop: u32) -> R<()> {
        // OmniLite: NotifyTotalTokensChanged gibt es nicht, keine Schwellen (D10)
        if self.lite() {
            return Ok(());
        }
        let t = (self.total_tokens(prop)? / FEE_THRESHOLD).max(1);
        // live ohne Rueckweg (Omni Core haelt sie nur im Speicher; clear_all_state loescht sie nicht)
        self.b.put_raw(&k_prop(b'T', prop, &[]), &t.to_be_bytes())?;
        if self.feature(Rule::Fees, self.height)? {
            self.eval_cache(prop)?;
        }
        Ok(())
    }

    /// AddFee (dbfees.cpp 106-156): Topf erhoehen (Ueberlauf haelt Omni Core an), dann immer EvalCache
    pub(crate) fn add_fee(&mut self, prop: u32, amount: i64) -> R<Option<Value>> {
        let current = self.fee_cache(prop)?;
        if current > 0 && amount > i64::MAX - current {
            return Err(format!("omni: Gebuehren-Topf #{prop} laeuft ueber ({current} + {amount})"));
        }
        self.set_fee_cache(prop, current + amount)?;
        self.eval_cache(prop)
    }

    /// EvalCache (dbfees.cpp 188-193)
    fn eval_cache(&mut self, prop: u32) -> R<Option<Value>> {
        let (cache, threshold) = (self.fee_cache(prop)?, self.threshold(prop)?);
        if cache >= threshold {
            return self.distribute_cache(prop).map(Some);
        }
        Ok(None)
    }

    /// DistributeCache (dbfees.cpp 196-236): an die OMNI- (bzw. TOMNI-) Halter wie STO, dann der Topf auf 0
    fn distribute_cache(&mut self, prop: u32) -> R<Value> {
        let cached = self.fee_cache(prop)?;
        let by = if is_test_eco(prop) { TOMNI } else { OMNI };
        let receivers = self.sto_receivers("FEEDISTRIBUTION", by, cached)?;
        let mut sent = 0i64;
        let mut list = Vec::new();
        for (addr, will) in &receivers {
            sent += will;
            self.add_slot(addr, prop, BALANCE, *will)?;
            list.push(json!([addr, will]));
        }
        if sent != cached {
            return Err(format!("omni: Ausschuettung #{prop} {sent} statt {cached}"));
        }
        self.set_fee_cache(prop, 0)?;
        Ok(json!({"property": prop, "block": self.height, "total": sent, "recipients": list}))
    }
}
