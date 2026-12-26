//! Threads, the posts of forums and their tags.

use serde_json::{Value, json};

use super::{Ask, Reply, Route, ok, said};
use crate::{
   Answer,
   convert::{
      channel::channel,
      guild,
      message,
      people,
      thread::{self, is_forum, listed, tag_up, thread, thread_up},
   },
   json::{id, id_at, items},
};

pub(super) const ROUTES: &[Route] = &[
   ("POST", "/channels/{id}/threads", start),
   ("POST", "/channels/{id}/messages/{id}/threads", |ask| made(ask, &Value::Object(thread_up(&ask.call.body)))),
   ("GET", "/guilds/{id}/threads/active", |ask| Ok(active(ask))),
   ("GET", "/channels/{id}/threads/archived/public", archived),
   ("GET", "/channels/{id}/threads/archived/private", archived),
   ("GET", "/channels/{id}/users/@me/threads/archived/private", archived),
   ("GET", "/channels/{id}/threads/search", search),
   ("PUT", "/channels/{id}/thread-members/@me", |ask| ask.same()),
   ("PUT", "/channels/{id}/thread-members/{id}", |ask| ask.same()),
   ("DELETE", "/channels/{id}/thread-members/@me", |ask| ask.same()),
   ("DELETE", "/channels/{id}/thread-members/{id}", |ask| ask.same()),
   ("PATCH", "/channels/{id}/thread-members/@me/settings", settings),
   ("POST", "/channels/{id}/post-data", posts),
   ("POST", "/channels/{id}/tags", |ask| tag(ask, true)),
   ("PUT", "/channels/{id}/tags/{id}", |ask| tag(ask, true)),
   ("DELETE", "/channels/{id}/tags/{id}", |ask| tag(ask, false)),
];

/// How many posts Fluxer tells of at once.
const POSTS: usize = 100;
const LOST: &str = "Something went wrong with your file. Remove it, add it again and then post it.";

/// A new thread or, in a forum, a new post with its first message.
fn start(ask: &Ask) -> Reply {
   let body = &ask.call.body;
   let mut up = thread_up(body);
   let forum = ask.with(|state| state.channel(ask.id(0)).and_then(|held| id_at(held, "type")).is_some_and(is_forum));
   if let Some(first) = body.get("message").filter(|first| forum || first.is_object()) {
      if message::lost_upload(first) {
         return Err(said(LOST));
      }
      let mut first = message::message_up(first);
      if let Value::Object(first) = &mut first {
         for not_here in ["message_reference", "nonce", "tts"] {
            first.remove(not_here);
         }
      }
      up.insert("message".to_owned(), first);
   } else if let Some(kind) = body.get("type").and_then(id) {
      up.insert("type".to_owned(), json!(kind));
   }
   made(ask, &Value::Object(up))
}

/// Asks for a thread to be made and gives it with its first message.
fn made(ask: &Ask, up: &Value) -> Reply {
   let held = ask.send("POST", &ask.call.path, Some(up))?;
   ask.with(|state| {
      let mut out = thread(&held, state).ok_or_else(Answer::unknown)?;
      if let Some(first) = held.get("message").filter(|first| first.is_object()) {
         out["message"] = message::message(first, state);
      }
      Ok(Answer::of(201, out))
   })
}

/// The threads that are open. Fluxer only lists them for bots, but has told
/// of them already.
fn active(ask: &Ask) -> Answer {
   ok(ask.with(|state| {
      let all: Vec<Value> = state.guilds.get(&ask.id(0)).into_iter().flat_map(|guild| guild.threads.values()).cloned().collect();
      let mine: Vec<Value> = all.iter().filter_map(|thread| thread.get("member")).cloned().collect();
      listed(&json!({ "threads": all, "members": mine }), state)
   }))
}

fn is(value: &Value, key: &str) -> bool {
   value.get(key).and_then(Value::as_bool) == Some(true)
}

fn archived(ask: &Ask) -> Reply {
   let found = ask.get(&format!("{}{}", ask.call.path, ask.query(100, &["before"])))?;
   let mut out = ask.with(|state| listed(&found, state));
   out["has_more"] = json!(is(&found, "has_more"));
   Ok(ok(out))
}

fn search(ask: &Ask) -> Reply {
   const KEYS: [&str; 9] =
      ["name", "tag_setting", "archived", "sort_by", "sort_order", "offset", "max_id", "min_id", "slop"];
   let mut query = ask.query(25, &KEYS);
   // Discord puts the tags into one, with commas
   for tag in ask.call.query.iter().filter(|(key, _)| key == "tag").flat_map(|(_, tags)| tags.split(',')) {
      if tag.parse::<u64>().is_ok() {
         query.push_str(if query.is_empty() { "?tag=" } else { "&tag=" });
         query.push_str(tag);
      }
   }
   let found = ask.get(&format!("{}{query}", ask.call.path))?;
   if !found.get("threads").is_some_and(Value::is_array) {
      return Ok(message::not_ready());
   }
   Ok(ok(ask.with(|state| {
      let mut out = listed(&found, state);
      out["first_messages"] = items(&found, "first_messages").map(|first| message::message(first, state)).collect();
      out["has_more"] = json!(is(&found, "has_more"));
      out["total_results"] = json!(found.get("total_results").and_then(Value::as_u64).unwrap_or(0));
      out
   })))
}

/// How loud a thread is for the account.
fn settings(ask: &Ask) -> Reply {
   /// All, only mentions, or nothing. The other flag is Fluxer's to set.
   const LOUDNESS: u64 = 0b1110;
   let change = &ask.call.body;
   let mut up = json!({});
   if let Some(flags) = change.get("flags").and_then(id) {
      up["flags"] = json!(flags & LOUDNESS);
   }
   if let Some(muted) = change.get("muted").filter(|muted| muted.is_boolean()) {
      up["muted"] = muted.clone();
   }
   if let Some(until) = change.get("mute_config") {
      up["mute_config"] = people::mute(Some(until));
   }
   let new = ask.send("PATCH", &ask.call.path, Some(&up))?;
   if new.is_object() {
      return Ok(ok(thread::member(&new)));
   }
   // it was like that already
   let held = ask.with(|state| state.channel(ask.id(0)).and_then(|held| held.get("member")).map(thread::member));
   Ok(held.map_or_else(Answer::empty, ok))
}

/// Who wrote some posts, and what they start with.
fn posts(ask: &Ask) -> Reply {
   let wanted: Vec<Value> =
      items(&ask.call.body, "thread_ids").filter_map(id).map(|post| json!(post.to_string())).collect();
   let mut out = serde_json::Map::new();
   for some in wanted.chunks(POSTS) {
      let found = ask.send("POST", &ask.call.path, Some(&json!({ "thread_ids": some })))?;
      let state = ask.state();
      for (post, held) in found.get("threads").and_then(Value::as_object).into_iter().flatten() {
         let part = |key: &str| held.get(key).filter(|part| part.is_object());
         out.insert(post.clone(), json!({
            "owner": part("owner").map(|owner| guild::member(owner, &state)),
            "first_message": part("first_message").map(|first| message::message(first, &state)),
         }));
      }
   }
   Ok(ok(json!({ "threads": out })))
}

fn tag(ask: &Ask, new: bool) -> Reply {
   let mut up = tag_up(&ask.call.body);
   if let Value::Object(up) = &mut up {
      up.remove("id");
   }
   let held = ask.send(&ask.call.method, &ask.call.path, new.then_some(&up))?;
   ask.with(|state| channel(&held, state)).map(ok).ok_or_else(Answer::unknown)
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use crate::rest::testing::{Fake, call};

   fn thread(id: &str, parent: &str) -> Value {
      json!({
         "id": id, "type": 11, "guild_id": "10", "parent_id": parent, "name": "t", "owner_id": "2", "flags": 0,
         "thread_metadata": { "archived": false, "locked": false, "auto_archive_duration": 4320 },
      })
   }

   fn with_forum(answers: &[(&str, u16, Value)]) -> Fake {
      let fake = Fake::new(answers);
      fake.account.state().apply("CHANNEL_CREATE", &json!({ "id": "16", "type": 15, "guild_id": "10", "name": "help" }));
      fake
   }

   #[test]
   fn starts_threads_and_posts() {
      let mut post = thread("50", "16");
      post["message"] = json!({ "id": "50", "channel_id": "50", "content": "hi", "author": { "id": "2" } });
      let fake = with_forum(&[
         ("POST /channels/16/threads", 201, post),
         ("POST /channels/11/threads", 201, thread("51", "11")),
         ("POST /channels/11/messages/9/threads", 201, thread("9", "11")),
      ]);
      let out = fake.serve(&call("POST", "/channels/16/threads?use_nested_fields=true", &json!({
         "name": "t", "applied_tags": ["7"], "auto_archive_duration": 4320, "type": 11,
         "message": { "content": "hi", "nonce": "1", "tts": false, "flags": 0 },
      })));
      assert_eq!((out.status, &out.body["message"]["author"]["username"]), (201, &json!("two")));
      let sent = fake.only().1;
      assert_eq!((&sent["message"]["content"], &sent["applied_tags"]), (&json!("hi"), &json!(["7"])));
      assert!(sent["message"].get("nonce").is_none() && sent.get("type").is_none());
      fake.serve(&call("POST", "/channels/11/threads", &json!({ "name": "t", "type": 12, "invitable": true, "location": "x" })));
      assert_eq!(fake.asked()[1].1, json!({ "name": "t", "type": 12, "invitable": true }));
      let out = fake.serve(&call("POST", "/channels/11/messages/9/threads", &json!({ "name": "t" })));
      assert_eq!((out.status, &out.body["id"]), (201, &json!("9")));
   }

   #[test]
   fn lists_threads() {
      let list = json!({ "threads": [thread("50", "11"), { "id": "x" }], "members": [{ "id": "50", "user_id": "1" }], "has_more": true });
      let mut found = list.clone();
      found["first_messages"] = json!([{ "id": "50", "channel_id": "50" }]);
      found["total_results"] = json!(1);
      let fake = Fake::new(&[
         ("GET /channels/11/threads/archived/public?limit=25&before=2026-01-01T00%3A00%3A00Z", 200, list),
         ("GET /channels/16/threads/search?limit=25&sort_by=relevance&tag=7&tag=8", 200, found),
         ("GET /channels/17/threads/search", 202, json!({ "code": "SEARCH_INDEX_NOT_READY", "retry_after": 2 })),
      ]);
      let out = fake.serve(&call("GET", "/channels/11/threads/archived/public?limit=25&before=2026-01-01T00%3A00%3A00Z", &Value::Null));
      assert_eq!((out.body["threads"].as_array().unwrap().len(), &out.body["has_more"]), (1, &json!(true)));
      let out = fake.serve(&call("GET", "/channels/16/threads/search?tag=7%2C8&limit=25&sort_by=relevance", &Value::Null));
      assert_eq!((&out.body["total_results"], &out.body["first_messages"][0]["id"]), (&json!(1), &json!("50")));
      let out = fake.serve(&call("GET", "/channels/17/threads/search", &Value::Null));
      assert_eq!((out.status, &out.body["code"]), (202, &json!(110_000)));
      // the open ones are known already
      let mut own = thread("50", "11");
      own["member"] = json!({ "flags": 1 });
      fake.account.state().apply("THREAD_CREATE", &own);
      let out = fake.serve(&call("GET", "/guilds/10/threads/active", &Value::Null));
      assert_eq!((&out.body["threads"][0]["id"], fake.asked().len()), (&json!("50"), 3));
      assert_eq!(out.body["members"].as_array().unwrap().len(), 1);
   }

   #[test]
   fn joins_and_mutes() {
      let path = "/channels/50/thread-members/@me/settings";
      let fake = Fake::new(&[]);
      let mut own = thread("50", "11");
      own["member"] = json!({ "flags": 3, "muted": false, "mute_config": null });
      fake.account.state().apply("THREAD_CREATE", &own);
      let out = fake.serve(&call("PATCH", path, &json!({ "flags": 3, "muted": false, "mute_config": null })));
      assert_eq!(fake.only().1, json!({ "flags": 2, "muted": false, "mute_config": null }));
      assert_eq!((out.status, &out.body["flags"]), (200, &json!(3)));
      assert_eq!(fake.serve(&call("PUT", "/channels/50/thread-members/@me?location=x", &Value::Null)).status, 204);
      assert_eq!(fake.asked()[1].0, "PUT /channels/50/thread-members/@me");
      assert_eq!(fake.serve(&call("DELETE", "/channels/50/thread-members/2", &Value::Null)).status, 204);
   }

   #[test]
   fn edits_a_thread_like_a_channel() {
      let fake = Fake::new(&[("PATCH /channels/50", 200, thread("50", "11"))]);
      fake.account.state().apply("THREAD_CREATE", &thread("50", "11"));
      let change = json!({ "archived": true, "locked": true, "applied_tags": [], "nsfw": false });
      let out = fake.serve(&call("PATCH", "/channels/50", &change));
      assert_eq!((out.status, &out.body["parent_id"]), (200, &json!("11")));
      assert_eq!(fake.only().1, json!({ "archived": true, "locked": true, "applied_tags": [] }));
      // and it is no channel of the server
      assert!(!fake.account.state().guilds[&10].channels.contains_key(&50));
   }

   #[test]
   fn tells_of_posts_and_tags() {
      let forum = json!({ "id": "16", "type": 15, "guild_id": "10", "available_tags": [{ "id": "7", "name": "a" }] });
      let fake = with_forum(&[
         ("POST /channels/16/post-data", 200, json!({ "threads": {
            "50": { "owner": { "user": { "id": "2" }, "roles": [] }, "first_message": { "id": "50", "channel_id": "50" } },
            "51": { "owner": null, "first_message": null },
         } })),
         ("POST /channels/16/tags", 200, forum.clone()),
         ("DELETE /channels/16/tags/7", 200, forum),
      ]);
      let out = fake.serve(&call("POST", "/channels/16/post-data", &json!({ "thread_ids": ["50", 51] })));
      assert_eq!(fake.only().1, json!({ "thread_ids": ["50", "51"] }));
      assert_eq!(out.body["threads"]["50"]["owner"]["user"]["username"], "two");
      assert_eq!(out.body["threads"]["51"], json!({ "owner": null, "first_message": null }));
      let out = fake.serve(&call("POST", "/channels/16/tags", &json!({ "id": "0", "name": "a", "moderated": true })));
      assert_eq!(out.body["available_tags"][0]["name"], "a");
      assert_eq!(fake.asked()[1].1, json!({ "name": "a", "moderated": true, "emoji_id": null, "emoji_name": null }));
      fake.serve(&call("DELETE", "/channels/16/tags/7", &Value::Null));
      assert_eq!(fake.asked()[2].1, Value::Null);
   }
}
