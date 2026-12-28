use plugin_harness::{
   Message,
   scenario,
};

scenario!(mentions_the_author_from_the_message_menu, |app| {
   let _open = app.dm().open();
   let row = app.action();
   assert_eq!(row.label(), "Quick Mention");
   let user = app.user();
   let message = Message::new(900).by(user.id());
   assert!(row.shown_on(&message));
   row.press(&message);
   assert_eq!(app.composed(), [format!("<@{}> ", user.id())]);
   assert_eq!(app.toasts(), [""; 0]);
});

scenario!(does_not_insert_without_a_message_box, |app| {
   app.action().press(&Message::new(900).by(app.user().id()));
   assert_eq!(app.composed(), [""; 0]);
   assert_eq!(app.toasts(), ["Could not mention: failed"]);
});
