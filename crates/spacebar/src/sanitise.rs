//! Trims what Phoenix sends to what Spacebar's schemas accept.
//!
//! Stricter servers such as Harmony close the gateway on any key Discord added
//! after them, and Phoenix sends plenty.

use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::servers::{Takes, Tweaks};

/// Identify properties Harmony accepts. Its source also lists the native
/// client ones (`os_arch`, `app_arch`, `os_sdk_version`,
/// `native_build_number`), but the live server closes the gateway over them.
const PROPERTIES: [&str; 24] = [
   "os",
   "browser",
   "device",
   "$os",
   "$browser",
   "$device",
   "os_version",
   "browser_user_agent",
   "browser_version",
   "release_channel",
   "client_build_number",
   "client_event_source",
   "client_version",
   "system_locale",
   "has_client_mods",
   "client_launch_id",
   "launch_signature",
   "client_heartbeat_session_id",
   "is_fast_connect",
   "gateway_connect_reasons",
   "referrer",
   "referring_domain",
   "referrer_current",
   "referring_domain_current",
];

/// Top-level identify keys Spacebar never accepted.
const DROPPED: [&str; 2] = ["qos_token", "client_state"];

/// Everything Spacebar takes in a voice state update. Phones always send
/// `preferred_regions` too, which closes the gateway.
const VOICE_STATE: [&str; 9] = [
   "guild_id",
   "channel_id",
   "self_mute",
   "self_deaf",
   "self_video",
   "preferred_region",
   "request_to_speak_timestamp",
   "suppress",
   "flags",
];

enum Shape {
   Leaf,
   Object(&'static [(&'static str, Self)]),
}

use Shape::{Leaf, Object};

const PRESENCE: &[(&str, Shape)] = &[("afk", Leaf), ("status", Leaf), ("since", Leaf)];

const ACTIVITY: &[(&str, Shape)] = &[
   ("name", Leaf),
   ("type", Leaf),
   ("url", Leaf),
   ("created_at", Leaf),
   ("timestamps", Object(&[("start", Leaf), ("end", Leaf)])),
   ("application_id", Leaf),
   ("parent_application_id", Leaf),
   ("details", Leaf),
   ("details_url", Leaf),
   ("state", Leaf),
   ("state_url", Leaf),
   (
      "emoji",
      Object(&[("name", Leaf), ("id", Leaf), ("animated", Leaf)]),
   ),
   ("party", Object(&[("id", Leaf), ("size", Leaf)])),
   (
      "assets",
      Object(&[
         ("large_image", Leaf),
         ("large_text", Leaf),
         ("small_image", Leaf),
         ("small_text", Leaf),
      ]),
   ),
   (
      "secrets",
      Object(&[("join", Leaf), ("spectate", Leaf), ("match", Leaf)]),
   ),
   ("instance", Leaf),
   ("flags", Leaf),
   ("id", Leaf),
   ("sync_id", Leaf),
   (
      "metadata",
      Object(&[
         ("button_urls", Leaf),
         ("context_uri", Leaf),
         ("album_id", Leaf),
         ("artist_ids", Leaf),
      ]),
   ),
   ("session_id", Leaf),
   ("platform", Leaf),
   ("supported_platforms", Leaf),
   ("status_display_type", Leaf),
   ("buttons", Leaf),
];

#[derive(Deserialize, Serialize)]
struct Payload {
   op: u8,
   d: Value,
   #[serde(flatten)]
   rest: Map<String, Value>,
}

fn pick(mut value: Map<String, Value>, shape: &[(&str, Shape)]) -> Map<String, Value> {
   let mut picked = Map::new();
   for (key, rule) in shape {
      let Some(field) = value.remove(*key) else {
         continue;
      };
      let field = match (rule, field) {
         (Object(inner), Value::Object(field)) => Value::Object(pick(field, inner)),
         (_, field) => field,
      };
      picked.insert((*key).to_owned(), field);
   }
   picked
}

/// Whether Spacebar's newer check takes `activity`, which refuses these fields.
/// Its older one then has to, and that refuses any `created_at`.
fn plain(activity: &Map<String, Value>) -> bool {
   const REFUSED: [&str; 6] =
      ["buttons", "party", "platform", "supported_platforms", "parent_application_id", "state_url"];
   let nested = |key: &str| activity.get(key).is_none_or(Value::is_object);
   !REFUSED.iter().any(|key| activity.contains_key(*key))
      && ["timestamps", "assets", "secrets", "metadata"].into_iter().all(nested)
      && match activity.get("emoji") {
         Some(Value::Object(emoji)) => {
            emoji.get("name").is_some_and(Value::is_string)
               && emoji.get("animated").is_some_and(Value::is_boolean)
         },
         emoji => emoji.is_none_or(Value::is_null),
      }
}

/// Spacebar types activity flags as a string, Discord sends a number. Harmony
/// also requires `created_at` and a timestamps `start`, which custom statuses
/// leave out. Elsewhere they only go out when nothing else would then keep the
/// server from taking them.
fn presence(mut value: Map<String, Value>, takes: Takes) -> Option<Map<String, Value>> {
   let Some(Value::Array(mut activities)) = value.remove("activities") else {
      return None;
   };
   if !takes.activities {
      activities.clear();
   }
   for activity in &mut activities {
      if let Value::Object(fields) = activity {
         *fields = pick(std::mem::take(fields), ACTIVITY);
      }
   }
   let dated =
      takes.dates || activities.iter().filter_map(Value::as_object).all(plain);
   let now = SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .map_or(0, |elapsed| {
         u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
      });
   let activities = activities
      .into_iter()
      .map(|activity| match activity {
         Value::Object(activity) => {
            let mut activity = activity;
            if let Some(Value::Number(flags)) = activity.get("flags") {
               let flags = flags.to_string();
               activity.insert("flags".to_owned(), Value::String(flags));
            }
            if dated {
               activity.entry("created_at").or_insert(Value::from(now));
               if let Some(Value::Object(timestamps)) = activity.get_mut("timestamps") {
                  timestamps.entry("start").or_insert(Value::from(now));
               }
            } else {
               activity.remove("created_at");
            }
            Value::Object(activity)
         },
         other => other,
      })
      .collect();
   let mut picked = pick(value, PRESENCE);
   picked.insert("activities".to_owned(), Value::Array(activities));
   Some(picked)
}

/// Spacebar only tells friends and servers someone came online when they
/// connect as offline, then switches them to online itself. Invisible stays
/// as it is.
fn announce(data: &mut Map<String, Value>) {
   if let Some(Value::Object(presence)) = data.get_mut("presence")
      && presence.get("status").and_then(Value::as_str) != Some("invisible")
   {
      presence.insert("status".to_owned(), Value::from("offline"));
   }
}

fn identify(mut data: Map<String, Value>, takes: Takes, tweaks: Tweaks) -> Map<String, Value> {
   for key in DROPPED {
      data.remove(key);
   }
   if let Some(Value::Object(properties)) = data.get_mut("properties") {
      properties.retain(|key, _| PROPERTIES.contains(&key.as_str()));
   }
   if let Some(Value::Object(presence)) = data.get("presence").cloned()
      && let Some(trimmed) = self::presence(presence, takes)
   {
      data.insert("presence".to_owned(), Value::Object(trimmed));
   }
   if tweaks.announce {
      announce(&mut data);
   }
   data
}

/// Whether a server that closes before READY does it over the token. Spacebar
/// says so with 4000, after which Phoenix connects again for good.
#[must_use]
pub fn refuses_token(code: i32, reason: &[u8]) -> bool {
   const REASONS: [&str; 5] = [
      "invalid token",
      "user not found",
      "user disabled",
      "failed to decode token",
      "unsupported token algorithm",
   ];
   code == 4000
      && REASONS.iter().any(|known| {
         reason
            .get(..known.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(known.as_bytes()))
      })
}

/// The trimmed payload, or `None` to send the frame as it is.
#[must_use]
pub fn sanitise(frame: &[u8], takes: Takes, tweaks: Tweaks) -> Option<Vec<u8>> {
   let mut payload = serde_json::from_slice::<Payload>(frame).ok()?;
   payload.d = match (payload.op, payload.d) {
      (2, Value::Object(data)) => Value::Object(identify(data, takes, tweaks)),
      (3, Value::Object(data)) => Value::Object(presence(data, takes)?),
      (4, Value::Object(mut data)) => {
         let sent = data.len();
         data.retain(|key, _| VOICE_STATE.contains(&key.as_str()));
         if data.len() == sent {
            return None;
         }
         Value::Object(data)
      },
      (37, mut data) => {
         if !subscriptions(&mut data) {
            return None;
         }
         data
      },
      _ => return None,
   };
   serde_json::to_vec(&payload).ok()
}

/// Harmony closes the gateway over a subscription turned off with `false`,
/// which phones send for accounts in the background. Leaving it out means the
/// same.
fn subscriptions(data: &mut Value) -> bool {
   let Some(Value::Object(guilds)) = data.get_mut("subscriptions") else {
      return false;
   };
   let mut changed = false;
   for guild in guilds.values_mut() {
      if let Value::Object(wanted) = guild {
         let sent = wanted.len();
         wanted.retain(|_, value| *value != Value::Bool(false));
         changed |= wanted.len() != sent;
      }
   }
   changed
}

/// Harmony sends a guild's `version` as a string where Discord sends a
/// number, and Phoenix drops a READY whose guilds don't decode. Spacebar
/// also sends `null` for some flags Phoenix reads as true or false, and `-1`
/// for a guild's AFK timeout, which Phoenix reads as a count of seconds.
fn guild(guild: &mut Value) {
   nest(guild);
   each(guild, "roles", role);
   if let Some(version) = guild.get_mut("version")
      && let Value::String(text) = version
   {
      *version = text.parse::<u64>().map_or(Value::Null, Value::from);
   }
   let fields = if guild.get("properties").is_some_and(Value::is_object) {
      &mut guild["properties"]
   } else {
      &mut *guild
   };
   flags(fields);
   voice_states(guild);
}

/// Spacebar leaves some flags of people in a call empty, and Phoenix leaves
/// out whoever it can't read.
fn voice_states(guild: &mut Value) -> bool {
   let Some(Value::Array(states)) = guild.get_mut("voice_states") else {
      return false;
   };
   states.iter_mut().fold(false, |changed, state| force_bools(state, &VOICE_FLAGS) | changed)
}

/// What Phoenix can't read among a guild's settings.
fn flags(fields: &mut Value) {
   force_bools(fields, &["premium_progress_bar_enabled"]);
   afk_timeout(fields);
}

/// What Phoenix reads from a guild's `properties`.
const GUILD_PROPERTIES: [&str; 25] = [
   "name",
   "description",
   "icon",
   "splash",
   "banner",
   "features",
   "preferred_locale",
   "owner_id",
   "application_id",
   "afk_channel_id",
   "afk_timeout",
   "system_channel_id",
   "verification_level",
   "explicit_content_filter",
   "default_message_notifications",
   "mfa_level",
   "vanity_url_code",
   "premium_tier",
   "premium_progress_bar_enabled",
   "system_channel_flags",
   "discovery_splash",
   "rules_channel_id",
   "public_updates_channel_id",
   "nsfw_level",
   "nsfw",
];
const LIMITS: [&str; 3] =
   ["max_members", "max_video_channel_users", "max_stage_video_channel_users"];

/// Bots get their guilds after READY and flat, the way bot libraries read
/// them. Phoenix wants what users get, most of it under `properties`.
fn nest(guild: &mut Value) {
   let Value::Object(fields) = guild else {
      return;
   };
   if fields.contains_key("properties") || !fields.get("name").is_some_and(Value::is_string) {
      return;
   }
   let mut properties: Map<String, Value> = GUILD_PROPERTIES
      .iter()
      .chain(&LIMITS)
      .filter_map(|&key| Some((key.to_owned(), fields.remove(key)?)))
      .collect();
   if let Some(id) = fields.get("id") {
      properties.insert("id".to_owned(), id.clone());
   }
   fields.insert("properties".to_owned(), Value::Object(properties));
   for (key, value) in [
      ("data_mode", Value::from("full")),
      ("lazy", Value::Bool(true)),
      ("version", Value::from(1)),
      ("stage_instances", Value::Array(Vec::new())),
      ("guild_hashes", Value::Object(Map::new())),
   ] {
      fields.entry(key).or_insert(value);
   }
}

/// Discord's default AFK timeout, in seconds.
const AFK_TIMEOUT: u64 = 300;

/// Sets a negative `afk_timeout` to Discord's default.
fn afk_timeout(fields: &mut Value) {
   if let Some(timeout) = fields.get_mut("afk_timeout")
      && timeout.as_i64().is_some_and(i64::is_negative)
   {
      *timeout = Value::from(AFK_TIMEOUT);
   }
}

const VOICE_FLAGS: [&str; 7] =
   ["deaf", "mute", "self_deaf", "self_mute", "self_video", "self_stream", "suppress"];

/// Sets each of `keys` that is present but not true or false to false.
fn force_bools(fields: &mut Value, keys: &[&str]) -> bool {
   let Value::Object(fields) = fields else {
      return false;
   };
   let mut changed = false;
   for &key in keys {
      if fields.get(key).is_some_and(|value| !value.is_boolean()) {
         fields.insert(key.to_owned(), Value::Bool(false));
         changed = true;
      }
   }
   changed
}

/// Spacebar leaves the unused one of a role's icon and emoji empty, and
/// Phoenix then shows that one, which is blank.
fn role(role: &mut Value) -> bool {
   let mut changed = false;
   for key in ["icon", "unicode_emoji"] {
      if let Some(value) = role.get_mut(key)
         && value.as_str() == Some("")
      {
         *value = Value::Null;
         changed = true;
      }
   }
   changed
}

/// Spacebar sends `null` for a relationship's spam and stranger flags, and
/// Phoenix drops every friend from READY when one doesn't decode.
fn relationship(relationship: &mut Value) -> bool {
   force_bools(relationship, &["is_spam_request", "stranger_request"])
}

/// Spacebar's own avatar decorations have short SKU ids where Discord's are
/// snowflakes, and Phoenix drops the whole DM whose recipient wears one. The
/// id is rebuilt from the asset hash, with bit 60 set for a snowflake's length,
/// the same way the Spacebar plugin does so it can still find the image.
fn decorations(value: &mut Value) {
   match value {
      Value::Array(items) => items.iter_mut().for_each(decorations),
      Value::Object(fields) => {
         if let Some(Value::Object(decoration)) = fields.get_mut("avatar_decoration_data")
            && let Some(sku) = decoration_sku(decoration)
         {
            decoration.insert("sku_id".to_owned(), Value::String(sku));
         }
         fields.values_mut().for_each(decorations);
      },
      _ => {},
   }
}

fn decoration_sku(decoration: &Map<String, Value>) -> Option<String> {
   let sku = decoration.get("sku_id").and_then(Value::as_str).unwrap_or_default();
   if sku.len() >= 17 && sku.bytes().all(|b| b.is_ascii_digit()) {
      return None;
   }
   let asset = decoration.get("asset")?.as_str()?;
   let hex = asset.strip_prefix("a_").unwrap_or(asset).get(..15)?;
   u64::from_str_radix(hex, 16).ok().map(|id| (id | 1 << 60).to_string())
}

/// `Channel.type` of a DM and a group.
const DMS: [u64; 2] = [1, 3];

/// Spacebar only counts the messages in a DM that mention the account, where
/// Discord counts them all and Phoenix marks a DM by that count. One left
/// unread gets a count of one, as READY doesn't say how many there are.
fn unread_dms(data: &mut Value) {
   let id = |value: &Value, key: &str| match value.get(key)? {
      Value::String(id) => id.parse::<u64>().ok(),
      id => id.as_u64(),
   };
   let list = |value: &Value| match value {
      Value::Array(items) => items.clone(),
      value => value.get("entries").and_then(Value::as_array).cloned().unwrap_or_default(),
   };
   let muted: Vec<u64> = data
      .get("user_guild_settings")
      .map_or_else(Vec::new, list)
      .iter()
      .filter(|settings| settings.get("guild_id").is_none_or(Value::is_null))
      .filter_map(|settings| settings.get("channel_overrides")?.as_array())
      .flatten()
      .filter(|channel| channel.get("muted").and_then(Value::as_bool) == Some(true))
      .filter_map(|channel| id(channel, "channel_id"))
      .collect();
   let newest: Vec<(u64, u64)> = data
      .get("private_channels")
      .and_then(Value::as_array)
      .into_iter()
      .flatten()
      .filter(|channel| id(channel, "type").is_some_and(|kind| DMS.contains(&kind)))
      .filter_map(|channel| Some((id(channel, "id")?, id(channel, "last_message_id")?)))
      .filter(|(channel, _)| !muted.contains(channel))
      .collect();
   let states = match data.get_mut("read_state") {
      Some(Value::Array(states)) => states,
      Some(Value::Object(held)) => match held.get_mut("entries") {
         Some(Value::Array(states)) => states,
         _ => return,
      },
      _ => return,
   };
   for (channel, newest) in newest {
      let state = states.iter_mut().find(|state| {
         id(state, "id") == Some(channel) && id(state, "read_state_type").unwrap_or(0) == 0
      });
      match state {
         Some(Value::Object(state)) => {
            let read = state.get("last_message_id").and_then(Value::as_str);
            let read = read.and_then(|read| read.parse::<u64>().ok()).unwrap_or(0);
            let counted = state.get("mention_count").and_then(Value::as_u64).unwrap_or(0);
            if newest > read && counted == 0 {
               state.insert("mention_count".to_owned(), Value::from(1));
            }
         },
         // it was never opened, so there is nothing about it.
         _ => states.push(serde_json::json!({
            "id": channel.to_string(),
            "last_message_id": "0",
            "mention_count": 1,
         })),
      }
   }
}

fn each(data: &mut Value, key: &str, fix: fn(&mut Value) -> bool) {
   if let Some(Value::Array(items)) = data.get_mut(key) {
      for item in items {
         fix(item);
      }
   }
}

/// Whether `frame` is the dispatch `name`, which servers put before or after
/// `d`, never inside it.
#[must_use]
pub fn is(frame: &[u8], name: &[u8]) -> bool {
   [&frame[..frame.len().min(64)], &frame[frame.len().saturating_sub(64)..]]
      .iter()
      .any(|end| end.windows(name.len()).any(|window| window == name))
}

/// Whether `frame` says that the server took the token.
#[must_use]
pub fn is_ready(frame: &[u8]) -> bool {
   is(frame, b"\"t\":\"READY\"")
}

/// The dispatches that [`dispatch`] has something to fix in.
const FIXED: [&[u8]; 18] = [
   b"\"t\":\"READY\"",
   b"\"t\":\"READY_SUPPLEMENTAL\"",
   b"\"t\":\"GUILD_CREATE\"",
   b"\"t\":\"GUILD_UPDATE\"",
   b"\"t\":\"GUILD_ROLE_CREATE\"",
   b"\"t\":\"GUILD_ROLE_UPDATE\"",
   b"\"t\":\"USER_UPDATE\"",
   b"\"t\":\"MESSAGE_CREATE\"",
   b"\"t\":\"MESSAGE_UPDATE\"",
   b"\"t\":\"MESSAGE_REACTION_ADD\"",
   b"\"t\":\"MESSAGE_REACTION_REMOVE\"",
   b"\"t\":\"MESSAGE_REACTION_REMOVE_EMOJI\"",
   b"\"t\":\"RELATIONSHIP_ADD\"",
   b"\"t\":\"CHANNEL_CREATE\"",
   b"\"t\":\"CHANNEL_UPDATE\"",
   b"\"t\":\"CHANNEL_DELETE\"",
   b"\"t\":\"GUILD_DELETE\"",
   b"\"t\":\"VOICE_STATE_UPDATE\"",
];

/// A server dispatch fixed up for Phoenix (guild versions, friends and DMs,
/// attachment flags, and the Servers page's tweaks), or `None` to pass it as
/// it is.
pub fn dispatch(frame: &[u8], tweaks: Tweaks) -> Option<Vec<u8>> {
   if !FIXED.into_iter().any(|name| is(frame, name)) {
      return None;
   }
   let mut payload = serde_json::from_slice::<Payload>(frame).ok()?;
   match payload.rest.get("t").and_then(Value::as_str) {
      Some("READY") => {
         crate::profile::note(&payload.d);
         each(&mut payload.d, "guilds", |value| {
            guild(value);
            crate::channel_order::remember_guild(value);
            true
         });
         if tweaks.boosts {
            each(&mut payload.d, "guilds", |value| {
               crate::tweaks::boost(value);
               true
            });
         }
         if let Some(user) = payload.d.get_mut("user") {
            crate::tweaks::account(user, tweaks);
         }
         each(&mut payload.d, "relationships", relationship);
         unread_dms(&mut payload.d);
         decorations(&mut payload.d);
      },
      Some("READY_SUPPLEMENTAL") => {
         let Some(Value::Array(guilds)) = payload.d.get_mut("guilds") else {
            return None;
         };
         if !guilds.iter_mut().fold(false, |changed, guild| voice_states(guild) | changed) {
            return None;
         }
      },
      Some("GUILD_CREATE") => {
         guild(&mut payload.d);
         crate::channel_order::remember_guild(&payload.d);
         if tweaks.boosts {
            crate::tweaks::boost(&mut payload.d);
         }
      },
      Some("GUILD_UPDATE") => {
         each(&mut payload.d, "roles", role);
         flags(&mut payload.d);
         if tweaks.boosts {
            crate::tweaks::boost(&mut payload.d);
         }
      },
      Some("GUILD_ROLE_CREATE" | "GUILD_ROLE_UPDATE") => {
         if !payload.d.get_mut("role").is_some_and(role) {
            return None;
         }
      },
      Some("USER_UPDATE") => {
         if !crate::tweaks::account(&mut payload.d, tweaks) & !crate::profile::numbers(&mut payload.d) {
            return None;
         }
      },
      Some("RELATIONSHIP_ADD") => {
         if !relationship(&mut payload.d) {
            return None;
         }
      },
      Some("MESSAGE_CREATE" | "MESSAGE_UPDATE") => {
         if !crate::attachments::flag_message(&mut payload.d) {
            return None;
         }
      },
      Some("MESSAGE_REACTION_ADD" | "MESSAGE_REACTION_REMOVE" | "MESSAGE_REACTION_REMOVE_EMOJI") => {
         if !crate::reactions::mend_event(&mut payload.d) {
            return None;
         }
      },
      Some("VOICE_STATE_UPDATE") => {
         if !force_bools(&mut payload.d, &VOICE_FLAGS) {
            return None;
         }
      },
      Some(event @ ("CHANNEL_CREATE" | "CHANNEL_UPDATE" | "CHANNEL_DELETE" | "GUILD_DELETE")) => {
         crate::channel_order::follow(event, &payload.d);
         return None;
      },
      _ => return None,
   }
   serde_json::to_vec(&payload).ok()
}

#[cfg(test)]
mod tests {
   use super::{dispatch, sanitise};
   use super::refuses_token;
   use crate::servers::{Takes, Tweaks};

   const SHOWN: Takes = Takes {
      activities: true,
      dates: true,
   };
   const HIDDEN: Takes = Takes {
      activities: false,
      dates: true,
   };

   const OFF: Tweaks = Tweaks {
      boosts: false,
      verified: false,
      claimed: false,
      announce: false,
      upload_limit: false,
   };

   #[test]
   fn trims_identify() {
      let frame = br#"{"op":2,"d":{"token":"t","qos_token":"q","client_state":{},"properties":{"os":"Windows","client_app_state":"focused"},"presence":{"status":"online","since":null,"broadcast":null,"activities":[{"name":"x","type":0,"flags":3,"extra":1,"created_at":5,"timestamps":{"start":1,"end":2}}]}}}"#;
      let out: serde_json::Value = serde_json::from_slice(&sanitise(frame, SHOWN, OFF).unwrap()).unwrap();
      assert_eq!(
         out,
         serde_json::json!({"op":2,"d":{"token":"t","properties":{"os":"Windows"},"presence":{"status":"online","since":null,"activities":[{"name":"x","type":0,"flags":"3","created_at":5,"timestamps":{"start":1,"end":2}}]}}})
      );
   }

   #[test]
   fn leaves_out_subscriptions_turned_off() {
      let frame = br#"{"op":37,"d":{"subscriptions":{"1":{"typing":false,"activities":false,"threads":true,"channels":{}}}}}"#;
      let out: serde_json::Value = serde_json::from_slice(&sanitise(frame, SHOWN, OFF).unwrap()).unwrap();
      assert_eq!(
         out,
         serde_json::json!({"op":37,"d":{"subscriptions":{"1":{"threads":true,"channels":{}}}}})
      );
      let wanted = br#"{"op":37,"d":{"subscriptions":{"1":{"typing":true}}}}"#;
      assert!(sanitise(wanted, SHOWN, OFF).is_none());
   }

   #[test]
   fn empty_role_icons_are_none() {
      let frame = br#"{"op":0,"t":"GUILD_CREATE","s":1,"d":{"id":"1","properties":{},"roles":[{"id":"1","icon":"","unicode_emoji":"x"},{"id":"2","icon":"a","unicode_emoji":""}]}}"#;
      let out: serde_json::Value = serde_json::from_slice(&dispatch(frame, OFF).unwrap()).unwrap();
      assert_eq!(
         out["d"]["roles"],
         serde_json::json!([{"id":"1","icon":null,"unicode_emoji":"x"},{"id":"2","icon":"a","unicode_emoji":null}])
      );
      let frame = br#"{"op":0,"t":"GUILD_ROLE_UPDATE","s":1,"d":{"guild_id":"1","role":{"id":"1","icon":""}}}"#;
      let out: serde_json::Value = serde_json::from_slice(&dispatch(frame, OFF).unwrap()).unwrap();
      assert_eq!(out["d"]["role"]["icon"], serde_json::Value::Null);
   }

   #[test]
   fn trims_voice_states() {
      let frame = br#"{"op":4,"d":{"guild_id":null,"channel_id":null,"self_mute":false,"preferred_regions":["london"]}}"#;
      let out: serde_json::Value = serde_json::from_slice(&sanitise(frame, SHOWN, OFF).unwrap()).unwrap();
      assert_eq!(
         out,
         serde_json::json!({"op":4,"d":{"guild_id":null,"channel_id":null,"self_mute":false}})
      );
      let known = br#"{"op":4,"d":{"guild_id":null,"self_mute":false}}"#;
      assert!(sanitise(known, SHOWN, OFF).is_none());
   }

   #[test]
   fn reads_the_event_name_after_the_payload() {
      let frame = br#"{"op":0,"s":3,"d":{"user_id":"1","self_stream":null,"padding":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"},"t":"VOICE_STATE_UPDATE"}"#;
      let out: serde_json::Value = serde_json::from_slice(&dispatch(frame, OFF).unwrap()).unwrap();
      assert_eq!(out["d"]["self_stream"], false);
   }

   #[test]
   fn fixes_negative_afk_timeouts() {
      let frame = br#"{"t":"READY","s":1,"op":0,"d":{"guilds":[{"id":"1","properties":{"afk_timeout":-1}},{"id":"2","afk_timeout":-1},{"id":"3","properties":{"afk_timeout":900}}]}}"#;
      let out: serde_json::Value = serde_json::from_slice(&dispatch(frame, OFF).unwrap()).unwrap();
      assert_eq!(out["d"]["guilds"][0]["properties"]["afk_timeout"], 300);
      assert_eq!(out["d"]["guilds"][1]["afk_timeout"], 300);
      assert_eq!(out["d"]["guilds"][2]["properties"]["afk_timeout"], 900);
   }

   #[test]
   fn fixes_voice_state_updates() {
      let frame = br#"{"t":"VOICE_STATE_UPDATE","s":3,"op":0,"d":{"user_id":"1","self_stream":null,"self_mute":true}}"#;
      let out: serde_json::Value = serde_json::from_slice(&dispatch(frame, OFF).unwrap()).unwrap();
      assert_eq!(out["d"]["self_stream"], false);
      assert_eq!(out["d"]["self_mute"], true);
      let frame = br#"{"t":"VOICE_STATE_UPDATE","s":4,"op":0,"d":{"user_id":"1","self_mute":true}}"#;
      assert!(dispatch(frame, OFF).is_none());
   }

   #[test]
   fn leaves_other_ops() {
      assert!(sanitise(br#"{"op":1,"d":5}"#, SHOWN, OFF).is_none());
   }

   #[test]
   fn fixes_guild_versions() {
      let frame = br#"{"t":"READY","s":1,"op":0,"d":{"guilds":[{"id":"1","version":"1"}]}}"#;
      let out: serde_json::Value = serde_json::from_slice(&dispatch(frame, OFF).unwrap()).unwrap();
      assert_eq!(out["d"]["guilds"][0]["version"], 1);
      assert!(dispatch(br#"{"t":"READY_SUPPLEMENTAL","s":2,"op":0,"d":{}}"#, OFF).is_none());
      let frame = br#"{"t":"READY_SUPPLEMENTAL","s":2,"op":0,"d":{"guilds":[{"id":"1","voice_states":[{"user_id":"2","self_video":null}]}]}}"#;
      let out: serde_json::Value = serde_json::from_slice(&dispatch(frame, OFF).unwrap()).unwrap();
      assert_eq!(out["d"]["guilds"][0]["voice_states"][0]["self_video"], false);
      let frame = br#"{"t":"READY","s":1,"op":0,"d":{"guilds":[{"id":"1","properties":{"premium_progress_bar_enabled":null},"voice_states":[{"self_stream":null,"self_mute":true}]}]}}"#;
      let out: serde_json::Value = serde_json::from_slice(&dispatch(frame, OFF).unwrap()).unwrap();
      let guild = &out["d"]["guilds"][0];
      assert_eq!(guild["properties"]["premium_progress_bar_enabled"], false);
      assert_eq!(guild["voice_states"][0]["self_stream"], false);
      assert_eq!(guild["voice_states"][0]["self_mute"], true);
   }

   #[test]
   fn fixes_friends_and_dms() {
      let frame = br#"{"t":"READY","s":1,"op":0,"d":{"guilds":[],"relationships":[{"id":"2","type":1,"is_spam_request":null,"stranger_request":null,"user_ignored":false}],"private_channels":[{"id":"3","type":1,"recipients":[{"id":"2","avatar_decoration_data":{"asset":"a_0123456789abcdef0123456789abcdef","sku_id":"1234"}},{"id":"4","avatar_decoration_data":{"asset":"x","sku_id":"1144058844004233369"}}]}]}}"#;
      let out: serde_json::Value = serde_json::from_slice(&dispatch(frame, OFF).unwrap()).unwrap();
      assert_eq!(out["d"]["relationships"][0]["is_spam_request"], false);
      assert_eq!(out["d"]["relationships"][0]["stranger_request"], false);
      assert_eq!(out["d"]["relationships"][0]["user_ignored"], false);
      let recipients = &out["d"]["private_channels"][0]["recipients"];
      let derived = (0x0012_3456_789a_bcde_u64 | 1 << 60).to_string();
      assert_eq!(recipients[0]["avatar_decoration_data"]["sku_id"], derived);
      assert_eq!(recipients[1]["avatar_decoration_data"]["sku_id"], "1144058844004233369");
      let friend = br#"{"t":"RELATIONSHIP_ADD","s":2,"op":0,"d":{"id":"2","type":1,"is_spam_request":false}}"#;
      assert!(dispatch(friend, OFF).is_none());
   }

   #[test]
   fn counts_unread_dms() {
      let frame = br#"{"t":"READY","s":1,"op":0,"d":{"guilds":[],"private_channels":[{"id":"1","type":1,"last_message_id":"20"},{"id":"2","type":1,"last_message_id":"20"},{"id":"3","type":3,"last_message_id":"20"},{"id":"4","type":1,"last_message_id":"20"},{"id":"5","type":1,"last_message_id":"20"},{"id":"6","type":1,"last_message_id":null}],"read_state":{"entries":[{"id":"1","last_message_id":"10","mention_count":0},{"id":"2","last_message_id":"20","mention_count":0},{"id":"3","last_message_id":"10","mention_count":4},{"id":"4","last_message_id":"10","mention_count":0},{"id":"9","last_message_id":"10","mention_count":0}],"partial":false},"user_guild_settings":{"entries":[{"guild_id":null,"channel_overrides":[{"channel_id":"4","muted":true}]}]}}}"#;
      let out: serde_json::Value = serde_json::from_slice(&dispatch(frame, OFF).unwrap()).unwrap();
      let states = out["d"]["read_state"]["entries"].as_array().unwrap();
      let counts: Vec<_> = states.iter().map(|state| (&state["id"], &state["mention_count"])).collect();
      let expected = serde_json::json!([["1", 1], ["2", 0], ["3", 4], ["4", 0], ["9", 0], ["5", 1]]);
      assert_eq!(serde_json::to_value(counts).unwrap(), expected);
   }

   #[test]
   fn applies_tweaks() {
      let on = Tweaks::default();
      let frame = br#"{"op":2,"d":{"token":"t","presence":{"status":"idle","activities":[]}}}"#;
      let out: serde_json::Value = serde_json::from_slice(&sanitise(frame, SHOWN, on).unwrap()).unwrap();
      assert_eq!(out["d"]["presence"]["status"], "offline");
      let frame = br#"{"op":2,"d":{"token":"t","presence":{"status":"invisible","activities":[]}}}"#;
      let out: serde_json::Value = serde_json::from_slice(&sanitise(frame, SHOWN, on).unwrap()).unwrap();
      assert_eq!(out["d"]["presence"]["status"], "invisible");
      let frame = br#"{"t":"READY","s":1,"op":0,"d":{"user":{"id":"1","verified":false},"guilds":[{"id":"9","properties":{"premium_tier":0,"features":[]}}]}}"#;
      let out: serde_json::Value = serde_json::from_slice(&dispatch(frame, on).unwrap()).unwrap();
      assert_eq!(out["d"]["user"]["verified"], true);
      assert_eq!(out["d"]["guilds"][0]["properties"]["premium_tier"], 3);
      let frame = br#"{"t":"USER_UPDATE","s":3,"op":0,"d":{"id":"1","verified":false}}"#;
      let out: serde_json::Value = serde_json::from_slice(&dispatch(frame, on).unwrap()).unwrap();
      assert_eq!(out["d"]["verified"], true);
      assert!(dispatch(frame, OFF).is_none());
   }

   #[test]
   fn dates_only_what_every_check_takes() {
      let takes = Takes {
         activities: true,
         dates: false,
      };
      let sent = |activity: &str| {
         let frame = format!(r#"{{"op":3,"d":{{"status":"online","activities":[{activity}]}}}}"#);
         let out = sanitise(frame.as_bytes(), takes, OFF).unwrap();
         serde_json::from_slice::<serde_json::Value>(&out).unwrap()["d"]["activities"][0].clone()
      };
      let dated = |activity: &str| sent(activity).get("created_at").is_some();
      assert!(dated(r#"{"name":"x","type":0,"timestamps":{"end":5}}"#));
      assert!(dated(r#"{"name":"Custom Status","type":4,"state":"hi","emoji":null}"#));
      for refused in [
         r#"{"name":"x","type":0,"created_at":5,"buttons":["a"],"metadata":{"button_urls":["b"]}}"#,
         r#"{"name":"Spotify","type":2,"created_at":5,"party":{"id":"spotify:1"}}"#,
         r#"{"name":"x","type":0,"platform":"desktop"}"#,
         r#"{"name":"x","type":0,"assets":null}"#,
         r#"{"name":"Custom Status","type":4,"emoji":{"name":"a"}}"#,
      ] {
         assert!(!dated(refused), "{refused}");
      }
      assert_eq!(
         sent(r#"{"name":"x","type":0,"buttons":["a"],"timestamps":{"end":5}}"#),
         serde_json::json!({"name":"x","type":0,"buttons":["a"],"timestamps":{"end":5}})
      );
   }

   #[test]
   fn knows_a_refused_token() {
      assert!(refuses_token(4000, b"Invalid Token"));
      assert!(refuses_token(4000, b"Invalid Token meow TokenExpiredError: jwt expired"));
      assert!(refuses_token(4000, b"User disabled"));
      assert!(!refuses_token(4000, b"Unknown opcode error while handling opcode 2"));
      assert!(!refuses_token(4000, b""));
      assert!(!refuses_token(4009, b"Invalid Token"));
   }

   #[test]
   fn hides_activities() {
      let frame = br#"{"op":3,"d":{"status":"online","activities":[{"name":"x","type":0}]}}"#;
      let out: serde_json::Value =
         serde_json::from_slice(&sanitise(frame, HIDDEN, OFF).unwrap()).unwrap();
      assert_eq!(
         out,
         serde_json::json!({"op":3,"d":{"status":"online","activities":[]}})
      );
   }

   #[test]
   fn nests_a_bots_guilds() {
      let frame = br#"{"t":"GUILD_CREATE","s":2,"op":0,"d":{"id":"9","name":"Home","owner_id":"1","afk_timeout":-1,"channels":[],"unavailable":false}}"#;
      let out: serde_json::Value = serde_json::from_slice(&dispatch(frame, OFF).unwrap()).unwrap();
      let guild = &out["d"];
      assert_eq!(guild["properties"]["name"], "Home");
      assert_eq!(guild["properties"]["id"], "9");
      assert_eq!(guild["properties"]["afk_timeout"], 300);
      assert_eq!((&guild["id"], guild.get("name")), (&serde_json::json!("9"), None));
      let gone = br#"{"t":"READY","s":1,"op":0,"d":{"guilds":[{"id":"9","unavailable":true}]}}"#;
      let out: serde_json::Value = serde_json::from_slice(&dispatch(gone, OFF).unwrap()).unwrap();
      assert_eq!(out["d"]["guilds"][0], serde_json::json!({"id":"9","unavailable":true}));
   }
}
