//! Keeps Discord's window out of sight when it starts minimized, on Windows.
//!
//! `--start-minimized` creates the window hidden. Discord then applies its
//! setting "Hide Discord Window from Screen Capture" to it, as `WDA_NONE` while
//! that is off. Windows 11 draws the empty frame of a hidden
//! `WS_EX_NOREDIRECTIONBITMAP` window after that call, until the window was
//! shown once. Skip only redundant resets on our hidden GPUI windows.

use std::{
   ffi::c_void,
   ptr::{
      NonNull,
      null_mut,
   },
   sync::atomic::{
      AtomicPtr,
      Ordering,
   },
};

use phoenix_hook::Inline;

static ORIGINAL: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

type SetWindowDisplayAffinity = unsafe extern "system" fn(window: isize, affinity: u32) -> i32;

#[link(name = "kernel32")]
unsafe extern "system" {
   fn GetModuleHandleA(name: *const u8) -> *mut c_void;
   fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
}

#[link(name = "user32")]
unsafe extern "system" {
   fn GetWindowDisplayAffinity(window: isize, affinity: *mut u32) -> i32;
}

/// Hooks `SetWindowDisplayAffinity` from [`crate::prepare`], before Discord's
/// threads run, when this start is a minimized one.
pub fn install() {
   if !std::env::args_os().any(|arg| arg == "--start-minimized") {
      return;
   }
   // SAFETY: Discord imports user32 and both names are NUL-terminated.
   let target = NonNull::new(unsafe {
      GetProcAddress(
         GetModuleHandleA(c"user32.dll".as_ptr().cast()),
         c"SetWindowDisplayAffinity".as_ptr().cast(),
      )
   });
   let detour = NonNull::new((detour as *const ()).cast_mut().cast());
   let (Some(target), Some(detour)) = (target, detour) else {
      log::warn!("start minimized: no SetWindowDisplayAffinity in user32");
      return;
   };
   // SAFETY: before Discord's threads run; the detour has
   // SetWindowDisplayAffinity's signature and reads the original from the slot
   // sunhook fills first.
   if let Err(err) = unsafe { Inline::attach_into(target, detour, &ORIGINAL) } {
      log::warn!("start minimized: {err}");
   }
}

unsafe extern "system" fn detour(window: isize, affinity: u32) -> i32 {
   const WDA_NONE: u32 = 0;
   let mut current = 0;
   if affinity == WDA_NONE
      && crate::os::Os::hidden_gpui_window(window)
      // SAFETY: Windows checks the handle and writes one DWORD to `current`.
      && unsafe { GetWindowDisplayAffinity(window, &raw mut current) } != 0
      && current == WDA_NONE
   {
      return 1;
   }
   // SAFETY: sunhook stores the original before the jump goes in.
   let original = unsafe {
      std::mem::transmute::<*mut c_void, SetWindowDisplayAffinity>(ORIGINAL.load(Ordering::Acquire))
   };
   // SAFETY: the caller's arguments.
   unsafe { original(window, affinity) }
}
