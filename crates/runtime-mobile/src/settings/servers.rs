//! The Servers page: where new logins go, the servers accounts can be on, and
//! what changes on Spacebar ones.

use phoenix_spacebar::{
   page::{
      self,
      Tweak,
   },
   servers::{
      self,
      Config,
      Kind,
   },
};

use crate::settings::{
   Field,
   ICON_UNINSTALL,
   Job,
   Press,
   WORKER,
   cards::{
      button,
      column,
      label,
      line,
   },
   rows::{
      InputKind,
      button_row,
      danger,
      section,
      select_row,
      switch_row,
      text_field,
      value_row,
   },
   settings,
   theme::Color,
   tree::Tree,
};

const ICON_LINK: &str = "res://ic_mana_link_plus";
/// The tweaks phones have. They pick their own upload limit.
const TWEAKS: [Tweak; 4] = [Tweak::Boosts, Tweak::Verified, Tweak::Claimed, Tweak::Announce];

/// The page. `removing` is the server whose removal was tapped once.
pub fn sections(status: Option<&(String, i64)>, removing: Option<&str>) -> Vec<Tree> {
   let routes = servers::routes();
   let (choices, chosen) = routes.login_choices();
   let mut logins: Vec<Tree> = choices
      .iter()
      .enumerate()
      .map(|(index, (key, name))| select_row(name, *key == chosen, Press::LoginServer(index)))
      .collect();
   logins.push(line(
      "Where Add Account and logging in go. Accounts already added stay on their own server.",
      Color::Muted.argb(),
   ));
   let mut out = vec![section("New logins", logins)];

   for (index, (key, server)) in routes.servers().enumerate() {
      let own = !servers::is_builtin(key);
      let host = page::host(&server.api);
      let mut rows = vec![value_row("Address", host)];
      if server.kind == Kind::Spacebar {
         rows.push(switch_row(
            None,
            "Show activity",
            Some("Shares your custom status and what you're playing. Turn it off if this server keeps disconnecting you."),
            routes.shows_activity(key),
            Press::ServerActivity(index),
            None,
         ));
      }
      if own {
         let sure = removing == Some(key);
         rows.push(danger(button_row(
            if sure { "Tap again to remove it" } else { "Remove server" },
            ICON_UNINSTALL,
            Some(Press::RemoveServer(index)),
            false,
         )));
         if sure {
            rows.push(line(
               "Accounts on it can't connect until you log in to them again.",
               Color::Error.argb(),
            ));
         }
      }
      out.push(section(&page::label(key, server), rows));
   }

   let mut add = vec![
      label("Add a server", 16.0, 700, Color::Text.argb()),
      text_field(Field::Server, Some(ICON_LINK), "rory.server.spacebar.chat", "", InputKind::Text),
      line("Enter the address of a Spacebar or Fluxer server. Everything else is found for you.", Color::Muted.argb()),
      button("Add server", Press::Submit(Field::Server)),
   ];
   if let Some((message, color)) = status {
      add.push(line(message, *color));
   }
   out.push(column(12.0, add));

   let tweaks = TWEAKS
      .into_iter()
      .enumerate()
      .map(|(index, tweak)| {
         let (_, title, description) = tweak.text();
         switch_row(
            None,
            title,
            Some(description),
            tweak.get(routes.tweaks()),
            Press::ServerTweak(index),
            None,
         )
      })
      .collect();
   out.push(section("Spacebar tweaks", tweaks));

   if !routes.linked().is_empty() {
      let accounts = routes
         .linked()
         .iter()
         .map(|(id, key)| {
            let name = routes.server(key).map_or_else(|| key.clone(), |server| page::label(key, server));
            value_row(&id.to_string(), &name)
         })
         .collect();
      out.push(section("Accounts", accounts));
   }
   out
}

fn save(change: impl FnOnce(&mut Config)) -> bool {
   match servers::update(change) {
      Ok(()) => true,
      Err(err) => {
         log::warn!("servers: could not save servers.json: {err}");
         phoenix_runtime::toast(&format!("Couldn't save: {err}"));
         false
      },
   }
}

/// The key of the server at `index` of the page.
fn key(index: usize) -> Option<String> {
   servers::routes().servers().nth(index).map(|(key, _)| key.to_owned())
}

pub fn log_in_at(index: usize) {
   let (choices, _) = servers::routes().login_choices();
   if let Some((key, _)) = choices.into_iter().nth(index) {
      save(|config| config.login = Some(key));
   }
}

pub fn toggle_activity(index: usize) {
   let Some(key) = key(index) else {
      return;
   };
   let on = !servers::routes().shows_activity(&key);
   let saved = save(|config| {
      if on == servers::activity_default(&key) {
         config.activities.remove(&key);
      } else {
         config.activities.insert(key, on);
      }
   });
   if saved {
      phoenix_runtime::toast("Restart Discord to apply");
   }
}

pub fn toggle_tweak(index: usize) {
   let Some(tweak) = TWEAKS.get(index) else {
      return;
   };
   let on = !tweak.get(servers::routes().tweaks());
   if save(|config| tweak.set(&mut config.tweaks, on)) {
      phoenix_runtime::toast("Restart Discord to apply");
   }
}

/// Removes the server at `index` on the second tap.
pub fn remove(index: usize) {
   let Some(key) = key(index) else {
      return;
   };
   let sure = {
      let mut state = settings();
      let sure = state.removing.as_ref() == Some(&key);
      state.removing = (!sure).then(|| key.clone());
      sure
   };
   if sure {
      save(|config| config.remove_server(&key));
   }
}

/// Finds the server at `address` and adds it, off the worker.
pub fn add(address: String) {
   status("Looking for the server...", Color::Muted);
   std::thread::spawn(move || {
      match page::add_server(&address) {
         Ok(name) => {
            status(&format!("Added {name}. Pick it under New logins to log in to it."), Color::String);
         },
         Err(err) => status(&err, Color::Error),
      }
      if let Some(worker) = WORKER.get() {
         let _ = worker.send(Job::Refresh);
      }
   });
}

fn status(text: &str, color: Color) {
   settings().server_status = Some((text.to_owned(), color.argb()));
}
