//! The Servers page: which server each account and new logins go to, the
//! custom servers beside the built-in ones, and the Spacebar tweaks.

use std::sync::PoisonError;

use phoenix_spacebar::page::{host, label};
pub use phoenix_spacebar::page::{Tweak, add_server};

use super::{Action, BtnSize, BtnVariant, Builder, RawDiv, UI_STATE};
use crate::{
   modal::ServerField,
   servers::{self, Identity, Server},
};

const FIELDS: [(&str, &str); 4] = [
   ("name", "Name"),
   ("api", "API"),
   ("gateway", "Gateway"),
   ("cdn", "CDN"),
];

#[derive(Clone)]
pub enum Press {
   Login(String),
   Expand(String),
   Remove(String),
   Unlink(u64),
   Add,
   Edit { key: String, field: &'static str },
}

pub fn tweak(tweak: Tweak, on: bool) {
   report(servers::update(|config| tweak.set(&mut config.tweaks, on)));
   if !matches!(tweak, Tweak::UploadLimit) {
      phoenix_ui_desktop::toast("Restart Discord to apply");
   }
}

fn tweaks(b: &Builder, root: RawDiv, routes: &servers::Routes) -> RawDiv {
   let root = b.push_div(
      root,
      b.text_block(
         "Spacebar Tweaks",
         "Changes to how Spacebar servers work in Discord. Discord accounts stay as they are.",
      ),
   );
   let mut card = b.card(8.0, 14.0, 8.0, 0.18);
   for (index, tweak) in Tweak::ALL.into_iter().enumerate() {
      if index > 0 {
         card = b.push_div(card, b.divider());
      }
      let (id, title, description) = tweak.text();
      card = b.push_div(
         card,
         b.switch_row(
            &format!("sunbird-servers-tweak-{id}"),
            title,
            Some(description),
            tweak.get(routes.tweaks()),
            Action::ServerTweak(tweak),
         ),
      );
   }
   b.push_div(root, card)
}

fn report(result: std::io::Result<()>) {
   if let Err(err) = result {
      log::warn!("servers: could not save servers.json: {err}");
      phoenix_ui_desktop::toast(&format!("Could not save: {err}"));
   }
}

pub fn activity(key: String, on: bool) {
   report(servers::update(|config| {
      if on == servers::activity_default(&key) {
         config.activities.remove(&key);
      } else {
         config.activities.insert(key, on);
      }
   }));
   phoenix_ui_desktop::toast("Restart Discord to apply");
}

fn activity_row(b: &Builder, key: &str, on: bool) -> RawDiv {
   b.switch_row(
      &format!("sunbird-servers-activity-{key}"),
      "Show Activity",
      Some("Shares your custom status and what you're playing. Turn it off if this server keeps disconnecting you."),
      on,
      Action::ServerActivity(key.to_owned()),
   )
}

pub fn press(press: Press) {
   match press {
      Press::Login(key) => {
         if key == "discord" {
            crate::bot_login::set(false);
         }
         report(servers::update(|config| config.login = Some(key)));
      },
      Press::Expand(key) => {
         let mut ui = UI_STATE.lock().unwrap_or_else(PoisonError::into_inner);
         ui.servers_open = if ui.servers_open.as_deref() == Some(key.as_str()) {
            None
         } else {
            Some(key)
         };
         ui.servers_confirm = None;
      },
      Press::Remove(key) => {
         let mut ui = UI_STATE.lock().unwrap_or_else(PoisonError::into_inner);
         if ui.servers_confirm.as_deref() != Some(key.as_str()) {
            ui.servers_confirm = Some(key);
            return;
         }
         ui.servers_confirm = None;
         ui.servers_open = None;
         drop(ui);
         report(servers::update(|config| config.remove_server(&key)));
      },
      Press::Unlink(id) => {
         report(servers::update(|config| config.unlink(&id.to_string())));
      },
      Press::Add => {
         crate::modal::open_server_editor(ServerField {
            key: "add".to_owned(),
            title: "Add a Server".to_owned(),
            initial: String::new(),
         });
      },
      Press::Edit { key, field } => {
         let routes = servers::routes();
         let Some(server) = routes.server(&key) else {
            return;
         };
         let initial = match field {
            "name" => label(&key, server),
            "api" => server.api.clone(),
            "gateway" => server.gateway.clone(),
            _ => server.cdn.clone().unwrap_or_default(),
         };
         let title = FIELDS
            .iter()
            .find(|(name, _)| *name == field)
            .map_or(field, |(_, title)| title);
         crate::modal::open_server_editor(ServerField {
            key: format!("{key}/{field}"),
            title: format!("{} {title}", label(&key, server)),
            initial,
         });
      },
   }
}

/// Saves one field of a custom server, `spec` being `key/field`.
pub fn edit_server(spec: &str, text: &str) -> Result<(), String> {
   let (key, field) = spec.rsplit_once('/').ok_or("Unknown field")?;
   let text = text.trim().trim_end_matches('/');
   let web = text.starts_with("https://") || text.starts_with("http://");
   let socket = text.starts_with("wss://") || text.starts_with("ws://");
   match field {
      "name" if text.is_empty() => return Err("Enter a name".to_owned()),
      "api" if !web => return Err("The API starts with https://".to_owned()),
      "gateway" if !socket => return Err("The gateway starts with wss://".to_owned()),
      "cdn" if !text.is_empty() && !web => return Err("The CDN starts with https://".to_owned()),
      _ => {},
   }
   let mut missing = false;
   servers::update(|config| {
      let Some(server) = config.custom.get_mut(key) else {
         missing = true;
         return;
      };
      let value = text.to_owned();
      server.edited |= field != "name";
      match field {
         "name" => server.name = Some(value),
         "api" => server.api = value,
         "gateway" => server.gateway = value,
         _ => server.cdn = (!value.is_empty()).then_some(value),
      }
   })
   .map_err(|err| format!("Could not save: {err}"))?;
   if missing {
      return Err("Only custom servers can be edited".to_owned());
   }
   Ok(())
}

fn status(b: &Builder, routes: &servers::Routes) -> RawDiv {
   let (title, subtitle) = match servers::viewing() {
      Some(Identity::Jwt(id) | Identity::Fluxer(id)) => {
         let key = routes
            .linked()
            .iter()
            .find(|(user, _)| *user == id)
            .map_or("spacebar", |(_, key)| key.as_str());
         routes.of_user(id).or_else(|| routes.home(id)).map_or_else(
            || {
               (
                  "Not connected".to_owned(),
                  format!("Account {id} is linked to no server, log in to it again"),
               )
            },
            |server| {
               (
                  format!("Connected to {}", label(key, server)),
                  format!("Account {id} · {}", host(&server.api)),
               )
            },
         )
      },
      Some(Identity::Discord) => ("Connected to Discord".to_owned(), "discord.com".to_owned()),
      _ => (
         "Not connected yet".to_owned(),
         "Open a channel to see which account is on screen".to_owned(),
      ),
   };
   let card = b.card(10.0, 16.0, 8.0, 0.20);
   b.push_div(card, b.text_block(&title, &subtitle))
}

fn logins(b: &Builder, root: RawDiv, routes: &servers::Routes) -> RawDiv {
   let mut root = b.push_div(
      root,
      b.text_block(
         "New Logins",
         "Where Add Account and logging in go. Accounts already added stay on their own server.",
      ),
   );
   let (choices, chosen) = routes.login_choices();
   let mut row = b.h_row(8.0, false);
   for (value, name) in choices {
      let variant = if value == chosen {
         BtnVariant::Primary
      } else {
         BtnVariant::Secondary
      };
      row = b.push_button(
         row,
         &format!("sunbird-servers-login-{value}"),
         &name,
         variant,
         BtnSize::Small,
         Action::Servers(Press::Login(value)),
      );
   }
   root = b.push_div(root, row);
   root
}

fn server_card(
   b: &Builder,
   key: &str,
   server: &Server,
   activity: bool,
   open: bool,
   confirm: bool,
) -> RawDiv {
   let mut card = b.card(8.0, 14.0, 8.0, 0.18);
   let name = label(key, server);
   if servers::is_builtin(key) {
      card = b.push_div(
         card,
         b.text_block(&name, &format!("{} · built in", host(&server.api))),
      );
      card = b.push_div(card, b.divider());
      return b.push_div(card, activity_row(b, key, activity));
   }
   card = b.push_div(
      card,
      b.action_row(
         &format!("sunbird-servers-open-{key}"),
         &name,
         host(&server.api),
         if open { "Done" } else { "Edit" },
         BtnVariant::Secondary,
         BtnSize::Small,
         Action::Servers(Press::Expand(key.to_owned())),
      ),
   );
   card = b.push_div(card, b.divider());
   card = b.push_div(card, activity_row(b, key, activity));
   if !open {
      return card;
   }
   card = b.push_div(card, b.divider());
   for (field, title) in FIELDS {
      let value = match field {
         "name" => name.clone(),
         "api" => server.api.clone(),
         "gateway" => server.gateway.clone(),
         _ => server.cdn.clone().unwrap_or_else(|| "not set".to_owned()),
      };
      card = b.push_div(
         card,
         b.action_row(
            &format!("sunbird-servers-{key}-{field}"),
            title,
            &value,
            "Edit",
            BtnVariant::Secondary,
            BtnSize::Small,
            Action::Servers(Press::Edit {
               key: key.to_owned(),
               field,
            }),
         ),
      );
   }
   b.push_div(
      card,
      b.action_row(
         &format!("sunbird-servers-remove-{key}"),
         "Remove Server",
         "Accounts on it can't connect until you log in to them again.",
         if confirm { "Confirm Remove" } else { "Remove" },
         BtnVariant::Critical,
         BtnSize::Small,
         Action::Servers(Press::Remove(key.to_owned())),
      ),
   )
}

fn accounts(b: &Builder, mut root: RawDiv, routes: &servers::Routes) -> RawDiv {
   root = b.push_div(
      root,
      b.text_block(
         "Accounts",
         "Accounts link themselves to the server they log in to. An unlinked account can't connect until you log in to it again.",
      ),
   );
   if routes.linked().is_empty() {
      return b.push_div(
         root,
         b.text_block("No linked accounts", "Log in to an account to link it."),
      );
   }
   let mut list = b.card(8.0, 14.0, 8.0, 0.18);
   for (index, (id, key)) in routes.linked().iter().enumerate() {
      if index > 0 {
         list = b.push_div(list, b.divider());
      }
      let server = routes
         .server(key)
         .map_or_else(|| key.clone(), |server| label(key, server));
      list = b.push_div(
         list,
         b.action_row(
            &format!("sunbird-servers-account-{id}"),
            &format!("Account {id}"),
            &server,
            "Unlink",
            BtnVariant::Secondary,
            BtnSize::Small,
            Action::Servers(Press::Unlink(*id)),
         ),
      );
   }
   b.push_div(root, list)
}

pub fn render(b: &Builder, mut root: RawDiv) -> RawDiv {
   let routes = servers::routes();
   let (open, confirm) = {
      let ui = UI_STATE.lock().unwrap_or_else(PoisonError::into_inner);
      (ui.servers_open.clone(), ui.servers_confirm.clone())
   };
   root = b.push_div(root, status(b, &routes));
   root = b.push_div(root, b.divider());
   root = logins(b, root, &routes);
   root = b.push_div(root, b.divider());
   root = b.push_div(
      root,
      b.text_block(
         "Servers",
         "Built-in servers and your own. Changes apply to the next request, no restart needed.",
      ),
   );
   for (key, server) in routes.servers() {
      root = b.push_div(
         root,
         server_card(
            b,
            key,
            server,
            routes.shows_activity(key),
            open.as_deref() == Some(key),
            confirm.as_deref() == Some(key),
         ),
      );
   }
   root = b.push_div(
      root,
      b.action_row(
         "sunbird-servers-add",
         "Add a Server",
         "Enter its address, like rory.server.spacebar.chat. Its endpoints are found for you.",
         "Add Server",
         BtnVariant::Primary,
         BtnSize::Small,
         Action::Servers(Press::Add),
      ),
   );
   root = b.push_div(root, b.divider());
   root = tweaks(b, root, &routes);
   root = b.push_div(root, b.divider());
   accounts(b, root, &routes)
}
