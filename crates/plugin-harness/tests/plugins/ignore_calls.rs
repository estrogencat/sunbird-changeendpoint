use plugin_harness::{
   Change,
   scenario,
};

scenario!(remembers_an_ignored_dm_after_a_restart, |app| {
   let dm = app.dm().open();
   drop(app.command("ignorecalls", ""));

   app.restart();
   drop(app.command("ignorecalls", "list"));

   assert_eq!(app.toasts(), [
      "Added this DM to the ignore list, so its calls won't ring".to_owned(),
      format!("Ignoring calls from {}", dm.id()),
   ]);
});

scenario!(ignores_no_server_channel, |app| {
   let _channel = app.server().channel().open();
   drop(app.command("ignorecalls", ""));
   drop(app.command("ignorecalls", "list"));

   assert_eq!(app.toasts(), [
      "Open a DM or group DM to ignore its calls",
      "No calls are ignored from here yet",
   ]);
});

scenario!(takes_a_dm_off_the_list_when_run_again, |app| {
   let _dm = app.dm().open();
   drop(app.command("ignorecalls", ""));
   drop(app.command("ignorecalls", ""));
   drop(app.command("ignorecalls", "list"));

   assert_eq!(app.toasts()[1..], [
      "Took this DM off the ignore list",
      "No calls are ignored from here yet",
   ]);
});

scenario!(silences_a_call_in_an_ignored_dm_and_says_so_once, |app| {
   app.change(Change::SignedIn);
   let dm = app.dm().open();
   drop(app.command("ignorecalls", ""));

   assert!(!app.called(dm, app.user()));
   assert!(!app.rung_again(dm));

   assert_eq!(app.toasts()[1..], ["Silenced an incoming call"]);
});

scenario!(lets_a_call_ring_from_a_dm_not_on_the_list, |app| {
   app.change(Change::SignedIn);
   let _ignored = app.dm().open();
   drop(app.command("ignorecalls", ""));
   let other = app.dm();

   assert!(app.called(other, app.user()));
   assert!(app.rung_again(other));

   assert_eq!(app.toasts().len(), 1);
});

scenario!(silences_a_later_ring_from_a_listed_caller, |app| {
   app.change(Change::SignedIn);
   let (dm, caller) = (app.dm(), app.user());
   app.setting("ids").text(&caller.id().to_string());

   assert!(!app.called(dm, caller));
   assert!(!app.rung_again(dm));
});

scenario!(silences_every_call_quietly_with_the_notice_off, |app| {
   app.change(Change::SignedIn);
   app.setting("all").switch(true);
   app.setting("notice").switch(false);

   assert!(!app.called(app.dm(), app.user()));

   assert_eq!(app.toasts(), [""; 0]);
});
