use plugin_harness::{
   Api,
   HeldKeys,
   Host,
   Message,
   scenario,
};

const DELETE: Api = Api::DeleteMessage {
   channel: 500,
   message: 900,
};

scenario!(shows_only_on_my_own_messages, |app| {
   let row = app.action();
   assert_eq!(row.label(), "Quick Delete");
   assert!(row.shown_on(&Message::new(900).by(app.me())));
   assert!(!row.shown_on(&Message::new(901)));
});

scenario!(deletes_without_a_toast, |app| {
   app.reply(DELETE, 204);
   app.action()
      .press(&Message::new(900).in_channel(500).by(app.me()));
   assert_eq!(app.requests(), [DELETE]);
   assert_eq!(app.toasts(), [""; 0]);
});

scenario!(says_when_discord_refuses, |app| {
   app.reply(DELETE, 403);
   app.action()
      .press(&Message::new(900).in_channel(500).by(app.me()));
   assert_eq!(app.toasts(), ["Delete failed: Discord returned HTTP 403"]);
});

const BACKSPACE: HeldKeys = HeldKeys {
   backspace: true,
   shift:     false,
   ctrl:      false,
   alt:       false,
};

scenario!(backspace_click_deletes_my_own_message, |app| {
   if !matches!(app.host(), Host::Linux | Host::Windows) {
      return;
   }
   app.reply(DELETE, 204);
   let mine = Message::new(900).in_channel(500).by(app.me());
   assert!(!app.click(&mine, HeldKeys::default()));
   assert!(!app.click(&Message::new(901).in_channel(500), BACKSPACE));
   assert!(app.click(&mine, BACKSPACE));
   assert_eq!(app.requests(), [DELETE]);
});
