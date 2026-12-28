use phoenix_runtime::MountSlot;
use plugin_harness::scenario;

scenario!(opens_the_recorder_in_the_open_channel, |app| {
   let channel = app.dm().open();
   app.button(MountSlot::ComposerActions).press();

   assert_eq!(app.recorders(), [channel.id()]);
   assert_eq!(app.toasts(), [""; 0]);
});

scenario!(opens_the_recorder_in_the_message_box_it_is_in, |app| {
   let thread = app.dm();
   let _channel = app.dm().open_beside(thread);
   app.button(MountSlot::ComposerActions).press_in(thread);

   assert_eq!(app.recorders(), [thread.id()]);
   assert_eq!(app.toasts(), [""; 0]);
});

scenario!(says_so_where_no_channel_is_open, |app| {
   app.button(MountSlot::ComposerActions).press();

   assert_eq!(app.recorders(), [0; 0]);
   assert_eq!(app.toasts(), ["Discord can't record here"]);
});
