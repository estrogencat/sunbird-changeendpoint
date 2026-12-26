//! Messages, and what is in them.
//!
//! Only what Fluxer sent comes out, so a part of a message stays a part. Fields
//! are picked one by one and by type, as one wrong value loses the message.

mod answers;
mod content;
mod send;

use serde_json::{
   Map,
   Value,
   json,
};

use crate::{
   convert::{
      guild,
      thread,
      user,
   },
   json::{
      id,
      id_at,
      items,
   },
   state::State,
};

pub use answers::{
   film,
   gif_home,
   gif_locale,
   gif_share_up,
   gif_suggestions,
   gifs,
   not_ready,
   old_pins,
   picture,
   pins,
   search,
   search_up,
};
pub use send::{
   Multipart,
   SINGLE_UPLOAD_LIMIT,
   await_upload,
   edit_up,
   forget_upload,
   in_parts,
   lost_upload,
   message_up,
   remember_upload,
   too_big,
   uploads,
   uploads_up,
   waiting_upload,
};

/// Fluxer's mark for a stage that ended by itself, which Discord doesn't have.
const STAGE_ENDED: i64 = 1 << 24;
/// Discord's mark for a forward. Fluxer never sets it.
const HAS_SNAPSHOT: i64 = 1 << 14;
/// The type of a message that only Fluxer's own app makes.
const CLIENT_SYSTEM: u64 = 99;

/// What a field has to be for Phoenix to take it.
#[derive(Clone, Copy)]
enum Kind {
   Text,
   Bool,
   /// A whole number, not below zero.
   Count,
   /// The same, in 32 bits.
   Small,
   Id,
}

impl Kind {
   fn fits(self, value: &Value) -> bool {
      match self {
         Self::Text => value.is_string(),
         Self::Bool => value.is_boolean(),
         Self::Count => value.is_u64(),
         Self::Small => value.as_u64().is_some_and(|number| u32::try_from(number).is_ok()),
         Self::Id => id(value).is_some(),
      }
   }
}

/// The fields of `from` that are there and of the right kind.
fn picked(from: &Value, keys: &[(&str, Kind)]) -> Map<String, Value> {
   keys
      .iter()
      .filter_map(|(key, kind)| {
         let found = from.get(key).filter(|found| kind.fits(found))?;
         Some(((*key).to_owned(), found.clone()))
      })
      .collect()
}

/// The ids in a list, dropping what isn't one.
fn ids(list: &Value) -> Value {
   list.as_array().into_iter().flatten().filter(|item| id(item).is_some()).cloned().collect()
}

/// A message, or a part of one from `MESSAGE_UPDATE`.
#[must_use]
pub fn message(message: &Value, state: &State) -> Value {
   let mut out = shared(message);
   out.extend(picked(message, &[
      ("id", Kind::Id),
      ("channel_id", Kind::Id),
      ("guild_id", Kind::Id),
      ("webhook_id", Kind::Id),
      ("pinned", Kind::Bool),
      ("mention_everyone", Kind::Bool),
      ("tts", Kind::Bool),
      ("channel_type", Kind::Count),
   ]));
   if let Some(nonce) = message.get("nonce").filter(|nonce| nonce.is_string() || nonce.is_u64()) {
      out.insert("nonce".to_owned(), nonce.clone());
   }
   if let Some(author) = message.get("author").filter(|author| id_at(author, "id").is_some()) {
      out.insert("author".to_owned(), user::user(state.whole(author)));
   }
   if let Some(member) = message.get("member").filter(|member| member.is_object()) {
      let mut member = guild::member(member, state);
      // the author is already there
      if let Value::Object(member) = &mut member {
         member.remove("user");
         member.remove("user_id");
      }
      out.insert("member".to_owned(), member);
   }
   if message.get("mentions").is_some_and(Value::is_array) {
      out.insert("mentions".to_owned(), mentions(message, message, state));
   }
   if let Some(channels) = message.get("mention_channels").filter(|list| list.is_array()) {
      out.insert("mention_channels".to_owned(), mentioned_channels(channels, message, state));
   }
   if let Some(reactions) = message.get("reactions").and_then(Value::as_array) {
      out.insert("reactions".to_owned(), reactions.iter().filter_map(content::reaction).collect());
   }
   if let Some(reference) = message.get("message_reference").filter(|found| found.is_object()) {
      let reference = picked(reference, &[
         ("type", Kind::Small),
         ("message_id", Kind::Id),
         ("channel_id", Kind::Id),
         ("guild_id", Kind::Id),
      ]);
      out.insert("message_reference".to_owned(), Value::Object(reference));
   }
   // absent, null (the target is gone) and a message all mean something else
   match message.get("referenced_message") {
      Some(Value::Null) => {
         out.insert("referenced_message".to_owned(), Value::Null);
      },
      Some(target @ Value::Object(_)) => {
         out.insert("referenced_message".to_owned(), self::message(target, state));
      },
      _ => {},
   }
   if let Some(snapshots) = message.get("message_snapshots").and_then(Value::as_array) {
      let wrapped: Vec<Value> = snapshots
         .iter()
         .filter(|held| held.is_object())
         .map(|held| json!({ "message": snapshot(held, message, state) }))
         .collect();
      if !wrapped.is_empty()
         && let Some(flags) = out.get("flags").and_then(Value::as_i64)
      {
         out.insert("flags".to_owned(), json!(flags | HAS_SNAPSHOT));
      }
      out.insert("message_snapshots".to_owned(), Value::Array(wrapped));
   }
   if let Some(call) = message.get("call").filter(|call| call.is_object()) {
      out.insert("call".to_owned(), ongoing_or_past(call));
   }
   if let Some(poll) = message.get("poll").filter(|poll| poll.is_object()) {
      out.insert("poll".to_owned(), content::poll(poll));
   }
   if let Some(thread) = message.get("thread").and_then(|held| thread::thread(held, state)) {
      out.insert("thread".to_owned(), thread);
   }
   Value::Object(out)
}

/// The fields a message and the copy inside a forward both have.
fn shared(message: &Value) -> Map<String, Value> {
   let mut out = picked(message, &[("content", Kind::Text), ("timestamp", Kind::Text)]);
   if let Some(edited) = message.get("edited_timestamp").filter(|found| found.is_string() || found.is_null()) {
      out.insert("edited_timestamp".to_owned(), edited.clone());
   }
   if let Some(kind) = message.get("type").and_then(Value::as_u64) {
      out.insert("type".to_owned(), json!(if kind == CLIENT_SYSTEM { 0 } else { kind }));
   }
   if let Some(flags) = message.get("flags").and_then(Value::as_i64) {
      out.insert("flags".to_owned(), json!(flags & !STAGE_ENDED));
   }
   if let Some(roles) = message.get("mention_roles").filter(|list| list.is_array()) {
      out.insert("mention_roles".to_owned(), ids(roles));
   }
   if let Some(files) = message.get("attachments").and_then(Value::as_array) {
      out.insert("attachments".to_owned(), files.iter().filter_map(content::attachment).collect());
   }
   if let Some(embeds) = message.get("embeds").and_then(Value::as_array) {
      out.insert("embeds".to_owned(), embeds.iter().filter_map(content::embed).collect());
   }
   if let Some(stickers) = message.get("stickers").and_then(Value::as_array) {
      out.insert("sticker_items".to_owned(), stickers.iter().filter_map(content::sticker).collect());
   }
   out
}

/// The users `from` mentions. Forwards only name their ids, which `message`,
/// the one around it, or `state` may know.
fn mentions(from: &Value, message: &Value, state: &State) -> Value {
   items(from, "mentions")
      .filter_map(|mention| {
         if mention.get("username").is_some() {
            return id_at(mention, "id").map(|_| user::user(mention));
         }
         let wanted = id_at(mention, "id").or_else(|| id(mention))?;
         items(message, "users")
            .find(|listed| id_at(listed, "id") == Some(wanted))
            .or_else(|| state.user(wanted))
            .map(user::user)
      })
      .collect()
}

/// Discord names the server of every mentioned channel, so the ones whose
/// server isn't known are left out.
fn mentioned_channels(channels: &Value, message: &Value, state: &State) -> Value {
   channels
      .as_array()
      .into_iter()
      .flatten()
      .filter_map(|channel| {
         let held = state.guild_of(id_at(channel, "id")?).or_else(|| id_at(message, "guild_id"))?;
         let mut out = picked(channel, &[("id", Kind::Id), ("name", Kind::Text), ("type", Kind::Small)]);
         out.insert("guild_id".to_owned(), json!(held.to_string()));
         Some(Value::Object(out))
      })
      .collect()
}

/// A forwarded message, which Fluxer keeps flat and without empty lists.
fn snapshot(held: &Value, message: &Value, state: &State) -> Value {
   let mut out = shared(held);
   out.insert("mentions".to_owned(), mentions(held, message, state));
   for (key, empty) in [
      ("content", json!("")),
      ("type", json!(0)),
      ("flags", json!(0)),
      ("mention_roles", json!([])),
      ("attachments", json!([])),
      ("embeds", json!([])),
      ("components", json!([])),
   ] {
      out.entry(key).or_insert(empty);
   }
   Value::Object(out)
}

/// The `call` of a call message.
fn ongoing_or_past(call: &Value) -> Value {
   let mut out = Map::new();
   if let Some(joined) = call.get("participants").filter(|list| list.is_array()) {
      out.insert("participants".to_owned(), ids(joined));
   }
   if let Some(ended) = call.get("ended_timestamp").filter(|found| found.is_string() || found.is_null()) {
      out.insert("ended_timestamp".to_owned(), ended.clone());
   }
   Value::Object(out)
}

/// `MESSAGE_REACTION_ADD` and the other reaction dispatches.
#[must_use]
pub fn reaction(event: &Value, state: &State) -> Value {
   let mut out = picked(event, &[
      ("user_id", Kind::Id),
      ("channel_id", Kind::Id),
      ("message_id", Kind::Id),
      ("guild_id", Kind::Id),
   ]);
   if !out.contains_key("guild_id")
      && let Some(guild) = id_at(event, "channel_id").and_then(|channel| state.guild_of(channel))
   {
      out.insert("guild_id".to_owned(), json!(guild.to_string()));
   }
   if let Some(emoji) = event.get("emoji").and_then(content::emoji) {
      out.insert("emoji".to_owned(), emoji);
   }
   if let Some(member) = event.get("member").filter(|member| member.is_object()) {
      out.insert("member".to_owned(), guild::member(member, state));
   }
   // one person's reaction, not a clearing of them all
   if out.contains_key("user_id") {
      out.insert("burst".to_owned(), json!(false));
      out.insert("type".to_owned(), json!(0));
      out.insert("burst_colors".to_owned(), json!([]));
   }
   Value::Object(out)
}

#[cfg(test)]
mod tests {
   use serde_json::{
      Value,
      json,
   };

   use super::{
      message,
      reaction,
   };
   use crate::state::State;

   fn state() -> State {
      let mut state = State::default();
      state.apply("READY", &json!({
         "user": { "id": "1", "username": "me" },
         "users": [{ "id": "3", "username": "three", "discriminator": "0003" }],
         "guilds": [{ "id": "10", "channels": [{ "id": "11", "type": 0 }] }],
      }));
      state
   }

   fn full() -> Value {
      json!({
         "id": "100", "channel_id": "11", "type": 0, "flags": 0, "content": "hi",
         "timestamp": "2026-01-01T00:00:00.000Z", "edited_timestamp": null,
         "pinned": false, "mention_everyone": false, "tts": false,
         "author": { "id": "2", "username": "two", "discriminator": "0002", "global_name": null, "avatar": null },
         "mentions": [], "mention_roles": [], "attachments": [], "embeds": [], "stickers": [],
      })
   }

   #[test]
   fn keeps_a_message_whole() {
      let out = message(&full(), &state());
      assert_eq!((&out["id"], &out["content"]), (&json!("100"), &json!("hi")));
      assert_eq!(out.get("edited_timestamp"), Some(&Value::Null));
      assert_eq!(out["author"]["username"], "two");
      assert_eq!(out["sticker_items"], json!([]));
      assert!(out.get("stickers").is_none() && out.get("referenced_message").is_none());
   }

   #[test]
   fn leaves_a_part_a_part() {
      let out = message(&json!({ "id": "100", "channel_id": "11", "content": "new" }), &state());
      assert_eq!(out, json!({ "id": "100", "channel_id": "11", "content": "new" }));
   }

   #[test]
   fn drops_what_does_not_fit() {
      let mut sent = full();
      for (key, bad) in [
         ("content", json!(null)),
         ("pinned", json!(null)),
         ("tts", json!("false")),
         ("type", json!("0")),
         ("flags", json!(null)),
         ("mentions", json!(null)),
         ("attachments", json!(null)),
         ("embeds", json!({})),
         ("mention_roles", json!([null, "7", ""])),
         ("webhook_id", json!(null)),
         ("nonce", json!(null)),
         ("something_new", json!(1)),
      ] {
         sent[key] = bad;
      }
      let out = message(&sent, &state());
      for key in ["content", "pinned", "tts", "type", "flags", "mentions", "attachments", "embeds"] {
         assert!(out.get(key).is_none(), "{key}");
      }
      assert!(["webhook_id", "nonce", "something_new"].iter().all(|key| out.get(key).is_none()));
      assert_eq!(out["mention_roles"], json!(["7"]));
   }

   #[test]
   fn tells_the_three_kinds_of_reply_apart() {
      let mut sent = full();
      sent["type"] = json!(19);
      sent["message_reference"] = json!({ "channel_id": "11", "message_id": "99", "guild_id": null, "type": 0 });
      sent["referenced_message"] = Value::Null;
      let out = message(&sent, &state());
      assert_eq!(out.get("referenced_message"), Some(&Value::Null));
      assert_eq!(out["message_reference"], json!({ "channel_id": "11", "message_id": "99", "type": 0 }));
      sent["referenced_message"] = full();
      assert_eq!(message(&sent, &state())["referenced_message"]["content"], "hi");
   }

   #[test]
   fn wraps_a_forward() {
      let mut sent = full();
      sent["content"] = json!("");
      sent["users"] = json!([{ "id": "4", "username": "four" }]);
      sent["message_snapshots"] = json!([{
         "content": null, "timestamp": "2026-01-01T00:00:00.000Z", "type": 0, "flags": 16_777_220,
         "mentions": ["3", "4", "5"], "stickers": [{ "id": "8", "name": "s", "animated": true }],
      }]);
      let out = message(&sent, &state());
      let copy = &out["message_snapshots"][0]["message"];
      assert_eq!((&copy["content"], &copy["flags"]), (&json!(""), &json!(4)));
      assert_eq!(copy["mentions"].as_array().map(Vec::len), Some(2));
      assert_eq!(copy["mentions"][0]["username"], "three");
      assert_eq!(copy["sticker_items"], json!([{ "id": "8", "name": "s", "format_type": 4 }]));
      assert_eq!((&copy["attachments"], &copy["embeds"]), (&json!([]), &json!([])));
      assert_eq!(out["flags"], 1 << 14);
      assert!(out.get("users").is_none());
   }

   #[test]
   fn names_the_server_of_a_mentioned_channel() {
      let mut sent = full();
      sent["mention_channels"] =
         json!([{ "id": "11", "name": "general", "type": 0 }, { "id": "77", "name": "x", "type": 0 }]);
      let out = message(&sent, &state());
      assert_eq!(out["mention_channels"], json!([{ "id": "11", "name": "general", "type": 0, "guild_id": "10" }]));
   }

   #[test]
   fn keeps_nonce_and_calls() {
      let mut sent = full();
      sent["nonce"] = json!("1234");
      sent["type"] = json!(99);
      sent["call"] = json!({ "participants": ["1", null], "ended_timestamp": null });
      let out = message(&sent, &state());
      assert_eq!((&out["nonce"], &out["type"]), (&json!("1234"), &json!(0)));
      assert_eq!(out["call"], json!({ "participants": ["1"], "ended_timestamp": null }));
   }

   #[test]
   fn takes_guild_members_without_their_user() {
      let mut sent = full();
      sent["guild_id"] = json!("10");
      sent["member"] = json!({ "roles": ["12"], "joined_at": "2026-01-01T00:00:00.000Z", "user": { "id": "2" } });
      let out = message(&sent, &state());
      assert_eq!((&out["guild_id"], &out["member"]["roles"]), (&json!("10"), &json!(["12"])));
      assert!(out["member"].get("user").is_none() && out["member"].get("user_id").is_none());
   }

   #[test]
   fn finishes_reaction_events() {
      let event = json!({
         "user_id": "2", "channel_id": "11", "message_id": "100", "emoji": { "name": "x" }, "session_id": "s",
      });
      let out = reaction(&event, &state());
      assert_eq!(out["emoji"], json!({ "id": null, "name": "x" }));
      assert_eq!((&out["guild_id"], &out["type"], &out["burst"]), (&json!("10"), &json!(0), &json!(false)));
      assert!(out.get("session_id").is_none());
      let cleared = reaction(&json!({ "channel_id": "20", "message_id": "100" }), &state());
      assert_eq!(cleared, json!({ "channel_id": "20", "message_id": "100" }));
   }
}
