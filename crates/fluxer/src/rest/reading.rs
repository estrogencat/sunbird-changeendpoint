//! What was read, and mentions.

use serde_json::{Map, Value, json};

use super::{Ask, Reply, Route, each, ok};
use crate::{
   Answer,
   convert::{link, message},
   json::{id, id_at, items},
};

pub(super) const ROUTES: &[Route] = &[
   ("POST", "/channels/{id}/messages/{id}/ack", read),
   ("DELETE", "/channels/{id}/messages/ack", |ask| ask.same()),
   ("POST", "/channels/{id}/pins/ack", |ask| ask.same()),
   ("POST", "/read-states/ack-bulk", read_many),
   ("POST", "/guilds/{id}/ack", read_server),
   ("GET", "/users/@me/mentions", mentions),
   ("DELETE", "/users/@me/mentions/{id}", |ask| ask.same()),
];

/// Whether `channel` only leads to a website, so Fluxer has nothing to mark.
fn leads_away(ask: &Ask, channel: u64) -> bool {
   ask.state().channel(channel).is_some_and(link::is_link)
}

fn read(ask: &Ask) -> Reply {
   if leads_away(ask, ask.id(0)) {
      return Ok(ok(json!({ "token": null })));
   }
   let mut up = Map::new();
   if let Some(count) = ask.call.body.get("mention_count").filter(|count| count.is_u64()) {
      up.insert("mention_count".to_owned(), count.clone());
   }
   if let Some(manual) = ask.call.body.get("manual").filter(|manual| manual.is_boolean()) {
      up.insert("manual".to_owned(), manual.clone());
   }
   ask.send("POST", &ask.call.path, Some(&Value::Object(up)))?;
   Ok(ok(json!({ "token": null })))
}

fn marked(ask: &Ask, marks: &[(u64, u64)]) -> Reply {
   let marks: Vec<_> = marks.iter().filter(|(channel, _)| !leads_away(ask, *channel)).collect();
   for some in marks.chunks(100) {
      let states: Vec<Value> = some
         .iter()
         .map(|(channel, message)| json!({ "channel_id": channel.to_string(), "message_id": message.to_string() }))
         .collect();
      ask.send("POST", "/read-states/ack-bulk", Some(&json!({ "read_states": states })))?;
   }
   Ok(Answer::empty())
}

fn read_many(ask: &Ask) -> Reply {
   let marks: Vec<(u64, u64)> = items(&ask.call.body, "read_states")
      // the others are about events and such, which only Discord has
      .filter(|state| id_at(state, "read_state_type").unwrap_or(0) == 0)
      .filter_map(|state| Some((id_at(state, "channel_id")?, id_at(state, "message_id")?)))
      .collect();
   marked(ask, &marks)
}

fn read_server(ask: &Ask) -> Reply {
   let marks: Vec<(u64, u64)> = ask
      .state()
      .guilds
      .get(&ask.id(0))
      .into_iter()
      .flat_map(|guild| {
         // threads one isn't in are never unread
         let joined = guild.threads.iter().filter(|(_, thread)| thread.get("member").is_some());
         guild.channels.iter().chain(joined)
      })
      .filter_map(|(channel, held)| Some((*channel, held.get("last_message_id").and_then(id)?)))
      .collect();
   marked(ask, &marks)
}

fn mentions(ask: &Ask) -> Reply {
   let mut query = ask.query(100, &["before", "roles", "everyone", "guild_id"]);
   // Fluxer only looks at the server when it isn't asked for all of them
   if ask.call.param("guild_id").is_some_and(|guild| !guild.is_empty()) {
      query.push_str("&guilds=false");
   }
   let list = ask.get(&format!("/users/@me/mentions{query}"))?;
   Ok(ok(ask.with(|state| each(&list, |held| message::message(held, state)))))
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use crate::rest::testing::{Fake, call};

   #[test]
   fn marks_as_read() {
      let fake = Fake::new(&[]);
      let body = json!({ "token": null, "manual": true, "mention_count": null, "last_viewed": 4, "flags": 1 });
      let answer = fake.serve(&call("POST", "/channels/11/messages/8/ack", &body));
      assert_eq!((answer.status, answer.body), (200, json!({ "token": null })));
      assert_eq!(fake.only(), ("POST /channels/11/messages/8/ack".to_owned(), json!({ "manual": true })));
   }

   #[test]
   fn marks_many() {
      let fake = Fake::new(&[]);
      let mut states: Vec<Value> =
         (1..=101).map(|id| json!({ "channel_id": id.to_string(), "message_id": "8", "read_state_type": 0 })).collect();
      states.push(json!({ "channel_id": "5", "message_id": "8", "read_state_type": 1 }));
      assert_eq!(fake.serve(&call("POST", "/read-states/ack-bulk", &json!({ "read_states": states }))).status, 204);
      let asked = fake.asked();
      assert_eq!((asked.len(), asked[1].1["read_states"].as_array().unwrap().len()), (2, 1));
      let none = json!({ "read_states": [{ "channel_id": "5", "message_id": "8", "read_state_type": 2 }] });
      assert_eq!(fake.serve(&call("POST", "/read-states/ack-bulk", &none)).status, 204);
      assert_eq!(fake.asked().len(), 2);
   }

   #[test]
   fn marks_a_server() {
      let fake = Fake::new(&[]);
      fake.serve(&call("POST", "/guilds/10/ack", &json!({})));
      assert_eq!(fake.only().1, json!({ "read_states": [{ "channel_id": "11", "message_id": "500" }] }));
   }

   #[test]
   fn lists_mentions() {
      let fake = Fake::new(&[("GET /users/@me/mentions?limit=25&roles=true&guild_id=10&guilds=false", 200, json!([{ "id": "8", "channel_id": "11" }]))]);
      let answer = fake.serve(&call("GET", "/users/@me/mentions?limit=25&roles=true&guild_id=10", &Value::Null));
      assert_eq!(answer.body[0]["id"], "8");
   }
}
