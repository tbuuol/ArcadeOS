//! Lowercasing as spec 9.3: Unicode 16.0.0 default full lowercase, locale-independent, with the final-sigma rule.
//! Rust's own tables are Unicode 17; the few mappings Unicode 17 added are left out here, and the sigma context uses
//! Unicode 16 data (`unicode_tables`).

use crate::unicode_tables::{CASED, CASE_IGNORABLE};

/// Characters Unicode 17 lowercases but Unicode 16 does not (they were unassigned in 16)
fn new_in_17(c: char) -> bool {
  matches!(c as u32, 0xa7ce | 0xa7d2 | 0xa7d4 | 0x16ea0..=0x16eb8)
}

fn in_ranges(t: &[(u32, u32)], c: char) -> bool {
  let c = c as u32;
  t.binary_search_by(|&(a, b)| {
    if b < c {
      std::cmp::Ordering::Less
    } else if a > c {
      std::cmp::Ordering::Greater
    } else {
      std::cmp::Ordering::Equal
    }
  })
  .is_ok()
}

fn ignorable(c: char) -> bool {
  in_ranges(CASE_IGNORABLE, c)
}

fn cased(c: char) -> bool {
  c == '\u{3a3}' || in_ranges(CASED, c)
}

/// The default full lowercase of `s` (Python's str.lower() on Unicode 16)
pub fn lower(s: &str) -> String {
  if s.is_ascii() {
    return s.to_ascii_lowercase();
  }
  let chars: Vec<char> = s.chars().collect();
  let mut out = String::with_capacity(s.len());
  for (i, &c) in chars.iter().enumerate() {
    if c == '\u{3a3}' {
      let before = chars[..i].iter().rev().find(|&&x| !ignorable(x)).is_some_and(|&x| cased(x));
      let after = chars[i + 1..].iter().find(|&&x| !ignorable(x)).is_some_and(|&x| cased(x));
      out.push(if before && !after { '\u{3c2}' } else { '\u{3c3}' });
    } else if new_in_17(c) {
      out.push(c);
    } else {
      out.extend(c.to_lowercase());
    }
  }
  out
}

#[cfg(test)]
mod tests {
  use super::lower;

  #[test]
  fn spec_examples() {
    assert_eq!(lower("ΑΒΣ.ltc"), "αβσ.ltc");
    assert_eq!(lower("ΑΒΣ"), "αβς");
    assert_eq!(lower("ΑΒΣ ltc"), "αβς ltc");
    assert_eq!(lower("Σ"), "σ");
    assert_eq!(lower("İ.ltc"), "i\u{307}.ltc");
    assert_eq!(lower("名.ltc"), "名.ltc");
    assert_eq!(lower("TeST"), "test");
    assert_eq!(lower("ŁTC"), "łtc");
    // added in Unicode 17: unchanged
    assert_eq!(lower("\u{a7ce}"), "\u{a7ce}");
    assert_eq!(lower("\u{16ea0}"), "\u{16ea0}");
  }
}
