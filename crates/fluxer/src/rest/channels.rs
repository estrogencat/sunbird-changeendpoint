//! Channels, in servers and private ones.

use serde_json::{Value, json};

use super::{Ask, Reply, Route, ok, order, said};
use crate::{
   Answer,
   convert::channel::{channel, channel_up, overwrite_up},
   json::id_at,
};

pub(super) const ROUTES: &[Route] = &[
   ("GET", "/channels/{id}", |ask| shown(ask, "GET", &ask.call.path, None)),
   ("PATCH", "/channels/{id}", edit),
   ("DELETE", "/channels/{id}", delete),
   ("GET", "/guilds/{id}/channels", list),
   ("POST", "/guilds/{id}/channels", create),
   ("PATCH", "/guilds/{id}/channels", reorder),
   ("PUT", "/channels/{id}/permissions/{id}", overwrite),
   ("DELETE", "/channels/{id}/permissions/{id}", |ask| ask.same()),
   ("PUT", "/channels/{id}/recipients/{id}", |ask| ask.same()),
   ("DELETE", "/channels/{id}/recipients/{id}", |ask| ask.same()),
];

/// Asks for something that is answered with a channel.
fn shown(ask: &Ask, method: &str, path: &str, body: Option<&Value>) -> Reply {
   let held = ask.send(method, path, body)?;
   ask.with(|state| {
      // DMs and groups
      if matches!(id_at(&held, "type"), Some(1 | 3)) {
         state.apply("CHANNEL_UPDATE", &held);
      }
      channel(&held, state).map(ok).ok_or_else(Answer::unknown)
   })
}

fn edit(ask: &Ask) -> Reply {
   let change = ask.with(|state| {
      let held = state.channel(ask.id(0));
      let mut change = channel_up(&ask.call.body, held);
      // Phoenix says what applies in the end. Fluxer's own mark is either that
      // or as the category and server have it
      if let Value::Object(change) = &mut change
         && let Some(nsfw) = change.remove("nsfw")
         && held.and_then(|held| channel(held, state)).is_none_or(|shown| shown.get("nsfw") != Some(&nsfw))
      {
         change.insert("nsfw_override".to_owned(), nsfw);
      }
      change
   });
   shown(ask, "PATCH", &ask.call.path, Some(&change))
}

fn delete(ask: &Ask) -> Reply {
   // Discord answers with the channel, so it is looked up while it is known
   let gone = ask.with(|state| state.channel(ask.id(0)).and_then(|held| channel(held, state)));
   ask.send("DELETE", &format!("{}{}", ask.call.path, ask.query(1, &["silent"])), None)?;
   Ok(gone.map_or_else(Answer::empty, ok))
}

fn list(ask: &Ask) -> Reply {
   let list = ask.get(&ask.call.path)?;
   Ok(ok(ask.with(|state| list.as_array().into_iter().flatten().filter_map(|held| channel(held, state)).collect())))
}

fn create(ask: &Ask) -> Reply {
   let mut answer = shown(ask, "POST", &ask.call.path, Some(&channel_up(&ask.call.body, None)))?;
   answer.status = 201;
   Ok(answer)
}

fn reorder(ask: &Ask) -> Reply {
   let moves = ask
      .with(|state| state.guilds.get(&ask.id(0)).map(|guild| order::moves(&ask.call.body, &guild.channels)))
      .ok_or_else(|| said("This server hasn't loaded yet. Try again in a moment."))?;
   if !moves.is_empty() {
      ask.send("PATCH", &ask.call.path, Some(&Value::Array(moves)))?;
   }
   Ok(Answer::empty())
}

fn overwrite(ask: &Ask) -> Reply {
   let change = overwrite_up(&ask.call.body, ask.id(1), ask.state().channel(ask.id(0)));
   ask.send("PUT", &ask.call.path, Some(&json!(change)))?;
   Ok(Answer::empty())
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use crate::rest::testing::{Fake, call};

   #[test]
   fn creates_and_edits() {
      let made = json!({ "id": "16", "guild_id": "10", "type": 0, "name": "new", "position": 4, "nsfw_override": null, "nsfw": false });
      let fake = Fake::new(&[("POST /guilds/10/channels", 200, made.clone()), ("PATCH /channels/11", 200, made)]);
      let answer = fake.serve(&call("POST", "/guilds/10/channels", &json!({ "name": "new", "type": 0, "position": 3, "video_quality_mode": 1 })));
      assert_eq!((answer.status, &answer.body["name"], &answer.body["flags"]), (201, &json!("new"), &json!(0)));
      assert_eq!(fake.only().1, json!({ "name": "new", "type": 0 }));
      let answer = fake.serve(&call("PATCH", "/channels/11", &json!({ "topic": "x", "flags": 0 })));
      assert_eq!((answer.status, &fake.asked()[1].1), (200, &json!({ "topic": "x" })));
   }

   #[test]
   fn keeps_the_age_limit_of_the_category() {
      let held = json!({ "id": "11", "guild_id": "10", "type": 0, "name": "n" });
      let fake = Fake::new(&[("PATCH /channels/11", 200, held)]);
      fake.serve(&call("PATCH", "/channels/11", &json!({ "name": "n", "nsfw": false })));
      assert_eq!(fake.only().1, json!({ "name": "n" }));
      fake.serve(&call("PATCH", "/channels/11", &json!({ "nsfw": true })));
      assert_eq!(fake.asked()[1].1, json!({ "nsfw_override": true }));
   }

   #[test]
   fn closes_dms_and_deletes_channels() {
      let fake = Fake::new(&[]);
      let closed = fake.serve(&call("DELETE", "/channels/20?silent=false", &Value::Null));
      assert_eq!((closed.status, &closed.body["recipients"][0]["username"]), (200, &json!("two")));
      assert_eq!(fake.asked()[0].0, "DELETE /channels/20?silent=false");
      assert_eq!(fake.serve(&call("DELETE", "/channels/11", &Value::Null)).body["id"], "11");
      assert_eq!(fake.serve(&call("DELETE", "/channels/77", &Value::Null)).status, 204);
      let refused = Fake::new(&[("DELETE /channels/11", 403, json!({ "code": "MISSING_PERMISSIONS" }))]);
      assert_eq!(refused.serve(&call("DELETE", "/channels/11", &Value::Null)).status, 403);
   }

   #[test]
   fn reorders() {
      let fake = Fake::new(&[]);
      let body = json!([{ "id": "14", "position": 0 }, { "id": "11", "position": 1 }]);
      assert_eq!(fake.serve(&call("PATCH", "/guilds/10/channels", &body)).status, 204);
      let (what, sent) = fake.only();
      assert_eq!(what, "PATCH /guilds/10/channels");
      assert_eq!(sent.as_array().unwrap().len(), 1);
      // the order that is already there
      let same = json!([{ "id": "11", "position": 0 }, { "id": "14", "position": 1 }]);
      assert_eq!(fake.serve(&call("PATCH", "/guilds/10/channels", &same)).status, 204);
      assert_eq!(fake.asked().len(), 1);
      assert_eq!(fake.serve(&call("PATCH", "/guilds/99/channels", &body)).status, 400);
   }

   #[test]
   fn changes_overwrites_and_groups() {
      let group = json!({ "id": "21", "type": 3, "name": "g", "owner_id": "1", "recipients": [] });
      let fake = Fake::new(&[("PATCH /channels/21", 200, group)]);
      let body = json!({ "id": "12", "type": 0, "allow": "1024", "deny": "0" });
      assert_eq!(fake.serve(&call("PUT", "/channels/11/permissions/12", &body)).status, 204);
      assert_eq!(fake.only().1, json!({ "type": 0, "allow": "1024", "deny": "0" }));
      fake.serve(&call("PUT", "/channels/21/recipients/2", &json!({})));
      assert_eq!(fake.asked()[1].0, "PUT /channels/21/recipients/2");
      fake.serve(&call("PATCH", "/channels/21", &json!({ "name": "g" })));
      assert_eq!(fake.account.state().dms[&21]["name"], "g");
   }
}
