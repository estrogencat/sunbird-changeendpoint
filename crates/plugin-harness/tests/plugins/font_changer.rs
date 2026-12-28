use phoenix_runtime::Look;
use plugin_harness::{
   App,
   Host,
   scenario,
};

/// The main and code fonts that are on, `None` while the plugin changes them.
/// The harness has Inter, Inter Display and JetBrains Mono installed.
fn fonts(app: &App) -> Option<(String, String)> {
   match &app.looks()[..] {
      [Look::Fonts { main, mono }] => Some((main.clone(), mono.clone())),
      _ => None,
   }
}

fn wait_for(app: &App, main: &str, mono: &str) {
   let wanted = Some((main.to_owned(), mono.to_owned()));
   app.wait_until("setting the fonts", |app| fonts(app) == wanted);
   assert_eq!(fonts(app), wanted);
}

scenario!(sets_the_one_font_a_search_matches, |app| {
   // Phones pick a face from a list instead.
   if matches!(app.host(), Host::Android) {
      return;
   }

   app.setting("mono").text("jetbrains");
   wait_for(app, "", "JetBrains Mono");
});

scenario!(asks_which_font_when_a_search_matches_two, |app| {
   if matches!(app.host(), Host::Android) {
      return;
   }
   app.pick(1);

   app.setting("main").text("int");
   wait_for(app, "Inter Display", "");
});

scenario!(asks_once_the_typing_ends, |app| {
   if matches!(app.host(), Host::Android) {
      return;
   }

   app.setting("main").text("int");
   // Only this one has a third match, JetBrains Mono.
   app.setting("main").text("in");
   app.pick(2);
   // For a second list, which must not come.
   app.pick(2);
   wait_for(app, "JetBrains Mono", "");

   assert_eq!(app.pickers(), 1);
});

scenario!(keeps_the_fonts_when_nothing_matches, |app| {
   if matches!(app.host(), Host::Android) {
      return;
   }
   app.setting("main").text("inter display");
   wait_for(app, "Inter Display", "");

   app.setting("main").text("comic sans");
   app.wait_until("saying that nothing matches", |app| app.pickers() == 1);

   wait_for(app, "Inter Display", "");
});

scenario!(
   leaves_out_a_picked_font_that_is_gone,
   storage = Some(r#"{"main":"Inter","mono":"Fira Code"}"#),
   |app| {
      if matches!(app.host(), Host::Android) {
         return;
      }

      wait_for(app, "Inter", "");
   }
);
