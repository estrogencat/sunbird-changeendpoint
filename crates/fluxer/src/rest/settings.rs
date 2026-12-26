//! The account's settings and its notification settings.

use serde_json::{Value, json};

use super::{Ask, Reply, Route, favorites, ok, said};
use crate::{
   Answer,
   convert::people,
   favorites::replaced,
   json::{id_at, text},
   kept,
   settings::{
      KEPT,
      from_proto,
      laid_over,
      to_proto,
   },
};

pub(super) const ROUTES: &[Route] = &[
   ("GET", "/users/@me/settings-proto/1", |ask| Ok(wrapped(&to_proto(&settings(ask)?)))),
   ("PATCH", "/users/@me/settings-proto/1", edit),
   ("GET", "/users/@me/settings-proto/2", |ask| Ok(favorites::settings(ask))),
   ("PATCH", "/users/@me/settings-proto/2", favorites::edit),
   ("GET", "/users/@me/settings-proto/{id}", |ask| Ok(wrapped(&ask.with(|state| state.other(ask.id(0)).clone())))),
   ("PATCH", "/users/@me/settings-proto/{id}", |ask| Ok(edit_other(ask))),
   ("GET", "/users/@me/notification-settings", |ask| Ok(notifications(ask))),
   ("PATCH", "/users/@me/notification-settings", |ask| Ok(edit_notifications(ask))),
   ("PATCH", "/users/@me/guilds/settings", edit_servers),
   ("PATCH", "/users/@me/guilds/@me/settings", |ask| edit_server(ask, "@me", &ask.call.body).map(ok)),
   ("PATCH", "/users/@me/guilds/{id}/settings", |ask| edit_server(ask, ask.part(0), &ask.call.body).map(ok)),
];

pub(super) fn wrapped(proto: &str) -> Answer {
   ok(json!({ "settings": proto }))
}

/// Fluxer's settings, which READY brings.
fn settings(ask: &Ask) -> Result<Value, Answer> {
   let held = ask.state().settings.clone();
   if held.get("status").is_some() {
      return Ok(held);
   }
   let asked = ask.get("/users/@me/settings")?;
   Ok(ask.with(|state| {
      state.apply("USER_SETTINGS_UPDATE", &asked);
      state.settings.clone()
   }))
}

fn edit(ask: &Ask) -> Reply {
   let _editing = ask.account.editing();
   let held = settings(ask)?;
   let patch = text(&ask.call.body, "settings").unwrap_or_default();
   // the rest has no place at Fluxer
   let all = laid_over(&to_proto(&held), patch);
   // before the change, as word of it may come sooner than the answer
   let before = keep(ask, Some(json!(all)));
   let new = match from_proto(patch, &held).map(|change| ask.send("PATCH", "/users/@me/settings", Some(&change))) {
      Some(Err(refused)) => {
         keep(ask, before);
         return Err(refused);
      },
      Some(Ok(new)) => Some(new),
      None => None,
   };
   kept::write(ask.account.user, kept::MAIN, &all);
   Ok(wrapped(&ask.with(|state| {
      if let Some(new) = new.filter(Value::is_object) {
         state.apply("USER_SETTINGS_UPDATE", &new);
      }
      to_proto(&state.settings)
   })))
}

/// Swaps what is kept beside Fluxer's settings.
fn keep(ask: &Ask, all: Option<Value>) -> Option<Value> {
   ask.with(|state| {
      let settings = state.settings.as_object_mut()?;
      match all {
         Some(all) => settings.insert(KEPT.to_owned(), all),
         None => settings.remove(KEPT),
      }
   })
}

/// Settings of a kind that Fluxer doesn't have.
fn edit_other(ask: &Ask) -> Answer {
   let patch = text(&ask.call.body, "settings").unwrap_or_default();
   wrapped(&ask.with(|state| {
      let held = state.other(ask.id(0));
      if let Some(new) = replaced(held, patch) {
         *held = new;
         kept::write(ask.account.user, ask.id(0), held);
      }
      held.clone()
   }))
}

/// The account's own notification flags, which Fluxer doesn't have.
fn notifications(ask: &Ask) -> Answer {
   ok(json!({ "flags": ask.with(|state| state.notifications) }))
}

fn edit_notifications(ask: &Ask) -> Answer {
   if let Some(flags) = id_at(&ask.call.body, "flags") {
      ask.with(|state| state.notifications = flags);
      kept::write_notifications(ask.account.user, flags);
   }
   notifications(ask)
}

/// Changes the notification settings of a server, or of DMs for `@me`.
fn edit_server(ask: &Ask, server: &str, change: &Value) -> Result<Value, Answer> {
   let _editing = ask.account.editing();
   // Fluxer replaces the channels as a whole, so the others have to be known
   if ask.state().me.is_null() && change.get("channel_overrides").is_some() {
      return Err(said("Your settings haven't loaded yet. Try again in a moment."));
   }
   let held = ask.state().guild_settings.get(&server.parse().unwrap_or(0)).cloned();
   let up = people::guild_settings_up(change, held.as_ref());
   // nothing in it that Fluxer has
   if up.as_object().is_none_or(serde_json::Map::is_empty)
      && let Some(held) = &held
   {
      return Ok(people::guild_settings(held));
   }
   let new = ask.send("PATCH", &format!("/users/@me/guilds/{server}/settings"), Some(&up))?;
   ask.state().apply("USER_GUILD_SETTINGS_UPDATE", &new);
   Ok(people::guild_settings(&new))
}

/// Several servers at once, which Fluxer only takes one by one.
fn edit_servers(ask: &Ask) -> Reply {
   let mut done = Vec::new();
   let mut refused = None;
   for (server, change) in ask.call.body.get("guilds").and_then(Value::as_object).into_iter().flatten() {
      if server != "@me" && server.parse::<u64>().is_err() {
         continue;
      }
      match edit_server(ask, server, change) {
         Ok(new) => done.push(new),
         Err(answer) => refused = Some(answer),
      }
   }
   match refused {
      Some(answer) if done.is_empty() => Err(answer),
      _ => Ok(ok(Value::Array(done))),
   }
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use super::{KEPT, replaced};
   use crate::{
      rest::testing::{Fake, call},
      settings::proto::{Field, Message, from_base64, to_base64},
   };

   fn read(answer: &Value) -> Message {
      Message::read(&from_base64(answer["settings"].as_str().unwrap()).unwrap()).unwrap()
   }

   fn patch(number: u32, part: &Message) -> Value {
      json!({ "settings": to_base64(&Message(vec![(number, Field::Bytes(part.write()))]).write()) })
   }

   fn words(text: &str) -> Field {
      Message::wrapped(Field::Bytes(text.as_bytes().to_vec()))
   }

   #[test]
   fn gives_the_settings_ready_had() {
      let fake = Fake::new(&[]);
      let answer = fake.serve(&call("GET", "/users/@me/settings-proto/1", &Value::Null));
      let status = read(&answer.body).message(11).unwrap().message(1).unwrap();
      assert_eq!((status.text(1), fake.asked().len()), (Some("online"), 0));
      // before READY they have to be asked for
      let early = Fake::new(&[("GET /users/@me/settings", 200, json!({ "status": "dnd" }))]);
      early.account.state().settings = Value::Null;
      let answer = early.serve(&call("GET", "/users/@me/settings-proto/1", &Value::Null));
      assert_eq!(read(&answer.body).message(11).unwrap().message(1).unwrap().text(1), Some("dnd"));
   }

   #[test]
   fn saves_the_settings() {
      let fake = Fake::new(&[("PATCH /users/@me/settings", 200, json!({ "status": "idle", "theme": "dark", "locale": "de" }))]);
      let answer = fake.serve(&call("PATCH", "/users/@me/settings-proto/1", &patch(11, &Message(vec![(1, words("idle"))]))));
      assert_eq!(fake.only(), ("PATCH /users/@me/settings".to_owned(), json!({ "status": "idle" })));
      assert_eq!(read(&answer.body).message(11).unwrap().message(1).unwrap().text(1), Some("idle"));
      assert_eq!(fake.account.state().settings["status"], "idle");
      // something only Discord has stays here
      let own = Message(vec![(1, Field::Varint(5))]);
      fake.serve(&call("PATCH", "/users/@me/settings-proto/1", &patch(99, &own)));
      assert_eq!(fake.asked().len(), 1);
      let answer = fake.serve(&call("GET", "/users/@me/settings-proto/1", &Value::Null));
      assert_eq!(read(&answer.body).message(99).unwrap().number(1), Some(5));
   }

   #[test]
   fn changes_nothing_when_refused() {
      let fake = Fake::new(&[("PATCH /users/@me/settings", 400, json!({ "code": "INVALID_FORM_BODY" }))]);
      let answer = fake.serve(&call("PATCH", "/users/@me/settings-proto/1", &patch(11, &Message(vec![(1, words("idle"))]))));
      assert_eq!((answer.status, &fake.account.state().settings["status"]), (400, &json!("online")));
      assert!(fake.account.state().settings.get(KEPT).is_none());
      assert_eq!(fake.serve(&call("PATCH", "/users/@me/settings-proto/1", &json!({ "settings": "!" }))).status, 200);
   }

   #[test]
   fn mutes_nothing_it_does_not_know() {
      let fake = Fake::new(&[]);
      fake.account.state().me = Value::Null;
      let body = json!({ "channel_overrides": { "11": { "muted": true } } });
      let early = fake.serve(&call("PATCH", "/users/@me/guilds/10/settings", &body));
      assert_eq!((early.status, fake.asked().len()), (400, 0));
   }

   #[test]
   fn keeps_the_rest_here() {
      let fake = Fake::new(&[]);
      let path = "/users/@me/settings-proto/3";
      assert_eq!(fake.serve(&call("GET", path, &Value::Null)).body, json!({ "settings": "" }));
      let two = Message(vec![(1, Field::Fixed64(5)), (1, Field::Fixed64(6))]);
      fake.serve(&call("PATCH", path, &patch(3, &two)));
      fake.serve(&call("PATCH", path, &patch(5, &Message(vec![(1, Field::Varint(1))]))));
      let held = read(&fake.serve(&call("GET", path, &Value::Null)).body);
      assert_eq!((held.message(3).unwrap().fixed64s(1), held.message(1).unwrap().number(3)), (vec![5, 6], Some(2)));
      // the last one was taken out
      let held = read(&fake.serve(&call("PATCH", path, &patch(3, &Message::default()))).body);
      assert!(held.message(3).unwrap().fixed64s(1).is_empty() && held.has(5));
      assert_eq!(fake.serve(&call("GET", "/users/@me/settings-proto/4", &Value::Null)).body, json!({ "settings": "" }));
      assert_eq!(fake.asked().len(), 0);
      assert_eq!(replaced("", "not base64!"), None);
   }

   #[test]
   fn keeps_the_notification_flags() {
      let path = "/users/@me/notification-settings";
      let fake = Fake::new(&[]);
      let flags = |answer: crate::Answer| answer.body["flags"].clone();
      assert_eq!(flags(fake.serve(&call("GET", path, &Value::Null))), 0);
      assert_eq!(flags(fake.serve(&call("PATCH", path, &json!({ "flags": 16, "x": 1 })))), 16);
      // a change of nothing leaves them
      assert_eq!(flags(fake.serve(&call("PATCH", path, &json!({})))), 16);
      // neither does a new connection
      let ready = json!({ "user": { "id": "1", "username": "me" } });
      fake.account.state().apply("READY", &ready);
      assert_eq!(flags(fake.serve(&call("GET", path, &Value::Null))), 16);
      let told = crate::ready::ready(&ready, &fake.account.state(), "").0;
      assert_eq!(told["notification_settings"], json!({ "flags": 16 }));
      assert_eq!(fake.asked().len(), 0);
   }

   #[test]
   fn changes_notifications() {
      let new = json!({ "guild_id": "10", "muted": true, "version": 2, "channel_overrides": null });
      let dms = json!({ "guild_id": null, "muted": true, "channel_overrides": null });
      let fake = Fake::new(&[
         ("PATCH /users/@me/guilds/10/settings", 200, new),
         ("PATCH /users/@me/guilds/@me/settings", 200, dms),
         ("PATCH /users/@me/guilds/12/settings", 403, json!({ "code": "MISSING_ACCESS" })),
      ]);
      let change = json!({ "channel_overrides": { "11": { "muted": true } } });
      let out = fake.serve(&call("PATCH", "/users/@me/guilds/10/settings", &change));
      assert_eq!((&out.body["muted"], &out.body["channel_overrides"]), (&json!(true), &json!([])));
      assert_eq!(fake.only().1["channel_overrides"].as_object().unwrap().len(), 2);
      assert_eq!(fake.account.state().guild_settings[&10]["muted"], true);
      let out = fake.serve(&call("PATCH", "/users/@me/guilds/10/settings", &json!({ "notify_highlights": 1 })));
      assert_eq!((out.status, fake.asked().len()), (200, 1));
      let many = json!({ "guilds": { "10": { "muted": true }, "@me": { "muted": true }, "12": { "muted": true } } });
      let out = fake.serve(&call("PATCH", "/users/@me/guilds/settings", &many));
      assert_eq!((out.status, out.body.as_array().unwrap().len()), (200, 2));
      assert_eq!(fake.account.state().guild_settings[&0]["muted"], true);
      let only = json!({ "guilds": { "12": { "muted": true } } });
      assert_eq!(fake.serve(&call("PATCH", "/users/@me/guilds/settings", &only)).status, 403);
   }
}
