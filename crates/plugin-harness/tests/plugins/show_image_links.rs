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

const IMAGE: &str = "https://example.org/a.png?size=4&v=2";
const GIF: &str = "http://example.org/SPOILER_loop.gif";

scenario!(
   shows_each_original_once_in_message_order_as_plain_text,
   |app| {
      let message = Message::new(900)
         .saying(&format!(" {GIF}\n{IMAGE}  {GIF} "))
         .media_embed("image", IMAGE)
         .media_embed("gifv", GIF);
      if app.host().desktop() {
         app.draw_message(&message);
      } else {
         app.cache_message(&message);
      }
      let draw = || app.decorations(Decoration::MessageContent, 900);
      app.wait_until("image links drawn", |_| !draw().is_empty());
      let rows = draw();
      assert_eq!(rows.len(), 1);
      let row = &rows[0];
      assert_eq!(row.pieces.len(), 2);
      assert_eq!(row.pieces[0].text, GIF);
      assert_eq!(row.pieces[1].text, IMAGE);
      let hit = DecorationHit {
         decorator: row.decorator,
         piece:     0,
      };
      assert!(!app.click_piece(&message, HeldKeys::default(), Some(hit)));
      assert!(app.opened().is_empty());
      assert!(app.raw_requests().is_empty());
   }
);

scenario!(follows_embed_only_updates_edits_and_deletes, |app| {
   let message = Message::new(901).saying(IMAGE);
   if app.host().desktop() {
      app.draw_message(&message);
   } else {
      app.gateway(Event::MessageCreate, &message);
   }
   let draw = || app.decorations(Decoration::MessageContent, 901);
   assert_eq!(draw().len(), 0);
   let preview = format!(r#"{{"id":"901","embeds":[{{"type":"image","url":"{IMAGE}"}}]}}"#);
   app.gateway_json(Event::MessageUpdate, &preview);
   assert_eq!(draw()[0].text(), IMAGE);
   app.gateway_json(Event::MessageUpdate, r#"{"id":"901","pinned":true}"#);
   assert_eq!(draw()[0].text(), IMAGE);
   app.gateway_json(Event::MessageUpdate, r#"{"id":"901","embeds":[]}"#);
   assert_eq!(draw().len(), 0);
   app.gateway_json(Event::MessageUpdate, &preview);
   assert_eq!(draw()[0].text(), IMAGE);
   app.gateway_json(Event::MessageUpdate, r#"{"id":"901","flags":4}"#);
   assert_eq!(draw().len(), 0);
   let partial = format!(
      r#"{{"id":"901","content":"{IMAGE}","embeds":[{{"type":"image","url":"{IMAGE}"}}]}}"#
   );
   app.gateway_json(Event::MessageUpdate, &partial);
   assert_eq!(draw().len(), 0);
   app.gateway_json(Event::MessageUpdate, r#"{"id":"901","flags":0}"#);
   assert_eq!(draw()[0].text(), IMAGE);
   let edited = Message::new(901).saying(GIF).media_embed("gifv", GIF);
   app.gateway(Event::MessageUpdate, &edited);
   if app.host().desktop() {
      assert_eq!(draw().len(), 0);
      app.draw_message(&edited);
   }
   assert_eq!(draw()[0].text(), GIF);
   app.gateway_json(Event::MessageUpdate, r#"{"id":"901","content":"changed"}"#);
   app.gateway_json(Event::MessageUpdate, &preview);
   assert_eq!(draw().len(), 0);
   app.draw_message(&message);
   app.gateway(Event::MessageUpdate, &message.media_embed("image", IMAGE));
   assert_eq!(draw()[0].text(), IMAGE);
   app.gateway_json(Event::MessageDelete, r#"{"id":"901"}"#);
   assert_eq!(draw().len(), 0);
});

scenario!(skips_concealed_mixed_and_unmatched_links, |app| {
   let draw = || app.decorations(Decoration::MessageContent, 902);
   let image = || Message::new(902).saying(IMAGE).media_embed("image", IMAGE);
   app.cache_message(&image());
   app.wait_until("cached image link drawn", |_| !draw().is_empty());
   for message in [
      image().saying(&format!("||{IMAGE}||")),
      image().saying(&format!("[image]({IMAGE})")),
      image().saying(&format!("<{IMAGE}>")),
      image().saying(&format!("photo {IMAGE}")),
      image().saying(&format!("{IMAGE} {GIF}")),
      image().file("SPOILER_a.png"),
      Message::new(902).saying(GIF).media_embed("video", GIF),
      Message::new(902).saying(GIF).media_embed("image", IMAGE),
      Message::new(902)
         .saying("file:///a.png")
         .media_embed("image", "file:///a.png"),
   ] {
      app.gateway(Event::MessageUpdate, &message);
      assert_eq!(draw().len(), 0);
   }
   app.gateway(Event::MessageUpdate, &image());
   let flagged = format!(
      r#"{{"id":"902","embeds":[{{"type":"image","url":"{IMAGE}","image":{{"flags":16}}}}]}}"#
   );
   app.gateway_json(Event::MessageUpdate, &flagged);
   assert_eq!(draw().len(), 0);
   app.gateway(Event::MessageUpdate, &image());
   assert_eq!(draw()[0].text(), IMAGE);
   app.gateway_json(Event::MessageDeleteBulk, r#"{"ids":["902"]}"#);
   assert_eq!(draw().len(), 0);
});

scenario!(retries_a_late_history_row_once, |app| {
   let before = app.message_queries();
   app.cache_message_late(&Message::new(904).saying(IMAGE).media_embed("image", IMAGE));
   app.wait_until("late image link drawn", |app| {
      app.decorations(Decoration::MessageContent, 904)
         .first()
         .is_some_and(|row| row.text() == IMAGE)
   });
   assert_eq!(app.message_queries() - before, 2);
});

scenario!(edits_and_deletes_outlive_the_cached_urls, |app| {
   if !app.host().desktop() {
      return;
   }
   let image = |id| Message::new(id).saying(IMAGE).media_embed("image", IMAGE);
   let draw = |id| app.decorations(Decoration::MessageContent, id);
   for id in [905, 906] {
      app.draw_message(&image(id));
      assert_eq!(draw(id)[0].text(), IMAGE);
   }
   for id in 1000..1512 {
      app.draw_message(&Message::new(id));
      assert_eq!(draw(id).len(), 0);
   }
   app.gateway_json(Event::MessageUpdate, r#"{"id":"905","content":"changed"}"#);
   app.gateway_json(Event::MessageDelete, r#"{"id":"906"}"#);
   for id in [905, 906] {
      app.draw_message(&image(id));
      assert_eq!(draw(id).len(), 0);
   }
});

scenario!(drops_observed_links_on_account_switch, |app| {
   let draw = || app.decorations(Decoration::MessageContent, 903);
   app.cache_message(&Message::new(903).saying(IMAGE).media_embed("image", IMAGE));
   app.wait_until("image link drawn", |_| !draw().is_empty());
   app.cache_message(&Message::new(903));
   app.accounts(42, false);
   assert_eq!(draw().len(), 0);
});
