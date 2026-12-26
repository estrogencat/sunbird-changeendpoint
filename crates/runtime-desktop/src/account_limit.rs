//! Signing in to more than five accounts, for `phoenix.ui.liftAccountLimit`.
//!
//! The Manage Accounts modal and the sign-in window both ask one check before
//! adding an account. Its entry goes through a shim that answers "under the
//! limit" while the limit is lifted, so the check never shows its notice, and
//! otherwise jumps to the check with every register as Discord passed it.
//!
//! Saving the accounts splits off every one past the fifth and deletes their
//! saved sign-ins, so the split hands back nothing to delete. It does so with
//! the limit in place too: Discord saves them each time one connects, which at
//! a start comes before any plugin lifts the limit, and in safe mode none
//! does. Only a lifted limit ever lets more than five in.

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
use phoenix_sigs::locate::accounts;

use crate::located::{self, LazyIndex};

static LIFTED: AtomicBool = AtomicBool::new(false);
static CHECK: AtomicUsize = AtomicUsize::new(0);
static HOLDERS: Mutex<usize> = Mutex::new(0);

/// Hooks the overflow split and the limit check from [`crate::prepare`],
/// before Discord's threads run. The split goes first and is kept without the
/// check, so accounts already signed in stay. The check is left alone without
/// the split, so a lifted limit never adds accounts that saving then drops.
pub fn install(image: &Image<'static>, ix: &LazyIndex<'_>) {
   match overflow(ix) {
      Ok(Some(split)) => {
         // SAFETY: runs before Discord's threads, and the shim keeps the
         // split's ABI.
         let hooked = unsafe {
            crate::hook::<usize>(image, split, split_shim as *const () as usize, "account overflow")
         };
         if hooked.is_none() {
            return;
         }
         log::info!("account limit: accounts past the fifth stay signed in");
      },
      Ok(None) => {},
      Err(err) => {
         log::warn!("account limit: {err}, it stays at five");
         return;
      },
   }
   let check = match located::get("accounts::account_limit", || accounts::account_limit(ix)) {
      Ok(check) => check,
      Err(err) => {
         log::warn!("account limit: {err}, no more accounts can be added past five");
         return;
      },
   };
   // SAFETY: runs before Discord's threads, and the shim keeps the check's ABI.
   if let Some(trampoline) =
      unsafe { crate::hook::<usize>(image, check, shim as *const () as usize, "account limit") }
   {
      CHECK.store(trampoline, Ordering::Release);
      log::info!("account limit: hooked @ {check:#x}");
   }
}

#[cfg(target_arch = "x86_64")]
fn overflow(ix: &LazyIndex<'_>) -> Result<Option<usize>, String> {
   located::get("accounts::account_overflow", || accounts::account_overflow(ix)).map(Some)
}

#[cfg(not(target_arch = "x86_64"))]
fn overflow(_: &LazyIndex<'_>) -> Result<Option<usize>, String> {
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

/// Hands back an empty `Vec` in `out`, as the split does with five or fewer
/// accounts.
#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
unsafe extern "C" fn split_shim(out: *mut [usize; 3], saved: *mut [usize; 3]) -> *mut [usize; 3] {
   core::arch::naked_asm!(
      // the output pointer arrives in rdi on System V.
      ".if {sysv}",
      "mov rcx, rdi",
      ".endif",
      "mov qword ptr [rcx], 0",
      "mov qword ptr [rcx + 8], 8",
      "mov qword ptr [rcx + 16], 0",
      "mov rax, rcx",
      "ret",
      sysv = const cfg!(not(target_os = "windows")) as u8,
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
   fn the_split_drops_no_account_with_the_limit_in_place() {
      let mut saved = [6, 8, 6];
      let mut out = [usize::MAX; 3];
      assert!(!LIFTED.load(Ordering::Acquire));
      // SAFETY: both headers are writable and the shim never reads account data.
      let result = unsafe { split_shim(&raw mut out, &raw mut saved) };
      assert_eq!(result, &raw mut out);
      assert_eq!(out, [0, 8, 0]);
      assert_eq!(saved, [6, 8, 6]);
   }
}
