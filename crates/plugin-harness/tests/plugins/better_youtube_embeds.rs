use phoenix_runtime::Tweak;
use plugin_harness::scenario;

scenario!(blocks_ads_and_unblocks_embeds, |app| {
   assert_eq!(app.tweaks(), [
      Tweak::YoutubeEmbedAds,
      Tweak::YoutubeEmbedUnblock
   ]);
   app.setting("block-ads").switch(false);
   assert_eq!(app.tweaks(), [Tweak::YoutubeEmbedUnblock]);
   app.setting("fix-blocked").switch(false);
   assert!(app.tweaks().is_empty());
});
