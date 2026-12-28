use phoenix_runtime::Tweak;
use plugin_harness::{
   Host,
   scenario,
};

scenario!(blocks_ads_and_unblocks_embeds, |app| {
   if matches!(app.host(), Host::Android) {
      assert_eq!(app.tweaks(), [Tweak::YoutubeEmbedAds]);
      app.setting("block-ads").switch(false);
      assert!(app.tweaks().is_empty());
      app.setting("block-ads").switch(true);
      assert_eq!(app.tweaks(), [Tweak::YoutubeEmbedAds]);
      return;
   }
   assert_eq!(app.tweaks(), [
      Tweak::YoutubeEmbedAds,
      Tweak::YoutubeEmbedUnblock
   ]);
   app.setting("block-ads").switch(false);
   assert_eq!(app.tweaks(), [Tweak::YoutubeEmbedUnblock]);
   app.setting("fix-blocked").switch(false);
   assert!(app.tweaks().is_empty());
});
