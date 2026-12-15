//! Signing in to more than five accounts, for `phoenix.ui.liftAccountLimit`.
//!
//! The Manage Accounts modal and the sign-in window both ask one check before
//! adding an account. Its entry goes through a shim that answers "under the
//! limit" while the limit is lifted, so the check never shows its notice, and
//! otherwise jumps to the check with every register as Discord passed it.
//!
//! Saving the accounts then splits off every one past the fifth and deletes
//! their saved sign-ins, so the split goes through a shim too, which hands back
//! nothing to delete while the limit is lifted.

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
use phoenix_sigs::{
   index::Index,
   locate::accounts,
};

static LIFTED: AtomicBool = AtomicBool::new(false);
static CHECK: AtomicUsize = AtomicUsize::new(0);
static SPLIT: AtomicUsize = AtomicUsize::new(0);
static HOLDERS: Mutex<usize> = Mutex::new(0);

/// Hooks the limit check and the overflow split from [`crate::prepare`],
/// before Discord's threads run. Neither is hooked unless both are found, so
/// a lifted limit never adds accounts that saving then drops.
pub fn install(image: &Image<'static>, ix: &Index<'_>) {
   let found = accounts::account_limit(ix).and_then(|check| Ok((check, overflow(ix)?)));
   let (check, split) = match found {
      Ok(found) => found,
      Err(err) => {
         log::warn!("account limit: {err}, it stays at five");
         return;
      },
   };
   if let Some(split) = split {
      // SAFETY: runs before Discord's threads, and the shim keeps the split's
      // ABI.
      let Some(trampoline) =
         (unsafe { crate::hook::<usize>(image, split, split_shim as *const () as usize, "account overflow") })
      else {
         return;
      };
      SPLIT.store(trampoline, Ordering::Release);
   }
   // SAFETY: runs before Discord's threads, and the shim keeps the check's ABI.
   if let Some(trampoline) =
      unsafe { crate::hook::<usize>(image, check, shim as *const () as usize, "account limit") }
   {
      CHECK.store(trampoline, Ordering::Release);
      log::info!("account limit: hooked @ {check:#x}");
   }
}

#[cfg(target_arch = "x86_64")]
fn overflow(ix: &Index<'_>) -> Result<Option<usize>, String> {
   accounts::account_overflow(ix).map(Some)
}

#[cfg(not(target_arch = "x86_64"))]
fn overflow(_: &Index<'_>) -> Result<Option<usize>, String> {
   Ok(None)
}

pub fn ready() -> bool {
   CHECK.load(Ordering::Acquire) != 0
}

/// Lifts the limit until the matching `lift(false)`. False when this build's
/// check was not found.
pub fn lift(hold: bool) -> bool {
   if !ready() {
      return false;
   }
   let mut holders = HOLDERS.lock().unwrap_or_else(PoisonError::into_inner);
   *holders = if hold {
      *holders + 1
   } else {
      holders.saturating_sub(1)
   };
   LIFTED.store(*holders > 0, Ordering::Release);
   true
}

#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
extern "C" fn shim() {
   core::arch::naked_asm!(
      "cmp byte ptr [rip + {lifted}], 0",
      "je 2f",
      "mov eax, 1",
      "ret",
      "2:",
      "jmp qword ptr [rip + {check}]",
      lifted = sym LIFTED,
      check = sym CHECK,
   );
}

/// Hands back an empty `Vec` in `out` while the limit is lifted, as the
/// split does with five or fewer accounts.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
unsafe extern "C" fn split_shim(out: *mut [usize; 3], saved: *mut [usize; 3]) -> *mut [usize; 3] {
   core::arch::naked_asm!(
      "cmp byte ptr [rip + {lifted}], 0",
      "je 2f",
      // the output pointer arrives in rdi on System V. leave the fallback untouched.
      ".if {sysv}",
      "mov rcx, rdi",
      ".endif",
      "mov qword ptr [rcx], 0",
      "mov qword ptr [rcx + 8], 8",
      "mov qword ptr [rcx + 16], 0",
      "mov rax, rcx",
      "ret",
      "2:",
      "jmp qword ptr [rip + {split}]",
      lifted = sym LIFTED,
      sysv = const cfg!(not(target_os = "windows")) as u8,
      split = sym SPLIT,
   );
}

#[cfg(not(target_arch = "x86_64"))]
extern "C" fn split_shim() {}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[unsafe(naked)]
extern "C" fn shim() {
   core::arch::naked_asm!(
      "adrp x16, {lifted}@PAGE",
      "ldrb w16, [x16, {lifted}@PAGEOFF]",
      "cbz w16, 2f",
      "mov w0, #1",
      "ret",
      "2:",
      "adrp x16, {check}@PAGE",
      "ldr x16, [x16, {check}@PAGEOFF]",
      "br x16",
      lifted = sym LIFTED,
      check = sym CHECK,
   );
}

#[cfg(all(test, target_arch = "x86_64"))]
mod tests {
   use super::*;

   #[test]
   fn lifted_split_returns_empty_without_changing_saved_accounts() {
      let mut saved = [6, 8, 6];
      let mut out = [usize::MAX; 3];
      LIFTED.store(true, Ordering::Release);
      // SAFETY: both headers are writable and the lifted path never reads account data.
      let result = unsafe { split_shim(&raw mut out, &raw mut saved) };
      LIFTED.store(false, Ordering::Release);
      assert_eq!(result, &raw mut out);
      assert_eq!(out, [0, 8, 0]);
      assert_eq!(saved, [6, 8, 6]);
   }
}
