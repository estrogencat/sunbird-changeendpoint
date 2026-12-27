use plugin_harness::scenario;

const GIF: &str = "https://klipy.com/gifs/wave-hello-1";

scenario!(rewrites_only_visible_gif_links, |app| {
   let protected = format!("||{GIF}|| [label]({GIF})");
   assert_eq!(app.rehearse(&protected), Some(protected));
   let hidden = format!("[\u{2065}]({GIF})");
   assert_eq!(app.rehearse(GIF).as_deref(), Some(hidden.as_str()));

   app.setting("shown").pick("name");
   assert_eq!(app.rehearse(GIF), Some(format!("[wave-hello.gif]({GIF})")));

   let long = "https://example.com/a-very-long-name-that-goes-on-and-on.gif";
   assert_eq!(
      app.rehearse(long),
      Some(format!("[a-very-long-name-that-goes-on.gif]({long})"))
   );

   app.setting("shown").pick("address");
   assert_eq!(app.rehearse(GIF).as_deref(), Some(GIF));
});
