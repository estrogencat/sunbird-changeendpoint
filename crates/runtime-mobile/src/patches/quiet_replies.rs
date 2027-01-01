//! Replies that start with their ping off, for `Tweak::RepliesWithoutPing`: the
//! switch in the bar over the message box is pressed once, as a reply starts.

use std::time::{
   Duration,
   Instant,
};

use phoenix_ui_mobile::{
   Op,
   Prop,
   get_prop,
   prop,
};
use phoenix_wire::{
   Key,
   Value,
};

use crate::patches::{
   Patches,
   aids,
   events,
   patches,
   tweak::Holds,
   worker::{
      Job,
      queue,
   },
};

/// Plugins holding the tweak.
pub static HOLDS: Holds = Holds::new();
/// How soon after its start a reply's bar comes. From the menu it comes as the
/// menu's sheet goes, which took 2 s.
const WINDOW: Duration = Duration::from_secs(5);
/// The finger going down on a row, all a swipe to reply tells of itself.
const ROW_PRESS_DOWN: Key = prop!("rowPressDown").key();

/// Presses the ping's switch, which the worker does once Discord has drawn it.
pub fn press(switch: i32) -> Vec<Op> {
   // The user may have pressed the switch while the worker was busy.
   let pending = patches().take_quiet_ping(switch);
   if pending && HOLDS.any()
      && !events::dispatch_event(switch, Prop::PRESS.key(), &Value::Obj(Vec::new()))
   {
      log::warn!("patches: could not press the reply mention switch");
   }
   Vec::new()
}

impl Patches {
   fn take_quiet_ping(&mut self, switch: i32) -> bool {
      self.quiet_ping.take_if(|id| *id == switch).is_some()
         && self.mirror.accessibility_id(switch) == Some(aids::REPLY_PING)
   }

   /// Notes that `event` on `node` may start a reply, or is the user setting
   /// the ping, which then stays.
   pub fn reply_starts(&mut self, node: i32, event: Key) {
      if !HOLDS.any() {
         return;
      }
      let aid = self.mirror.accessibility_id(node);
      if event == Prop::PRESS.key() && aid == Some(aids::REPLY_PING) {
         self.quiet_ping = None;
         self.reply_started = None;
      } else if event == Prop::PRESS.key() && aid == Some(aids::MESSAGE_REPLY)
         || event == ROW_PRESS_DOWN
            && self
               .mirror
               .find_down(node, &|aid| aid == aids::MESSAGE_ROW, 3)
               .is_some()
      {
         self.quiet_ping = None;
         self.reply_started = Some(Instant::now());
      }
   }

   /// Turns the ping off in the bar `ops` bring for a reply that just started.
   /// A bar that comes back with its channel has its ping as the user left it,
   /// and comes in one batch with the channel's messages.
   pub fn quiet_reply(&mut self, ops: &[Op]) {
      if self.reply_started.is_none() && self.quiet_ping.is_none() {
         return;
      }
      let ping = ops.iter().rev().find_map(|op| {
         let (Op::Create { id, props, .. } | Op::Update { id, props }) = op else {
            return None;
         };
         let on = get_prop(props, Prop::ACCESSIBILITY_CHECKED)?;
         (self.mirror.accessibility_id(*id) == Some(aids::REPLY_PING))
            .then_some((*id, *on == Value::Bool(true)))
      });
      if let Some((switch, false)) = ping {
         self.quiet_ping.take_if(|id| *id == switch);
      }
      let Some(at) = self.reply_started else {
         return;
      };
      if at.elapsed() > WINDOW {
         self.reply_started = None;
         return;
      }
      let Some((switch, on)) = ping else {
         return;
      };
      self.reply_started = None;
      if on && HOLDS.any()
         && !ops.iter().any(|op| {
            matches!(op, Op::Create { id, .. }
               if self.mirror.accessibility_id(*id) == Some(aids::MESSAGE_ROW))
         })
      {
         self.quiet_ping = Some(switch);
         queue(Job::QuietReply(switch));
      }
   }
}

#[cfg(test)]
mod tests {
   use phoenix_ui_mobile::ViewKind;

   use super::*;
   use crate::patches::worker::queued;

   fn view(id: i32, aid: &str) -> Op {
      Op::Create {
         id,
         kind: ViewKind::View,
         props: vec![(Prop::ACCESSIBILITY_ID, Value::Str(aid.to_owned()))],
      }
   }

   #[test]
   fn only_a_reply_that_just_started_loses_its_ping() {
      let held = HOLDS.take();
      let mut patches = Patches::default();
      let presses = |patches: &mut Patches, id, on| {
         let bar = [view(id, aids::REPLY_PING), Op::Update {
            id,
            props: vec![(Prop::ACCESSIBILITY_CHECKED, Value::Bool(on))],
         }];
         patches.mirror.apply(&bar, true);
         patches.quiet_reply(&bar);
         queued()
            .iter()
            .any(|job| matches!(job, Job::QuietReply(switch) if *switch == id))
      };
      patches.mirror.apply(
         &[
            Op::Root { id: 1 },
            view(1, ""),
            view(2, aids::MESSAGE_REPLY),
            view(3, ""),
            view(4, aids::MESSAGE_ROW),
            view(5, ""),
            Op::Children {
               id:  3,
               ids: vec![4],
            },
            Op::Children {
               id:  1,
               ids: vec![2, 3, 5],
            },
         ],
         true,
      );
      let tap = Prop::PRESS.key();

      assert!(!presses(&mut patches, 10, true), "a bar that came back");
      patches.reply_starts(2, tap);
      assert!(presses(&mut patches, 11, true));
      patches.reply_starts(11, tap);
      assert!(!patches.take_quiet_ping(11), "the user got there first");
      assert!(!presses(&mut patches, 12, true), "once per reply");
      // A reply to another message reuses the bar, and Discord turns its ping
      // back on.
      patches.reply_starts(2, tap);
      patches.quiet_reply(&[Op::Update {
         id:    11,
         props: vec![(Prop::ACCESSIBILITY_CHECKED, Value::Bool(true))],
      }]);
      assert!(matches!(queued()[..], [Job::QuietReply(11)]));
      assert!(patches.take_quiet_ping(11));
      assert!(!patches.take_quiet_ping(11));
      patches.reply_starts(3, ROW_PRESS_DOWN);
      assert!(presses(&mut patches, 13, true));
      patches.reply_starts(3, ROW_PRESS_DOWN);
      patches.quiet_reply(&[view(4, aids::MESSAGE_ROW), Op::Update {
         id:    13,
         props: vec![(Prop::ACCESSIBILITY_CHECKED, Value::Bool(true))],
      }]);
      assert!(queued().is_empty(), "the bar came back with its channel");
      patches.reply_starts(5, ROW_PRESS_DOWN);
      assert!(!presses(&mut patches, 14, true), "no message was touched");
      patches.reply_starts(2, tap);
      assert!(!presses(&mut patches, 15, false), "a DM's starts off");
      assert!(!presses(&mut patches, 15, true), "the user turned it on");

      assert!(HOLDS.release(held));
      patches.reply_starts(2, tap);
      assert!(!presses(&mut patches, 16, true));
   }
}
