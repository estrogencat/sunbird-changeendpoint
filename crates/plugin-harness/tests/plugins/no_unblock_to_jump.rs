use phoenix_runtime::Tweak;
use plugin_harness::scenario;

scenario!(lets_jump_skip_the_unblock_prompt, |app| {
   assert_eq!(app.tweaks(), [Tweak::NoUnblockToJump]);
   app.turn(false);
   assert!(app.tweaks().is_empty());
});
