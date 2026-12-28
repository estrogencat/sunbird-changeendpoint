use std::fs;

use phoenix_runtime::MountSlot;
use plugin_harness::{
   App,
   Host,
   scenario,
};

scenario!(shrug_inserts_only_in_the_pressed_box_while_visible, |app| {
   let parent = app.dm().open();
   app.type_message("hello ");
   let thread = app.dm().open_beside(parent);
   let shrug = app.button(MountSlot::ComposerActions);
   if !app.host().desktop() {
      shrug.press_in(parent);
      assert_eq!(app.composed(), [""; 0]);
      shrug.press_in(thread);
      assert_eq!(thread.draft().as_deref(), Some(r"¯\_(ツ)_/¯"));
      return;
   }
   shrug.press_in(parent);
   assert_eq!(parent.draft().as_deref(), Some(r"hello ¯\_(ツ)_/¯"));
   assert_eq!(thread.draft().as_deref(), Some(""));

   let _only = thread.open();
   shrug.press_in(parent);
   assert_eq!(app.composed(), [r"¯\_(ツ)_/¯"]);
   assert_eq!(thread.draft().as_deref(), Some(""));
});

scenario!(the_picked_color_reaches_the_badge, |app| {
   if matches!(app.host(), Host::Android | Host::Ios) {
      return;
   }
   app.button(MountSlot::HeaderActions).press();
   let page = app.page();
   assert_eq!(page.badge_color(), Some(0x58_65F2));
   page.pick_color(0x01_2ABC);
   assert_eq!(app.page().badge_color(), Some(0x01_2ABC));
});

/// What `/example-secret typed` answers.
fn secret(app: &App, typed: &str) -> String {
   let before = app.toasts().len();
   drop(app.command("example-secret", typed));
   let mut toasts = app.toasts();
   assert_eq!(toasts.len(), before + 1);
   toasts.pop().unwrap()
}

// Check the value in the recording store, not in the command's reply.
fn example_code() -> Option<String> {
   phoenix_runtime::platform()
      .unwrap()
      .secret("wasm__example", "code")
      .unwrap()
}

scenario!(a_secret_is_kept_replaced_and_forgotten, |app| {
   assert_eq!(secret(app, "get code"), "(nothing)");
   assert_eq!(secret(app, "set code one"), "kept");
   assert_eq!(secret(app, "set code two"), "kept");
   assert_eq!(secret(app, "get code"), "present");
   assert_eq!(example_code().as_deref(), Some("two"));
   assert_eq!(secret(app, "delete code"), "forgotten");
   assert_eq!(secret(app, "get code"), "(nothing)");
   assert_eq!(secret(app, "get ../code"), "bad-name");
   assert_eq!(secret(app, &format!("set code {}", "x".repeat(1025))), "bad-value");
});

/// A JS plugin that stores what it found as `code`, then keeps its own.
const OTHER: &str = r#"
(async () => {
   const { secrets, storage } = phoenix;
   const found = await secrets.get("code");
   if (await secrets.set("code", "of js") !== undefined) throw Error("set result");
   await secrets.set("gone", "soon");
   if (await secrets.delete("gone") !== undefined) throw Error("delete result");
   storage.set("seen", [found, await secrets.get("code"), await secrets.get("gone")]);
})();
"#;

scenario!(a_secret_stays_with_its_plugin, |app| {
   let run_js = |name: &str, found: &str| {
      let stored = phoenix_runtime::state().unwrap().storage_path(name);
      phoenix_runtime::save_source(name, OTHER.to_owned()).unwrap();
      let seen = format!(r#"[{found},"of js",null]"#);
      app.wait_until("reading its secrets", |_| {
         fs::read_to_string(&stored).is_ok_and(|stored| stored.contains(&seen))
      });
   };

   assert_eq!(secret(app, "set code rust"), "kept");
   run_js("other", "null");
   assert_eq!(secret(app, "get code"), "present");
   assert_eq!(example_code().as_deref(), Some("rust"));

   // Like its storage, they are there for a copy installed later.
   phoenix_runtime::uninstall("other").unwrap();
   assert!(phoenix_runtime::state().unwrap().storage_path("other").is_file());
   run_js("other", r#""of js""#);

   // Switching formats under the same name neither reads nor overwrites the component's secret.
   run_js("example", "null");
   assert_eq!(example_code().as_deref(), Some("rust"));
});

scenario!(only_the_published_copy_can_change_a_secret, |app| {
   let stored = phoenix_runtime::state().unwrap().storage_path("other");
   let source = r#"
      const { secrets, storage } = phoenix;
      const seen = storage.get("seen") || [];
      if (!seen.length) secrets.set("code", "kept");
      secrets.get("code").then(value => storage.set("seen", [...seen, value]));
      phoenix.onUnload(() => secrets.delete("code"));
   "#;
   let reads = |expected: &str| {
      app.wait_until("the active copy reading its secret", |_| {
         fs::read_to_string(&stored).is_ok_and(|text| text.contains(expected))
      });
   };
   phoenix_runtime::save_source("other", source.into()).unwrap();
   reads(r#"["kept"]"#);

   let broken = r#"
      for (let i = 0; i < 16; ++i) phoenix.secrets.set("code", "lost");
      throw new Error("failed start");
   "#;
   assert!(phoenix_runtime::save_source("other", broken.into()).is_err());
   reads(r#"["kept","kept"]"#);

   let delete = "phoenix.secrets.delete('code');";
   let result = phoenix_runtime::engine()
      .unwrap()
      .install("other", delete.into(), true, true, || {
         Err(phoenix_runtime::Error::Js("failed rename".into()))
      });
   assert!(result.is_err());
   reads(r#"["kept","kept","kept"]"#);

   phoenix_runtime::reload("other");
   reads(r#"["kept","kept","kept","kept"]"#);
});
