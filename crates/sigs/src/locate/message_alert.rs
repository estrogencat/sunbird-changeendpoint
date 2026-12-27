//! `ops::notifications::alerts`' choice of how a new message alerts, which
//! the `silence-alert-<message>` tweak answers for the messages it names.
//!
//! `message_alert(out, client, channel, message, settings, away) -> out`
//! writes a `MessageAlert`: the sound to play, whether to post a desktop
//! notification and flash the window. For a message that doesn't alert it
//! writes no sound and no flags, a zero word and a zero `u32` at 0x10, in two
//! places: where no account may alert and where the lookup finds nothing.

use crate::{
   Found,
   index::{
      Func,
      Index,
      Op,
      Value,
      flow,
   },
   locate::abi::{
      Abi,
      Arg,
   },
};

/// Where `MessageAlert` keeps its flags, after the sound's name.
pub const FLAGS: usize = 0x10;

/// `message_alert`, the one function in `alerts.rs` that answers a message
/// with no alert through its return slot.
pub fn message_alert(ix: &Index<'_>) -> Found<usize> {
   let source = ix.source("client/src/ops/notifications/alerts.rs");
   let found = source
      .iter()
      .filter(|func| answers_none(ix, func))
      .map(|func| func.start)
      .collect::<Vec<usize>>();
   let func = crate::one("message alert", &found)?;
   Abi::sret(&[
      Arg::Ptr,
      Arg::Scalar,
      Arg::Scalar,
      Arg::Ptr,
      Arg::Scalar,
   ])
   .check(ix, "message alert", func)?;
   Ok(func)
}

/// Whether `func` zeroes the sound and the flags through its return slot.
fn answers_none(ix: &Index<'_>, func: &Func<'_>) -> bool {
   let (mut sound, mut flags) = (0, 0);
   flow::follow(ix.isa, &func.flat_steps(), ix.isa.sret(), |step, holds| {
      if let Op::Store {
         value: Value::Imm(0),
         base,
         offset,
         size,
      } = step.op
         && holds(base)
      {
         sound += usize::from(offset == 0 && size == 8);
         flags += usize::from(usize::try_from(offset) == Ok(FLAGS) && size == 4);
      }
   });
   sound >= 2 && flags >= 2
}
