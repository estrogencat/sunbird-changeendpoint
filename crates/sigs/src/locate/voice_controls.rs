//! Discord's own mute, deafen and leave-voice entry points, for
//! `phoenix.discord.voice`.
//!
//! Each starts its op a few single-caller steps below the buttons. Walking up
//! from the op's type name, mute and deafen end at the first function not
//! called from exactly one place: click listeners call it, or on Windows only
//! a table of function pointers holds it. Leaving ends below the small
//! function passing the `"leave voice"` label, its only caller. Mute and deafen
//! take `(source: u8, cx: &mut App)`, leaving `(cx, label: *const u8, len)`.

use crate::{
   Found,
   index::{
      Func,
      Index,
   },
   locate::abi::{
      Abi,
      Arg::{
         Ptr,
         Scalar,
      },
   },
};

const MUTE_OP: &[u8] = b"discord_desktop_voice::voice::mute_toggles::voice_op<discord_desktop_voice::voice::mute_toggles::toggle_mute::";
const DEAFEN_OP: &[u8] = b"discord_desktop_voice::voice::mute_toggles::voice_op<discord_desktop_voice::voice::mute_toggles::toggle_deafen::";
const LEAVE_OP: &[u8] = b"discord_desktop_voice::voice::op_runner::run<discord_desktop_voice::voice::op_runner::account_op_then<discord_desktop_voice::voice::watch_and_leave::op_offering_feedback<discord_desktop_voice::voice::watch_and_leave::disconnect::";
pub const LEAVE_LABEL: &str = "leave voice";
/// The largest click listener calling a toggle entry, a tail call of 12 to
/// 18 bytes on the pinned builds.
const LISTENER: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VoiceControls {
   pub toggle_mute:   usize,
   pub toggle_deafen: usize,
   pub leave:         usize,
}

pub fn voice_controls(ix: &Index<'_>) -> Found<VoiceControls> {
   let found = VoiceControls {
      toggle_mute:   toggle(ix, MUTE_OP)?,
      toggle_deafen: toggle(ix, DEAFEN_OP)?,
      leave:         leave(ix)?,
   };
   Abi::plain(&[Scalar, Ptr]).check(ix, "toggle_mute", found.toggle_mute)?;
   Abi::plain(&[Scalar, Ptr]).check(ix, "toggle_deafen", found.toggle_deafen)?;
   Abi::plain(&[Ptr, Ptr, Scalar]).check(ix, "leave voice", found.leave)?;
   Ok(found)
}

/// The toggle entry: two or more click listeners call it (Linux and macOS),
/// or nothing calls it and exactly one function takes its address, Windows'
/// table of the buttons' functions.
fn toggle(ix: &Index<'_>, op: &[u8]) -> Found<usize> {
   let func = walk(ix, op, |_| false)?;
   let callers = func
      .callers()
      .iter()
      .map(|caller| caller.end - caller.start)
      .collect::<Vec<_>>();
   let takers = ix.loaders(func.start..func.start + 1).iter().count();
   let listeners = callers.len() > 1 && callers.iter().all(|&size| size <= LISTENER);
   if listeners || (callers.is_empty() && takers == 1) {
      Ok(func.start)
   } else {
      Err(format!(
         "voice toggle {:#x} has callers of {callers:?} bytes and {takers} functions taking its \
          address, expected click listeners or one table",
         func.start
      ))
   }
}

/// The leave entry, whose only caller passes the `"leave voice"` label.
fn leave(ix: &Index<'_>) -> Found<usize> {
   let labelled = ix.literal(LEAVE_LABEL.as_bytes());
   let is_label = |func: &Func<'_>| labelled.iter().any(|label| label.start == func.start);
   let func = walk(ix, LEAVE_OP, is_label)?;
   if func
      .callers()
      .one("the leave-voice entry's caller")
      .is_ok_and(|caller| is_label(&caller))
   {
      Ok(func.start)
   } else {
      Err(format!(
         "leave voice {:#x} is not called only by the label's function",
         func.start
      ))
   }
}

/// Walks up from the op's task while each function has exactly one caller,
/// stopping below a caller `stop` picks.
fn walk<'ix>(ix: &'ix Index<'ix>, op: &[u8], stop: impl Fn(&Func<'_>) -> bool) -> Found<Func<'ix>> {
   let mut func = ix.literal(op).one("a voice op")?;
   for _ in 0..6 {
      match func.callers().one("") {
         Ok(caller) if !stop(&caller) => func = caller,
         _ => return Ok(func),
      }
   }
   Err(format!("no voice entry above the op at {:#x}", func.start))
}
