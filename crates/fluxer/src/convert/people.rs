//! The account's friends, statuses, read marks and notification settings.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use crate::{
   convert::{guild, user},
   json::{id_at, items, text},
   login::time,
   state::State,
};

/// Notification settings that are a plain on or off, the same on both sides.
const SWITCHES: [&str; 5] = ["muted", "mobile_push", "suppress_everyone", "suppress_roles", "hide_muted_channels"];

/// Discord keeps "which messages make it unread" in its flags, Fluxer apart:
/// the bits for "only mentions" and "all messages".
const SERVER_UNREADS: (u64, u64) = (1 << 12, 1 << 11);
const CHANNEL_UNREADS: (u64, u64) = (1 << 9, 1 << 10);

/// The channel flags about new forum posts, which both sides have alike.
const FORUM_FLAGS: u64 = 1 << 13 | 1 << 14;

/// A friend, block or request. Fluxer's may name its user only by id.
#[must_use]
pub fn relationship(relationship: &Value, state: &State) -> Value {
   let named = relationship.get("user");
   let who = id_at(relationship, "id").or_else(|| id_at(named?, "id"));
   let mut out = Map::new();
   if let Some(who) = who {
      put(&mut out, "id", who.to_string());
      put(&mut out, "user_id", who.to_string());
   }
   if let Some(kind) = number(relationship, "type").and_then(|kind| u8::try_from(kind).ok()) {
      put(&mut out, "type", kind);
   }
   let whole = named
      .map(|named| state.whole(named))
      .filter(|named| named.get("username").is_some())
      .or_else(|| state.user(who?));
   if let Some(whole) = whole {
      put(&mut out, "user", user::user(whole));
   }
   put(&mut out, "nickname", text(relationship, "nickname"));
   if let Some(since) = text(relationship, "since") {
      put(&mut out, "since", since);
   }
   // Phoenix drops every friend over one of these being null
   for never_null in ["is_spam_request", "is_stranger_request", "user_ignored"] {
      put(&mut out, never_null, false);
   }
   Value::Object(out)
}

/// A status, for `PRESENCE_UPDATE` and the friends in `READY_SUPPLEMENTAL`.
/// Holds both `user_id` and `user`.
#[must_use]
pub fn presence(presence: &Value, state: &State) -> Value {
   let named = presence.get("user");
   let who = named.and_then(|named| id_at(named, "id")).or_else(|| id_at(presence, "user_id"));
   let status = one_of(text(presence, "status"), &["online", "idle", "dnd"]).unwrap_or("offline");
   let mut out = Map::new();
   if let Some(who) = who {
      put(&mut out, "user_id", who.to_string());
      let user = match named {
         Some(named) if named.get("username").is_some() => user::user(named),
         _ => json!({ "id": who.to_string() }),
      };
      put(&mut out, "user", user);
   }
   if let Some(guild) = id_at(presence, "guild_id") {
      put(&mut out, "guild_id", guild.to_string());
   }
   let device = if flag(presence, "mobile") == Some(true) { "mobile" } else { "desktop" };
   let client = if status == "offline" { json!({}) } else { json!({ device: status }) };
   put(&mut out, "status", status);
   put(&mut out, "client_status", client);
   let custom = presence.get("custom_status").and_then(|custom| activity(custom, state));
   put(&mut out, "activities", Value::Array(custom.into_iter().collect()));
   Value::Object(out)
}

/// Phoenix's own status, for the gateway: `{status, afk}`. The custom one goes
/// over the settings, where it keeps the time it ends at.
/// `None` when it says nothing Fluxer takes.
#[must_use]
pub fn presence_up(presence: &Value) -> Option<Value> {
   // Fluxer closes the connection over a status it doesn't know
   let status = match text(presence, "status")? {
      known @ ("online" | "idle" | "dnd" | "invisible") => known,
      "offline" => "invisible",
      _ => return None,
   };
   let mut out = Map::new();
   put(&mut out, "status", status);
   put(&mut out, "afk", flag(presence, "afk").unwrap_or(false));
   Some(Value::Object(out))
}

/// One of the account's sessions, for READY and `SESSIONS_REPLACE`.
#[must_use]
pub fn session(session: &Value) -> Value {
   let name = text(session, "session_id").unwrap_or_default();
   let client = match (name, flag(session, "mobile")) {
      ("all", _) => "unknown",
      (_, Some(true)) => "mobile",
      _ => "desktop",
   };
   let status = one_of(text(session, "status"), &["online", "idle", "dnd", "invisible"]).unwrap_or("offline");
   let mut out = Map::new();
   put(&mut out, "session_id", name);
   put(&mut out, "status", status);
   put(&mut out, "activities", json!([]));
   put(&mut out, "client_info", json!({ "client": client, "os": "unknown", "version": 0 }));
   if let Some(active) = flag(session, "active") {
      put(&mut out, "active", active);
   }
   Value::Object(out)
}

/// Up to where a channel was read, or `None` when it has no channel.
#[must_use]
pub fn read_state(state: &Value) -> Option<Value> {
   let channel = id_at(state, "id")?;
   let mentions = number(state, "mention_count").map_or(0, |count| u32::try_from(count).unwrap_or(u32::MAX));
   let mut out = Map::new();
   put(&mut out, "id", channel.to_string());
   put(&mut out, "last_message_id", id_at(state, "last_message_id").unwrap_or(0).to_string());
   put(&mut out, "mention_count", mentions);
   put(&mut out, "flags", number(state, "flags").unwrap_or(0));
   if let Some(pinned) = text(state, "last_pin_timestamp") {
      put(&mut out, "last_pin_timestamp", pinned);
   }
   Some(Value::Object(out))
}

/// A server's notification settings, or those of DMs.
#[must_use]
pub fn guild_settings(settings: &Value) -> Value {
   let mut out = Map::new();
   // anything but an id or null here would lose all of READY
   put(&mut out, "guild_id", id_at(settings, "guild_id").map(|guild| guild.to_string()));
   copy_switches(&mut out, settings, &SWITCHES);
   copy_level(&mut out, settings);
   put(&mut out, "mute_config", mute(settings.get("mute_config")));
   let overrides = entries(settings.get("channel_overrides")).into_iter().map(|(channel, entry)| {
      let mut out = Map::new();
      put(&mut out, "channel_id", channel.to_string());
      copy_switches(&mut out, entry, &["muted", "collapsed"]);
      copy_level(&mut out, entry);
      put(&mut out, "mute_config", mute(entry.get("mute_config")));
      put(&mut out, "flags", number(entry, "flags").unwrap_or(0) | unread_flags(entry, CHANNEL_UNREADS));
      Value::Object(out)
   });
   put(&mut out, "channel_overrides", Value::Array(overrides.collect()));
   put(&mut out, "flags", number(settings, "flags").unwrap_or(0) | unread_flags(settings, SERVER_UNREADS));
   if let Some(version) = number(settings, "version").and_then(|version| i64::try_from(version).ok()) {
      put(&mut out, "version", version);
   }
   put(&mut out, "notify_highlights", 0);
   put(&mut out, "mute_scheduled_events", false);
   Value::Object(out)
}

/// A change to those. Fluxer replaces all channels at once, so `held`, its
/// current ones, fill in what `change` leaves out.
#[must_use]
pub fn guild_settings_up(change: &Value, held: Option<&Value>) -> Value {
   let mut out = Map::new();
   copy_switches(&mut out, change, &SWITCHES);
   copy_level(&mut out, change);
   if let Some(muted) = change.get("mute_config") {
      put(&mut out, "mute_config", mute(Some(muted)));
   }
   if let Some(flags) = number(change, "flags") {
      put(&mut out, "unread_badges", unread_badges(flags, SERVER_UNREADS));
   }
   match change.get("channel_overrides") {
      None => {},
      Some(Value::Null) => put(&mut out, "channel_overrides", Value::Null),
      Some(changed) => put(&mut out, "channel_overrides", overrides_up(changed, held)),
   }
   Value::Object(out)
}

/// Someone's profile, for `GET /users/{id}/profile`.
#[must_use]
pub fn profile(profile: &Value, state: &State) -> Value {
   let null = Value::Null;
   let about = profile.get("user_profile").unwrap_or(&null);
   let mut who = user::user(state.whole(profile.get("user").unwrap_or(&null)));
   if let Value::Object(who) = &mut who {
      put(who, "bio", text(about, "bio").unwrap_or_default());
      put(who, "banner", text(about, "banner"));
      put(who, "accent_color", color(about, "accent_color"));
   }
   let premium = number(profile, "premium_type").is_some_and(|kind| kind > 0);
   let mut out = Map::new();
   put(&mut out, "user", who);
   put(&mut out, "user_profile", metadata(about));
   put(&mut out, "badges", json!([]));
   put(&mut out, "connected_accounts", json!([]));
   put(&mut out, "premium_type", if premium { 2 } else { 0 });
   put(&mut out, "premium_since", text(profile, "premium_since"));
   put(&mut out, "premium_guild_since", Value::Null);
   if profile.get("mutual_guilds").is_some_and(Value::is_array) {
      let guilds = items(profile, "mutual_guilds")
         .filter_map(|guild| Some(json!({ "id": id_at(guild, "id")?.to_string(), "nick": text(guild, "nick") })));
      put(&mut out, "mutual_guilds", Value::Array(guilds.collect()));
   }
   if profile.get("mutual_friends").is_some_and(Value::is_array) {
      let friends: Vec<Value> = items(profile, "mutual_friends")
         .filter(|friend| id_at(friend, "id").is_some())
         .map(|friend| user::user(state.whole(friend)))
         .collect();
      put(&mut out, "mutual_friends_count", friends.len());
      put(&mut out, "mutual_friends", Value::Array(friends));
   }
   if let Some(member) = profile.get("guild_member").filter(|member| member.is_object()) {
      put(&mut out, "guild_member", guild::member(member, state));
   }
   if let Some(own) = profile.get("guild_member_profile").filter(|own| own.is_object()) {
      let mut shown = metadata(own);
      let guild = id_at(own, "guild_id").or_else(|| id_at(profile.get("guild_member")?, "guild_id"));
      if let Some(guild) = guild {
         shown["guild_id"] = json!(guild.to_string());
      }
      put(&mut out, "guild_member_profile", shown);
   }
   Value::Object(out)
}

fn put(out: &mut Map<String, Value>, key: &str, value: impl Into<Value>) {
   out.insert(key.to_owned(), value.into());
}

/// `said` when it is one of `known`.
fn one_of<'a>(said: Option<&'a str>, known: &[&str]) -> Option<&'a str> {
   said.filter(|said| known.contains(said))
}

/// A number, which may come as a string.
fn number(value: &Value, key: &str) -> Option<u64> {
   id_at(value, key)
}

fn flag(value: &Value, key: &str) -> Option<bool> {
   value.get(key)?.as_bool()
}

fn color(value: &Value, key: &str) -> Option<u32> {
   u32::try_from(number(value, key)?).ok()
}

/// What a profile says about its owner.
fn metadata(about: &Value) -> Value {
   json!({
      "bio": text(about, "bio").unwrap_or_default(),
      "pronouns": text(about, "pronouns").unwrap_or_default(),
      "accent_color": color(about, "accent_color"),
      "banner": text(about, "banner"),
   })
}

/// A custom status as the activity Discord shows it as.
fn activity(custom: &Value, state: &State) -> Option<Value> {
   let expired = text(custom, "expires_at")
      .and_then(time::unix_ms)
      .is_some_and(|until| until <= time::now_ms());
   if expired {
      return None;
   }
   let said = text(custom, "text").filter(|said| !said.is_empty());
   let custom_emoji = id_at(custom, "emoji_id");
   let name = text(custom, "emoji_name")
      .filter(|name| !name.is_empty())
      .or_else(|| emoji_name(state, custom_emoji?));
   if said.is_none() && name.is_none() {
      return None;
   }
   let mut out = Map::new();
   put(&mut out, "id", "custom");
   put(&mut out, "name", "Custom Status");
   put(&mut out, "type", 4);
   if let Some(said) = said {
      put(&mut out, "state", said);
   }
   if let Some(name) = name {
      let mut emoji = json!({ "name": name, "animated": flag(custom, "emoji_animated").unwrap_or(false) });
      if let Some(custom_emoji) = custom_emoji {
         emoji["id"] = json!(custom_emoji.to_string());
      }
      put(&mut out, "emoji", emoji);
   }
   Some(Value::Object(out))
}

fn emoji_name(state: &State, emoji: u64) -> Option<&str> {
   state
      .guilds
      .values()
      .flat_map(|guild| &guild.emojis)
      .find(|held| id_at(held, "id") == Some(emoji))
      .and_then(|held| text(held, "name"))
}

fn copy_switches(out: &mut Map<String, Value>, from: &Value, keys: &[&str]) {
   for key in keys {
      if let Some(on) = flag(from, key) {
         put(out, key, on);
      }
   }
}

/// 0 all, 1 mentions, 2 nothing, 3 as the server.
fn level(from: &Value) -> Option<u64> {
   number(from, "message_notifications").filter(|level| *level <= 3)
}

fn copy_level(out: &mut Map<String, Value>, from: &Value) {
   if let Some(level) = level(from) {
      put(out, "message_notifications", level);
   }
}

#[must_use]
pub fn mute(config: Option<&Value>) -> Value {
   let Some(config) = config.filter(|config| config.is_object()) else {
      return Value::Null;
   };
   let window = config
      .get("selected_time_window")
      .and_then(|window| window.as_i64().or_else(|| window.as_str()?.parse().ok()));
   json!({ "end_time": text(config, "end_time"), "selected_time_window": window.unwrap_or(-1) })
}

fn unread_flags(entry: &Value, (mentions, all): (u64, u64)) -> u64 {
   match number(entry, "unread_badges") {
      Some(0) => all,
      Some(1) => mentions,
      _ => 0,
   }
}

fn unread_badges(flags: u64, (mentions, all): (u64, u64)) -> Value {
   if flags & mentions != 0 {
      json!(1)
   } else if flags & all != 0 {
      json!(0)
   } else {
      Value::Null
   }
}

/// Channel overrides by channel, from a map or a list.
fn entries(overrides: Option<&Value>) -> Vec<(u64, &Value)> {
   match overrides {
      Some(Value::Object(map)) => map
         .iter()
         .filter_map(|(channel, entry)| Some((channel.parse().ok()?, entry)))
         .collect(),
      Some(Value::Array(list)) => list
         .iter()
         .filter_map(|entry| Some((id_at(entry, "channel_id")?, entry)))
         .collect(),
      _ => Vec::new(),
   }
}

/// All of the account's channel overrides with `changed` worked in, each with
/// the three fields Fluxer insists on.
fn overrides_up(changed: &Value, held: Option<&Value>) -> Value {
   // `held` may be the server's whole settings or only the overrides in them
   let held = held.and_then(|held| held.get("channel_overrides").or(Some(held)));
   let mut all: BTreeMap<u64, Map<String, Value>> = BTreeMap::new();
   for (channel, entry) in entries(held).into_iter().filter(|(_, entry)| entry.is_object()) {
      let mut own = Map::new();
      copy_switches(&mut own, entry, &["muted", "collapsed"]);
      copy_level(&mut own, entry);
      if let Some(muted) = entry.get("mute_config").filter(|muted| muted.is_object()) {
         put(&mut own, "mute_config", mute(Some(muted)));
      }
      if let Some(badges) = number(entry, "unread_badges") {
         put(&mut own, "unread_badges", badges);
      }
      if let Some(flags) = number(entry, "flags") {
         put(&mut own, "flags", flags);
      }
      all.insert(channel, own);
   }
   for (channel, entry) in entries(Some(changed)) {
      if !entry.is_object() {
         all.remove(&channel);
         continue;
      }
      let own = all.entry(channel).or_default();
      copy_switches(own, entry, &["muted", "collapsed"]);
      copy_level(own, entry);
      if let Some(muted) = entry.get("mute_config") {
         put(own, "mute_config", mute(Some(muted)));
      }
      if let Some(flags) = number(entry, "flags") {
         put(own, "unread_badges", unread_badges(flags, CHANNEL_UNREADS));
         put(own, "flags", flags & FORUM_FLAGS);
      }
   }
   let all = all.into_iter().map(|(channel, mut own)| {
      own.entry("collapsed").or_insert_with(|| json!(false));
      own.entry("muted").or_insert_with(|| json!(false));
      own.entry("message_notifications").or_insert_with(|| json!(3));
      (channel.to_string(), Value::Object(own))
   });
   Value::Object(all.collect())
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use super::{
      guild_settings,
      guild_settings_up,
      presence,
      presence_up,
      profile,
      read_state,
      relationship,
      session,
   };
   use crate::state::State;

   fn state() -> State {
      let mut state = State::default();
      state.apply("READY", &json!({
         "user": { "id": "1", "username": "me" },
         "users": [{ "id": "2", "username": "two", "discriminator": "0002", "avatar": null }],
         "guilds": [{ "id": "10", "emojis": [{ "id": "50", "name": "blob" }] }],
      }));
      state
   }

   #[test]
   fn gives_a_relationship_its_user() {
      let out = relationship(&json!({ "id": "2", "type": 1, "nickname": null, "since": "2026-01-01T00:00:00.000Z",
         "share_voice_activity": false }), &state());
      assert_eq!((&out["id"], &out["user_id"], &out["type"]), (&json!("2"), &json!("2"), &json!(1)));
      assert_eq!(out["user"]["username"], "two");
      assert_eq!(out["nickname"], Value::Null);
      assert_eq!(out["since"], "2026-01-01T00:00:00.000Z");
      for never_null in ["is_spam_request", "is_stranger_request", "user_ignored"] {
         assert_eq!(out[never_null], false);
      }
      assert!(out.get("share_voice_activity").is_none() && out.get("stranger_request").is_none());
   }

   #[test]
   fn leaves_out_what_a_relationship_lacks() {
      let out = relationship(&json!({ "id": 99, "type": "3", "since": null }), &state());
      assert_eq!((&out["id"], &out["type"]), (&json!("99"), &json!(3)));
      assert!(out.get("user").is_none() && out.get("since").is_none());
      let odd = relationship(&json!({ "id": "2", "type": 4000, "user": { "id": "2" } }), &state());
      assert!(odd.get("type").is_none());
      assert_eq!(odd["user"]["username"], "two");
   }

   #[test]
   fn shows_a_status() {
      let out = presence(&json!({
         "user": { "id": "2" }, "status": "idle", "mobile": true, "afk": false,
         "custom_status": { "text": "hi", "emoji_id": "50", "expires_at": null },
      }), &state());
      assert_eq!((&out["user_id"], &out["user"]), (&json!("2"), &json!({ "id": "2" })));
      assert_eq!(out["client_status"], json!({ "mobile": "idle" }));
      assert_eq!(out["activities"][0]["type"], 4);
      assert_eq!(out["activities"][0]["state"], "hi");
      assert_eq!(out["activities"][0]["emoji"], json!({ "name": "blob", "id": "50", "animated": false }));
      assert!(out.get("mobile").is_none() && out.get("custom_status").is_none() && out.get("guild_id").is_none());
   }

   #[test]
   fn shows_who_is_away() {
      for status in [json!("invisible"), json!("offline"), json!(null), json!(7)] {
         let out = presence(&json!({ "user_id": "2", "status": status, "custom_status": null }), &state());
         assert_eq!((&out["status"], &out["client_status"]), (&json!("offline"), &json!({})));
         assert_eq!(out["activities"], json!([]));
      }
      let gone = presence(&json!({ "user": { "id": "2", "username": "two" }, "status": "dnd", "guild_id": "10",
         "custom_status": { "text": "old", "expires_at": "2000-01-01T00:00:00Z" } }), &state());
      assert_eq!(gone["activities"], json!([]));
      assert_eq!((&gone["guild_id"], &gone["user"]["username"]), (&json!("10"), &json!("two")));
   }

   #[test]
   fn sends_the_own_status() {
      let up = presence_up(&json!({ "status": "dnd", "since": 0, "afk": null, "activities": [
         { "type": 0, "name": "a game" },
         { "type": 4, "name": "Custom Status", "state": "busy", "emoji": { "id": null, "name": "🙂" } },
      ] }));
      assert_eq!(up, Some(json!({ "status": "dnd", "afk": false })));
      assert_eq!(presence_up(&json!({ "status": "offline" })), Some(json!({ "status": "invisible", "afk": false })));
      assert_eq!(presence_up(&json!({ "status": "idle", "afk": true, "activities": null })),
         Some(json!({ "status": "idle", "afk": true })));
      assert_eq!(presence_up(&json!({ "status": "unknown" })), None);
      assert_eq!(presence_up(&Value::Null), None);
   }

   #[test]
   fn lists_sessions() {
      let all = session(&json!({ "session_id": "all", "status": "online", "mobile": false, "afk": false }));
      assert_eq!(all["client_info"]["client"], "unknown");
      let phone = session(&json!({ "session_id": "ab", "status": "invisible", "mobile": true }));
      assert_eq!((&phone["client_info"]["client"], &phone["status"]), (&json!("mobile"), &json!("invisible")));
      assert_eq!(phone["activities"], json!([]));
      let odd = session(&json!({ "status": null }));
      assert_eq!((&odd["session_id"], &odd["status"]), (&json!(""), &json!("offline")));
   }

   #[test]
   fn reads_read_marks() {
      let out = read_state(&json!({ "id": "11", "mention_count": "2", "last_message_id": null,
         "last_pin_timestamp": null, "version": "0" })).unwrap();
      assert_eq!(out, json!({ "id": "11", "last_message_id": "0", "mention_count": 2, "flags": 0 }));
      let odd = read_state(&json!({ "id": 11, "mention_count": -1, "last_message_id": "9" })).unwrap();
      assert_eq!((&odd["mention_count"], &odd["last_message_id"]), (&json!(0), &json!("9")));
      assert!(read_state(&json!({ "id": null })).is_none());
      assert!(read_state(&json!({ "mention_count": 1 })).is_none());
   }

   #[test]
   fn turns_overrides_into_a_list() {
      let out = guild_settings(&json!({
         "guild_id": "10", "message_notifications": 1, "muted": true, "mobile_push": null,
         "mute_config": { "end_time": null, "selected_time_window": -1 }, "unread_badges": 1, "version": 3,
         "suppress_everyone": false, "suppress_roles": false, "hide_muted_channels": false,
         "channel_overrides": {
            "12": { "collapsed": true, "message_notifications": 3, "muted": false, "mute_config": null, "unread_badges": 0 },
            "x": {},
         },
      }));
      assert_eq!(out["guild_id"], "10");
      assert!(out.get("mobile_push").is_none());
      assert_eq!(out["flags"], 1 << 12);
      assert_eq!(out["mute_config"], json!({ "end_time": null, "selected_time_window": -1 }));
      assert_eq!(out["channel_overrides"], json!([{
         "channel_id": "12", "collapsed": true, "message_notifications": 3, "muted": false,
         "mute_config": null, "flags": 1 << 10,
      }]));
      let dms = guild_settings(&json!({ "guild_id": null, "channel_overrides": null, "message_notifications": 9 }));
      assert_eq!((&dms["guild_id"], &dms["channel_overrides"]), (&Value::Null, &json!([])));
      assert!(dms.get("message_notifications").is_none() && dms.get("muted").is_none() && dms.get("version").is_none());
   }

   #[test]
   fn keeps_the_other_channels_on_a_change() {
      let held = json!({ "guild_id": "10", "muted": false, "channel_overrides": {
         "12": { "collapsed": true, "message_notifications": 2, "muted": false, "mute_config": null, "unread_badges": null },
         "13": { "collapsed": false, "message_notifications": 0, "muted": true, "mute_config": null },
      } });
      let change = json!({ "channel_overrides": {
         "12": { "muted": true, "mute_config": { "selected_time_window": 3600, "end_time": "2026-01-01T01:00:00Z" } },
         "14": { "flags": 1 << 9 },
      }, "suppress_roles": true });
      for held in [&held, &held["channel_overrides"]] {
         let up = guild_settings_up(&change, Some(held));
         assert_eq!(up["suppress_roles"], true);
         assert!(up.get("muted").is_none() && up.get("message_notifications").is_none());
         let overrides = &up["channel_overrides"];
         assert_eq!(overrides["12"]["muted"], true);
         assert_eq!(overrides["12"]["collapsed"], true);
         assert_eq!(overrides["12"]["message_notifications"], 2);
         assert_eq!(overrides["12"]["mute_config"]["selected_time_window"], 3600);
         assert_eq!(overrides["13"]["muted"], true);
         assert_eq!(overrides["14"], json!({ "collapsed": false, "muted": false, "message_notifications": 3,
            "unread_badges": 1, "flags": 0 }));
      }
   }

   #[test]
   fn changes_only_what_was_asked() {
      let held = json!({ "channel_overrides": null });
      assert_eq!(guild_settings_up(&json!({ "muted": true, "mute_config": null }), Some(&held)),
         json!({ "muted": true, "mute_config": null }));
      assert_eq!(guild_settings_up(&json!({ "flags": 1 << 11 }), None), json!({ "unread_badges": 0 }));
      assert_eq!(guild_settings_up(&json!({ "channel_overrides": null }), None), json!({ "channel_overrides": null }));
      let new = guild_settings_up(&json!({ "channel_overrides": { "5": { "muted": true } } }), Some(&held));
      assert_eq!(new["channel_overrides"]["5"]["muted"], true);
      assert_eq!(new["channel_overrides"].as_object().unwrap().len(), 1);
   }

   #[test]
   fn builds_a_profile() {
      let out = profile(&json!({
         "user": { "id": "2", "username": "two" },
         "user_profile": { "bio": null, "pronouns": "they", "banner": null, "accent_color": 255 },
         "premium_type": 1, "premium_since": null,
         "mutual_guilds": [{ "id": "10", "nick": null }],
         "mutual_friends": [{ "id": "1" }],
         "profile_badges": [{}], "connected_accounts": [{ "type": "x" }], "timezone_offset": null,
      }), &state());
      assert_eq!(out["user"]["id"], "2");
      assert_eq!((&out["user_profile"]["bio"], &out["user_profile"]["accent_color"]), (&json!(""), &json!(255)));
      assert_eq!((&out["premium_type"], &out["badges"], &out["connected_accounts"]), (&json!(2), &json!([]), &json!([])));
      assert_eq!(out["mutual_guilds"], json!([{ "id": "10", "nick": null }]));
      assert_eq!((&out["mutual_friends_count"], &out["mutual_friends"][0]["username"]), (&json!(1), &json!("me")));
      assert!(out.get("guild_member").is_none() && out.get("guild_member_profile").is_none());
   }

   #[test]
   fn builds_a_profile_from_next_to_nothing() {
      let bare = profile(&json!({ "user": { "id": "2" } }), &state());
      assert_eq!(bare["user"]["id"], "2");
      assert_eq!(bare["premium_type"], 0);
      assert!(bare.get("mutual_guilds").is_none() && bare.get("mutual_friends").is_none());
      let own = profile(&json!({ "user": { "id": "2" }, "guild_member_profile": { "bio": "b", "guild_id": "10" },
         "guild_member": null }), &state());
      assert_eq!(own["guild_member_profile"]["guild_id"], "10");
      assert_eq!(own["guild_member_profile"]["pronouns"], "");
   }
}
