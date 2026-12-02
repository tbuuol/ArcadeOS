//! Vorzeichenlose 256-Bit-Zahl, nur was Omni Core mit arith_uint256 rechnet (Crowdsale-Formel, verpasster
//! Herausgeber-Bonus): Addition, Subtraktion, Multiplikation, Division mit Rest, Vergleich. Eigene, kleine Umsetzung statt
//! einer fremden Kiste im Konsens-Pfad. Zwischenwerte der Crowdsale-Formel erreichen ~3.3e71, u128 reicht nicht.

use std::cmp::Ordering;

/// vier 64-Bit-Glieder, das niedrigste zuerst
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct U256([u64; 4]);

impl U256 {
    pub const ZERO: U256 = U256([0; 4]);

    pub fn from_u64(v: u64) -> U256 {
        U256([v, 0, 0, 0])
    }

    /// ConvertTo256: nur nicht-negative Werte (das C++ bricht sonst ab)
    pub fn from_i64(v: i64) -> Result<U256, String> {
        if v < 0 {
            return Err(format!("omni: negative Zahl {v} in 256-Bit-Rechnung"));
        }
        Ok(U256::from_u64(v as u64))
    }

    pub fn max_i64() -> U256 {
        U256::from_u64(i64::MAX as u64)
    }

    pub fn is_zero(&self) -> bool {
        self.0 == [0; 4]
    }

    /// ConvertTo64: nur bis i64::MAX
    pub fn to_i64(self) -> Result<i64, String> {
        if self.0[1..] == [0, 0, 0] && self.0[0] <= i64::MAX as u64 {
            Ok(self.0[0] as i64)
        } else {
            Err("omni: 256-Bit-Ergebnis groesser als i64".into())
        }
    }

    pub fn add(self, o: U256) -> U256 {
        let mut r = [0u64; 4];
        let mut carry = 0u128;
        for (i, x) in r.iter_mut().enumerate() {
            let s = self.0[i] as u128 + o.0[i] as u128 + carry;
            *x = s as u64;
            carry = s >> 64;
        }
        assert_eq!(carry, 0, "U256 Ueberlauf");
        U256(r)
    }

    /// self - o, self >= o
    pub fn sub(self, o: U256) -> U256 {
        assert!(self >= o, "U256 negativ");
        let mut r = [0u64; 4];
        let mut borrow = 0i128;
        for (i, x) in r.iter_mut().enumerate() {
            let mut d = self.0[i] as i128 - o.0[i] as i128 - borrow;
            borrow = 0;
            if d < 0 {
                d += 1i128 << 64;
                borrow = 1;
            }
            *x = d as u64;
        }
        U256(r)
    }

    pub fn mul(self, o: U256) -> U256 {
        let mut r = [0u128; 8];
        for i in 0..4 {
            let mut carry = 0u128;
            for j in 0..4 {
                let t = r[i + j] + (self.0[i] as u128) * (o.0[j] as u128) + carry;
                r[i + j] = t & u64::MAX as u128;
                carry = t >> 64;
            }
            r[i + 4] += carry;
        }
        assert!(r[4..].iter().all(|x| *x == 0), "U256 Ueberlauf");
        U256([r[0] as u64, r[1] as u64, r[2] as u64, r[3] as u64])
    }

    fn bit(&self, i: usize) -> bool {
        self.0[i / 64] >> (i % 64) & 1 == 1
    }

    fn shl1(self) -> U256 {
        let mut r = [0u64; 4];
        for (i, x) in r.iter_mut().enumerate() {
            *x = self.0[i] << 1 | if i > 0 { self.0[i - 1] >> 63 } else { 0 };
        }
        U256(r)
    }

    /// (self / d, self % d), abgerundet
    pub fn div_rem(self, d: U256) -> (U256, U256) {
        assert!(!d.is_zero(), "U256 Division durch 0");
        let (mut q, mut r) = (U256::ZERO, U256::ZERO);
        for i in (0..256).rev() {
            r = r.shl1();
            if self.bit(i) {
                r.0[0] |= 1;
            }
            if r >= d {
                r = r.sub(d);
                q.0[i / 64] |= 1 << (i % 64);
            }
        }
        (q, r)
    }

    pub fn div(self, d: U256) -> U256 {
        self.div_rem(d).0
    }

    pub fn rem(self, d: U256) -> U256 {
        self.div_rem(d).1
    }

    /// v * 2^128
    pub fn from_u64_shl128(v: u64) -> U256 {
        U256([0, 0, v, 0])
    }

    /// grosses Ende zuerst
    pub fn to_be_bytes(self) -> [u8; 32] {
        let mut out = [0u8; 32];
        for i in 0..4 {
            out[i * 8..i * 8 + 8].copy_from_slice(&self.0[3 - i].to_be_bytes());
        }
        out
    }
}

impl PartialOrd for U256 {
    fn partial_cmp(&self, o: &U256) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl Ord for U256 {
    fn cmp(&self, o: &U256) -> Ordering {
        for i in (0..4).rev() {
            match self.0[i].cmp(&o.0[i]) {
                Ordering::Equal => continue,
                x => return x,
            }
        }
        Ordering::Equal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arithmetic_against_u128() {
        let xs = [0u128, 1, 7, 604_800, 1_000_000_000_000, u64::MAX as u128, (u64::MAX as u128) * 3 + 5, 1u128 << 100];
        let u = |v: u128| U256([v as u64, (v >> 64) as u64, 0, 0]);
        for &a in &xs {
            for &b in &xs {
                if a.checked_mul(b).is_some() {
                    assert_eq!(u(a).mul(u(b)), u(a * b));
                }
                assert_eq!(u(a).add(u(b)), u(a + b));
                if a >= b {
                    assert_eq!(u(a).sub(u(b)), u(a - b));
                }
                if b != 0 {
                    assert_eq!(u(a).div_rem(u(b)), (u(a / b), u(a % b)));
                }
                assert_eq!(u(a).cmp(&u(b)), a.cmp(&b));
            }
        }
        // ueber 128 Bit: (2^127 * 2^100) / 2^100 = 2^127
        let big = u(1u128 << 127).mul(u(1u128 << 100));
        assert_eq!(big.div(u(1u128 << 100)), u(1u128 << 127));
        assert!(big > u(u128::MAX));
    }
}
