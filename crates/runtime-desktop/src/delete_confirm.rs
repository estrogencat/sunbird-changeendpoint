//! Discord passes Shift to its message commands to skip the delete
//! confirmation or turn off a reply's mention.

use std::{
   cell::Cell,
   sync::{
      OnceLock,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
};

use phoenix_hook::image::Image;

/// `run(pane, command, message id, skip, window, app)`.
type RunFn = unsafe extern "C" fn(usize, u8, u64, bool, usize, usize);
/// `run(&mut (pane, window, app), command, message id, skip)`.
type GroupedFn = unsafe extern "C" fn(usize, u8, u64, bool);

/// Discord's command runner.
struct Runner<F> {
   run:    F,
   /// The number Delete has there.
   delete: u8,
}

static RUNNER: OnceLock<Runner<RunFn>> = OnceLock::new();
static GROUPED: OnceLock<Runner<GroupedFn>> = OnceLock::new();
static SKIP: AtomicBool = AtomicBool::new(false);
static QUIET_REPLIES: AtomicBool = AtomicBool::new(false);
thread_local! {
   static SHIFT_REPLY: Cell<Option<u64>> = const { Cell::new(None) };
}

/// A tap that requires Shift has already used it. Scope that decision to the
/// synchronous command so the next click on Discord's Reply still sees Shift.
pub fn with_reply<T>(message: Option<u64>, run: impl FnOnce() -> T) -> T {
   struct Guard(Option<u64>);
   impl Drop for Guard {
      fn drop(&mut self) {
         SHIFT_REPLY.set(self.0);
      }
   }
   let _guard = Guard(SHIFT_REPLY.replace(message));
   run()
}

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   const LABEL: &str = "message commands: hook failed";
   let found = match crate::located::DELETE_COMMAND.get(ix) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("message commands: {err}, using Discord's Shift behavior");
         return;
      },
   };
   let delete = found.command;
   // SAFETY: before Discord's threads. The locator checks whether the
   // context is grouped, and each detour forwards its exact arguments.
   unsafe {
      if found.grouped {
         if let Some(run) =
            crate::hook::<GroupedFn>(image, found.run, grouped as *const () as usize, LABEL)
         {
            let _ = GROUPED.set(Runner { run, delete });
         }
      } else if let Some(run) =
         crate::hook::<RunFn>(image, found.run, run_detour as *const () as usize, LABEL)
      {
         let _ = RUNNER.set(Runner { run, delete });
      }
   }
}

pub fn ready() -> bool {
   RUNNER.get().is_some() || GROUPED.get().is_some()
}

pub fn skip(on: bool) {
   SKIP.store(on, Ordering::Relaxed);
}

/// Has replies start with their ping off.
pub fn quiet_replies(on: bool) {
   QUIET_REPLIES.store(on, Ordering::Relaxed);
}

pub fn replies_are_quiet() -> bool {
   QUIET_REPLIES.load(Ordering::Relaxed)
}

impl<F> Runner<F> {
   fn modifier(&self, command: u8, message: u64, held: bool) -> bool {
      if command == phoenix_sigs::locate::chat::REPLY {
         // Shift still asks for the other way than replies start.
         let shift = held && SHIFT_REPLY.get() != Some(message);
         return shift != replies_are_quiet();
      }
      held || command == self.delete && SKIP.load(Ordering::Relaxed)
   }
}

unsafe extern "C" fn grouped(context: usize, command: u8, message: u64, skip: bool) {
   let runner = GROUPED.wait();
   let skip = runner.modifier(command, message, skip);
   // SAFETY: forwards the borrowed context unchanged, on the same stack.
   unsafe { (runner.run)(context, command, message, skip) };
}

unsafe extern "C" fn run_detour(
   pane: usize,
   command: u8,
   message: u64,
   skip: bool,
   window: usize,
   app: usize,
) {
   let runner = RUNNER.wait();
   let skip = runner.modifier(command, message, skip);
   // SAFETY: forwards the runner's own arguments, `skip` as Shift sets it.
   unsafe { (runner.run)(pane, command, message, skip, window, app) };
}

#[cfg(test)]
mod tests {
   #[test]
   fn only_the_shift_bound_reply_ignores_shift() {
      let runner = super::Runner {
         run:    (),
         delete: 12,
      };
      for command in [0, 1, runner.delete] {
         assert!(!runner.modifier(command, 42, false));
         assert!(runner.modifier(command, 42, true));
      }
      super::with_reply(Some(42), || {
         assert!(!runner.modifier(0, 42, true));
         assert!(runner.modifier(0, 43, true));
         assert!(runner.modifier(1, 42, true));
         assert!(runner.modifier(runner.delete, 42, true));
         super::with_reply(None, || assert!(runner.modifier(0, 42, true)));
         assert!(!runner.modifier(0, 42, true));
      });
      assert!(runner.modifier(0, 42, true));

      super::quiet_replies(true);
      assert!(runner.modifier(0, 42, false));
      assert!(!runner.modifier(0, 42, true));
      super::with_reply(Some(42), || assert!(runner.modifier(0, 42, true)));
      assert!(!runner.modifier(1, 42, false));
      assert!(!runner.modifier(runner.delete, 42, false));
      super::quiet_replies(false);
   }
}
