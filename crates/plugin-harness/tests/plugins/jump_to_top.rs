use phoenix_runtime::MountSlot;
use plugin_harness::{
   App,
   scenario,
};

fn button_shows(app: &App) {
   app.wait_until("the button", |app| app.has_button(MountSlot::HeaderActions));
}

scenario!(jumps_to_the_start_of_a_server_channel, |app| {
   let server = app.server();
   let channel = server.channel().open();
   button_shows(app);
   let button = app.button(MountSlot::HeaderActions);
   assert_eq!(button.label(), "Jump To Top");
   button.press();
   let id = channel.id();
   assert_eq!(app.opened(), [format!(
      "discord://-/channels/{}/{id}/{id}",
      server.id()
   )]);
});

scenario!(jumps_to_the_start_of_a_dm, |app| {
   let dm = app.dm_with(app.user()).open();
   button_shows(app);
   app.button(MountSlot::HeaderActions).press();
   let id = dm.id();
   assert_eq!(app.opened(), [format!(
      "discord://-/channels/@me/{id}/{id}"
   )]);
});

scenario!(has_no_button_without_a_channel_or_on_a_forum_post, |app| {
   assert!(!app.has_button(MountSlot::HeaderActions));
   let server = app.server();
   let _channel = server.channel().open();
   button_shows(app);
   let _post = server.forum_post().open();
   app.wait_until("the button leaving", |app| {
      !app.has_button(MountSlot::HeaderActions)
   });
   let _channel = server.channel().open();
   button_shows(app);
});
