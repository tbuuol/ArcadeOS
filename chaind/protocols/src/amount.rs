//! Amounts (spec 3.3 and the conventions at the top): units are u128 in the token's own precision.

/// The largest number of decimals a token may have
pub const MAX_DEC: u8 = 18;

/// 10^n for n <= 38
pub fn pow10(n: u32) -> u128 {
  10u128.pow(n)
}

/// MAXU(dec) = (2^64 - 1) * 10^dec units
pub fn maxu(dec: u8) -> u128 {
  u128::from(u64::MAX) * pow10(u32::from(dec))
}

/// decimal(text, dec): one or more ASCII digits, optionally '.' and one or more digits; at most `dec` fraction digits
/// (none at all with dec 0); the value in units must fit in 128 bits
pub fn decimal(text: &str, dec: u8) -> Option<u128> {
  let (whole, frac) = match text.split_once('.') {
    Some((w, f)) => (w, Some(f)),
    None => (text, None),
  };
  let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
  if !digits(whole) {
    return None;
  }
  let frac = match frac {
    None => "",
    Some(f) => {
      if dec == 0 || !digits(f) || f.len() > usize::from(dec) {
        return None;
      }
      f
    }
  };
  let mut v: u128 = 0;
  for b in whole.bytes() {
    v = v.checked_mul(10)?.checked_add(u128::from(b - b'0'))?;
  }
  v = v.checked_mul(pow10(u32::from(dec)))?;
  let mut f: u128 = 0;
  for b in frac.bytes() {
    f = f * 10 + u128::from(b - b'0');
  }
  f *= pow10(u32::from(dec) - frac.len() as u32);
  v.checked_add(f)
}

/// dotted(units, dec): exactly `dec` fraction digits, no dot when dec is 0
pub fn dotted(units: u128, dec: u8) -> String {
  if dec == 0 {
    return units.to_string();
  }
  let p = pow10(u32::from(dec));
  format!("{}.{:0width$}", units / p, units % p, width = usize::from(dec))
}

/// The same amount with 18 decimal places, as an integer string
pub fn scaled(units: u128, dec: u8) -> String {
  // units <= MAXU(dec), so units * 10^(18-dec) <= MAXU(18) < 2^128
  (units * pow10(u32::from(MAX_DEC - dec.min(MAX_DEC)))).to_string()
}

/// The amount as scaled u128
pub fn scaled_u128(units: u128, dec: u8) -> u128 {
  units * pow10(u32::from(MAX_DEC - dec.min(MAX_DEC)))
}

/// dotted with trailing zeros (and a trailing dot) stripped
pub fn stripped(units: u128, dec: u8) -> String {
  let s = dotted(units, dec);
  if s.contains('.') {
    s.trim_end_matches('0').trim_end_matches('.').to_string()
  } else {
    s
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn t28_decimal_table_at_18() {
    let e18 = pow10(18);
    for (t, v) in [
      ("0", Some(0)),
      ("00", Some(0)),
      ("0.0", Some(0)),
      ("1", Some(e18)),
      ("0001", Some(e18)),
      ("1.0", Some(e18)),
      ("0.01", Some(pow10(16))),
      ("1.001", Some(1_001 * pow10(15))),
      ("0.000000000000000001", Some(1)),
      ("18446744073709551615.000000000000000000", Some(maxu(18))),
      ("0.0000000000000000001", None),
    ] {
      assert_eq!(decimal(t, 18), v, "{t}");
    }
    assert_eq!(decimal("0.01", 1), None);
    assert_eq!(decimal("0.1", 1), Some(1));
  }

  #[test]
  fn t15_syntax_with_dec_2_and_0() {
    for t in ["1.001", "1.", ".5", " 1", "1e2", "-1", "+1", "1..0", "", "١"] {
      assert_eq!(decimal(t, 2), None, "{t}");
    }
    assert_eq!(decimal("01.50", 2), Some(150));
    assert_eq!(decimal("1.0", 0), None);
    assert_eq!(decimal("1", 0), Some(1));
  }

  #[test]
  fn t16_bounds() {
    for dec in 0..=18 {
      assert!(decimal("18446744073709551615", dec).unwrap() <= maxu(dec));
      assert!(decimal("18446744073709551616", dec).map_or(true, |v| v > maxu(dec)));
    }
    for dec in 1..=18 {
      assert!(decimal("18446744073709551615.1", dec).unwrap() > maxu(dec));
    }
    // 2^128 overflows
    assert_eq!(decimal("340282366920938463463374607431768211456", 0), None);
  }

  #[test]
  fn dotted_examples() {
    assert_eq!(dotted(1, 0), "1");
    assert_eq!(dotted(1, 2), "0.01");
    assert_eq!(dotted(100, 2), "1.00");
    assert_eq!(dotted(1, 18), "0.000000000000000001");
    assert_eq!(scaled(10000, 2), "100000000000000000000");
    assert_eq!(stripped(3050, 2), "30.5");
    assert_eq!(stripped(3000, 2), "30");
  }
}
