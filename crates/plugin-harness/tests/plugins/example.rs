use std::fs;

use phoenix_runtime::{
   MountSlot,
   discord::RequestAction,
};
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

/// Installs a JS plugin with the ipc id `example.<name>`.
fn join(name: &str, source: &str) -> Result<(), phoenix_runtime::Error> {
   phoenix_runtime::save_source(
      name,
      format!(
         "// @id example.{name}\n// @permissions ipc\nconst {{ ipc, storage }} = phoenix;\n{source}"
      ),
   )
}

/// Waits until `name` has stored `entry`, as its storage file spells it.
fn stores(app: &App, name: &str, entry: &str) {
   let stored = phoenix_runtime::state().unwrap().storage_path(name);
   app.wait_until(&format!("{name} storing {entry}"), |_| {
      fs::read_to_string(&stored).is_ok_and(|stored| stored.contains(entry))
   });
}

fn toasts(app: &App, text: &str) {
   app.wait_until(&format!("the toast {text}"), |app| {
      app.toasts().iter().any(|toast| toast == text)
   });
}

const GREETER: &str = r#"
   const example = { plugin: "sunbird.example", service: "greeter", version: "^1" };
   const greeter = ipc.register({
      name: "greeter",
      version: "1.4.0",
      access: ["sunbird.example"],
      events: ["greeted"],
      methods: {
         async greet(payload, caller) {
            greeter.publish("greeted", { payload });
            return `${payload} ${caller}`;
         },
      },
   });
"#;

scenario!(plugins_of_both_runtimes_use_each_others_services, |app| {
   let peer = format!(
      r#"{GREETER}
      storage.set("found", ipc.services().map(({{ plugin }}) => plugin));
      ipc.subscribe(example, "greeted", payload => storage.set("heard", payload));
      ipc.call(example, "greet", {{ from: "js" }}, undefined).then(answer => storage.set("answer", answer));
      ipc.call(example, "greet").catch(err => storage.set("refused", err.message));
      ipc.call({{ ...example, version: "^2" }}, "greet", 1)
         .catch(err => storage.set("mismatch", err.message));
      "#
   );
   join("peer", &peer).unwrap();
   stores(app, "peer", r#""found":["sunbird.example"]"#);
   stores(app, "peer", r#""heard":{"from":"js"}"#);
   stores(app, "peer", r#""answer":"hello example.peer""#);
   stores(app, "peer", r#""refused":"nothing to say""#);
   stores(app, "peer", r#""mismatch":"version-mismatch""#);
   toasts(app, "services of sunbird.example, example.peer");

   drop(app.command("example-greet", ""));
   toasts(app, r#""hi sunbird.example""#);
   toasts(app, r#"greeted {"payload":"hi"}"#);
});

scenario!(desktop_sends_run_typed_commands_and_hooks, |app| {
   if !app.host().desktop() {
      return;
   }
   let send = |text: &str| {
      let body = serde_json::json!({ "content": text }).to_string();
      phoenix_runtime_desktop::intercept_send_body("500", body.as_bytes())
   };
   let greeter = r#"
      ipc.register({
         name: "greeter", version: "1.0.0", access: "public", methods: { greet: () => "hi" },
      });
   "#;
   join("peer", greeter).unwrap();

   assert!(matches!(send("hello"), RequestAction::Pass));
   let RequestAction::Replace(body) = send("teh cat") else {
      panic!("onSend did not edit the message");
   };
   assert_eq!(body, br#"{"content":"the cat"}"#);
   // The command waits on the JS plugin, so the send must not hold the engine.
   assert!(matches!(send("/example-greet"), RequestAction::Drop));
   toasts(app, r#""hi""#);
});

scenario!(a_call_fails_when_the_other_plugin_does, |app| {
   let greet = |expected: &str| {
      drop(app.command("example-greet", ""));
      toasts(app, expected);
   };
   let greeter = |greet: &str| {
      let source = format!(
         r#"const held = [];
         ipc.register({{
            name: "greeter", version: "1.0.0", access: "public", methods: {{ greet() {{ {greet} }} }},
         }});"#
      );
      join("peer", &source).unwrap();
   };
   greet("failed: not-found");
   greeter("throw new Error('busy')");
   greet("failed: busy");
   greeter("return new Promise(resolve => held.push(resolve))");
   greet("failed: timeout");

   // A copy that fails to start leaves the last one serving.
   greeter("return 1");
   assert!(join("peer", "throw new Error('broken')").is_err());
   greet("1");
   let before = app.toasts().len();
   phoenix_runtime::uninstall("peer").unwrap();
   app.wait_until("word that the service is gone", |app| {
      app.toasts()[before..].iter().any(|toast| toast == "services of sunbird.example")
   });
});

/// Calls a service as Discord starts, before any wasm plugin has loaded.
const EARLY: &str = r#"// @id example.early
// @permissions ipc
const { ipc, storage } = phoenix;
ipc.register({
   name: "echo", version: "1.0.0", access: "public", methods: { echo: payload => payload },
});
ipc.call({ plugin: "example.early", service: "echo", version: "^1" }, "echo", "early")
   .then(answer => storage.set("answer", answer), err => storage.set("failed", err.message));
"#;

scenario!(js_plugins_call_each_other_while_discord_starts, scripts = &[("early", EARLY)], |app| {
   stores(app, "early", r#""answer":"early""#);
});

scenario!(js_plugins_follow_a_service_across_restarts, |app| {
   let listener = r#"
      const example = { plugin: "sunbird.example", service: "greeter", version: "^1" };
      let changes = 0;
      ipc.onServicesChange(() => { throw new Error("keeps no other handler from running"); });
      ipc.onServicesChange(() => {
         storage.set("seen", [++changes, ipc.services().length]);
         if (ipc.services().length) ipc.call(example, "greet", changes);
      });
      ipc.subscribe(example, "greeted", payload => storage.set("heard", payload));
   "#;
   join("listener", listener).unwrap();
   app.turn(false);
   stores(app, "listener", r#""seen":[1,0]"#);
   app.turn(true);
   stores(app, "listener", r#""seen":[2,1]"#);
   stores(app, "listener", r#""heard":2"#);
});

scenario!(js_calls_end_when_cancelled_or_when_the_account_changes, |app| {
   assert!(phoenix_runtime::account::current_user().is_some());
   let provider = r#"
      const held = [];
      const wait = () => new Promise(resolve => held.push(resolve));
      ipc.register({ name: "slow", version: "1.0.0", access: "public", methods: { wait } });
   "#;
   join("provider", provider).unwrap();
   let caller = r#"
      const slow = { plugin: "example.provider", service: "slow", version: "*" };
      const wait = key => {
         const call = ipc.call(slow, "wait", null, 60_000);
         call.catch(err => storage.set(key, err.message));
         return call;
      };
      wait("cancelled").cancel();
      wait("switched");
   "#;
   join("caller", caller).unwrap();
   stores(app, "caller", r#""cancelled":"cancelled""#);
   app.accounts(77, false);
   phoenix_runtime::account::nudge_now();
   stores(app, "caller", r#""switched":"cancelled""#);
});

scenario!(ipc_needs_an_id_no_other_plugin_has, |_app| {
   join("one", "ipc.services();").unwrap();
   let taken = "// @id example.one\n// @permissions ipc\n";
   assert!(phoenix_runtime::save_source("two", taken.to_owned()).is_err());
   let nameless = "// @permissions ipc\n";
   assert!(phoenix_runtime::save_source("two", nameless.to_owned()).is_err());
   let ungranted = "// @id example.two\nif (phoenix.ipc) throw new Error('ipc');";
   phoenix_runtime::save_source("two", ungranted.to_owned()).unwrap();
});
