//! Unlocks color themes for Fluxer accounts, see
//! [`phoenix_spacebar::theme_perk`]. Only what builds an account's perks is
//! hooked, once there is such an account. On iOS the patcher prepares that, see
//! [`detour`](phoenix_sigs::ios::detour).

use std::{
   sync::OnceLock,
   thread,
};
#[cfg(target_os = "android")]
use std::{
   ffi::c_void,
   ptr::NonNull,
};
#[cfg(target_os = "ios")]
use std::{
   slice,
   sync::atomic::{
      AtomicUsize,
      Ordering,
   },
};

#[cfg(target_os = "android")]
use phoenix_hook::{
   Hook as _,
   Inline,
};
#[cfg(target_os = "ios")]
use phoenix_sigs::ios::detour::{
   LEN,
   Room,
   THEME_PERK,
   Written,
   header_len,
};
#[cfg(target_os = "android")]
use phoenix_sigs::locate::stream;
use phoenix_spacebar::{
   servers,
   theme_perk,
};

#[cfg(target_os = "android")]
type Hook = Inline;
/// The address of the original.
#[cfg(target_os = "ios")]
type Hook = usize;

static HOOK: OnceLock<Option<Hook>> = OnceLock::new();

/// Hooks it before Phoenix builds the first perks. Without them it takes a
/// picked theme for one whose Nitro ran out.
pub fn start() {
   if wanted() {
      HOOK.get_or_init(hook);
   }
}

/// Hooks it for the first account on Fluxer, off the caller's thread since
/// finding it takes a moment.
pub fn changed() {
   if wanted() && HOOK.get().is_none() {
      thread::spawn(|| HOOK.get_or_init(hook));
   }
}

fn wanted() -> bool {
   !servers::routes().on_fluxer().is_empty()
}

#[cfg(target_os = "android")]
fn hook() -> Option<Hook> {
   let image = &phoenix_runtime::state()?.image;
   let found = crate::located::get("theme_perk", image, false, stream::theme_perk)
      .inspect_err(|err| log::warn!("color themes: {err}, they need Nitro on Fluxer too"))
      .ok()?;
   theme_perk::start(found.field.into(), found.user);
   let target = NonNull::new(found.perks as *mut c_void)?;
   let detour = NonNull::new(entry as *mut c_void)?;
   // SAFETY: the index found the start of the function, and `entry` has its ABI.
   unsafe { Inline::attach(target, detour) }
      .inspect_err(|err| log::warn!("color themes: {err}"))
      .ok()
}

#[cfg(target_os = "ios")]
fn hook() -> Option<Hook> {
   let hooked = attach();
   if hooked.is_none() {
      log::warn!("color themes: this IPA was patched without them, they need Nitro on Fluxer too");
   }
   hooked
}

/// Sends the detour that the patcher wrote to [`entry`].
#[cfg(target_os = "ios")]
fn attach() -> Option<Hook> {
   let (header, slide) = crate::bridge::ios::loaded()?;
   // SAFETY: `header` is the Mach-O header of the loaded framework, which its
   // load commands follow and which stays for good.
   let commands = unsafe { slice::from_raw_parts(header as *const u8, header_len(&*(header as *const _))?) };
   let room = Room::of(commands)?;
   let code = room.code.checked_add_signed(slide)?;
   // SAFETY: `Room` only gives bytes inside the mapped `__TEXT`.
   let written = Written::read(unsafe { &*(code as *const [u8; LEN]) }, &THEME_PERK)?;
   let [field, from, to, _] = written.facts;
   theme_perk::start(field as usize, (from as usize, to as usize));
   // SAFETY: an aligned word at the end of the mapped `__DATA`, which only the
   // detour reads. Its mark says that it is there.
   let word = unsafe { AtomicUsize::from_ptr(room.word.checked_add_signed(slide)? as *mut usize) };
   word.store(entry as *const () as usize, Ordering::Release);
   Some(code + written.original)
}

/// `perks(store)`, which writes its answer to where `x8` points.
#[unsafe(naked)]
extern "C" fn entry(store: *const u8) {
   core::arch::naked_asm!(
      "mov x1, x0",
      "mov x0, x8",
      "b {built}",
      built = sym built,
   )
}

extern "C" fn built(out: *mut u8, store: *const u8) {
   let Some(hook) = HOOK.wait() else {
      return;
   };
   #[cfg(target_os = "android")]
   let original = hook.original().as_ptr() as usize;
   #[cfg(target_os = "ios")]
   let original = *hook;
   // SAFETY: this runs the original with what it was called with. It keeps
   // what any function does.
   unsafe {
      core::arch::asm!(
         "blr {original}",
         original = in(reg) original,
         in("x0") store,
         in("x8") out,
         clobber_abi("C"),
      );
   }
   // SAFETY: `out` is what the original just filled from `store`.
   unsafe { theme_perk::mark(out, store) };
}
