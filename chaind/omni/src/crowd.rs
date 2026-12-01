//! Die Crowdsale-Rechnung von Omni Core (sp.cpp calculateFundraiser, GetMissedIssuerBonus), Schritt fuer Schritt wie
//! im C++ (arith_uint256), Spezifikation /state/log/omni-state-3b-spec.md §2.4/§2.5.

use crate::u256::U256;

/// calculateFundraiser: (Nutzer, Herausgeber, Crowdsale voll und damit zu)
#[allow(clippy::too_many_arguments)]
pub fn fundraiser(inflate: bool, amt: i64, bonus_perc: u8, deadline: i64, now: i64, num: i64, issuer_perc: u8, total: i64) -> Result<(i64, i64, bool), String> {
    let n = U256::from_u64;
    let weeks_sec = n(604_800);
    let precision = n(1_000_000_000_000);
    let pct = n(100);
    let mut bonus_seconds = U256::ZERO;
    if now < deadline {
        bonus_seconds = U256::from_i64(deadline)?.sub(U256::from_i64(now)?);
    }
    let mut weeks = bonus_seconds.div(weeks_sec).mul(precision);
    weeks = weeks.add(bonus_seconds.rem(weeks_sec).mul(precision).div(weeks_sec));
    let eb = weeks.mul(n(bonus_perc as u64));
    let bonus = precision.mul(pct).add(eb).div(pct);
    let issuer_pct = n(issuer_perc as u64).mul(precision).div(pct);
    let sat = n(100_000_000);
    let mut created = U256::from_i64(amt)?;
    if inflate {
        created = created.mul(n(100_000_000));
    }
    created = created.mul(U256::from_i64(num)?).mul(bonus);
    let issuer_tokens = created.div(sat).div(precision).mul(issuer_pct.div(n(100))).mul(precision);
    let mut created_int = created.div(precision).div(sat);
    let mut issuer_int = issuer_tokens.div(precision).div(sat).div(n(100));
    let total = U256::from_i64(total)?;
    let max = U256::max_i64();
    let mut close = false;
    if total.add(created_int).add(issuer_int) > max {
        let max_creatable = max.sub(total);
        let ratio = created_int.add(issuer_int).mul(precision).mul(sat).div(max_creatable);
        issuer_int = issuer_int.mul(precision).mul(sat).div(ratio);
        if issuer_int > max_creatable {
            return Err("omni: Crowdsale-Rechnung: Herausgeber ueber dem Moeglichen".into());
        }
        created_int = max_creatable.sub(issuer_int);
        close = true;
    }
    Ok((created_int.to_i64()?, issuer_int.to_i64()?, close))
}

/// GetMissedIssuerBonus: was dem Herausgeber am Ende noch fehlt (die Anteile je Kauf sind abgerundet)
pub fn missed_bonus(percentage: u8, user_created: i64, issuer_created: i64) -> Result<i64, String> {
    let users = U256::from_i64(user_created)?;
    let credited = U256::from_i64(issuer_created)?;
    let total = users.add(credited);
    let exact = users.mul(U256::from_u64(percentage as u64)).div(U256::from_u64(100));
    if exact < credited {
        return Ok(0);
    }
    let mut missing = exact.sub(credited);
    if total.add(missing) > U256::max_i64() {
        missing = U256::max_i64().sub(total);
    }
    missing.to_i64()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// crowdsale_participation_tests.cpp (Omni Core)
    #[test]
    fn the_three_omni_core_vectors() {
        assert_eq!(fundraiser(true, 3_000_000_000, 6, 1_407_064_860_000, 1_407_877_014, 3_133_700_000_000, 10, 0).unwrap(), (8_384_883_669_867_978_007, 838_488_366_986_797_800, true));
        assert_eq!(fundraiser(true, i64::MAX, 255, i64::MAX, 0, i64::MAX, 255, i64::MAX - 1).unwrap(), (1, 0, true));
        assert_eq!(fundraiser(false, 1_000_000_000, 255, 500_000_000, 500_007_119, 50, 19, 0).unwrap(), (500, 95, false));
    }

    #[test]
    fn early_bird_two_and_a_half_weeks_and_missed_bonus() {
        // Spezifikation C3: 2,5 Wochen vor Schluss, 10 % je Woche -> 1,25
        assert_eq!(fundraiser(false, 100_000_000, 10, 1_512_000, 0, 10_000_000_000, 0, 0).unwrap(), (12_500_000_000, 0, false));
        // C4: dreimal 6 unteilbare, 10 %: je 0 fuer den Herausgeber, am Ende fehlt 1
        assert_eq!(fundraiser(false, 200_000_000, 0, 10, 0, 3, 10, 0).unwrap(), (6, 0, false));
        assert_eq!(missed_bonus(10, 18, 0).unwrap(), 1);
        assert_eq!(missed_bonus(10, 18, 5).unwrap(), 0);
    }
}
