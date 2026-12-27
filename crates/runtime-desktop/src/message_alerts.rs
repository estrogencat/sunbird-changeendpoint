//! Messages that arrive without a sound, a desktop notification or a taskbar
//! flash, for the `silence-alert-<message>` tweak
//! ([`phoenix_sigs::locate::message_alert`]).
//!
//! The detour answers for a held message what Discord writes for one that
//! doesn't alert, so everything after it, like the unread badge, stays as it
//! is.

use std::{
   ffi::c_void,
   sync::OnceLock,
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::message_alert::{
   self,
   FLAGS,
};

/// `message_alert(out, client, channel, message, settings, away) -> out`.
type AlertFn = unsafe extern "C" fn(*mut u8, *const c_void, u64, u64, *const c_void, u8) -> *mut u8;

static ALERT: OnceLock<AlertFn> = OnceLock::new();

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let func = match crate::located::get("message_alert::message_alert", || {
      message_alert::message_alert(ix)
   }) {
      Ok(func) => func,
      Err(err) => {
         log::warn!("message alerts: {err}");
         return;
      },
   };
   // SAFETY: runs before Discord's threads, and the detour has the function's
   // ABI.
   let Some(orig) = (unsafe {
      crate::hook_sret::<AlertFn>(
         image,
         func,
         alert_detour as *const () as usize,
         "message alerts",
      )
   }) else {
      return;
   };
   let _ = ALERT.set(orig);
   log::info!("message alerts: hooked @ {func:#x}");
}

pub fn ready() -> bool {
   ALERT.get().is_some()
}

unsafe extern "C" fn alert_detour(
   out: *mut u8,
   client: *const c_void,
   channel: u64,
   message: u64,
   settings: *const c_void,
   away: u8,
) -> *mut u8 {
   // Either id, since a private channel's is never a message's.
   if !out.is_null() && crate::holds::silent_alert([channel, message]) {
      // SAFETY: the caller's return slot, written as Discord does for a
      // message that doesn't alert.
      unsafe {
         out.cast::<u64>().write_unaligned(0);
         out.add(FLAGS).cast::<u32>().write_unaligned(0);
      }
      return out;
   }
   // SAFETY: forwards Discord's own arguments.
   unsafe { ALERT.wait()(out, client, channel, message, settings, away) }
}
