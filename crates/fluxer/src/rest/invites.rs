//! Invites.

use std::collections::HashSet;

use serde_json::{Map, Value, json};

use super::{Ask, Reply, Route, each, ok};
use crate::{
   convert::{guild, user},
   json::{id_at, items, text},
};

pub(super) const ROUTES: &[Route] = &[
   ("GET", "/invites/{word}", look),
   ("POST", "/invites/{word}", accept),
   ("DELETE", "/invites/{word}", delete),
   ("GET", "/channels/{id}/invites", list),
   ("POST", "/channels/{id}/invites", create),
   ("GET", "/guilds/{id}/invites", list),
];

/// Fluxer's link channels, which look like text channels to Phoenix.
const LINK: u64 = 998;
/// A week, the longest an invite lasts.
const WEEK: u64 = 7 * DAY;
const DAY: u64 = 24 * 60 * 60;

fn channel(held: &Value) -> Option<Value> {
   let kind = id_at(held, "type").unwrap_or(0);
   let mut out = json!({
      "id": id_at(held, "id")?.to_string(),
      "name": text(held, "name"),
      "type": if kind == LINK { 0 } else { kind },
   });
   let people: Vec<Value> = items(held, "recipients")
      .filter_map(|who| Some(json!({ "username": text(who, "username")? })))
      .collect();
   if !people.is_empty() {
      out["recipients"] = Value::Array(people);
   }
   Some(out)
}

/// An invite as Phoenix knows it.
fn invite(held: &Value) -> Value {
   let mut out = Map::new();
   let mut put = |key: &str, value: Value| out.insert(key.to_owned(), value);
   put("type", json!(id_at(held, "type").unwrap_or(0)));
   put("code", json!(text(held, "code").unwrap_or_default()));
   put("expires_at", json!(text(held, "expires_at")));
   put("flags", json!(0));
   if let Some(server) = held.get("guild").filter(|server| id_at(server, "id").is_some()) {
      let mut shown = guild::flat(server);
      for (key, value) in [("verification_level", 0), ("nsfw_level", 0)] {
         if shown.get(key).is_none() {
            shown[key] = json!(value);
         }
      }
      put("guild_id", shown["id"].clone());
      put("guild", shown);
   }
   if let Some(channel) = held.get("channel").and_then(channel) {
      put("channel", channel);
   }
   if let Some(who) = held.get("inviter").filter(|who| id_at(who, "id").is_some()) {
      put("inviter", user::user(who));
   }
   for (theirs, ours) in [
      ("member_count", "approximate_member_count"),
      ("presence_count", "approximate_presence_count"),
      ("uses", "uses"),
      ("max_uses", "max_uses"),
      ("max_age", "max_age"),
   ] {
      if let Some(count) = id_at(held, theirs) {
         put(ours, json!(count));
      }
   }
   if let Some(temporary) = held.get("temporary").and_then(Value::as_bool) {
      put("temporary", json!(temporary));
   }
   if let Some(made) = text(held, "created_at") {
      put("created_at", json!(made));
   }
   Value::Object(out)
}

fn look(ask: &Ask) -> Reply {
   Ok(ok(invite(&ask.get(&format!("/invites/{}", ask.part(0)))?)))
}

fn accept(ask: &Ask) -> Reply {
   // the gateway may tell of the server before the answer comes
   let before: HashSet<u64> = ask.state().guilds.keys().copied().collect();
   let mut joined = invite(&ask.send("POST", &format!("/invites/{}", ask.part(0)), None)?);
   let new = id_at(&joined, "guild_id").is_some_and(|guild| !before.contains(&guild));
   joined["new_member"] = json!(new);
   joined["show_verification_form"] = json!(false);
   Ok(ok(joined))
}

fn delete(ask: &Ask) -> Reply {
   // Phoenix gets the invite back, which Fluxer doesn't send
   ask.send("DELETE", &format!("/invites/{}", ask.part(0)), None)?;
   Ok(ok(json!({ "type": 0, "code": crate::json::unescape(ask.part(0)) })))
}

fn list(ask: &Ask) -> Reply {
   Ok(ok(each(&ask.get(&ask.call.path)?, invite)))
}

fn create(ask: &Ask) -> Reply {
   let body = &ask.call.body;
   let mut up = json!({
      "max_uses": id_at(body, "max_uses").unwrap_or(0).min(100),
      // leaving it out means a day to Discord, and forever to Fluxer
      "max_age": id_at(body, "max_age").unwrap_or(DAY).min(WEEK),
   });
   for key in ["unique", "temporary"] {
      if let Some(on) = body.get(key).and_then(Value::as_bool) {
         up[key] = json!(on);
      }
   }
   Ok(ok(invite(&ask.send("POST", &ask.call.path, Some(&up))?)))
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use crate::rest::testing::{Fake, call};

   fn held() -> Value {
      json!({
         "code": "aB3", "type": 0, "guild": { "id": "40", "name": "forty", "icon": null, "features": [], "badge_ids": [] },
         "channel": { "id": "41", "name": "x", "type": 998 }, "inviter": null, "member_count": 9, "presence_count": 4,
         "expires_at": null, "temporary": false,
      })
   }

   #[test]
   fn shows_an_invite() {
      let fake = Fake::new(&[("GET /invites/aB3", 200, held())]);
      let out = fake.serve(&call("GET", "/invites/aB3?with_counts=true&with_expiration=true", &Value::Null)).body;
      assert_eq!((&out["guild_id"], &out["guild"]["name"]), (&json!("40"), &json!("forty")));
      assert_eq!((&out["approximate_member_count"], &out["approximate_presence_count"]), (&json!(9), &json!(4)));
      assert_eq!((&out["channel"]["type"], &out["guild"]["verification_level"]), (&json!(0), &json!(0)));
      assert!(out.get("inviter").is_none() && out["guild"].get("badge_ids").is_none());
      let gone = Fake::new(&[("GET /invites/no", 404, json!({ "code": "UNKNOWN_INVITE", "message": "x" }))]);
      let answer = gone.serve(&call("GET", "/invites/no", &Value::Null));
      assert_eq!((answer.status, &answer.body["code"]), (404, &json!(10006)));
   }

   #[test]
   fn accepts_one() {
      let fake = Fake::new(&[("POST /invites/aB3", 200, held())]);
      let out = fake.serve(&call("POST", "/invites/aB3", &json!({ "session_id": "s" }))).body;
      assert_eq!((&out["new_member"], &out["show_verification_form"]), (&json!(true), &json!(false)));
      assert_eq!(fake.only().1, Value::Null);
   }

   #[test]
   fn creates_and_lists() {
      let mut made = held();
      made["uses"] = json!(0);
      made["created_at"] = json!("2026-01-01T00:00:00.000Z");
      let fake = Fake::new(&[("POST /channels/11/invites", 200, made.clone()), ("GET /guilds/10/invites", 200, json!([made]))]);
      let out = fake.serve(&call("POST", "/channels/11/invites", &json!({ "max_uses": 0, "target_type": null, "flags": 0 })));
      assert_eq!((out.status, &out.body["uses"]), (200, &json!(0)));
      assert_eq!(fake.only().1, json!({ "max_uses": 0, "max_age": 86400 }));
      let list = fake.serve(&call("GET", "/guilds/10/invites", &Value::Null));
      assert_eq!(list.body[0]["code"], "aB3");
      assert_eq!(fake.serve(&call("DELETE", "/invites/aB3", &Value::Null)).status, 200);
   }
}
