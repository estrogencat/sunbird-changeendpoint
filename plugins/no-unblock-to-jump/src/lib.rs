use std::cell::RefCell;

use sunbird::plugin::tweaks::{
   Held,
   take,
};
use sunbird_sdk::Tweak;

thread_local! {
   static HELD: RefCell<Option<Held>> = const { RefCell::new(None) };
}

struct NoUnblockToJump;

#[sunbird_sdk::plugin(
   platform: "windows-x86_64",
   grants: [],
   description: "Jumps to a blocked or ignored person's message without asking you to unblock them first",
   version: "1.0.0",
   author: "Lumince",
   enabled: false,
   min_sunbird: "2026.12.27.0307",
)]
impl Plugin for NoUnblockToJump {
   async fn init() -> Result<(), String> {
      let held = take(Tweak::NoUnblockToJump.name()).map_err(|err| err.name())?;
      HELD.set(Some(held));
      Ok(())
   }
}
