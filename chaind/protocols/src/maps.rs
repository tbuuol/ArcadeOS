//! .litemap (spec 5): "<height>.litemap" claims a block height not above the inscription's own block. On Bitcoin
//! the same as OPI's Bitmap: "<height>.bitmap", content type exactly text/plain or text/plain;... (brc20-spec M1, M2).

use crate::engine::{Created, Ctx, Moved};
use crate::names::{activity, record, Registration};
use crate::store::{be32, k, Plugin, R};
use serde_json::json;

const P: Plugin = Plugin::Litemaps;
pub const SUFFIX: &str = ".litemap";
pub const BTC_SUFFIX: &str = ".bitmap";

/// The suffix of this thread's chain
pub fn suffix() -> &'static str {
  match crate::chain() {
    crate::Chain::Litecoin => SUFFIX,
    crate::Chain::Bitcoin => BTC_SUFFIX,
  }
}

pub fn key_claim(height: u32) -> Vec<u8> {
  k(&[b"mR", &be32(height)])
}
pub fn key_asset(seq: u32) -> Vec<u8> {
  k(&[b"mI", &be32(seq)])
}

/// "<digits>.litemap" (Bitcoin ".bitmap") exactly: no leading zero unless "0", fits in 32 bits
pub fn claim_of(body: &str) -> Option<u32> {
  let digits = body.strip_suffix(suffix())?;
  if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) || (digits.len() > 1 && digits.starts_with('0')) {
    return None;
  }
  digits.parse().ok()
}

pub fn created(ctx: &mut Ctx, ev: &Created) -> R<()> {
  if ev.cursed() || ev.unbound {
    return Ok(());
  }
  // Bitcoin: OPI feeds only text/plain alone or with ";..." (M2)
  let btc = crate::chain() == crate::Chain::Bitcoin;
  let ct_ok = ev.content_type.as_deref().is_some_and(|c| {
    std::str::from_utf8(c).is_ok() && c.starts_with(b"text/plain") && (!btc || c.len() == 10 || c[10] == b';')
  });
  if !ct_ok {
    return Ok(());
  }
  let Some(body) = ev.body.as_deref().and_then(|b| std::str::from_utf8(b).ok()) else { return Ok(()) };
  let Some(height) = claim_of(body).filter(|&n| n <= ctx.h) else { return Ok(()) };
  let key = key_claim(height);
  if ctx.db.has(ctx.w, &key)? {
    return Ok(());
  }
  let reg = Registration { name: body.to_string(), claimed_height: Some(height), seq: ev.insc.seq, id: ev.insc.id.clone(), number: ev.insc.number, height: ev.insc.height };
  ctx.db.put_json(ctx.w, &key, &reg)?;
  ctx.db.put(ctx.w, &key_asset(ev.insc.seq), &be32(height))?;
  ctx.track(&ev.insc)?;
  let row = format!("inscribe;{};{height}", ev.insc.id);
  let event = json!({"inscription_id": ev.insc.id, "inscription_number": ev.insc.number, "name": body, "claimed_height": height});
  ctx.emit(P, row, &event, ev.insc.seq)?;
  activity(ctx, P, &ev.txid, &ev.insc.id, "register", &[(&ev.insc.owner, "receiver")], record(&reg, &ev.insc))
}

pub fn moved(ctx: &mut Ctx, ev: &Moved) -> R<()> {
  let Some(h) = ctx.db.get(ctx.w, &key_asset(ev.before.seq))? else { return Ok(()) };
  let height = u32::from_be_bytes(h.as_slice().try_into().map_err(|_| "maps: claim unreadable")?);
  let reg: Registration = ctx.db.get_json(ctx.w, &key_claim(height))?.ok_or("maps: claim missing")?;
  let list = [(&ev.before.owner, "sender"), (&ev.after.owner, "receiver")];
  activity(ctx, P, &ev.txid, &ev.before.id, "move", &list, record(&reg, &ev.after))
}

#[cfg(test)]
mod tests {
  use super::claim_of;

  #[test]
  fn m1_m3_claim_format() {
    assert_eq!(claim_of("0.litemap"), Some(0));
    assert_eq!(claim_of("00.litemap"), None);
    assert_eq!(claim_of("0.litemap\n"), None);
    assert_eq!(claim_of("123.LITEMAP"), None);
    assert_eq!(claim_of("4294967296.litemap"), None);
    assert_eq!(claim_of("4294967295.litemap"), Some(u32::MAX));
    assert_eq!(claim_of(" 5.litemap"), None);
    assert_eq!(claim_of(".litemap"), None);
  }
}
