//! READY, which Fluxer sends in one piece and Phoenix wants in two.

use std::collections::HashSet;

use serde_json::{Map, Value, json};

use crate::{
   convert::{channel, guild, link, people, user},
   gateway::hidden,
   json::{id_at, items, text},
   settings,
   state::State,
   voice,
};

/// Whether Fluxer can't reach a server at the moment.
fn unreachable(guild: &Value) -> bool {
   guild.get("unavailable").and_then(Value::as_bool) == Some(true)
}

/// Lists that Phoenix gets elsewhere.
pub fn without_people(guild: &mut Value, lists: &[&str]) {
   if let Value::Object(guild) = guild {
      for list in lists {
         guild.insert((*list).to_owned(), json!([]));
      }
   }
}

/// The account's own member, by itself, as roles come from it.
fn own_member(guild: u64, me: Option<u64>, state: &State) -> Value {
   let held = state.guilds.get(&guild).map(|guild| &guild.me).filter(|member| member.is_object());
   let (Some(held), Some(me)) = (held, me) else {
      return json!([]);
   };
   let mut member = guild::member(held, state);
   if let Value::Object(member) = &mut member {
      member.insert("user_id".to_owned(), json!(me.to_string()));
   }
   json!([member])
}

/// The data of READY and of `READY_SUPPLEMENTAL` for Fluxer's `ready`, which
/// `state` already holds. `relay` is where Phoenix connects again.
#[must_use]
pub fn ready(ready: &Value, state: &State, relay: &str) -> (Value, Value) {
   let me = id_at(&state.me, "id");
   let (mut guilds, mut members, mut extras, mut nobody) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
   let mut talkers = Vec::new();
   let session = text(ready, "session_id").unwrap_or_default();
   for entry in items(ready, "guilds") {
      let mut there = Vec::new();
      let Some(key) = id_at(entry, "id") else {
         continue;
      };
      let name = key.to_string();
      if unreachable(entry) {
         if entry.get("unavailable_hidden").and_then(Value::as_bool) == Some(true) {
            continue;
         }
         guilds.push(json!({ "id": name, "unavailable": true }));
         members.push(json!([]));
         extras.push(json!({ "id": name }));
      } else {
         let mut whole = guild::full(entry, state);
         without_people(&mut whole, &["members", "presences", "voice_states"]);
         guilds.push(whole);
         members.push(own_member(key, me, state));
         let mut talking = voice::states(key, state, session);
         there.extend(talking.iter_mut().filter_map(|line| {
            let user = line["user_id"].clone();
            let mut member = line.as_object_mut()?.remove("member")?;
            member["user_id"] = user;
            Some(member)
         }));
         extras.push(json!({
            "id": name,
            "voice_states": talking,
            "activity_instances": [],
            "embedded_activities": [],
         }));
      }
      // these lists all go by the place of the server
      nobody.push(json!([]));
      talkers.push(Value::Array(there));
   }

   let mut out = filled();
   let mut put = |key: &str, value: Value| out.insert(key.to_owned(), value);
   put("user", user::me(ready.get("user").unwrap_or(&state.me)));
   put("users", Value::Array(users(ready, me)));
   put("guilds", Value::Array(guilds));
   put("merged_members", Value::Array(members));
   put(
      "private_channels",
      items(ready, "private_channels")
         .filter(|dm| id_at(dm, "id").is_some_and(|key| !hidden(key, state)))
         .filter_map(|dm| channel::channel(dm, state))
         .collect(),
   );
   put(
      "relationships",
      items(ready, "relationships")
         .filter(|one| id_at(one, "id").is_some())
         .map(|one| people::relationship(one, state))
         .collect(),
   );
   let links = || state.guilds.values().flat_map(|guild| guild.channels.values()).filter(|held| link::is_link(held));
   put("read_state", versioned(
      items(ready, "read_states")
         .filter(|read| {
            id_at(read, "id").is_some_and(|key| !hidden(key, state) && !state.channel(key).is_some_and(link::is_link))
         })
         .cloned()
         .chain(links().filter_map(link::seen))
         .filter_map(|read| people::read_state(&read))
         .collect(),
   ));
   put("user_guild_settings", versioned(items(ready, "user_guild_settings").map(people::guild_settings).collect()));
   if state.settings.is_object() {
      put("user_settings_proto", json!(settings::to_proto(&state.settings)));
   }
   put("notification_settings", json!({ "flags": state.notifications }));
   put("sessions", Value::Array(sessions(ready, session)));
   put("session_id", json!(session));
   put("resume_gateway_url", json!(relay));
   put("country_code", json!(text(ready, "country_code").unwrap_or("US")));
   put("auth_session_id_hash", json!(text(ready, "auth_session_id_hash").unwrap_or_default()));

   let mut friends = Vec::new();
   for presence in items(ready, "presences") {
      if let Value::Object(mut presence) = people::presence(presence, state) {
         presence.insert("processed_at_timestamp".to_owned(), json!(0));
         friends.push(Value::Object(presence));
      }
   }
   let mut more = Map::new();
   more.insert("guilds".to_owned(), Value::Array(extras));
   more.insert("merged_members".to_owned(), Value::Array(talkers));
   more.insert("merged_presences".to_owned(), json!({ "guilds": nobody, "friends": friends }));
   for empty in ["lazy_private_channels", "disclose", "game_invites"] {
      more.insert(empty.to_owned(), json!([]));
   }
   (Value::Object(out), Value::Object(more))
}

/// What Discord sends and Fluxer has nothing for.
fn filled() -> Map<String, Value> {
   let mut out = Map::new();
   for empty in [
      "_trace",
      "connected_accounts",
      "experiments",
      "game_relationships",
      "geo_ordered_rtc_regions",
      "guild_experiments",
      "guild_join_requests",
      "linked_users",
      "presences",
   ] {
      out.insert(empty.to_owned(), json!([]));
   }
   let rest = json!({
      "v": 9,
      "analytics_token": "",
      "api_code_version": 1,
      "consents": { "personalization": { "consented": false } },
      "friend_suggestion_count": 0,
      "session_type": "normal",
      "static_client_session_id": "",
      "tutorial": null,
   });
   if let Value::Object(rest) = rest {
      out.extend(rest);
   }
   out
}

fn versioned(entries: Vec<Value>) -> Value {
   let mut out = Map::new();
   out.insert("entries".to_owned(), Value::Array(entries));
   out.insert("partial".to_owned(), json!(false));
   out.insert("version".to_owned(), json!(1));
   Value::Object(out)
}

/// Everyone else that READY names, once each.
fn users(ready: &Value, me: Option<u64>) -> Vec<Value> {
   let mut seen: HashSet<u64> = me.into_iter().collect();
   items(ready, "users")
      .chain(items(ready, "private_channels").flat_map(|dm| items(dm, "recipients")))
      .chain(items(ready, "guilds").flat_map(|guild| items(guild, "voice_states")).filter_map(|line| {
         line.get("member")?.get("user")
      }))
      .filter(|one| one.get("username").is_some_and(Value::is_string))
      .filter(|one| id_at(one, "id").is_some_and(|key| seen.insert(key)))
      .map(user::user)
      .collect()
}

/// The account's sessions, with this one among them.
fn sessions(ready: &Value, own: &str) -> Vec<Value> {
   let mut sessions: Vec<Value> = items(ready, "sessions")
      .filter(|session| text(session, "session_id").is_some())
      .map(people::session)
      .collect();
   if !sessions.iter().any(|session| text(session, "session_id") == Some(own)) {
      sessions.push(people::session(&json!({ "session_id": own, "status": "online" })));
   }
   sessions
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use super::ready;
   use crate::state::State;

   fn payload() -> Value {
      json!({
         "version": 1,
         "session_id": "abc",
         "user": { "id": "1", "username": "me", "discriminator": "0001", "email": null, "flags": 0 },
         "users": [
            { "id": "1", "username": "me" },
            { "id": "2", "username": "two", "discriminator": "0002", "avatar": null },
            { "id": "2", "username": "two" },
            { "id": "3" },
         ],
         "guilds": [
            { "id": "30", "unavailable": true },
            { "id": "40", "unavailable": true, "unavailable_hidden": true },
            {
               "id": "10", "member_count": 3, "online_count": 1, "joined_at": "2026-01-01T00:00:00.000Z",
               "properties": { "id": "10", "name": "ten", "owner_id": "2" },
               "roles": [{ "id": "10", "name": "@everyone", "permissions": "1024" }],
               "channels": [
                  { "id": "11", "type": 0, "name": "general", "last_message_id": "5" },
                  { "id": "12", "type": 998, "name": "link", "url": "https://a.test" },
               ],
               "members": [
                  { "user": { "id": "2" }, "roles": [] },
                  { "user": { "id": "1" }, "roles": ["13"], "joined_at": "2026-01-01T00:00:00.000Z" },
               ],
               "emojis": [], "stickers": [], "presences": [],
               "voice_states": [{ "user_id": "2", "channel_id": "11" }],
            },
            { "no": "id" },
         ],
         "private_channels": [
            { "id": "20", "type": 1, "last_message_id": null, "recipients": [{ "id": "4", "username": "four" }] },
            { "id": "1", "type": 999, "last_message_id": null },
         ],
         "relationships": [{ "id": "2", "type": 1, "nickname": null }, { "type": 1 }],
         "presences": [{ "user": { "id": "2" }, "status": "online", "custom_status": null, "mobile": false, "afk": false }],
         "sessions": [{ "session_id": "all", "status": "online", "afk": false, "mobile": false }],
         "read_states": [
            { "id": "11", "mention_count": 0, "last_message_id": null, "last_pin_timestamp": null, "version": "7" },
            { "id": "1", "mention_count": 2, "last_message_id": "5", "version": "7" },
            { "id": "12", "mention_count": 0, "version": "7" },
            { "id": null },
         ],
         "user_guild_settings": [{ "guild_id": null, "channel_overrides": null }],
         "user_settings": null,
         "notes": {}, "pinned_dms": [], "rtc_regions": [], "webauthn_credentials": [], "country_code": null,
      })
   }

   fn both(payload: &Value) -> (Value, Value) {
      let mut state = State::default();
      state.apply("READY", payload);
      ready(payload, &state, "ws://127.0.0.1:1/g")
   }

   fn ids(list: &Value) -> Vec<&str> {
      list.as_array().unwrap().iter().map(|item| item["id"].as_str().unwrap()).collect()
   }

   #[test]
   fn servers_and_their_lists_line_up() {
      let (first, second) = both(&payload());
      assert_eq!(ids(&first["guilds"]), ["30", "10"]);
      assert_eq!(ids(&second["guilds"]), ["30", "10"]);
      assert_eq!(first["guilds"][0], json!({ "id": "30", "unavailable": true }));
      assert_eq!(first["merged_members"][0], json!([]));
      assert_eq!(first["merged_members"][1][0]["user_id"], "1");
      assert_eq!(first["merged_members"][1][0]["roles"], json!(["13"]));
      assert_eq!(first["merged_members"][1].as_array().unwrap().len(), 1);
      assert_eq!(second["merged_members"], json!([[], []]));
      assert_eq!(second["merged_presences"]["guilds"], json!([[], []]));
      assert_eq!(first["guilds"][1]["voice_states"], json!([]));
      assert_eq!(first["guilds"][1]["members"], json!([]));
   }

   #[test]
   fn names_everyone_else_once() {
      let (first, _) = both(&payload());
      assert_eq!(ids(&first["users"]), ["2", "4"]);
   }

   #[test]
   fn leaves_personal_notes_out() {
      let (first, _) = both(&payload());
      assert_eq!(ids(&first["private_channels"]), ["20"]);
      assert_eq!(ids(&first["read_state"]["entries"]), ["11", "12"]);
      // the one message in a link channel isn't news
      assert_eq!(first["read_state"]["entries"][1]["last_message_id"], "12");
      assert_eq!(first["read_state"]["partial"], false);
      assert_eq!(ids(&first["relationships"]), ["2"]);
   }

   #[test]
   fn has_what_phoenix_needs_to_come_back() {
      let (first, second) = both(&payload());
      assert_eq!(first["session_id"], "abc");
      assert_eq!(first["resume_gateway_url"], "ws://127.0.0.1:1/g");
      assert_eq!(first["country_code"], "US");
      assert!(first["sessions"].as_array().unwrap().iter().any(|session| session["session_id"] == "abc"));
      assert!(first.get("user_settings_proto").is_none() && first.get("notes").is_none());
      assert!(first.get("required_action").is_none());
      assert_eq!(second["merged_presences"]["friends"][0]["user"]["id"], "2");
   }

   #[test]
   fn survives_nearly_nothing() {
      let (first, second) = both(&json!({ "user": { "id": "1", "username": "me" }, "guilds": null, "users": null }));
      assert_eq!((&first["guilds"], &first["session_id"]), (&json!([]), &json!("")));
      assert_eq!(second["guilds"], json!([]));
   }
}
