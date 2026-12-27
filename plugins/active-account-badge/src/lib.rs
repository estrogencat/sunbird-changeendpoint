use std::cell::RefCell;

use sunbird::plugin::tweaks::{
   Held,
   take,
};
use sunbird_sdk::Tweak;

thread_local! {
   static BADGE: RefCell<Option<Held>> = const { RefCell::new(None) };
}

struct ActiveAccountBadge;

#[sunbird_sdk::plugin(
   platform: "windows-x86_64",
   grants: [],
   description: "Show only the active account on the Windows taskbar badge. Other accounts stay connected and keep their unread messages.",
   version: "0.1.0",
   min_sunbird: "2026.12.26.1755",
   author: "Sunbird",
   enabled: false,
)]
impl Plugin for ActiveAccountBadge {
   async fn init() -> Result<(), String> {
      let held = take(Tweak::ActiveAccountBadge.name()).map_err(|err| err.name())?;
      BADGE.set(Some(held));
      Ok(())
   }
}
