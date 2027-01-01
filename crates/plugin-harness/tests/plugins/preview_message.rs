use phoenix_runtime::MountSlot;
use plugin_harness::{
   Host,
   scenario,
};

scenario!(shows_what_the_message_box_holds, |app| {
   let _channel = app.dm().open();
   app.type_message("**bold** and <@42>");
   app.button(MountSlot::ComposerActions).press();

   assert_eq!(app.toasts(), [""; 0]);
   let preview = app.added().expect("the preview is in the chat");
   assert_eq!(preview.content(), "**bold** and <@42>");
   assert_eq!(app.draft_reads(), 1);
   app.type_message("second draft");
   app.button(MountSlot::ComposerActions).press();
   assert_eq!(app.added().unwrap().content(), "second draft");
   assert!(app.composed().is_empty());
   assert!(app.requests().is_empty());
});

scenario!(previews_the_draft_in_the_pressed_box, |app| {
   let parent = app.dm().open();
   app.type_message("parent draft");
   let thread = app.dm().open_beside(parent);
   app.type_message("thread draft");

   let button = app.button(MountSlot::ComposerActions);
   button.press_in(parent);
   if app.host().desktop() {
      let preview = app.added().unwrap();
      assert_eq!(preview.channel_id(), Some(parent.id()));
      assert_eq!(preview.content(), "parent draft");
   } else {
      assert!(app.added().is_none());
      assert_eq!(app.toasts(), ["No message box to preview"]);
   }
   button.press_in(thread);
   let preview = app.added().unwrap();
   assert_eq!(preview.channel_id(), Some(thread.id()));
   assert_eq!(preview.content(), "thread draft");
});

scenario!(a_cached_channel_does_not_prove_the_box_is_still_visible, |app| {
   let _open = app.dm().open();
   app.type_message("draft");
   app.miss_composer_check();
   app.button(MountSlot::ComposerActions).press();

   assert!(app.added().is_none());
   assert_eq!(app.draft_reads(), 1);
   assert_eq!(app.toasts(), ["Could not confirm the message box is still open"]);
});

scenario!(a_saved_draft_is_not_a_visible_box, |app| {
   let closed = app.dm().open();
   app.type_message("saved draft");
   let _open = app.dm().open();
   app.button(MountSlot::ComposerActions).press_in(closed);

   assert!(app.added().is_none());
   assert_eq!(app.toasts(), ["No message box to preview"]);
   assert_eq!(closed.open().draft().as_deref(), Some("saved draft"));
});

scenario!(adds_nothing_while_the_message_box_is_empty, |app| {
   let _channel = app.dm().open();
   app.type_message("  \n");
   app.button(MountSlot::ComposerActions).press();

   assert_eq!(app.toasts(), ["Nothing to preview yet"]);
   assert!(app.added().is_none());
});

scenario!(says_so_without_a_message_box, |app| {
   app.type_message("left in a channel now closed");
   app.button(MountSlot::ComposerActions).press();

   assert_eq!(app.toasts(), ["No message box to preview"]);
   assert!(app.added().is_none());
});

scenario!(avoids_an_ambiguous_account, |app| {
   let _channel = app.dm().open();
   app.accounts(42, true);
   app.type_message("private draft");
   app.button(MountSlot::ComposerActions).press();
   assert!(app.added().is_none());
   assert_eq!(app.toasts(), ["Could not preview here"]);
});

scenario!(shows_where_the_setting_says, |app| {
   let channel = app.dm().open();
   app.type_message("from the menu");
   assert!(app.attach_actions().is_empty());

   app.setting("shown").pick("menu");
   if !matches!(app.host(), Host::Linux | Host::Windows) {
      assert!(app.attach_actions().is_empty());
      assert!(
         app.has_button(MountSlot::ComposerActions),
         "it stays in the chat bar"
      );
      return;
   }
   assert!(!app.has_button(MountSlot::ComposerActions));
   app.attach_actions()[0].press(channel);
   assert_eq!(app.added().unwrap().content(), "from the menu");

   app.setting("shown").pick("both");
   assert_eq!(app.attach_actions().len(), 1);
   assert!(app.has_button(MountSlot::ComposerActions));
});

scenario!(previews_the_message_box_its_menu_is_in, |app| {
   if !matches!(app.host(), Host::Linux | Host::Windows) {
      return;
   }
   let parent = app.dm().open();
   app.type_message("parent draft");
   let thread = app.dm().open_beside(parent);
   app.type_message("thread draft");
   app.setting("shown").pick("menu");
   for (channel, draft) in [(parent, "parent draft"), (thread, "thread draft")] {
      app.attach_actions()[0].press(channel);
      let preview = app.added().expect("the preview is beside its box");
      assert_eq!(preview.content(), draft);
      assert_eq!(preview.channel_id(), Some(channel.id()));
   }
   assert_eq!(app.toasts(), [""; 0]);
});
