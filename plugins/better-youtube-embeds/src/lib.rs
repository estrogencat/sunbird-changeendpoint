//! Blocks ads in YouTube embeds and plays embeds YouTube keeps off other
//! sites, like Vencord's BetterYouTubeEmbeds.

#[derive(sunbird_sdk::Settings)]
#[expect(dead_code, reason = "the host reads these switches itself")]
struct Options {
   #[setting(
      key = "block-ads",
      title = "Block ads",
      description = "Plays YouTube embeds without their ads. A video may take a few seconds to \
                     start",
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
   platform: ["windows-x86_64", "linux-x86_64"],
   settings: Options,
   grants: [],
   description: "Blocks ads in YouTube embeds and plays videos YouTube keeps off other sites",
   version: "1.0.0",
   min_sunbird: "2026.12.27.0248",
   author: "Lumince",
   enabled: false,
)]
impl Plugin for BetterYoutubeEmbeds {}
