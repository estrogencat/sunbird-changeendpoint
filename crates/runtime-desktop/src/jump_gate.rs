//! Skip only the blocked and ignored prompts when jumping to a message.

use std::{
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
   },
   thread,
   time::Duration,
};

use phoenix_sigs::locate::{
   CodePatch,
   apply_all,
   jump_gate,
};

static PATCHES: OnceLock<Vec<CodePatch>> = OnceLock::new();
static HOLDERS: Mutex<usize> = Mutex::new(0);

pub fn install(ix: &crate::located::LazyIndex<'_>) {
   match crate::located::get("jump_gate::prompts", || jump_gate::prompts(ix)) {
      Ok(patches) => {
         let _ = PATCHES.set(patches);
      },
      Err(err) => log::warn!("jump gate: {err}, blocked and ignored people keep the prompt"),
   }
}

pub fn acquire() -> bool {
   let mut count = HOLDERS.lock().unwrap_or_else(PoisonError::into_inner);
   if *count == 0 {
      let Some(patches) = PATCHES.get() else { return false };
      for (index, patch) in patches.iter().enumerate() {
         if !write(patch, true) {
            restore(&patches[..index]);
            return false;
         }
      }
   }
   *count += 1;
   true
}

pub fn release() {
   let mut count = HOLDERS.lock().unwrap_or_else(PoisonError::into_inner);
   *count = count.saturating_sub(1);
   if *count == 0 && let Some(patches) = PATCHES.get() {
      restore(patches);
   }
   drop(count);
}

fn write(patch: &CodePatch, on: bool) -> bool {
   let Some(state) = phoenix_runtime::state() else { return false };
   // SAFETY: each independent branch fits in one aligned word.
   unsafe { apply_all(&state.image, std::slice::from_ref(patch), on) }
      .inspect_err(|err| log::error!("jump prompt: {err}"))
      .is_ok()
}

fn restore(patches: &[CodePatch]) {
   let mut pending: Vec<_> = patches.iter().copied().filter(|p| !write(p, false)).collect();
   if pending.is_empty() {
      return;
   }
   // The last hold is gone. Retry only failed writes, unless re-enabled.
   let retry = thread::Builder::new().spawn(move || {
      for delay in [10, 100, 1000] {
         thread::sleep(Duration::from_millis(delay));
         let count = HOLDERS.lock().unwrap_or_else(PoisonError::into_inner);
         if *count != 0 {
            return;
         }
         pending.retain(|p| !write(p, false));
         drop(count);
         if pending.is_empty() {
            return;
         }
      }
      log::error!("jump prompt: restart required to restore the prompt");
   });
   if let Err(err) = retry {
      log::error!("jump prompt: cannot retry restoring the prompt: {err}");
   }
}
