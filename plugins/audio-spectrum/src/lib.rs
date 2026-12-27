use std::cell::RefCell;

use sunbird::plugin::{
   log::{
      Level,
      write,
   },
   tweaks::{
      Held,
      take,
   },
};
use sunbird_sdk::Tweak;

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "spectrum",
      title = "Spectrum",
      description = "Show the volume at each frequency, from low to high",
      default = true
   )]
   spectrum: bool,
   #[setting(
      key = "wave",
      title = "Wave",
      description = "Draw the waveform over the bars",
      default = false
   )]
   wave:     bool,
}

thread_local! {
   static HELD: RefCell<Vec<Held>> = const { RefCell::new(Vec::new()) };
}

/// Takes what `options` say. The holds before stay when that fails.
fn apply(options: &Options) -> Result<(), String> {
   let looks = [
      (options.spectrum, Tweak::VoiceMessageSpectrum),
      (options.wave, Tweak::VoiceMessageWave),
   ];
   let chosen = looks.into_iter().filter(|(on, _)| *on);
   let held = chosen
      .map(|(_, look)| take(look.name()))
      .collect::<Result<_, _>>()
      .map_err(|err| format!("voice messages: {}", err.name()))?;
   HELD.set(held);
   Ok(())
}

struct AudioSpectrum;

#[sunbird_sdk::plugin(
   settings: Options,
   grants: [],
   description: "Show a live spectrum, waveform or both on playing voice messages",
   version: "0.1.0",
   platform: ["windows-x86_64", "linux-x86_64"],
   min_sunbird: "2026.12.27.0217",
   enabled: false,
   author: "DarkPhilosophy",
)]
impl Plugin for AudioSpectrum {
   async fn init() -> Result<(), String> {
      apply(&Options::load())
   }

   async fn setting_changed(_key: OptionsKey, options: Options) {
      if let Err(err) = apply(&options) {
         write(Level::Warn, &err);
      }
   }
}
