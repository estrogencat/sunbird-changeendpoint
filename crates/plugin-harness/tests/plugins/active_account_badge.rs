use phoenix_runtime::Tweak;
use plugin_harness::scenario;

scenario!(follows_the_plugin_switch, |app| {
   assert_eq!(app.tweaks(), [Tweak::ActiveAccountBadge]);
   app.turn(false);
   assert_eq!(app.tweaks(), Vec::<Tweak>::new());
   app.turn(true);
   assert_eq!(app.tweaks(), [Tweak::ActiveAccountBadge]);
});
