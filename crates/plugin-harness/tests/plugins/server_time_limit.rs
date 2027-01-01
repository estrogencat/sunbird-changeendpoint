use std::time::Duration;

use phoenix_runtime::gateway::observe_send;
use plugin_harness::{
   App,
   Server,
   scenario,
};

const LIMITED: &str = r#"{"config":{"limits":{"900":45}}}"#;

fn press(app: &App, label: &str) {
   let page = app.page();
   let at = page
      .buttons()
      .iter()
      .position(|button| *button == label)
      .unwrap_or_else(|| panic!("no {label} in {:?}", page.buttons()));
   page.press(at);
}

/// Whether the open settings list a server with its 45 minutes left.
fn limited(app: &App) -> bool {
   app.page()
      .texts()
      .iter()
      .any(|text| text.starts_with("Used ") && text.ends_with("45m 00s left"))
}

scenario!(
   removes_a_server_with_its_cross,
   storage = Some(LIMITED),
   |app| {
      app.setting("options").press();
      assert!(limited(app), "{:?}", app.page().texts());

      press(app, "Remove");
      assert!(
         app.page()
            .texts()
            .iter()
            .any(|text| text.starts_with("No limits yet."))
      );
      press(app, "Save");

      app.setting("options").press();
      assert!(
         app.page()
            .texts()
            .iter()
            .any(|text| text.starts_with("No limits yet."))
      );
   }
);

scenario!(saves_when_closed, storage = Some(LIMITED), |app| {
   app.setting("options").press();
   press(app, "Remove");
   app.page().dismiss();

   app.setting("options").press();
   assert!(
      app.page()
         .texts()
         .iter()
         .any(|text| text.starts_with("No limits yet."))
   );
});

scenario!(
   keeps_a_removed_server_when_canceled,
   storage = Some(LIMITED),
   |app| {
      app.setting("options").press();
      press(app, "Remove");
      press(app, "Cancel");

      app.setting("options").press();
      assert!(limited(app), "{:?}", app.page().texts());
   }
);

/// The minutes and seconds left on the only server in the settings.
fn left(app: &App) -> String {
   app.setting("options").press();
   let left = app
      .page()
      .texts()
      .iter()
      .find_map(|text| text.strip_prefix("Used ")?.split(", ").last())
      .expect("a listed server")
      .to_owned();
   press(app, "Cancel");
   left
}

fn limit_from_menu(app: &App, server: Server) {
   let actions = app.server_actions();
   let action = actions
      .iter()
      .find(|action| action.label() == "Time limit")
      .expect("the server menu's row");
   action.press_row(0, server);
}

scenario!(counts_the_open_server_unless_away, |app| {
   if !app.host().desktop() {
      return;
   }
   let server = app.server();
   limit_from_menu(app, server);
   assert_eq!(left(app), "15m 00s left");

   let _ = server.channel().open();
   app.elapse(Duration::from_millis(3500));
   let counted = left(app);
   assert!(counted.starts_with("14m "), "{counted}");

   let _ = observe_send(r#"{"op":3,"d":{"since":1,"status":"idle","afk":true,"activities":[]}}"#);
   let paused = left(app);
   app.restart();
   app.elapse(Duration::from_millis(2500));
   assert_eq!(left(app), paused);

   let _ = observe_send(r#"{"op":3,"d":{"afk":false}}"#);
   app.elapse(Duration::from_millis(2500));
   assert_ne!(left(app), paused);
});

scenario!(adds_extra_time, |app| {
   if !app.host().desktop() {
      return;
   }
   limit_from_menu(app, app.server());
   app.setting("options").press();
   app.page().type_text(1, "10");
   press(app, "Save");

   assert_eq!(left(app), "25m 00s left");
});

scenario!(
   leaves_a_server_without_time,
   storage = Some(r#"{"config":{"limits":{"1125899906842624":0}}}"#),
   |app| {
      let server = app.server();
      assert_eq!(server.id(), 1125899906842624);
      let _ = server.channel().open();
      app.wait_until("leaving the server", |app| !app.opened().is_empty());

      // The recorder stays on this server. Do not keep launching links
      // if the operating system routes the first one to another client.
      app.elapse(Duration::from_secs(4));
      assert_eq!(app.opened(), ["discord://-/channels/@me"]);
   }
);

scenario!(phones_add_the_open_server_only_when_asked, |app| {
   if app.host().desktop() {
      return;
   }
   let _ = app.server().channel().open();
   app.setting("options").press();
   app.page().dismiss();
   app.setting("options").press();
   assert!(!app.page().buttons().contains(&"Remove"));

   let add = app
      .page()
      .buttons()
      .iter()
      .position(|button| button.starts_with("Add "));
   app.page().press(add.expect("a button to add it"));
   press(app, "Save");
   assert_eq!(left(app), "30m 00s left");
});
