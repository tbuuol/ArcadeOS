//! Etappe 3d: eindeutige Tokens (nftdb.cpp; Typ 5, Typ 201, Zuteilungen eindeutiger Properties, die Pruefung am
//! Blockende; Spezifikation /state/log/omni-state-3d-spec.md §2).
//!
//! Schluessel `N` + Property u32 BE + Art (b'G' 71, b'H' 72, b'I' 73, b'R' 82, die Reihenfolge des C++) + Anfang u64 BE +
//! Ende u64 BE -> Wert (Eigentuemer bzw. Daten). Die Reihenfolge eines Vorsilben-Durchlaufs ist die der LevelDB-Schluessel,
//! "der erste Treffer" ist also derselbe. Live ohne Rueckweg (Omni Core setzt die NFT-Datenbank bei einer normalen Reorg
//! nicht zurueck).
//!
//! Ids sind im C++ int64; s-1 und e+1 werden wie dort gerechnet (bei 2^63-1 laeuft e+1 ueber: hier umlaufend, ein
//! negativer Id hat nie einen Bereich; Entscheidung 3).

use crate::state::{text, Ctx, Rule, TxIn, R};

pub(crate) const GRANT: u8 = b'G';
pub(crate) const HOLDER: u8 = b'H';
pub(crate) const ISSUER: u8 = b'I';
pub(crate) const RANGE: u8 = b'R';

pub(crate) fn k_nft_pre(prop: u32, ty: u8) -> Vec<u8> {
    let mut k = vec![b'N'];
    k.extend_from_slice(&prop.to_be_bytes());
    k.push(ty);
    k
}

fn k_nft(prop: u32, ty: u8, s: i64, e: i64) -> Vec<u8> {
    let mut k = k_nft_pre(prop, ty);
    k.extend_from_slice(&(s as u64).to_be_bytes());
    k.extend_from_slice(&(e as u64).to_be_bytes());
    k
}

/// (Anfang, Ende) aus einem Schluessel
pub(crate) fn nft_bounds(k: &[u8]) -> (i64, i64) {
    let s = u64::from_be_bytes(k[6..14].try_into().unwrap()) as i64;
    let e = u64::from_be_bytes(k[14..22].try_into().unwrap()) as i64;
    (s, e)
}

impl Ctx<'_, '_, '_> {
    /// Alle Bereiche einer Art in Schluessel-Reihenfolge: (Anfang, Ende, Wert)
    fn nft_ranges(&self, prop: u32, ty: u8) -> R<Vec<(i64, i64, Vec<u8>)>> {
        Ok(self.b.prefix(&k_nft_pre(prop, ty))?.into_iter().map(|(k, v)| {
            let (s, e) = nft_bounds(&k);
            (s, e, v)
        }).collect())
    }

    /// GetRange: der erste Bereich, der den Id enthaelt, sonst (0, 0)
    fn nft_range(&self, prop: u32, id: i64, ty: u8) -> R<(i64, i64)> {
        Ok(self.nft_ranges(prop, ty)?.into_iter().find(|(s, e, _)| id >= *s && id <= *e).map(|(s, e, _)| (s, e)).unwrap_or((0, 0)))
    }

    /// GetNonFungibleTokenData (bzw. -Owner fuer RANGE): der Wert des ersten Bereichs mit dem Id, sonst leer
    pub(crate) fn nft_value(&self, prop: u32, id: i64, ty: u8) -> R<Vec<u8>> {
        Ok(self.nft_ranges(prop, ty)?.into_iter().find(|(s, e, _)| id >= *s && id <= *e).map(|(_, _, v)| v).unwrap_or_default())
    }

    pub(crate) fn nft_owner(&self, prop: u32, id: i64) -> R<String> {
        Ok(text(&self.nft_value(prop, id, RANGE)?))
    }

    /// IsRangeContiguous: der erste Eigentuemer-Bereich mit dem Anfang enthaelt auch das Ende
    fn nft_contiguous(&self, prop: u32, s: i64, e: i64) -> R<bool> {
        for (a, b, _) in self.nft_ranges(prop, RANGE)? {
            if s >= a && s <= b {
                return Ok(e >= s && e <= b);
            }
        }
        Ok(false)
    }

    /// GetHighestRangeEnd
    pub(crate) fn nft_highest(&self, prop: u32) -> R<i64> {
        Ok(self.nft_ranges(prop, RANGE)?.into_iter().map(|(_, e, _)| e).fold(0, i64::max))
    }

    fn nft_add(&mut self, prop: u32, s: i64, e: i64, val: &[u8], ty: u8) -> R<()> {
        self.b.put_raw(&k_nft(prop, ty, s, e), val)
    }

    fn nft_delete(&mut self, prop: u32, s: i64, e: i64, ty: u8) -> R<()> {
        self.b.delete_raw(&k_nft(prop, ty, s, e))
    }

    /// CreateNonFungibleTokens (nftdb.cpp 275-304): gibt den (nicht verschmolzenen) neuen Bereich
    pub(crate) fn nft_create(&mut self, prop: u32, amount: i64, owner: &str, info: &[u8]) -> R<(i64, i64)> {
        let highest = self.nft_highest(prop)?;
        let start = highest + 1;
        let end = if (amount > 0 && highest > i64::MAX - amount) || (amount < 0 && highest < i64::MIN - amount) { i64::MAX } else { highest + amount };
        self.nft_add(prop, start, end, info, GRANT)?;
        let mut merged_start = start;
        if self.nft_owner(prop, highest)? == owner {
            let (a, b) = self.nft_range(prop, highest, RANGE)?;
            self.nft_delete(prop, a, b, RANGE)?;
            merged_start = a;
        }
        self.nft_add(prop, merged_start, end, owner.as_bytes(), RANGE)?;
        Ok((start, end))
    }

    /// MoveNonFungibleTokens (nftdb.cpp 113-176)
    fn nft_move(&mut self, prop: u32, s: i64, e: i64, from: &str, to: &str) -> R<bool> {
        if self.nft_owner(prop, s)? != from || self.nft_owner(prop, e)? != from || !self.nft_contiguous(prop, s, e)? {
            return Ok(false);
        }
        let (a, b) = self.nft_range(prop, s, RANGE)?;
        let complete = a == s && b == e;
        let below = self.nft_owner(prop, s.wrapping_sub(1))? == to;
        let after = self.nft_owner(prop, e.wrapping_add(1))? == to;
        self.nft_delete(prop, a, b, RANGE)?;
        if !complete {
            if a < s {
                self.nft_add(prop, a, s - 1, from.as_bytes(), RANGE)?;
            }
            if b > e {
                self.nft_add(prop, e + 1, b, from.as_bytes(), RANGE)?;
            }
        }
        if !below && !after {
            self.nft_add(prop, s, e, to.as_bytes(), RANGE)?;
        } else {
            let (mut ns, mut ne) = (s, e);
            if below {
                let (x, y) = self.nft_range(prop, s.wrapping_sub(1), RANGE)?;
                ns = x;
                self.nft_delete(prop, x, y, RANGE)?;
            }
            if after {
                let (x, y) = self.nft_range(prop, e.wrapping_add(1), RANGE)?;
                ne = y;
                self.nft_delete(prop, x, y, RANGE)?;
            }
            self.nft_add(prop, ns, ne, to.as_bytes(), RANGE)?;
        }
        Ok(true)
    }

    /// ChangeNonFungibleTokenData (nftdb.cpp 180-224): sammelt bis zur ersten Luecke
    fn nft_change_data(&mut self, prop: u32, s: i64, e: i64, data: &[u8], ty: u8) -> R<()> {
        let mut ranges = std::collections::BTreeSet::new();
        let mut i = s;
        while i <= e {
            let r = self.nft_range(prop, i, ty)?;
            if r == (0, 0) {
                break;
            }
            ranges.insert(r);
            i = r.1.wrapping_add(1);
        }
        if let (Some(&first), Some(&last)) = (ranges.first(), ranges.last()) {
            let before = self.nft_value(prop, first.0, ty)?;
            let after = self.nft_value(prop, last.0, ty)?;
            for (a, b) in &ranges {
                self.nft_delete(prop, *a, *b, ty)?;
            }
            if first.0 < s {
                self.nft_add(prop, first.0, s - 1, &before, ty)?;
            }
            if last.1 > e {
                self.nft_add(prop, e + 1, last.1, &after, ty)?;
            }
        }
        self.nft_add(prop, s, e, data, ty)
    }

    /// Die Bereichs-Pruefungen von 5 und 201 (Schritte 3-6): Omni Core -60023 fuer alle, OmniLite einzeln -85025 (Anfang),
    /// -85026 (Ende), -85027 (Anfang > Ende); -85028 (Anzahl <= 0) kann danach nicht mehr eintreten (D7)
    fn nft_range_code(&self, start: u64, end: u64) -> Option<i32> {
        let max = i64::MAX as u64;
        let lite = self.lite();
        if start == 0 || start > max {
            Some(if lite { -85025 } else { -60023 })
        } else if end == 0 || end > max {
            Some(if lite { -85026 } else { -60023 })
        } else if start > end {
            Some(if lite { -85027 } else { -60023 })
        } else {
            None
        }
    }

    /// Codes von 5 und 201 je Regelsatz: (Typ nicht erlaubt, keine NFT-Property)
    fn nft_codes(&self) -> (i32, i32) {
        if self.lite() { (-85023, -85024) } else { (-60022, -82027) }
    }

    /// Typ 5 (logicMath_SendNonFungible, tx.cpp 1425-1503). Verfuegbar ist BALANCE (ein Knoten ohne Wallet: PENDING 0)
    pub(crate) fn send_nft(&mut self, t: &TxIn, prop: u32, start: u64, end: u64) -> R<i32> {
        let (bad_type, not_nft) = self.nft_codes();
        if !self.type_allowed(self.height, prop, 5, t.version)? {
            return Ok(bad_type);
        }
        if !self.is_nft(prop)? {
            return Ok(not_nft);
        }
        if let Some(c) = self.nft_range_code(start, end) {
            return Ok(c);
        }
        let (s, e) = (start as i64, end as i64);
        let amount = e - s + 1;
        if self.balance(t.sender, prop)? < amount {
            return Ok(if self.lite() { -85032 } else { -60025 });
        }
        if self.nft_owner(prop, s)? != t.sender || self.nft_owner(prop, e)? != t.sender || !self.nft_contiguous(prop, s, e)? {
            return Ok(if self.lite() { -85033 } else { -60026 });
        }
        let to = if t.receiver.is_empty() { t.sender } else { t.receiver };
        self.add(t.sender, prop, -amount)?;
        self.add(to, prop, amount)?;
        if !self.nft_move(prop, s, e, t.sender, to)? {
            return Err(format!("omni: MoveNonFungibleTokens #{prop} {s}-{e} schlug fehl (assert im C++)"));
        }
        Ok(0)
    }

    /// Typ 201 (logicMath_NonFungibleData, tx.cpp 2751-2825): Herausgeber-Daten ohne Pruefung des Absenders (so im C++),
    /// Halter-Daten nur vom Eigentuemer des ganzen Bereichs. OmniLite ab Feature 18: Herausgeber-Daten nur vom
    /// Herausgeber (getIssuer am Block), sonst -85031 (tx.cpp 2264-2279, D8a)
    pub(crate) fn set_nft_data(&mut self, t: &TxIn, prop: u32, start: u64, end: u64, issuer_data: bool, data: &[u8]) -> R<i32> {
        let (bad_type, not_nft) = self.nft_codes();
        if !self.type_allowed(self.height, prop, 201, t.version)? {
            return Ok(bad_type);
        }
        if !self.is_nft(prop)? {
            return Ok(not_nft);
        }
        if let Some(c) = self.nft_range_code(start, end) {
            return Ok(c);
        }
        let (s, e) = (start as i64, end as i64);
        if !issuer_data && (self.nft_owner(prop, s)? != t.sender || self.nft_owner(prop, e)? != t.sender || !self.nft_contiguous(prop, s, e)?) {
            return Ok(if self.lite() { -85030 } else { -60026 });
        }
        if issuer_data && self.lite() && self.feature(Rule::NftIssuer, self.height)? && self.issuer(prop)?.as_deref() != Some(t.sender) {
            return Ok(-85031);
        }
        self.nft_change_data(prop, s, e, data, if issuer_data { ISSUER } else { HOLDER })?;
        Ok(0)
    }

    /// SanityCheck am Blockende (omnicore.cpp 2111, nftdb.cpp 404-434): getTotalTokens == GetHighestRangeEnd fuer jede
    /// Property mit Bereichen, sonst haelt Omni Core an (AbortNode) - hier der Index
    pub(crate) fn nft_sanity(&self) -> R<()> {
        let mut props: Vec<u32> = self.b.prefix(b"N")?.into_iter().filter(|(k, _)| k.get(5) == Some(&RANGE)).map(|(k, _)| u32::from_be_bytes(k[1..5].try_into().unwrap())).collect();
        props.dedup();
        for p in props {
            let (total, highest) = (self.total_tokens(p)?, self.nft_highest(p)?);
            if total != highest {
                return Err(format!("omni: Failed sanity check on property {p} ({total} != {highest}): Omni Core haelt hier an (AbortNode)"));
            }
        }
        Ok(())
    }
}
