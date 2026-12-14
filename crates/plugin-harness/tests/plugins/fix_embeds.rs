use plugin_harness::scenario;

scenario!(sends_links_through_the_default_mirrors, |app| {
   assert_eq!(
      app.send("https://x.com/sunbird/status/1").as_deref(),
      Some("https://fixupx.com/sunbird/status/1")
   );
   assert_eq!(
      app.send("https://www.instagram.com/reel/abc/").as_deref(),
      Some("https://kkinstagram.com/reel/abc/")
   );
});

scenario!(leaves_a_site_that_is_switched_off, |app| {
   app.setting("twitter").switch(false);

   assert_eq!(
      app.send("https://x.com/sunbird/status/1").as_deref(),
      Some("https://x.com/sunbird/status/1")
   );
});

scenario!(prefers_a_custom_mirror, |app| {
   app.setting("customTwitterDomain").text("example.org");

   assert_eq!(
      app.send("https://twitter.com/sunbird/status/1").as_deref(),
      Some("https://example.org/sunbird/status/1")
   );
});

scenario!(rewrites_tiktok_and_keeps_its_short_link_prefix, |app| {
   assert_eq!(
      app.send("https://vm.tiktok.com/ZM123/").as_deref(),
      Some("https://vm.tnktok.com/ZM123/")
   );
   assert_eq!(
      app.send("https://www.tiktok.com/@sunbird/video/1")
         .as_deref(),
      Some("https://www.tnktok.com/@sunbird/video/1")
   );
});

scenario!(sends_through_the_mirror_picked_from_the_list, |app| {
   app.setting("twitterDomain").pick("vxtwitter.com");

   assert_eq!(
      app.send("https://x.com/sunbird/status/1").as_deref(),
      Some("https://vxtwitter.com/sunbird/status/1")
   );
});

scenario!(uses_the_default_mirror_for_custom_with_none_set, |app| {
   app.setting("tiktokDomain").pick("custom");

   assert_eq!(
      app.send("https://m.tiktok.com/@sunbird/video/1").as_deref(),
      Some("https://m.tnktok.com/@sunbird/video/1")
   );
});

scenario!(takes_only_the_host_of_a_pasted_custom_mirror, |app| {
   app.setting("customInstagramDomain")
      .text(" https://ddinstagram.com/reel/ ");

   assert_eq!(
      app.send("https://instagram.com/p/abc/").as_deref(),
      Some("https://ddinstagram.com/p/abc/")
   );
});

scenario!(rewrites_hosts_from_the_custom_rules, |app| {
   app.setting("customRules")
      .text("reddit.com=rxddit.com, junk, bsky.app=bskx.app");

   assert_eq!(
      app.send("https://www.reddit.com/r/rust and https://bsky.app/profile/a")
         .as_deref(),
      Some("https://rxddit.com/r/rust and https://bskx.app/profile/a")
   );
});

scenario!(rewrites_every_link_but_not_a_lookalike, |app| {
   assert_eq!(
      app.send("(https://notx.com/1) HTTPS://X.COM/2 https://mobile.twitter.com/3")
         .as_deref(),
      Some("(https://notx.com/1) HTTPS://fixupx.com/2 https://fixupx.com/3")
   );
});

scenario!(rewrites_a_tiktok_link_with_no_prefix, |app| {
   assert_eq!(
      app.send("https://tiktok.com/@sunbird/video/1").as_deref(),
      Some("https://tnktok.com/@sunbird/video/1")
   );
});
