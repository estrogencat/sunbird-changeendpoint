use phoenix_runtime::Tweak;
use plugin_harness::{
   Host,
   scenario,
};

scenario!(typing_dots_are_opt_in_and_independent_of_fade, |app| {
   assert_eq!(app.tweaks(), [Tweak::NoAnimationMessageFade]);
   app.setting("messageFade").switch(false);
   assert!(app.tweaks().is_empty());

   app.setting("typingDots").switch(true);
   if matches!(app.host(), Host::Windows) {
      assert_eq!(app.tweaks(), [Tweak::NoAnimationTypingDots]);
   } else {
      assert!(app.tweaks().is_empty());
   }
   app.setting("typingDots").switch(false);
   assert!(app.tweaks().is_empty());
});
