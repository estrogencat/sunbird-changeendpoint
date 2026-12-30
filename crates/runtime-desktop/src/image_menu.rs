//! Offers Copy Image and Save Image on other servers too. Phoenix only does for
//! pictures from Discord and a few GIF sites.

use std::{panic, sync::OnceLock};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::sunbird;

use crate::{
   located::{self, LazyIndex},
   servers::{self, Identity},
};

/// The host, the picture's type and its original one, each a pointer and a
/// length.
type Offers = unsafe extern "C" fn(*const u8, usize, *const u8, usize, *const u8, usize) -> bool;

static ORIGINAL: OnceLock<Offers> = OnceLock::new();

pub fn install(image: &Image<'static>, ix: &LazyIndex<'_>) {
   let check = match located::get("sunbird::picture_host", || sunbird::picture_host(ix)) {
      Ok(check) => check,
      Err(err) => {
         log::warn!("image menu: {err}, pictures of other servers can't be copied or saved from it");
         return;
      },
   };
   // SAFETY: runs from `prepare` before Discord's threads, and `offers` takes
   // the check's arguments and returns a `bool` like it.
   if let Some(original) = unsafe { crate::hook::<Offers>(image, check, offers as *const () as usize, "image menu") } {
      let _ = ORIGINAL.set(original);
      log::info!("image menu: hooked @ {check:#x}");
   }
}

unsafe extern "C" fn offers(
   host: *const u8,
   host_len: usize,
   kind: *const u8,
   kind_len: usize,
   original_kind: *const u8,
   original_kind_len: usize,
) -> bool {
   let elsewhere = panic::catch_unwind(|| matches!(servers::viewing(), Some(Identity::Jwt(_) | Identity::Fluxer(_))));
   elsewhere.unwrap_or(false)
      // SAFETY: as called.
      || unsafe { ORIGINAL.wait()(host, host_len, kind, kind_len, original_kind, original_kind_len) }
}
