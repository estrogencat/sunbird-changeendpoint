//! Discord's server badge, the mark before a server's name in its tooltip.

use crate::{
   Found,
   index::Index,
   locate::abi::{
      Abi,
      Arg,
   },
};

/// The partner badge's picture, which the badge draws for partnered servers.
const PARTNER: &[u8] = b"features_ui/partner.svg";

/// `fn(out: &mut AnyElement, kind: u8, size: f32, boosted: bool, cx: &mut
/// App) -> out`, the busiest of the functions loading [`PARTNER`]: the
/// tooltip, the server header and the invite screens all draw it.
pub fn guild_badge(ix: &Index<'_>) -> Found<usize> {
   let loaders = ix.literal(PARTNER);
   let badge = loaders
      .iter()
      .max_by_key(|func| func.callers().iter().count())
      .ok_or("the partner badge is never drawn")?;
   let callers = badge.callers().iter().count();
   if callers < 2 {
      return Err(format!(
         "the partner badge's drawer {:#x} has {callers} callers",
         badge.start
      ));
   }
   Abi::sret(&[Arg::Scalar]).check(ix, "the server badge", badge.start)?;
   Ok(badge.start)
}
