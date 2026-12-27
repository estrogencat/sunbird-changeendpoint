use plugin_harness::{
   Host,
   Message,
   scenario,
};

scenario!(hover_button_opens_or_copies_the_hovered_message, |app| {
   if matches!(app.host(), Host::Android | Host::Ios) {
      assert!(app.message_buttons().is_empty());
      return;
   }
   let buttons = app.message_buttons();
   let [button] = &buttons[..] else {
      panic!("expected one hover button");
   };
   button.press(&Message::new(900).saying("**first**"));
   assert!(app.page().texts().contains(&"**first**"));
   assert_eq!(app.copied(), Vec::<String>::new());

   let raw = "  **second**\n<@123> ||spoiler||  ";
   button.right_click(&Message::new(901).saying(raw));
   assert_eq!(app.copied(), [raw]);
   assert_eq!(app.banners().len(), 1);
   assert_eq!(app.banners()[0].title, "Copied raw message");
   assert!(app.page().texts().contains(&"**first**"));
   button.right_click(&Message::new(902));
   assert_eq!(app.copied(), [raw]);
   assert_eq!(app.banners().len(), 2);
   assert_eq!(app.banners()[1].title, "No raw text to copy");
});

scenario!(hiding_the_hover_button_keeps_the_menu_action, |app| {
   app.setting("hoverButton").switch(false);
   assert!(app.message_buttons().is_empty());
   app.action().press(&Message::new(900).saying("**hi**"));
   assert!(app.page().texts().contains(&"**hi**"));
   app.setting("hoverButton").switch(true);
   if !matches!(app.host(), Host::Android | Host::Ios) {
      assert_eq!(app.message_buttons().len(), 1);
   }
});

scenario!(opens_a_page_with_the_raw_text, |app| {
   app.action().press(&Message::new(900).saying("**hi**"));

   let page = app.page();
   assert_eq!(page.title(), "View Raw · someone");
   assert!(page.texts().contains(&"**hi**"));
   assert_eq!(page.buttons(), [
      "Copy raw message",
      "Copy raw JSON",
      "Copy message ID"
   ]);
});

scenario!(copies_the_message_id, |app| {
   app.action().press(&Message::new(900).saying("**hi**"));

   app.page().press(2);

   assert_eq!(app.copied(), ["900"]);
   assert_eq!(app.toasts(), ["Copied message ID"]);
});

scenario!(offers_no_raw_text_for_a_message_without_any, |app| {
   app.action().press(&Message::new(900));

   assert_eq!(app.page().buttons(), ["Copy raw JSON", "Copy message ID"]);
});
