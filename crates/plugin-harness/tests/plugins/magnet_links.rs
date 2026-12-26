use phoenix_runtime::{
   Decoration,
   DecorationHit,
};
use plugin_harness::{
   Event,
   HeldKeys,
   Message,
   scenario,
};

const FIRST: &str =
   "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=Ubuntu+24.04%20LTS";
const SECOND: &str =
   "magnet:?xt=urn:btih:fedcba9876543210fedcba9876543210fedcba98&dn=Fedora%2041&x=?dn=Wrong";
const THIRD: &str = "magnet:?xt=urn:btih:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

scenario!(opens_each_magnet_link_clicked_in_a_message, |app| {
   let message = Message::new(500).saying(&format!(
      "magnet:?xt=&dn=EmptyXt magnet:?{FIRST}! then ({SECOND}) and <{THIRD}>."
   ));
   app.draw_message(&message);
   app.cache_message(&message);

   app.wait_until("magnet pieces rendered", |app| {
      !app.decorations(Decoration::MessageContent, 500).is_empty()
   });
   let drawn = app.decorations(Decoration::MessageContent, 500);
   assert_eq!(drawn.len(), 1);
   let decorator = drawn[0].decorator;
   let pieces = &drawn[0].pieces;
   assert_eq!(pieces.len(), 3);
   assert!(pieces[0].text.ends_with("Ubuntu 24.04 LTS"));
   assert!(pieces[1].text.ends_with("Fedora 41"));
   assert!(pieces[2].text.ends_with("Magnet"));
   assert_eq!(pieces[0].index, 0);
   assert_eq!(pieces[1].index, 1);
   assert_eq!(pieces[2].index, 2);

   let keys = HeldKeys::default();
   assert!(!app.click(&message, keys));
   assert!(app.opened().is_empty());

   for (piece, expected) in [(1, SECOND), (0, FIRST), (2, THIRD)] {
      let hit = DecorationHit { decorator, piece };
      assert!(app.click_piece(&message, keys, Some(hit)));
      assert_eq!(app.opened().last().map(String::as_str), Some(expected));
   }
   assert_eq!(app.opened(), [SECOND, FIRST, THIRD]);
});

scenario!(reads_cached_message_when_drawn_message_is_absent, |app| {
   let message = Message::new(501).saying(&format!("{FIRST} {SECOND}"));
   app.cache_message(&message);

   app.wait_until("magnet pieces loaded from cache", |app| {
      !app.decorations(Decoration::MessageContent, 501).is_empty()
   });
   let drawn = app.decorations(Decoration::MessageContent, 501);
   assert_eq!(drawn.len(), 1);
   assert_eq!(drawn[0].pieces.len(), 2);

   let hit = DecorationHit {
      decorator: drawn[0].decorator,
      piece:     1,
   };
   assert!(app.click_piece(&message, HeldKeys::default(), Some(hit)));
   assert_eq!(app.opened(), [SECOND]);
});

scenario!(edits_and_deletes_replace_the_click_targets, |app| {
   const LINK: &str =
      "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=Morbius+(2022)";
   let plain = Message::new(502).saying("magnet:?");
   let edited = Message::new(502).saying(&format!("**{FIRST}** [dl](<{LINK}>) ({LINK})"));
   let draw = || app.decorations(Decoration::MessageContent, 502);
   let _ = app.receive(Event::MessageCreate, &plain);
   assert!(draw().is_empty());
   let _ = app.receive(Event::MessageUpdate, &edited);
   let rows = draw();
   assert_eq!(rows.len(), 1);
   let pieces = &rows[0].pieces;
   assert_eq!(pieces.len(), 3);
   assert!(pieces[0].text.ends_with("Ubuntu 24.04 LTS"));
   assert!(pieces[1].text.ends_with("Morbius (2022)"));
   assert!(pieces[2].text.ends_with("Morbius (2022)"));
   let click = |piece| {
      let hit = DecorationHit {
         decorator: rows[0].decorator,
         piece,
      };
      app.click_piece(&edited, HeldKeys::default(), Some(hit))
   };
   assert!(click(2));
   assert!(click(1));
   assert!(click(0));
   assert!(!click(3));
   app.gateway_json(Event::MessageUpdate, r#"{"id":"502","pinned":true}"#);
   assert_eq!(draw()[0].pieces.len(), 3);
   let _ = app.receive(Event::MessageUpdate, &plain);
   assert!(draw().is_empty());
   assert!(!click(0));
   let _ = app.receive(Event::MessageUpdate, &edited);
   assert_eq!(draw().len(), 1);
   app.gateway_json(Event::MessageDelete, r#"{"id":"502"}"#);
   assert!(draw().is_empty());
   assert!(!click(1));
   assert_eq!(app.opened(), [LINK, LINK, FIRST]);
});
