//! Channels, DMs and groups.

use serde_json::{Map, Value, json};

use super::{
   link,
   thread,
   user::{self, Kind, U32, fit, put},
};
use crate::{
   json::{id, id_at, items},
   state::State,
};

/// Fluxer's personal notes, which Discord has nothing like.
const NOTES: u64 = 999;
const DM: u64 = 1;
const VOICE: u64 = 2;
const GROUP: u64 = 3;
const STAGE: u64 = 13;
const BITRATE: u64 = 64_000;

const ATTACH_FILES: u64 = 1 << 15;
const VOICE_MESSAGES: u64 = 1 << 46;
/// Permissions only Fluxer has, which a change has to keep.
const FLUXER_ONLY: u64 = 0b1111 << 53;

/// Fluxer's permissions for Phoenix. Fluxer lets whoever may attach files send
/// voice messages, which Discord has a permission of its own for.
pub(super) const fn permissions(bits: u64) -> u64 {
   if bits & ATTACH_FILES == 0 { bits } else { bits | VOICE_MESSAGES }
}

/// Phoenix's permissions for Fluxer, over those `held` there now.
pub(super) fn permissions_up(bits: u64, held: Option<u64>) -> u64 {
   let bits = bits & !VOICE_MESSAGES;
   held.map_or(bits, |held| bits & !FLUXER_ONLY | held & FLUXER_ONLY)
}

const CHANNEL: [(&str, Kind); 15] = [
   ("id", Kind::Id),
   ("type", Kind::Uint(0xFFFF)),
   ("name", Kind::MaybeText),
   ("topic", Kind::MaybeText),
   ("position", Kind::Int),
   ("parent_id", Kind::MaybeId),
   ("rate_limit_per_user", Kind::MaybeUint(U32)),
   ("bitrate", Kind::MaybeUint(U32)),
   ("user_limit", Kind::MaybeUint(U32)),
   ("rtc_region", Kind::MaybeText),
   ("last_message_id", Kind::MaybeId),
   ("last_pin_timestamp", Kind::MaybeText),
   ("icon", Kind::MaybeText),
   ("owner_id", Kind::MaybeId),
   ("nsfw", Kind::Bool),
];

/// What a server's channel takes from around it.
#[derive(Default)]
pub(super) struct Around<'a> {
   pub guild:  Option<u64>,
   /// Its category.
   pub parent: Option<&'a Value>,
   /// Whether the whole server is for adults.
   pub nsfw:   bool,
}

fn flag(value: &Value, key: &str) -> Option<bool> {
   value.get(key)?.as_bool()
}

/// A role's or member's overwrite, without its id.
fn overwrite(kind: u64, allow: u64, deny: u64) -> Map<String, Value> {
   let mut out = Map::new();
   put(&mut out, "type", kind);
   put(&mut out, "allow", allow.to_string());
   put(&mut out, "deny", deny.to_string());
   out
}

fn overwrite_kind(overwrite: &Value) -> Option<u64> {
   let kind = overwrite.get("type")?;
   match kind.as_str() {
      Some("role") => Some(0),
      Some("member") => Some(1),
      _ => id(kind).filter(|kind| *kind <= 1),
   }
}

fn bits(value: &Value, key: &str) -> u64 {
   value.get(key).and_then(id).unwrap_or(0)
}

fn overwrite_down(held: &Value) -> Option<Value> {
   let target = id_at(held, "id")?;
   let mut out = overwrite(
      overwrite_kind(held)?,
      permissions(bits(held, "allow")),
      permissions(bits(held, "deny")),
   );
   put(&mut out, "id", target.to_string());
   Some(Value::Object(out))
}

fn server(out: &mut Map<String, Value>, channel: &Value, around: &Around) {
   if let Some(guild) = around.guild {
      put(out, "guild_id", guild.to_string());
   }
   out.entry("parent_id").or_insert(Value::Null);
   out.entry("position").or_insert(Value::from(0));
   // Fluxer's `nsfw` is the channel's own mark, Discord's is what applies
   let nsfw = flag(channel, "nsfw_override")
      .or_else(|| flag(around.parent?, "nsfw_override"))
      .unwrap_or_else(|| around.nsfw || flag(channel, "nsfw") == Some(true));
   put(out, "nsfw", nsfw);
   let overwrites: Vec<Value> = items(channel, "permission_overwrites").filter_map(overwrite_down).collect();
   put(out, "permission_overwrites", overwrites);
   if matches!(out.get("type").and_then(Value::as_u64), Some(VOICE | STAGE)) {
      out.entry("bitrate").or_insert(Value::from(BITRATE));
      out.entry("user_limit").or_insert(Value::from(0));
   }
}

fn private(out: &mut Map<String, Value>, channel: &Value, state: &State) {
   // a closed DM comes without its people, so they are looked up
   let listed = channel.get("recipients").or_else(|| state.channel(id_at(channel, "id")?)?.get("recipients"));
   let recipients: Vec<Value> = listed
      .and_then(Value::as_array)
      .into_iter()
      .flatten()
      .filter_map(|held| {
         let known = held.get("id").map_or_else(|| id(held), id)?;
         let named = json!({ "id": known.to_string() });
         Some(user::user(state.whole(if held.is_object() { held } else { &named })))
      })
      .collect();
   put(out, "recipients", recipients);
   put(out, "is_spam", false);
}

pub(super) fn build(channel: &Value, state: &State, around: &Around) -> Option<Value> {
   let kind = channel.get("type").and_then(id);
   if kind == Some(NOTES) {
      return None;
   }
   if kind.is_some_and(thread::is_thread) {
      return thread::thread(channel, state);
   }
   let mut out = fit(channel, &CHANNEL);
   // nothing can be done with one that has no id
   if !out.contains_key("id") {
      return None;
   }
   put(&mut out, "flags", 0);
   if matches!(kind, Some(DM | GROUP)) {
      private(&mut out, channel, state);
   } else {
      server(&mut out, channel, around);
      thread::describe(&mut out, channel, kind);
      if link::is_link(channel) {
         link::show(&mut out, channel);
      }
   }
   Some(Value::Object(out))
}

/// A channel, or `None` for personal notes, which Discord doesn't have. `state`
/// has the recipients that are only named by id.
#[must_use]
pub fn channel(channel: &Value, state: &State) -> Option<Value> {
   let guild = id_at(channel, "guild_id").or_else(|| state.guild_of(id_at(channel, "id")?));
   let around = Around {
      guild,
      parent: id_at(channel, "parent_id").and_then(|parent| state.channel(parent)),
      nsfw: guild
         .and_then(|guild| state.guilds.get(&guild)?.field("nsfw")?.as_bool())
         .unwrap_or(false),
   };
   build(channel, state, &around)
}

fn held_overwrite(channel: Option<&Value>, target: u64) -> Option<&Value> {
   items(channel?, "permission_overwrites").find(|held| id_at(held, "id") == Some(target))
}

/// One overwrite of a channel, for `PUT /channels/{id}/permissions/{target}`.
/// `held` is Fluxer's current channel.
#[must_use]
pub fn overwrite_up(change: &Value, target: u64, held: Option<&Value>) -> Value {
   let now = held_overwrite(held, target);
   let kind = overwrite_kind(change).or_else(|| overwrite_kind(now?)).unwrap_or(0);
   let up = |key: &str| permissions_up(bits(change, key), now.map(|now| bits(now, key)));
   Value::Object(overwrite(kind, up("allow"), up("deny")))
}

const CHANGES: [(&str, Kind); 12] = [
   ("type", Kind::Uint(0xFFFF)),
   ("name", Kind::Text),
   ("topic", Kind::MaybeText),
   ("url", Kind::MaybeText),
   ("parent_id", Kind::MaybeId),
   ("bitrate", Kind::MaybeUint(U32)),
   ("user_limit", Kind::MaybeUint(U32)),
   ("rate_limit_per_user", Kind::MaybeUint(U32)),
   ("nsfw", Kind::Bool),
   ("rtc_region", Kind::MaybeText),
   ("icon", Kind::MaybeText),
   ("owner_id", Kind::MaybeId),
];

/// A new channel in a server, or a change to one. `held` is Fluxer's current
/// one, whose permission bits that Discord doesn't know have to stay.
#[must_use]
pub fn channel_up(change: &Value, held: Option<&Value>) -> Value {
   if thread::is_for_thread(change, held) {
      return Value::Object(thread::thread_up(change));
   }
   let mut out = fit(change, &CHANGES);
   // a group changes hands with `owner` in Discord
   if let Some(owner) = id_at(change, "owner") {
      put(&mut out, "owner_id", owner.to_string());
   }
   if let Some(nicks) = change.get("nicks").filter(|nicks| nicks.is_object()) {
      put(&mut out, "nicks", nicks.clone());
   }
   if change.get("permission_overwrites").is_some_and(Value::is_array) {
      let overwrites: Vec<Value> = items(change, "permission_overwrites")
         .filter_map(|wanted| {
            let target = id_at(wanted, "id")?;
            let mut up = overwrite_up(wanted, target, held);
            up["id"] = Value::from(target.to_string());
            Some(up)
         })
         .collect();
      put(&mut out, "permission_overwrites", overwrites);
   }
   let kind = change.get("type").and_then(id).or_else(|| id_at(held?, "type"));
   thread::describe_up(&mut out, change, kind);
   if held.is_some_and(link::is_link) {
      link::change_up(&mut out);
   }
   Value::Object(out)
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use super::{channel, channel_up, overwrite_up};
   use crate::state::State;

   fn state() -> State {
      let mut state = State::default();
      state.apply("READY", &json!({
         "user": { "id": "1", "username": "me" },
         "users": [{ "id": "2", "username": "two", "discriminator": "0002", "flags": 4 }],
         "private_channels": [{ "id": "20", "type": 1, "recipients": [{ "id": "2", "username": "two" }] }],
         "guilds": [{
            "id": "10",
            "properties": { "id": "10", "nsfw": true },
            "channels": [
               { "id": "12", "type": 4, "nsfw_override": false },
               { "id": "11", "type": 0, "parent_id": "12" },
            ],
         }],
      }));
      state
   }

   #[test]
   fn translates_a_server_channel() {
      let out = channel(
         &json!({
            "id": "11", "type": 0, "guild_id": "10", "name": "general", "topic": null, "position": "3",
            "parent_id": null, "nsfw": false, "nsfw_override": null, "content_warning_level": 0,
            "last_message_id": null, "rate_limit_per_user": 0, "bitrate": null,
            "permission_overwrites": [
               { "id": "10", "type": 0, "allow": "32768", "deny": "2048" },
               { "id": "2", "type": "member", "allow": null },
               { "type": 0, "allow": "1" },
               { "id": "3", "type": 7 },
            ],
         }),
         &state(),
      )
      .unwrap();
      assert_eq!((&out["position"], &out["flags"], &out["nsfw"]), (&json!(3), &json!(0), &json!(true)));
      assert_eq!(out["parent_id"], Value::Null);
      assert_eq!(out["permission_overwrites"], json!([
         { "id": "10", "type": 0, "allow": ((1_u64 << 46) | 32768).to_string(), "deny": "2048" },
         { "id": "2", "type": 1, "allow": "0", "deny": "0" },
      ]));
      assert!(out.get("nsfw_override").is_none() && out.get("content_warning_level").is_none());
   }

   #[test]
   fn fills_what_a_channel_leaves_out() {
      let state = state();
      // the category's mark beats the server's
      let child = channel(&json!({ "id": "11", "type": 0, "parent_id": "12" }), &state).unwrap();
      assert_eq!((&child["nsfw"], &child["guild_id"]), (&json!(false), &json!("10")));
      let voice = channel(&json!({ "id": "13", "type": 2, "guild_id": "10", "name": null }), &state).unwrap();
      assert_eq!((&voice["bitrate"], &voice["user_limit"]), (&json!(64_000), &json!(0)));
      assert_eq!((&voice["position"], &voice["permission_overwrites"]), (&json!(0), &json!([])));
      let category = channel(&json!({ "id": "12", "type": 4, "guild_id": "10" }), &state).unwrap();
      assert_eq!(category["parent_id"], Value::Null);
   }

   #[test]
   fn drops_kinds_discord_lacks() {
      let state = State::default();
      assert!(channel(&json!({ "id": "1", "type": "999" }), &state).is_none());
      assert!(channel(&json!({ "id": null, "type": 0 }), &state).is_none());
      assert!(channel(&json!({ "id": "1", "type": 77 }), &state).is_some());
   }

   #[test]
   fn translates_dms_and_groups() {
      let state = state();
      let group = channel(
         &json!({
            "id": "21", "type": 3, "name": null, "icon": null, "owner_id": "1", "nicks": { "2": "t" },
            "recipients": [{ "id": "2" }, "4", { "username": "no id" }],
         }),
         &state,
      )
      .unwrap();
      assert!(group.get("nicks").is_none() && group.get("permission_overwrites").is_none());
      assert_eq!(group["recipients"], json!([
         { "id": "2", "username": "two", "discriminator": "0002", "public_flags": 2 },
         { "id": "4" },
      ]));
      // a closed DM arrives without its people
      let closed = channel(&json!({ "id": "20", "type": 1 }), &state).unwrap();
      assert_eq!(closed["recipients"][0]["username"], "two");
      let alone = channel(&json!({ "id": "22", "type": 3 }), &state).unwrap();
      assert_eq!(alone["recipients"], json!([]));
   }

   #[test]
   fn keeps_fluxer_permissions_on_the_way_up() {
      let kept = (1_u64 << 54) | (1 << 56);
      let held = json!({ "permission_overwrites": [{ "id": "10", "type": 0, "allow": kept.to_string(), "deny": "0" }] });
      let wanted = ((1_u64 << 46) | 32768 | (1 << 53)).to_string();
      let out = channel_up(
         &json!({
            "name": "x", "type": 0, "nsfw": null, "position": 4, "flags": 0, "parent_id": null,
            "permission_overwrites": [{ "id": "10", "type": 0, "allow": wanted, "deny": "1024" }],
         }),
         Some(&held),
      );
      assert_eq!(out, json!({
         "name": "x", "type": 0, "parent_id": null,
         "permission_overwrites": [{ "id": "10", "type": 0, "allow": (kept | 32768).to_string(), "deny": "1024" }],
      }));
      assert_eq!(
         overwrite_up(&json!({ "allow": "1" }), 10, Some(&held)),
         json!({ "type": 0, "allow": (kept | 1).to_string(), "deny": "0" }),
      );
      // nothing to keep for a new one
      let new = overwrite_up(&json!({ "type": 1, "allow": wanted }), 2, None);
      assert_eq!(new["allow"], (32768 | (1_u64 << 53)).to_string());
      assert_eq!(channel_up(&json!({ "owner": "2" }), None), json!({ "owner_id": "2" }));
   }
}
