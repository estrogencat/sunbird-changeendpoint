//! Live stages, and who speaks in them.

use serde_json::{Map, Value, json};

use super::{Ask, Reply, Route, ok};
use crate::{
   Answer,
   convert::guild,
   json::{id, id_at, kept, text},
};

pub(super) const ROUTES: &[Route] = &[
   ("POST", "/stage-instances", |ask| live(ask, true)),
   ("GET", "/stage-instances/{id}", |ask| live(ask, false)),
   ("PATCH", "/stage-instances/{id}", |ask| live(ask, true)),
   ("DELETE", "/stage-instances/{id}", |ask| ask.same()),
   ("PATCH", "/guilds/{id}/voice-states/@me", speak),
   ("PATCH", "/guilds/{id}/voice-states/{id}", speak),
];

fn live(ask: &Ask, changes: bool) -> Reply {
   let wanted = &ask.call.body;
   let mut up = kept(wanted, &["topic", "send_start_notification"]);
   if let Some(channel) = id_at(wanted, "channel_id") {
      up.insert("channel_id".to_owned(), json!(channel.to_string()));
   }
   let held = ask.send(&ask.call.method, &ask.call.path, changes.then_some(&Value::Object(up)))?;
   guild::stage(&held).map(ok).ok_or_else(Answer::unknown)
}

/// A raised hand, an invite to speak or an answer to one.
fn speak(ask: &Ask) -> Reply {
   let wanted = &ask.call.body;
   let mut up = Map::new();
   if let Some(channel) = wanted.get("channel_id").and_then(id) {
      up.insert("channel_id".to_owned(), json!(channel.to_string()));
   }
   if let Some(suppress) = wanted.get("suppress").filter(|suppress| suppress.is_boolean()) {
      up.insert("suppress".to_owned(), suppress.clone());
   }
   if let Some(since) = wanted.get("request_to_speak_timestamp") {
      up.insert("request_to_speak_timestamp".to_owned(), json!(text(wanted, "request_to_speak_timestamp").filter(|_| !since.is_null())));
   }
   ask.send("PATCH", &ask.call.path, Some(&Value::Object(up)))?;
   Ok(Answer::empty())
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use crate::rest::testing::{Fake, call};

   #[test]
   fn runs_a_stage() {
      let stage = json!({
         "id": "70", "guild_id": "10", "channel_id": "17", "topic": "talk", "privacy_level": 2,
         "discoverable_disabled": true, "guild_scheduled_event_id": null,
      });
      let fake = Fake::new(&[
         ("POST /stage-instances", 200, stage.clone()),
         ("GET /stage-instances/17", 200, stage.clone()),
         ("PATCH /stage-instances/17", 200, stage.clone()),
      ]);
      let wanted = json!({ "channel_id": 17, "topic": "talk", "privacy_level": 1, "send_start_notification": false });
      assert_eq!(fake.serve(&call("POST", "/stage-instances", &wanted)).body, stage);
      // only one kind of privacy is taken, which goes without saying
      assert_eq!(fake.only().1, json!({ "channel_id": "17", "topic": "talk", "send_start_notification": false }));
      assert_eq!(fake.serve(&call("GET", "/stage-instances/17", &Value::Null)).status, 200);
      assert_eq!(fake.serve(&call("PATCH", "/stage-instances/17", &json!({ "topic": "new" }))).status, 200);
      assert_eq!(fake.serve(&call("DELETE", "/stage-instances/17", &Value::Null)).status, 204);
   }

   #[test]
   fn raises_a_hand() {
      let fake = Fake::new(&[]);
      let hand = json!({ "channel_id": "17", "suppress": null, "request_to_speak_timestamp": "2026-01-01T00:00:00.000Z" });
      assert_eq!(fake.serve(&call("PATCH", "/guilds/10/voice-states/@me", &hand)).status, 204);
      assert_eq!(fake.only().1, json!({ "channel_id": "17", "request_to_speak_timestamp": "2026-01-01T00:00:00.000Z" }));
      fake.serve(&call("PATCH", "/guilds/10/voice-states/2", &json!({ "channel_id": "17", "suppress": false })));
      assert_eq!(fake.asked()[1].1, json!({ "channel_id": "17", "suppress": false }));
      fake.serve(&call("PATCH", "/guilds/10/voice-states/@me", &json!({ "channel_id": "17", "request_to_speak_timestamp": null })));
      assert_eq!(fake.asked()[2].1["request_to_speak_timestamp"], Value::Null);
   }
}
