//! Keeping a Phoenix test build from expiring, for
//! `phoenix.ui.ignoreBuildExpiry`.
//!
//! The banner counting down a build's last week and the screen shown once it
//! expired both read one state. Its entry goes through a shim that answers
//! "fine" while expiry is ignored, and otherwise jumps to it with every
//! register as Discord passed it.

use std::sync::{
   Mutex,
   PoisonError,
   atomic::{
      AtomicBool,
      AtomicUsize,
      Ordering,
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::index::Index;

static IGNORED: AtomicBool = AtomicBool::new(false);
static STATE: AtomicUsize = AtomicUsize::new(0);
static HOLDERS: Mutex<usize> = Mutex::new(0);

/// Hooks the expiry state from [`crate::prepare`], before Discord's threads
/// run.
#[cfg(target_arch = "x86_64")]
pub fn install(image: &Image<'static>, ix: &Index<'_>) {
   let state = match phoenix_sigs::locate::build_expiry::build_expiry(ix) {
      Ok(state) => state,
      Err(err) => {
         log::warn!("build expiry: {err}, it stays on");
         return;
      },
   };
   // SAFETY: runs before Discord's threads, and the shim keeps the state's ABI.
   if let Some(trampoline) =
      unsafe { crate::hook::<usize>(image, state, shim as *const () as usize, "build expiry") }
   {
      STATE.store(trampoline, Ordering::Release);
      log::info!("build expiry: hooked @ {state:#x}");
   }
}

#[cfg(not(target_arch = "x86_64"))]
pub fn install(_: &Image<'static>, _: &Index<'_>) {}

pub fn ready() -> bool {
   STATE.load(Ordering::Acquire) != 0
}

/// Ignores expiry until the matching `ignore(false)`. False when this build's
/// expiry was not found.
pub fn ignore(hold: bool) -> bool {
   if !ready() {
      return false;
   }
   let mut holders = HOLDERS.lock().unwrap_or_else(PoisonError::into_inner);
   *holders = if hold {
      *holders + 1
   } else {
      holders.saturating_sub(1)
   };
   IGNORED.store(*holders > 0, Ordering::Release);
   true
}

/// Writes the "fine" tag into the returned state while expiry is ignored.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
extern "C" fn shim() {
   core::arch::naked_asm!(
      "cmp byte ptr [rip + {ignored}], 0",
      "je 2f",
      "mov dword ptr [rcx], 0",
      "mov rax, rcx",
      "ret",
      "2:",
      "jmp qword ptr [rip + {state}]",
      ignored = sym IGNORED,
      state = sym STATE,
   );
}
