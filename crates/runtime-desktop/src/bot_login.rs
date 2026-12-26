//! Lets the login form go without a password while it takes a bot's token, and
//! without anything while logins go to Fluxer, which has its own page.

use std::{panic, sync::OnceLock};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::sunbird;
pub use phoenix_spacebar::bots::{offered, on, set};

/// `fn(login: &str, password: &str) -> u8`, a Rust ABI function whose pointer
/// pairs sit in registers on Win64 and System V alike.
type FilledFn = unsafe extern "C" fn(*const u8, usize, *const u8, usize) -> u8;

const LOGIN_EMPTY: u8 = 0;
const FILLED: u8 = 2;

static ORIGINAL: OnceLock<FilledFn> = OnceLock::new();

pub fn install(image: &Image<'static>) {
   let func = match crate::located::get("sunbird::login_filled", || sunbird::login_filled(image)) {
      Ok(func) => func,
      Err(err) => {
         log::warn!("bot login: {err}, the password can't stay empty");
         return;
      },
   };
   // SAFETY: runs from `prepare` before Discord's threads, and `detour` has the
   // check's four-argument ABI.
   match unsafe { image.hook_entry(func, detour as *const () as usize) } {
      Ok(trampoline) => {
         // SAFETY: the trampoline replays the entry and jumps back into `func`.
         let _ = ORIGINAL.set(unsafe { std::mem::transmute::<usize, FilledFn>(trampoline) });
         log::info!("bot login: hooked the empty field check @ {func:#x}");
      },
      Err(err) => log::warn!("bot login: hook failed: {err}, the password can't stay empty"),
   }
}

unsafe extern "C" fn detour(
   login: *const u8,
   login_len: usize,
   password: *const u8,
   password_len: usize,
) -> u8 {
   if panic::catch_unwind(phoenix_spacebar::fluxer::chosen).unwrap_or(false) {
      return FILLED;
   }
   if panic::catch_unwind(on).unwrap_or(false) {
      return if login_len == 0 { LOGIN_EMPTY } else { FILLED };
   }
   // SAFETY: forwards every argument to the original check.
   unsafe { ORIGINAL.wait()(login, login_len, password, password_len) }
}

/// Whether the password can stay empty.
pub fn skips_password() -> bool {
   ORIGINAL.get().is_some()
}
