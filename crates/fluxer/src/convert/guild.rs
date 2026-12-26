//! Servers and what is in them, besides channels.

use std::collections::HashMap;

use serde_json::{Map, Value, json};

use super::{
   channel::{self, Around, permissions, permissions_up},
   thread,
   user::{self, Kind, U8, U32, fit, put, second_factor},
};
use crate::{
   json::{id, id_at, items, text},
   state::{Guild, State},
};

const VIEW_CHANNEL: u64 = 1 << 10;
/// Where Discord starts treating a server as a large one.
const LARGE: u64 = 250;
/// Boosts for level 3, where Discord unlocks every perk. Fluxer has no
/// boosting and allows them anyway.
const BOOSTS: u64 = 14;

/// Features only Discord's client wants to hear of.
const ADDED: [&str; 2] = ["ROLE_ICONS", "NEWS"];

const PROPERTIES: [(&str, Kind); 18] = [
   ("name", Kind::Text),
   ("icon", Kind::MaybeText),
   ("banner", Kind::MaybeText),
   ("splash", Kind::MaybeText),
   ("vanity_url_code", Kind::MaybeText),
   ("owner_id", Kind::Id),
   ("system_channel_id", Kind::MaybeId),
   ("system_channel_flags", Kind::Uint(U32)),
   ("rules_channel_id", Kind::MaybeId),
   ("afk_channel_id", Kind::MaybeId),
   ("afk_timeout", Kind::Uint(U32)),
   ("verification_level", Kind::Uint(U8)),
   ("mfa_level", Kind::Uint(U8)),
   ("nsfw_level", Kind::Uint(U8)),
   ("nsfw", Kind::Bool),
   ("explicit_content_filter", Kind::Uint(U8)),
   ("default_message_notifications", Kind::Uint(U8)),
   ("max_stage_video_channel_users", Kind::Uint(U32)),
];

/// Fluxer's features, with those Discord's client needs to show what the
/// server has.
fn features(guild: &Value) -> Vec<Value> {
   let mut all: Vec<&str> = items(guild, "features").filter_map(Value::as_str).collect();
   let has = |key: &str| text(guild, key).is_some_and(|hash| !hash.is_empty());
   let moves = |key: &str| text(guild, key).is_some_and(|hash| hash.starts_with("a_"));
   for (feature, wanted) in [
      ("ROLE_ICONS", true),
      ("NEWS", !all.contains(&"ANNOUNCEMENT_CHANNELS_DISABLED")),
      ("BANNER", has("banner")),
      ("INVITE_SPLASH", has("splash")),
      ("ANIMATED_ICON", moves("icon")),
      ("ANIMATED_BANNER", moves("banner")),
   ] {
      if wanted && !all.contains(&feature) {
         all.push(feature);
      }
   }
   all.into_iter().map(Value::from).collect()
}

/// What Phoenix keeps under `properties`, from Fluxer's server `guild`.
fn properties(guild: &Value, own: Option<u64>) -> Map<String, Value> {
   let mut out = fit(guild, &PROPERTIES);
   if let Some(own) = own {
      put(&mut out, "id", own.to_string());
   }
   let all = features(guild);
   let huge = all.iter().any(|feature| feature == "VERY_LARGE_GUILD");
   put(&mut out, "features", all);
   out.entry("max_stage_video_channel_users").or_insert(Value::from(50));
   for (key, value) in [
      ("description", Value::Null),
      ("preferred_locale", Value::from("en-US")),
      ("application_id", Value::Null),
      ("premium_tier", Value::from(3)),
      ("premium_progress_bar_enabled", Value::Bool(false)),
      ("discovery_splash", Value::Null),
      ("home_header", Value::Null),
      ("public_updates_channel_id", Value::Null),
      ("safety_alerts_channel_id", Value::Null),
      ("latest_onboarding_question_id", Value::Null),
      ("hub_type", Value::Null),
      ("max_members", Value::from(if huge { 10_000_000 } else { 1_000_000 })),
      ("max_video_channel_users", Value::from(25)),
   ] {
      put(&mut out, key, value);
   }
   out
}

/// Fluxer keeps a server's own fields at the top or in `properties`.
fn own_fields(guild: &Value) -> &Value {
   guild.get("properties").filter(|own| own.is_object()).unwrap_or(guild)
}

/// The items at `key` that have an id, translated. One without would cost
/// Phoenix the whole server.
fn listed(guild: &Value, key: &str, change: impl Fn(&Value) -> Value) -> Vec<Value> {
   items(guild, key).filter(|item| id_at(item, "id").is_some()).map(change).collect()
}

fn channels(guild: &Value, state: &State, own: Option<u64>) -> Vec<Value> {
   let by_id: HashMap<u64, &Value> =
      items(guild, "channels").filter_map(|channel| Some((id_at(channel, "id")?, channel))).collect();
   let nsfw = own_fields(guild).get("nsfw") == Some(&Value::Bool(true));
   let mut out: Vec<Value> = items(guild, "channels")
      .filter(|channel| id_at(channel, "id").is_some())
      .filter_map(|channel| {
         let around = Around {
            guild: own,
            parent: id_at(channel, "parent_id").and_then(|parent| by_id.get(&parent).copied()),
            nsfw,
         };
         channel::build(channel, state, &around)
      })
      .collect();
   // a category the account can't see isn't sent
   for channel in &mut out {
      if id_at(channel, "parent_id").is_some_and(|parent| !by_id.contains_key(&parent)) {
         channel["parent_id"] = Value::Null;
      }
   }
   out
}

/// A server as READY and `GUILD_CREATE` hold it, with its name and settings
/// under `properties`. `guild` is Fluxer's entry with all its lists.
#[must_use]
pub fn full(guild: &Value, state: &State) -> Value {
   let fields = own_fields(guild);
   let own = id_at(guild, "id").or_else(|| id_at(fields, "id"));
   let mut out = Map::new();
   if let Some(own) = own {
      put(&mut out, "id", own.to_string());
   }
   if guild.get("unavailable") == Some(&Value::Bool(true)) {
      put(&mut out, "unavailable", true);
      return Value::Object(out);
   }
   put(&mut out, "properties", properties(fields, own));
   put(&mut out, "roles", listed(guild, "roles", role));
   put(&mut out, "channels", channels(guild, state, own));
   put(&mut out, "emojis", listed(guild, "emojis", emoji));
   put(&mut out, "stickers", listed(guild, "stickers", |held| sticker(held, own.unwrap_or(0))));
   let members: Vec<Value> = items(guild, "members")
      .filter(|held| held.get("user").and_then(|user| id_at(user, "id")).is_some())
      .map(|held| member(held, state))
      .collect();
   put(&mut out, "members", members);
   let count = guild.get("member_count").and_then(id);
   if let Some(count) = count {
      put(&mut out, "member_count", count);
   }
   put(&mut out, "large", count.is_some_and(|count| count > LARGE));
   if let Some(joined) = text(guild, "joined_at") {
      put(&mut out, "joined_at", joined);
   }
   put(&mut out, "premium_subscription_count", BOOSTS);
   put(&mut out, "data_mode", "full");
   put(&mut out, "lazy", true);
   put(&mut out, "version", 1);
   put(&mut out, "threads", items(guild, "threads").filter_map(|held| {
      let mut held = held.clone();
      held["guild_id"] = json!(own?.to_string());
      thread::thread(&held, state)
   }).collect::<Vec<_>>());
   put(&mut out, "stage_instances", items(guild, "stage_instances").filter_map(stage).collect::<Vec<_>>());
   for key in [
      "presences",
      "voice_states",
      "guild_scheduled_events",
      "soundboard_sounds",
   ] {
      put(&mut out, key, json!([]));
   }
   put(&mut out, "guild_hashes", json!({}));
   put(&mut out, "application_command_counts", json!({}));
   Value::Object(out)
}

const STAGE: [(&str, Kind); 7] = [
   ("id", Kind::Id),
   ("guild_id", Kind::Id),
   ("channel_id", Kind::Id),
   ("topic", Kind::Text),
   ("privacy_level", Kind::Uint(U8)),
   ("discoverable_disabled", Kind::Bool),
   ("guild_scheduled_event_id", Kind::MaybeId),
];

/// A live stage, `None` for one that isn't whole.
#[must_use]
pub fn stage(held: &Value) -> Option<Value> {
   let out = fit(held, &STAGE);
   ["id", "guild_id", "channel_id"].iter().all(|key| out.contains_key(*key)).then_some(Value::Object(out))
}

/// A server as `GUILD_UPDATE` and the API hold it, with everything on top.
#[must_use]
pub fn flat(guild: &Value) -> Value {
   let fields = own_fields(guild);
   let own = id_at(guild, "id").or_else(|| id_at(fields, "id"));
   let mut out = properties(fields, own);
   put(&mut out, "premium_subscription_count", BOOSTS);
   // the lists only when the answer has them, so none get emptied
   let has = |key: &str| guild.get(key).is_some_and(Value::is_array);
   if has("roles") {
      put(&mut out, "roles", listed(guild, "roles", role));
   }
   if has("channels") {
      put(&mut out, "channels", channels(guild, &State::default(), own));
   }
   if has("emojis") {
      put(&mut out, "emojis", listed(guild, "emojis", emoji));
   }
   if has("stickers") {
      put(&mut out, "stickers", listed(guild, "stickers", |held| sticker(held, own.unwrap_or(0))));
   }
   for (key, names) in [
      ("member_count", &["member_count", "approximate_member_count"][..]),
      ("online_count", &["approximate_presence_count"][..]),
   ] {
      if let Some(count) = guild.get(key).and_then(id) {
         for name in names {
            put(&mut out, name, count);
         }
      }
   }
   if let Some(bits) = guild.get("permissions").and_then(id) {
      put(&mut out, "permissions", permissions(bits).to_string());
   }
   Value::Object(out)
}

const CHANGES: [(&str, Kind); 12] = [
   ("name", Kind::Text),
   ("icon", Kind::MaybeText),
   ("banner", Kind::MaybeText),
   ("splash", Kind::MaybeText),
   ("system_channel_id", Kind::MaybeId),
   ("afk_channel_id", Kind::MaybeId),
   ("default_message_notifications", Kind::Uint(1)),
   ("verification_level", Kind::Uint(4)),
   ("mfa_level", Kind::Uint(1)),
   ("explicit_content_filter", Kind::Uint(2)),
   ("nsfw", Kind::Bool),
   ("password", Kind::Text),
];

/// A change to a server, for `PATCH /guilds/{id}`.
#[must_use]
pub fn guild_up(change: &Value) -> Value {
   let mut out = fit(change, &CHANGES);
   let number = |key: &str| change.get(key).and_then(id);
   // Fluxer only has the first of these flags
   if let Some(flags) = number("system_channel_flags") {
      put(&mut out, "system_channel_flags", flags & 1);
   }
   if let Some(timeout) = number("afk_timeout") {
      put(&mut out, "afk_timeout", timeout.clamp(60, 3600));
   }
   // and only knows whether a server is for adults
   if let Some(level) = number("nsfw_level") {
      put(&mut out, "nsfw_level", if matches!(level, 1 | 3) { 3 } else { 0 });
   }
   if change.get("features").is_some_and(Value::is_array) {
      let kept: Vec<Value> = items(change, "features")
         .filter(|feature| feature.as_str().is_some_and(|feature| !ADDED.contains(&feature)))
         .cloned()
         .collect();
      put(&mut out, "features", kept);
   }
   second_factor(change, &mut out);
   Value::Object(out)
}

const ROLE: [(&str, Kind); 7] = [
   ("id", Kind::Id),
   ("name", Kind::Text),
   ("position", Kind::Int),
   ("color", Kind::Uint(U32)),
   ("hoist", Kind::Bool),
   ("mentionable", Kind::Bool),
   ("managed", Kind::Bool),
];

#[must_use]
pub fn role(role: &Value) -> Value {
   let mut out = fit(role, &ROLE);
   if let Some(color) = out.get("color").cloned() {
      put(&mut out, "colors", json!({ "primary_color": color, "secondary_color": null, "tertiary_color": null }));
   }
   if let Some(bits) = role.get("permissions").and_then(id) {
      put(&mut out, "permissions", permissions(bits).to_string());
   }
   // an empty one would show as a blank icon
   for key in ["icon", "unicode_emoji"] {
      if role.get(key).is_some() {
         let shown = text(role, key).filter(|shown| !shown.is_empty());
         put(&mut out, key, shown.map_or(Value::Null, Value::from));
      }
   }
   if let Some(bot) = role.get("tags").and_then(|tags| id_at(tags, "bot_id")) {
      put(&mut out, "tags", json!({ "bot_id": bot.to_string() }));
   }
   put(&mut out, "flags", 0);
   Value::Object(out)
}

const ROLE_CHANGES: [(&str, Kind); 6] = [
   ("name", Kind::Text),
   ("color", Kind::Uint(0xFF_FFFF)),
   ("hoist", Kind::Bool),
   ("mentionable", Kind::Bool),
   ("icon", Kind::MaybeText),
   ("unicode_emoji", Kind::MaybeText),
];

/// A new or changed role. `held` is Fluxer's current one, whose permission bits
/// that Discord doesn't know have to stay.
#[must_use]
pub fn role_up(change: &Value, held: Option<&Value>) -> Value {
   let mut out = fit(change, &ROLE_CHANGES);
   if let Some(color) = change.get("colors").and_then(|colors| id_at(colors, "primary_color")) {
      put(&mut out, "color", color & 0xFF_FFFF);
   }
   if let Some(bits) = change.get("permissions").and_then(id) {
      let now = held.and_then(|held| id_at(held, "permissions"));
      put(&mut out, "permissions", permissions_up(bits, now).to_string());
   }
   Value::Object(out)
}

/// Who added an emoji or sticker, when Fluxer says.
fn added_by(from: &Value, out: &mut Map<String, Value>) {
   if let Some(who) = from.get("user").filter(|who| id_at(who, "id").is_some()) {
      put(out, "user", user::user(who));
   }
}

#[must_use]
pub fn emoji(emoji: &Value) -> Value {
   let mut out = fit(emoji, &[("id", Kind::Id), ("name", Kind::Text), ("animated", Kind::Bool)]);
   put(&mut out, "roles", json!([]));
   put(&mut out, "require_colons", true);
   put(&mut out, "managed", false);
   put(&mut out, "available", true);
   added_by(emoji, &mut out);
   Value::Object(out)
}

#[must_use]
pub fn sticker(sticker: &Value, guild: u64) -> Value {
   let mut out = fit(sticker, &[("id", Kind::Id), ("name", Kind::Text)]);
   let description = text(sticker, "description").filter(|description| !description.is_empty());
   put(&mut out, "description", description.map_or(Value::Null, Value::from));
   // Discord's tags are one string, never empty
   let mut tags = text(sticker, "tags").map_or_else(
      || items(sticker, "tags").filter_map(Value::as_str).collect::<Vec<_>>().join(","),
      str::to_owned,
   );
   if tags.is_empty() {
      text(sticker, "name").unwrap_or_default().clone_into(&mut tags);
   }
   put(&mut out, "tags", tags);
   put(&mut out, "type", 2);
   // Fluxer only says whether it moves: 4 is a GIF, 1 a still picture
   let moves = sticker.get("animated") == Some(&Value::Bool(true));
   put(&mut out, "format_type", if moves { 4 } else { 1 });
   put(&mut out, "available", true);
   if let Some(guild) = Some(guild).filter(|guild| *guild > 0).or_else(|| id_at(sticker, "guild_id")) {
      put(&mut out, "guild_id", guild.to_string());
   }
   added_by(sticker, &mut out);
   Value::Object(out)
}

const MEMBER: [(&str, Kind); 8] = [
   ("guild_id", Kind::Id),
   ("nick", Kind::MaybeText),
   ("avatar", Kind::MaybeText),
   ("banner", Kind::MaybeText),
   ("joined_at", Kind::MaybeText),
   ("mute", Kind::Bool),
   ("deaf", Kind::Bool),
   ("communication_disabled_until", Kind::MaybeText),
];

/// A member. `state` has the user when `member` only holds its id.
#[must_use]
pub fn member(member: &Value, state: &State) -> Value {
   let mut out = fit(member, &MEMBER);
   let named = member.get("user").filter(|who| id_at(who, "id").is_some());
   if let Some(who) = named {
      put(&mut out, "user", user::user(state.whole(who)));
   }
   if let Some(who) = named.and_then(|who| id_at(who, "id")).or_else(|| id_at(member, "user_id")) {
      put(&mut out, "user_id", who.to_string());
   }
   if member.get("roles").is_some_and(Value::is_array) {
      let roles: Vec<Value> =
         items(member, "roles").filter_map(id).map(|role| Value::from(role.to_string())).collect();
      put(&mut out, "roles", roles);
   }
   put(&mut out, "flags", 0);
   put(&mut out, "pending", false);
   put(&mut out, "premium_since", Value::Null);
   Value::Object(out)
}

/// `MurmurHash3` x86 32-bit with seed 0.
fn murmur3(bytes: &[u8]) -> u32 {
   let scramble =
      |block: u32| block.wrapping_mul(0xcc9e_2d51).rotate_left(15).wrapping_mul(0x1b87_3593);
   let (blocks, tail) = bytes.as_chunks::<4>();
   let mut hash = blocks.iter().fold(0_u32, |hash, block| {
      let block = u32::from_le_bytes(*block);
      (hash ^ scramble(block)).rotate_left(13).wrapping_mul(5).wrapping_add(0xe654_6b64)
   });
   // scrambling an empty tail changes nothing
   hash ^= scramble(tail.iter().rev().fold(0, |word, &byte| word << 8 | u32::from(byte)));
   hash ^= u32::try_from(bytes.len()).unwrap_or_default();
   hash = (hash ^ (hash >> 16)).wrapping_mul(0x85eb_ca6b);
   hash = (hash ^ (hash >> 13)).wrapping_mul(0xc2b2_ae35);
   hash ^ (hash >> 16)
}

/// The id Phoenix gives the member list of `channel`: `everyone`, or a hash of
/// who may see the channel.
#[must_use]
pub fn list_id(guild: &Guild, channel: &Value) -> String {
   let sees = |value: &Value, key: &str| value.get(key).and_then(id).is_some_and(|bits| bits & VIEW_CHANNEL != 0);
   let everyone = guild.field("id").and_then(id).and_then(|own| guild.roles.get(&own));
   let overwrites = || items(channel, "permission_overwrites");
   if everyone.is_some_and(|role| sees(role, "permissions")) && !overwrites().any(|held| sees(held, "deny")) {
      return "everyone".to_owned();
   }
   let mut tokens: Vec<String> = overwrites()
      .filter_map(|held| {
         let target = id_at(held, "id")?;
         if sees(held, "allow") {
            Some(format!("allow:{target}"))
         } else {
            sees(held, "deny").then(|| format!("deny:{target}"))
         }
      })
      .collect();
   tokens.sort_unstable();
   murmur3(tokens.join(",").as_bytes()).to_string()
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use super::{emoji, flat, full, guild_up, list_id, member, murmur3, role, role_up, sticker};
   use crate::state::State;

   fn entry() -> Value {
      json!({
         "id": "10",
         "properties": {
            "id": "10", "name": "ten", "icon": "a_1234abcd", "banner": null, "splash": null,
            "owner_id": "1", "features": ["VERIFIED"], "afk_timeout": 300, "afk_channel_id": null,
            "system_channel_flags": 0, "verification_level": 0, "nsfw": false, "nsfw_level": 0,
            "mfa_level": 0, "explicit_content_filter": 0, "default_message_notifications": 1,
            "max_stage_video_channel_users": 50, "banner_width": null, "disabled_operations": 0,
         },
         "member_count": 251,
         "online_count": 2,
         "joined_at": "2026-01-01T00:00:00.000Z",
         "roles": [{ "id": "10", "name": "@everyone", "color": 0, "position": 0, "permissions": "1024" }, { "name": "lost" }],
         "channels": [
            { "id": "11", "type": 0, "name": "general", "parent_id": "99" },
            { "id": "12", "type": 998, "name": "a link" },
            { "type": 0 },
         ],
         "emojis": [{ "id": "13", "name": "blob", "animated": true, "nsfw": false }],
         "stickers": [{ "id": "14", "name": "wave", "description": "", "tags": ["a", "b"], "animated": false }],
         "members": [{ "user": { "id": "1" }, "roles": [], "joined_at": "2026-01-01T00:00:00.000Z", "mute": false, "deaf": false }],
         "presences": [],
         "voice_states": [{ "user_id": "1" }],
      })
   }

   fn state() -> State {
      let mut state = State::default();
      state.apply("READY", &json!({
         "user": { "id": "1", "username": "me", "email": "a@b.test" },
         "guilds": [entry()],
      }));
      state
   }

   #[test]
   fn translates_a_whole_server() {
      let state = state();
      let out = full(&entry(), &state);
      let properties = &out["properties"];
      assert_eq!((&properties["id"], &properties["premium_tier"]), (&json!("10"), &json!(3)));
      assert_eq!(properties["features"], json!(["VERIFIED", "ROLE_ICONS", "NEWS", "ANIMATED_ICON"]));
      assert!(properties.get("banner_width").is_none() && properties.get("disabled_operations").is_none());
      assert_eq!((&out["large"], &out["version"], &out["data_mode"]), (&json!(true), &json!(1), &json!("full")));
      assert_eq!((&out["voice_states"], &out["threads"]), (&json!([]), &json!([])));
      assert_eq!(out["roles"].as_array().unwrap().len(), 1);
      let channels = out["channels"].as_array().unwrap();
      assert_eq!(channels.len(), 2);
      assert_eq!((&channels[0]["parent_id"], &channels[0]["guild_id"]), (&Value::Null, &json!("10")));
      assert_eq!(out["stickers"][0]["guild_id"], "10");
      let own = &out["members"][0];
      assert_eq!((&own["user"]["username"], &own["user_id"]), (&json!("me"), &json!("1")));
      assert!(own["user"].get("email").is_none());
   }

   #[test]
   fn keeps_stubs_and_odd_servers_readable() {
      let state = State::default();
      assert_eq!(
         full(&json!({ "id": "30", "unavailable": true, "unavailable_hidden": true }), &state),
         json!({ "id": "30", "unavailable": true }),
      );
      let odd = full(
         &json!({ "id": 31, "properties": { "name": null, "afk_timeout": -1, "nsfw": null, "owner_id": "" }, "joined_at": null, "roles": null }),
         &state,
      );
      assert_eq!(odd["id"], "31");
      let properties = &odd["properties"];
      for key in ["name", "afk_timeout", "nsfw", "owner_id"] {
         assert!(properties.get(key).is_none(), "{key}");
      }
      assert!(odd.get("joined_at").is_none() && odd.get("member_count").is_none());
      assert_eq!(odd["roles"], json!([]));
   }

   #[test]
   fn flattens_for_updates() {
      let out = flat(&json!({ "id": "10", "guild_id": "10", "name": "ten", "features": [], "banner": "abcd", "online_count": 2, "permissions": "32768" }));
      assert_eq!((&out["name"], &out["premium_tier"]), (&json!("ten"), &json!(3)));
      assert_eq!(out["features"], json!(["ROLE_ICONS", "NEWS", "BANNER"]));
      assert_eq!(out["approximate_presence_count"], 2);
      assert_eq!(out["permissions"], ((1_u64 << 46) | 32768).to_string());
      for key in ["properties", "roles", "channels", "emojis", "stickers", "guild_id"] {
         assert!(out.get(key).is_none(), "{key}");
      }
      let listed = flat(&entry());
      assert_eq!(listed["channels"].as_array().unwrap().len(), 2);
      assert_eq!(listed["approximate_member_count"], 251);
   }

   #[test]
   fn sends_server_changes() {
      let out = guild_up(&json!({
         "name": "x", "icon": null, "description": "no", "preferred_locale": "fr", "afk_timeout": 30,
         "system_channel_flags": 7, "nsfw_level": 2, "features": ["NEWS", "BANNER", "ROLE_ICONS"],
         "owner_id": "2", "code": "000000", "splash": null, "system_channel_id": "11",
      }));
      assert_eq!(out, json!({
         "name": "x", "icon": null, "afk_timeout": 60, "system_channel_flags": 1, "nsfw_level": 0,
         "features": ["BANNER"], "mfa_method": "totp", "mfa_code": "000000", "splash": null,
         "system_channel_id": "11",
      }));
   }

   #[test]
   fn translates_roles_both_ways() {
      let out = role(&json!({
         "id": "12", "name": "mod", "color": 255, "position": 2, "hoist_position": null, "permissions": "32768",
         "hoist": true, "mentionable": false, "managed": false, "icon": "", "unicode_emoji": null,
      }));
      assert_eq!(out["colors"]["primary_color"], 255);
      assert_eq!((&out["icon"], &out["flags"]), (&Value::Null, &json!(0)));
      assert_eq!(out["permissions"], ((1_u64 << 46) | 32768).to_string());
      assert!(out.get("hoist_position").is_none());
      let bad = role(&json!({ "id": "12", "name": null, "permissions": null, "position": "x" }));
      assert_eq!(bad, json!({ "id": "12", "flags": 0 }));

      let held = json!({ "permissions": (1_u64 << 55).to_string() });
      let up = role_up(
         &json!({ "permissions": ((1_u64 << 46) | 8).to_string(), "color": 1, "colors": { "primary_color": 2 }, "flags": 0 }),
         Some(&held),
      );
      assert_eq!(up, json!({ "permissions": ((1_u64 << 55) | 8).to_string(), "color": 2 }));
      assert_eq!(role_up(&json!({ "name": "new role" }), None), json!({ "name": "new role" }));
   }

   #[test]
   fn translates_expressions() {
      let out = emoji(&json!({ "id": "13", "name": "blob", "animated": false, "user": { "id": "2", "flags": 0 } }));
      assert_eq!((&out["available"], &out["require_colons"]), (&json!(true), &json!(true)));
      assert_eq!(out["user"]["id"], "2");
      let still = sticker(&json!({ "id": "14", "name": "wave", "description": "", "tags": [], "animated": false }), 10);
      assert_eq!(still, json!({
         "id": "14", "name": "wave", "description": null, "tags": "wave", "type": 2, "format_type": 1,
         "available": true, "guild_id": "10",
      }));
      let moving = sticker(&json!({ "id": "15", "name": "go", "tags": ["a", "b"], "animated": true }), 10);
      assert_eq!((&moving["tags"], &moving["format_type"]), (&json!("a,b"), &json!(4)));
   }

   #[test]
   fn translates_members() {
      let state = state();
      let out = member(
         &json!({ "user": { "id": "4", "username": "four" }, "nick": null, "roles": ["12", 13, null], "guild_id": "10", "profile_flags": 1, "accent_color": 2, "mute": null }),
         &state,
      );
      assert_eq!(out["roles"], json!(["12", "13"]));
      assert_eq!((&out["user"]["username"], &out["user_id"]), (&json!("four"), &json!("4")));
      assert!(out.get("mute").is_none() && out.get("profile_flags").is_none());
      // the member of a message has no user
      let bare = member(&json!({ "roles": [] }), &state);
      assert!(bare.get("user").is_none() && bare.get("user_id").is_none());
   }

   #[test]
   fn hashes_like_murmur() {
      for (text, hash) in [
         ("", 0),
         ("a", 1_009_084_850),
         ("abc", 3_017_643_002),
         ("hello", 613_153_351),
         ("hello, world", 345_750_399),
         ("The quick brown fox jumps over the lazy dog", 776_992_547),
      ] {
         assert_eq!(murmur3(text.as_bytes()), hash, "{text}");
      }
   }

   #[test]
   fn names_member_lists() {
      let mut state = state();
      let id = |state: &State, overwrites: Value| {
         list_id(&state.guilds[&10], &json!({ "permission_overwrites": overwrites }))
      };
      assert_eq!(id(&state, json!([])), "everyone");
      assert_eq!(id(&state, json!([{ "id": "5", "type": 0, "allow": "1024", "deny": "0" }])), "everyone");
      assert_eq!(id(&state, json!([{ "id": "100000000000000001", "deny": "1024" }])), "1737306444");
      assert_eq!(
         id(&state, json!([
            { "id": "100000000000000001", "deny": "1024", "allow": "0" },
            { "id": "100000000000000002", "allow": "1024", "deny": "0" },
            { "id": "100000000000000003", "allow": "2048", "deny": "0" },
         ])),
         "2971903971",
      );
      // when not everyone can see it is a hash, even with no overwrites
      state.apply("GUILD_ROLE_UPDATE", &json!({ "guild_id": "10", "role": { "id": "10", "permissions": "0" } }));
      assert_eq!(id(&state, json!([])), "0");
   }
}
