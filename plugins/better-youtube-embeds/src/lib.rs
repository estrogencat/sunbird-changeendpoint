//! Blocks ads in YouTube embeds and plays embeds YouTube keeps off other
//! sites on supported desktops.

use sunbird::plugin::{
   host::running_on,
   settings,
   types::Platform,
};

#[derive(sunbird_sdk::Settings)]
#[expect(dead_code, reason = "the host reads these switches itself")]
struct Options {
   #[setting(
      key = "block-ads",
      title = "Block ads",
      description = "Plays YouTube embeds without their ads. Reopen the player after changing this. \
                     A video may take a few seconds to start",
      default = true,
      tweak = YoutubeEmbedAds
   )]
   block_ads:   bool,
   #[setting(
      key = "fix-blocked",
      title = "Play blocked videos",
      description = "Reopens a video YouTube won't play outside its site, like many music videos, \
                     from youtube-nocookie.com",
      default = true,
      tweak = YoutubeEmbedUnblock
   )]
   fix_blocked: bool,
}

struct BetterYoutubeEmbeds;

#[sunbird_sdk::plugin(
   platform: ["android", "windows-x86_64", "linux-x86_64"],
   grants: [],
   description: "Blocks ads in YouTube embeds. Also retries blocked videos on desktop",
   version: "1.1.0",
   min_sunbird: "2026.12.27.1758",
   author: "Lumince, Velq-crow",
   enabled: false,
)]
impl Plugin for BetterYoutubeEmbeds {
   async fn init() -> Result<(), String> {
      let [ads, unblock] = Options::specs();
      if matches!(running_on(), Platform::Android) {
         settings::define(&[ads]);
      } else {
         settings::define(&[ads, unblock]);
      }
      Ok(())
   }
}
