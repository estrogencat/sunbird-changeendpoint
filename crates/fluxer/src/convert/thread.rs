//! Threads, the posts of forums, and what a forum has besides other channels.

use serde_json::{Map, Value, json};

use super::{
   guild,
   people,
   user::{Kind, U8, U32, fit, put},
};
use crate::{
   json::{id, id_at, items, text},
   state::State,
};

const FORUM: u64 = 15;
const GALLERY: u64 = 16;

/// Whether channels of this `kind` are threads.
#[must_use]
pub const fn is_thread(kind: u64) -> bool {
   matches!(kind, 10..=12)
}

/// Whether channels of this `kind` hold posts instead of messages.
#[must_use]
pub const fn is_forum(kind: u64) -> bool {
   matches!(kind, FORUM | GALLERY)
}

const THREAD: [(&str, Kind); 12] = [
   ("id", Kind::Id),
   ("type", Kind::Uint(0xFFFF)),
   ("name", Kind::Text),
   ("parent_id", Kind::Id),
   ("owner_id", Kind::MaybeId),
   ("last_message_id", Kind::MaybeId),
   ("last_pin_timestamp", Kind::MaybeText),
   ("rate_limit_per_user", Kind::Uint(U32)),
   ("message_count", Kind::Uint(U32)),
   ("total_message_sent", Kind::Uint(U32)),
   ("member_count", Kind::Uint(U32)),
   ("newly_created", Kind::Bool),
];

const METADATA: [(&str, Kind); 6] = [
   ("archived", Kind::Bool),
   ("locked", Kind::Bool),
   ("auto_archive_duration", Kind::Uint(U32)),
   ("invitable", Kind::Bool),
   ("archive_timestamp", Kind::Text),
   ("create_timestamp", Kind::Text),
];

const MEMBER: [(&str, Kind); 5] = [
   ("id", Kind::Id),
   ("user_id", Kind::Id),
   ("join_timestamp", Kind::Text),
   ("flags", Kind::Uint(U32)),
   ("muted", Kind::Bool),
];

/// The ids at `key`, when there is a list of them.
fn ids(from: &Value, key: &str) -> Option<Vec<Value>> {
   from.get(key).filter(|list| list.is_array())?;
   Some(items(from, key).filter_map(id).map(|id| Value::from(id.to_string())).collect())
}

/// Someone in a thread: whose it is, since when and how loud it is for them.
#[must_use]
pub fn member(held: &Value) -> Value {
   let mut out = fit(held, &MEMBER);
   out.entry("flags").or_insert_with(|| json!(0));
   if let Some(muted) = held.get("mute_config") {
      put(&mut out, "mute_config", people::mute(Some(muted)));
   }
   Value::Object(out)
}

/// The same with who they are in the server, as a thread's list of people has
/// it.
#[must_use]
pub fn person(held: &Value, state: &State) -> Value {
   let mut out = member(held);
   if let Some(known) = held.get("member").filter(|known| known.is_object()) {
      out["member"] = guild::member(known, state);
   }
   if let Some(presence) = held.get("presence").filter(|presence| presence.is_object()) {
      out["presence"] = people::presence(presence, state);
   }
   out
}

/// A thread or a post, `None` without what Phoenix can't do without. `state`
/// knows the server when the thread doesn't name it.
#[must_use]
pub fn thread(held: &Value, state: &State) -> Option<Value> {
   let mut out = fit(held, &THREAD);
   if !["id", "type", "parent_id"].iter().all(|key| out.contains_key(*key)) {
      return None;
   }
   let own = id_at(held, "id")?;
   if let Some(guild) = id_at(held, "guild_id")
      .or_else(|| state.guild_of(own))
      .or_else(|| state.guild_of(id_at(held, "parent_id")?))
   {
      put(&mut out, "guild_id", guild.to_string());
   }
   put(&mut out, "flags", held.get("flags").and_then(id).unwrap_or(0));
   let mut metadata = held.get("thread_metadata").map_or_else(Map::new, |metadata| fit(metadata, &METADATA));
   for switch in ["archived", "locked"] {
      metadata.entry(switch).or_insert(Value::Bool(false));
   }
   put(&mut out, "thread_metadata", metadata);
   for list in ["applied_tags", "member_ids_preview"] {
      if let Some(ids) = ids(held, list) {
         put(&mut out, list, ids);
      }
   }
   if let Some(mine) = held.get("member").filter(|mine| mine.is_object()) {
      let mut mine = member(mine);
      // Fluxer leaves these out where they go without saying
      mine["id"] = json!(own.to_string());
      if let Some(me) = id_at(&state.me, "id") {
         mine["user_id"] = json!(me.to_string());
      }
      put(&mut out, "member", mine);
   }
   Some(Value::Object(out))
}

/// The threads of an answer and who of us is in them, below `threads` and
/// `members`.
#[must_use]
pub fn listed(answer: &Value, state: &State) -> Value {
   json!({
      "threads": items(answer, "threads").filter_map(|held| thread(held, state)).collect::<Vec<_>>(),
      "members": items(answer, "members").map(member).collect::<Vec<_>>(),
   })
}

const EMOJI: [(&str, Kind); 2] = [("emoji_id", Kind::MaybeId), ("emoji_name", Kind::MaybeText)];

fn tag(held: &Value) -> Option<Value> {
   let mut out = fit(held, &EMOJI);
   put(&mut out, "id", id_at(held, "id")?.to_string());
   put(&mut out, "name", text(held, "name").unwrap_or_default());
   put(&mut out, "moderated", held.get("moderated").and_then(Value::as_bool).unwrap_or(false));
   Some(Value::Object(out))
}

/// What new threads in a channel start with, which text channels have too.
const STARTS: [(&str, Kind); 2] = [
   ("default_auto_archive_duration", Kind::MaybeUint(U32)),
   ("default_thread_rate_limit_per_user", Kind::Uint(U32)),
];

const LOOK: [(&str, Kind); 3] = [
   ("default_sort_order", Kind::MaybeUint(U8)),
   ("default_forum_layout", Kind::Uint(U8)),
   ("default_tag_setting", Kind::Text),
];

/// Adds what `channel` has for its threads and posts.
pub(super) fn describe(out: &mut Map<String, Value>, channel: &Value, kind: Option<u64>) {
   out.extend(fit(channel, &STARTS));
   if !kind.is_some_and(is_forum) {
      return;
   }
   out.extend(fit(channel, &LOOK));
   put(out, "flags", channel.get("flags").and_then(id).unwrap_or(0));
   put(out, "available_tags", items(channel, "available_tags").filter_map(tag).collect::<Vec<_>>());
   let reaction = channel.get("default_reaction_emoji").filter(|emoji| emoji.is_object());
   put(out, "default_reaction_emoji", reaction.map_or(Value::Null, |emoji| Value::Object(fit(emoji, &EMOJI))));
}

/// One of Phoenix's tags. A new one has no id yet, which Fluxer refuses to
/// find anything else in.
#[must_use]
pub fn tag_up(tag: &Value) -> Value {
   let mut out = Map::new();
   if let Some(known) = id_at(tag, "id").filter(|known| *known != 0) {
      put(&mut out, "id", known.to_string());
   }
   put(&mut out, "name", text(tag, "name").unwrap_or_default());
   put(&mut out, "moderated", tag.get("moderated").and_then(Value::as_bool).unwrap_or(false));
   put(&mut out, "emoji_id", id_at(tag, "emoji_id").map(|emoji| emoji.to_string()));
   put(&mut out, "emoji_name", text(tag, "emoji_name").filter(|name| !name.is_empty()));
   Value::Object(out)
}

const THREAD_CHANGES: [(&str, Kind); 7] = [
   ("name", Kind::Text),
   ("archived", Kind::Bool),
   ("locked", Kind::Bool),
   ("invitable", Kind::Bool),
   ("auto_archive_duration", Kind::Uint(U32)),
   ("rate_limit_per_user", Kind::MaybeUint(U32)),
   ("flags", Kind::Uint(U32)),
];

/// Whether `change` is one to a thread. An archived one isn't known here, but
/// then the change says something that only threads have.
pub(super) fn is_for_thread(change: &Value, held: Option<&Value>) -> bool {
   const ONLY: [&str; 5] = ["archived", "locked", "invitable", "auto_archive_duration", "applied_tags"];
   held
      .and_then(|held| id_at(held, "type"))
      .map_or_else(|| ONLY.iter().any(|key| change.get(key).is_some()), is_thread)
}

/// A change to a thread, or the settings of a new one.
#[must_use]
pub fn thread_up(change: &Value) -> Map<String, Value> {
   let mut out = fit(change, &THREAD_CHANGES);
   if let Some(tags) = ids(change, "applied_tags") {
      put(&mut out, "applied_tags", tags);
   }
   out
}

const FORUM_CHANGES: [(&str, Kind); 4] = [
   ("default_sort_order", Kind::MaybeUint(U8)),
   ("default_forum_layout", Kind::MaybeUint(U8)),
   ("default_tag_setting", Kind::MaybeText),
   ("flags", Kind::Uint(U32)),
];

/// Adds what `change` says of a channel's threads and posts. Fluxer only takes
/// the second part for a forum.
pub(super) fn describe_up(out: &mut Map<String, Value>, change: &Value, kind: Option<u64>) {
   const ONLY: [&str; 5] = [
      "available_tags",
      "default_reaction_emoji",
      "default_sort_order",
      "default_forum_layout",
      "default_tag_setting",
   ];
   out.extend(fit(change, &STARTS));
   // one that was just made may not be known yet
   if !kind.map_or_else(|| ONLY.iter().any(|key| change.get(key).is_some()), is_forum) {
      return;
   }
   out.extend(fit(change, &FORUM_CHANGES));
   if change.get("available_tags").is_some_and(Value::is_array) {
      put(out, "available_tags", items(change, "available_tags").map(tag_up).collect::<Vec<_>>());
   }
   if let Some(emoji) = change.get("default_reaction_emoji") {
      put(out, "default_reaction_emoji", if emoji.is_object() { Value::Object(fit(emoji, &EMOJI)) } else { Value::Null });
   }
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use super::{listed, member, person, tag_up, thread, thread_up};
   use crate::{
      convert::channel::{channel, channel_up},
      state::State,
   };

   fn state() -> State {
      let mut state = State::default();
      state.apply("READY", &json!({
         "user": { "id": "1", "username": "me" },
         "users": [{ "id": "2", "username": "two" }],
         "guilds": [{ "id": "10", "channels": [{ "id": "11", "type": 0 }, { "id": "15", "type": 15 }] }],
      }));
      state
   }

   fn post() -> Value {
      json!({
         "id": "50", "type": 11, "parent_id": "15", "owner_id": "2", "name": "a post", "last_message_id": null,
         "rate_limit_per_user": 0, "flags": 2, "message_count": 3, "total_message_sent": 4, "member_count": 2,
         "thread_metadata": { "archived": false, "auto_archive_duration": 4320, "locked": null,
            "archive_timestamp": "2026-01-01T00:00:00.000Z", "create_timestamp": "2026-01-01T00:00:00.000Z" },
         "applied_tags": ["7", 8, "x"],
         "member": { "flags": 1, "join_timestamp": "2026-01-01T00:00:00.000Z", "muted": false, "mute_config": null },
      })
   }

   #[test]
   fn translates_a_thread() {
      let out = thread(&post(), &state()).unwrap();
      assert_eq!((&out["guild_id"], &out["flags"], &out["applied_tags"]), (&json!("10"), &json!(2), &json!(["7", "8"])));
      assert_eq!((&out["thread_metadata"]["locked"], &out["thread_metadata"]["archived"]), (&json!(false), &json!(false)));
      assert_eq!((&out["member"]["id"], &out["member"]["user_id"]), (&json!("50"), &json!("1")));
      assert!(out.get("permission_overwrites").is_none());
      // the same through the door for channels
      assert_eq!(channel(&post(), &state()).unwrap(), out);
      assert!(thread(&json!({ "id": "50", "type": 11 }), &state()).is_none());
      let bare = thread(&json!({ "id": "50", "type": 11, "parent_id": "11" }), &state()).unwrap();
      assert_eq!(bare["thread_metadata"], json!({ "archived": false, "locked": false }));
   }

   #[test]
   fn translates_who_is_in_one() {
      let held = json!({
         "id": "50", "user_id": "2", "flags": 0, "join_timestamp": "2026-01-01T00:00:00.000Z",
         "member": { "user": { "id": "2" }, "nick": "t", "roles": [] }, "presence": null,
      });
      let out = person(&held, &state());
      assert_eq!((&out["member"]["user"]["username"], &out["member"]["nick"]), (&json!("two"), &json!("t")));
      assert!(out.get("presence").is_none() && out.get("mute_config").is_none());
      assert_eq!(member(&json!({ "mute_config": null }))["mute_config"], Value::Null);
      let all = listed(&json!({ "threads": [post(), { "id": "1" }], "members": [held] }), &state());
      assert_eq!((all["threads"].as_array().unwrap().len(), all["members"].as_array().unwrap().len()), (1, 1));
   }

   #[test]
   fn describes_forums() {
      let forum = json!({
         "id": "15", "type": 15, "guild_id": "10", "name": "help", "flags": 16, "default_sort_order": null,
         "default_forum_layout": 1, "default_tag_setting": "match_some", "default_reaction_emoji": null,
         "default_auto_archive_duration": null, "default_thread_rate_limit_per_user": 5,
         "available_tags": [{ "id": "7", "name": "solved", "moderated": true, "emoji_id": null, "emoji_name": "x" }, {}],
      });
      let out = channel(&forum, &state()).unwrap();
      assert_eq!((&out["flags"], &out["default_forum_layout"]), (&json!(16), &json!(1)));
      assert_eq!(out["available_tags"], json!([
         { "id": "7", "name": "solved", "moderated": true, "emoji_id": null, "emoji_name": "x" },
      ]));
      assert_eq!((&out["default_reaction_emoji"], &out["default_sort_order"]), (&Value::Null, &Value::Null));
      let text = channel(&json!({ "id": "11", "type": 0, "flags": 9, "default_thread_rate_limit_per_user": 3 }), &state());
      let text = text.unwrap();
      assert_eq!((&text["flags"], &text["default_thread_rate_limit_per_user"]), (&json!(0), &json!(3)));
      assert!(text.get("available_tags").is_none());
   }

   #[test]
   fn sends_changes_up() {
      let up = thread_up(&json!({ "archived": true, "locked": null, "applied_tags": ["7"], "topic": "x", "flags": 2 }));
      assert_eq!(Value::Object(up), json!({ "archived": true, "applied_tags": ["7"], "flags": 2 }));
      assert_eq!(
         tag_up(&json!({ "id": "", "name": "new", "emoji_name": "" })),
         json!({ "name": "new", "moderated": false, "emoji_id": null, "emoji_name": null }),
      );
      let change = json!({
         "flags": 16, "available_tags": [{ "id": "7", "name": "a" }], "default_reaction_emoji": null,
         "default_sort_order": 1, "default_auto_archive_duration": 1440,
      });
      let forum = channel_up(&change, Some(&json!({ "id": "15", "type": 15 })));
      assert_eq!((&forum["flags"], &forum["default_sort_order"]), (&json!(16), &json!(1)));
      assert_eq!((&forum["available_tags"][0]["id"], &forum["default_reaction_emoji"]), (&json!("7"), &Value::Null));
      assert_eq!(channel_up(&change, None), forum);
      let text = channel_up(&change, Some(&json!({ "id": "11", "type": 0 })));
      assert_eq!(text, json!({ "default_auto_archive_duration": 1440 }));
      let thread = json!({ "locked": true, "nsfw": false });
      assert_eq!(channel_up(&thread, Some(&post())), json!({ "locked": true }));
      assert_eq!(channel_up(&thread, None), json!({ "locked": true }));
      // a new one says itself what it is
      assert_eq!(channel_up(&json!({ "type": 15, "flags": 0 }), None), json!({ "type": 15, "flags": 0 }));
   }
}
