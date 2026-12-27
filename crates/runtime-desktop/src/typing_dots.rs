//! Mana consumes the element ID and updates window state even when the dots
//! are still. Let it run, then return the absence of a pulse for that pose.

use std::sync::{
   OnceLock,
   atomic::{
      AtomicBool,
      Ordering,
   },
};

use phoenix_hook::image::Image;

// Rust ABI on Win64 returns the discriminant in EAX and phase in XMM0.
type Pulse = unsafe fn(*mut u8, *mut u8, *mut u8, *mut u8) -> Option<f32>;

static ORIGINAL: OnceLock<Pulse> = OnceLock::new();
static STILL: AtomicBool = AtomicBool::new(false);

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let site = match crate::located::get("typing_dots::pulse", || {
      phoenix_sigs::locate::typing_dots::pulse(ix)
   }) {
      Ok(site) => site,
      Err(err) => {
         log::warn!("typing dots: {err}");
         return;
      },
   };
   // SAFETY: installed at startup on the verified Win64 pulse call.
   if let Some(original) =
      unsafe { crate::hook_call::<Pulse>(image, site, pulse as *const () as usize, "typing dots") }
   {
      let _ = ORIGINAL.set(original);
   }
}

pub fn ready() -> bool {
   ORIGINAL.get().is_some()
}

pub fn enable(still: bool) {
   STILL.store(still, Ordering::Relaxed);
}

fn pulse(id: *mut u8, motion: *mut u8, window: *mut u8, app: *mut u8) -> Option<f32> {
   // SAFETY: these are the original call's four arguments.
   let phase = unsafe { ORIGINAL.wait()(id, motion, window, app) };
   if STILL.load(Ordering::Relaxed) {
      None
   } else {
      phase
   }
}

#[cfg(test)]
mod tests {
   use std::{
      ptr::null_mut,
      sync::atomic::AtomicUsize,
   };

   use super::*;

   #[test]
   fn still_dots_advance_motion_and_resume_on_release() {
      static CALLS: AtomicUsize = AtomicUsize::new(0);
      fn original(_: *mut u8, _: *mut u8, _: *mut u8, _: *mut u8) -> Option<f32> {
         (CALLS.fetch_add(1, Ordering::Relaxed) < 3).then_some(0.25)
      }
      assert!(ORIGINAL.set(original).is_ok());
      let draw = || pulse(null_mut(), null_mut(), null_mut(), null_mut());
      assert_eq!(draw(), Some(0.25));
      enable(true);
      assert_eq!(draw(), None);
      enable(false);
      assert_eq!(draw(), Some(0.25));
      assert_eq!(draw(), None);
   }
}
