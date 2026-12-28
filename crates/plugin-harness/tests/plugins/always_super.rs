use phoenix_runtime::{
   Chosen,
   Control,
   MountSlot,
   Tweak,
   Uninstalled,
};
use plugin_harness::{
   App,
   Change,
   Host,
   Paths,
   scenario,
};

const NO_NITRO: &str =
   "Always super needs Nitro: Discord sends super reactions only from Nitro accounts";

/// What the plugin holds while on. Phones have no super reactions tweak, so
/// there it resends each reaction as a super one instead.
fn held(app: &App) -> Vec<Tweak> {
   if matches!(app.host(), Host::Android | Host::Ios) {
      Vec::new()
   } else {
      vec![Tweak::SuperReactions]
   }
}

scenario!(holds_super_reactions_until_switched_off, |app| {
   assert_eq!(app.tweaks(), held(app));

   app.setting("enabled").switch(false);

   assert_eq!(app.tweaks(), []);
});

scenario!(switches_off_from_the_chat_bar, |app| {
   // Phones have no chat bar button.
   if matches!(app.host(), Host::Android | Host::Ios) {
      return;
   }
   let button = || app.button(MountSlot::ComposerActions);
   assert_eq!(button().label(), "Always super (on)");

   button().press();

   assert_eq!(button().label(), "Always super (off)");
   assert_eq!(app.tweaks(), []);
});

scenario!(holds_super_reactions_again_when_switched_on, |app| {
   app.setting("enabled").switch(false);
   app.setting("enabled").switch(true);

   assert_eq!(app.tweaks(), held(app));
});

scenario!(relabels_the_chat_bar_button_from_settings, |app| {
   if matches!(app.host(), Host::Android | Host::Ios) {
      return;
   }

   app.setting("enabled").switch(false);

   assert_eq!(
      app.button(MountSlot::ComposerActions).label(),
      "Always super (off)"
   );
});

scenario!(lets_go_of_super_reactions_without_nitro, |app| {
   app.change(Change::SignedIn);

   assert_eq!(app.tweaks(), []);
   assert_eq!(app.toasts(), [NO_NITRO]);
});

scenario!(says_once_that_it_needs_nitro, |app| {
   app.change(Change::SignedIn);
   app.change(Change::SignedIn);
   app.restart();
   app.change(Change::SignedIn);

   assert_eq!(app.toasts(), [NO_NITRO]);
});

scenario!(stays_off_after_a_restart_once_pressed_off, |app| {
   if matches!(app.host(), Host::Android | Host::Ios) {
      return;
   }
   app.button(MountSlot::ComposerActions).press();

   app.restart();

   assert_eq!(
      app.button(MountSlot::ComposerActions).label(),
      "Always super (off)"
   );
   assert_eq!(app.tweaks(), []);
});

scenario!(a_removed_plugin_starts_over_when_installed_again, |app| {
   let path = Paths::from_env(app.host())
      .unwrap()
      .plugins
      .join("always-super.wasm");
   let component = std::fs::read(path).unwrap();
   let install = || phoenix_runtime::save_wasm("other", &component).unwrap();
   let other = || {
      let mut plugins = phoenix_runtime::plugins().into_iter();
      plugins.find(|plugin| plugin.name == "other").unwrap()
   };
   let fallback = || {
      // A plugin defines its settings once it runs.
      app.wait_until("settings", |_| !other().settings.is_empty());
      let mut settings = other().settings.into_iter();
      settings
         .find(|setting| setting.key == "fallback")
         .unwrap()
         .control
   };
   // The engine keeps what was set in a JS plugin, as it keeps at start what
   // `plugins.json` holds for every plugin.
   let script = r#"phoenix.settings.define({fallback: {type: "switch", title: "Fallback"}});"#;
   phoenix_runtime::install_file("other.js", script.into()).unwrap();
   phoenix_runtime::set_setting("other", "fallback", Chosen::Switch(false));
   install();
   assert_eq!(fallback(), Control::Switch(false));
   phoenix_runtime::set_enabled("other", false);
   // An update writes the new version over the old one.
   install();
   assert!(!other().state.is_on(), "an update turned the plugin on");
   assert_eq!(
      phoenix_runtime::uninstall("other").unwrap(),
      Uninstalled::Removed
   );
   install();
   assert!(other().state.is_on());
   assert_eq!(fallback(), Control::Switch(true));
});
