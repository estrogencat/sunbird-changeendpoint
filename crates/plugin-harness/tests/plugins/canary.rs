use phoenix_runtime::{
   Chosen,
   Decoration,
   DecorationHit,
};
use plugin_harness::{
   HeldKeys,
   Message,
   Paths,
   scenario,
};

scenario!(
   clicks_identify_the_piece_only_for_its_owner,
   storage = None,
   settings = &[("clicks", Chosen::Text("A".to_owned()))],
   |app| {
      let message = Message::new(123);
      let keys = HeldKeys::default();
      let content = Decoration::MessageContent;
      let markup = Decoration::MessageContentMarkup;
      let first = app.decorations(content, 123)[0].decorator;
      let markup = app.decorations(markup, 123);
      let second = markup[0].decorator;
      // An empty first piece is skipped without changing the remaining indices.
      assert_eq!(markup[0].pieces[0].index, 1);

      // Another instance listens with exactly the same tags.
      let path = Paths::from_env(app.host())
         .unwrap()
         .plugins
         .join("canary.wasm");
      phoenix_runtime::save_wasm("other", &std::fs::read(path).unwrap()).unwrap();
      phoenix_runtime::set_enabled("other", true);
      app.wait_until("other started", |_| {
         phoenix_runtime::plugins()
            .iter()
            .any(|p| p.name == "other" && p.state.is_on())
      });
      phoenix_runtime::set_setting("other", "clicks", Chosen::Text("B".to_owned()));
      phoenix_runtime::reload("other");
      app.wait_until("both listeners", |app| {
         app.decorations(content, 123).len() == 2
      });

      for (decorator, piece) in [(first, 0), (first, 1), (first, 2), (second, 1)] {
         let hit = DecorationHit { decorator, piece };
         assert!(app.click_piece(&message, keys, Some(hit)));
         // Render again before any other click can reset the guest.
         assert_eq!(app.decorations(content, 123)[0].pieces.len(), 3);
      }
      assert_eq!(app.toasts(), ["A 0:0", "A 0:1", "A 0:2", "A 1:1"]);
      assert!(app.click(&message, keys));
      assert_eq!(&app.toasts()[4..], ["A message", "B message"]);

      app.turn(false);
      assert!(!app.click_on(&message, keys, Some(first)));
      assert_eq!(app.toasts().len(), 6);
      assert!(app.click(&message, keys));
      assert_eq!(&app.toasts()[6..], ["B message"]);
   }
);
