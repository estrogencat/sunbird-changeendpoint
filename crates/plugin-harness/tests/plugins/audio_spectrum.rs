use phoenix_runtime::Tweak;
use plugin_harness::scenario;

scenario!(draws_what_is_chosen, |app| {
   assert_eq!(app.tweaks(), [Tweak::VoiceMessageSpectrum]);
   app.setting("wave").switch(true);
   assert_eq!(app.tweaks(), [
      Tweak::VoiceMessageSpectrum,
      Tweak::VoiceMessageWave
   ]);
   app.setting("spectrum").switch(false);
   assert_eq!(app.tweaks(), [Tweak::VoiceMessageWave]);
   app.setting("wave").switch(false);
   assert!(app.tweaks().is_empty());
});
