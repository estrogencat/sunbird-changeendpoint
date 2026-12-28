//! Signing in to more than five accounts. On iOS the patcher writes the same
//! patches into the IPA.

use phoenix_sigs::locate::{
   apply_all,
   mobile,
};

/// Lifts the limit before Phoenix reads its accounts.
pub fn lift() {
   let Some(state) = phoenix_runtime::state() else {
      return;
   };
   let patches = match crate::located::get("account_limit", &state.image, true, mobile::account_limit) {
      Ok(patches) => patches,
      Err(err) => {
         log::warn!("account limit: {err}, it stays at five");
         return;
      },
   };
   // SAFETY: this runs in the loader's constructor, before Phoenix's threads.
   match unsafe { apply_all(&state.image, &patches, true) } {
      Ok(()) => log::info!("account limit: lifted"),
      Err(err) => log::error!("account limit: {err}"),
   }
}
