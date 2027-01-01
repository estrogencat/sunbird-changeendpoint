//! Has Phoenix get the videos of other servers through the relay, which sends
//! the parts it asks for. See [`crate::relay::film`].

use std::{panic, slice, str, sync::OnceLock};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::sunbird;

use crate::located::{self, LazyIndex};

/// Phoenix's opener takes the address and returns the loader's two ends in two
/// registers, which only Rust's own calls do on Windows. Linux builds from
/// 101989 take two more words, which the others never look at.
type Open = unsafe fn(*const u8, usize, usize, usize) -> (usize, usize);

/// Longer addresses are left alone.
const LONGEST: usize = 8192;

static ORIGINAL: OnceLock<Open> = OnceLock::new();

pub fn install(image: &Image<'static>, ix: &LazyIndex<'_>) {
   let open = match located::get("sunbird::video_open", || sunbird::video_open(ix)) {
      Ok(open) => open,
      Err(err) => {
         log::warn!("videos: {err}, the ones of other servers can stop partway");
         return;
      },
   };
   // SAFETY: runs from `prepare` before Discord's threads, and `detour` takes
   // the opener's arguments and returns what it returns.
   match unsafe { image.hook_entry(open, detour as *const () as usize) } {
      Ok(trampoline) => {
         // SAFETY: the trampoline replays the entry and jumps back.
         let _ = ORIGINAL.set(unsafe { std::mem::transmute::<usize, Open>(trampoline) });
         log::info!("videos: hooked the opener @ {open:#x}");
      },
      Err(err) => log::warn!("videos: hook failed: {err}"),
   }
}

unsafe fn detour(url: *const u8, len: usize, asks: usize, how: usize) -> (usize, usize) {
   let moved = panic::catch_unwind(|| {
      if url.is_null() || len > LONGEST {
         return None;
      }
      // SAFETY: Phoenix's own `&str`.
      let url = str::from_utf8(unsafe { slice::from_raw_parts(url, len) }).ok()?;
      crate::relay::video(url)
   });
   let original = ORIGINAL.wait();
   match moved {
      // SAFETY: the opener copies the address, which lives until it returns.
      Ok(Some(moved)) => unsafe { original(moved.as_ptr(), moved.len(), asks, how) },
      // SAFETY: as called.
      _ => unsafe { original(url, len, asks, how) },
   }
}
