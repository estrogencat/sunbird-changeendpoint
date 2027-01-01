use plugin_harness::{
   Api,
   Change,
   Event,
   Message,
   Method,
   Read,
   Received,
   scenario,
};
use serde_json::json;

scenario!(keeps_a_blocked_user_out_until_unblocked, |app| {
   let user = app.user().id();
   let message = Message::new(900).by(user);

   app.change(Change::Blocked { user });
   assert!(app.receive(Event::MessageCreate, &message).is_none());

   app.change(Change::Forgiven { user });
   assert!(app.receive(Event::MessageCreate, &message).is_some());
});

scenario!(keeps_an_ignored_user_out_unless_switched_off, |app| {
   let user = app.user().id();
   let message = Message::new(900).by(user);

   app.change(Change::Ignored { user });
   assert!(app.receive(Event::MessageCreate, &message).is_none());

   app.setting("applyToIgnored").switch(false);
   assert!(app.receive(Event::MessageCreate, &message).is_some());
});

scenario!(hides_an_edit_from_a_blocked_user, |app| {
   let user = app.user().id();
   app.change(Change::Blocked { user });

   let edit = Message::new(900).by(user).saying("edited");

   assert!(app.receive(Event::MessageUpdate, &edit).is_none());
});

scenario!(hides_a_blocked_user_with_ignored_shown, |app| {
   let user = app.user().id();
   app.setting("applyToIgnored").switch(false);

   app.change(Change::Ignored { user });
   app.change(Change::Blocked { user });

   assert!(
      app.receive(Event::MessageCreate, &Message::new(900).by(user))
         .is_none()
   );
});

scenario!(unblocks_only_the_user_forgiven, |app| {
   let (forgiven, still) = (app.user().id(), app.user().id());
   app.change(Change::Blocked { user: forgiven });
   app.change(Change::Blocked { user: still });

   app.change(Change::Forgiven { user: forgiven });

   assert!(
      app.receive(Event::MessageCreate, &Message::new(900).by(forgiven))
         .is_some()
   );
   assert!(
      app.receive(Event::MessageCreate, &Message::new(901).by(still))
         .is_none()
   );
});

scenario!(hides_a_blocked_user_from_the_first_messages, |app| {
   let blocked = app.user().id();
   // The plugin started before the session did, so it asks again only now.
   app.reply_with(
      Api::Other {
         method: Method::Get,
         path:   "/users/@me/relationships".to_owned(),
      },
      200,
      &[json!({ "id": blocked.to_string(), "type": 2 })],
   );

   let shown: Vec<Received> = app.reads(Read::Messages { channel: 500 }, &[
      Message::new(901).by(blocked).saying("blocked"),
      Message::new(900).by(app.user().id()).saying("kept"),
   ]);

   let texts = shown.iter().map(Received::content).collect::<Vec<_>>();
   assert_eq!(texts, ["kept"]);
});

scenario!(fills_up_a_page_a_blocked_user_wrote_on, |app| {
   let (blocked, other) = (app.user().id(), app.user().id());
   app.change(Change::Blocked { user: blocked });
   let older = Message::new(849).by(other).saying("older");
   app.reply_with(Api::Messages { channel: 500 }, 200, &[older]);

   let page = (850..900)
      .rev()
      .map(|id| Message::new(id).by(if id == 870 { blocked } else { other }))
      .collect::<Vec<_>>();
   let shown: Vec<Received> = app.reads(Read::Messages { channel: 500 }, &page);

   assert_eq!(shown.len(), page.len());
   assert_eq!(shown[49].content(), "older");
});
