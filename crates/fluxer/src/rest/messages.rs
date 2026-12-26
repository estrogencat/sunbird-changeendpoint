//! Messages, reactions, pins, polls, files and GIFs.

use serde_json::{Value, json};

use super::{Ask, Reply, Route, each, favorites, ok, said};
use crate::{
   Answer,
   Call,
   convert::{link, message, user},
   json::{escape, id, id_at, items, text},
};

pub(super) const ROUTES: &[Route] = &[
   ("GET", "/channels/{id}/messages", history),
   ("GET", "/channels/{id}/messages/{id}", one),
   ("POST", "/channels/{id}/messages", send),
   ("POST", "/channels/{id}/greet", greet),
   ("PATCH", "/channels/{id}/messages/{id}", edit),
   ("DELETE", "/channels/{id}/messages/{id}", |ask| ask.same()),
   ("POST", "/channels/{id}/messages/bulk-delete", delete_many),
   ("POST", "/channels/{id}/messages/{id}/crosspost", |ask| changed(ask, "POST", &ask.call.path, None)),
   ("POST", "/channels/{id}/typing", typing),
   // Discord's newer paths also name the kind of reaction, where 1 is a super one
   ("PUT", "/channels/{id}/messages/{id}/reactions/{word}/@me", |ask| react(ask, "/@me")),
   ("PUT", "/channels/{id}/messages/{id}/reactions/{word}/{id}/@me", |ask| react(ask, "/@me")),
   ("DELETE", "/channels/{id}/messages/{id}/reactions/{word}/@me", |ask| react(ask, "/@me")),
   ("DELETE", "/channels/{id}/messages/{id}/reactions/{word}/{id}/@me", |ask| react(ask, "/@me")),
   ("DELETE", "/channels/{id}/messages/{id}/reactions/{word}/{id}", |ask| react(ask, &format!("/{}", ask.part(3)))),
   ("DELETE", "/channels/{id}/messages/{id}/reactions/{word}/{id}/{id}", |ask| react(ask, &format!("/{}", ask.part(4)))),
   ("DELETE", "/channels/{id}/messages/{id}/reactions/{word}", |ask| react(ask, "")),
   ("DELETE", "/channels/{id}/messages/{id}/reactions", |ask| ask.same()),
   ("GET", "/channels/{id}/messages/{id}/reactions/{word}", reacted),
   ("GET", "/channels/{id}/messages/pins", |ask| pins(ask, message::pins)),
   ("GET", "/channels/{id}/pins", |ask| pins(ask, message::old_pins)),
   ("PUT", "/channels/{id}/messages/pins/{id}", pin),
   ("DELETE", "/channels/{id}/messages/pins/{id}", pin),
   ("PUT", "/channels/{id}/pins/{id}", pin),
   ("DELETE", "/channels/{id}/pins/{id}", pin),
   ("GET", "/channels/{id}/messages/search", search),
   ("GET", "/guilds/{id}/messages/search", search),
   ("POST", "/channels/{id}/messages/search/tabs", search_tabs),
   ("POST", "/guilds/{id}/messages/search/tabs", search_tabs),
   ("POST", "/users/@me/messages/search/tabs", search_tabs),
   ("PUT", "/channels/{id}/polls/{id}/answers/@me", vote),
   ("GET", "/channels/{id}/polls/{id}/answers/{id}", voted),
   ("POST", "/channels/{id}/polls/{id}/expire", |ask| changed(ask, "POST", &ask.call.path, None)),
   ("POST", "/channels/{id}/attachments", upload),
   ("DELETE", "/attachments/{word}", |ask| Ok(drop_upload(ask))),
   ("POST", "/attachments/refresh-urls", refresh),
   ("GET", "/gifs/trending", gif_home),
   ("GET", "/gifs/trending-gifs", |ask| gifs(ask, "trending", message::gifs)),
   ("GET", "/gifs/search", |ask| gifs(ask, "search", message::gifs)),
   ("GET", "/gifs/suggest", |ask| gifs(ask, "suggest", |found, _| message::gif_suggestions(found))),
   ("GET", "/gifs/trending-search", |_| Ok(ok(json!([])))),
   ("POST", "/gifs/select", |ask| Ok(share_gif(ask))),
];

const LOST: &str = "Something went wrong with your file. Remove it, add it again and then send your message.";
const ONLY_A_LINK: &str = "This channel only holds a link, so nobody can write here.";
const TOO_BIG: &str = "Files over 10 MB can't be sent to Fluxer from here yet.";
/// What a wave becomes, as Fluxer doesn't have Discord's stickers.
const WAVE: &str = "\u{1f44b}";

/// What a channel for a website holds, `None` for any other.
fn website(ask: &Ask) -> Option<Reply> {
   ask.with(|state| {
      let held = state.channel(ask.id(0)).filter(|held| link::is_link(held))?;
      let guild = state.guild_of(ask.id(0)).and_then(|guild| state.guilds.get(&guild));
      let name = guild.and_then(|guild| guild.field("name")?.as_str()).unwrap_or("Website");
      // there is nothing on its other pages
      let more = ["before", "after"].iter().any(|page| ask.call.param(page).is_some());
      Some(Ok(ok(link::message(held, name).filter(|_| !more).into_iter().collect())))
   })
}

fn history(ask: &Ask) -> Reply {
   if let Some(answer) = website(ask) {
      return answer;
   }
   let query = ask.query(100, &["before", "after", "around"]);
   let list = ask.get(&format!("/channels/{}/messages{query}", ask.part(0)))?;
   Ok(ok(ask.with(|state| each(&list, |held| message::message(held, state)))))
}

fn one(ask: &Ask) -> Reply {
   changed(ask, "GET", &ask.call.path, None)
}

/// Asks for something that is answered with a message.
fn changed(ask: &Ask, method: &str, path: &str, body: Option<&Value>) -> Reply {
   let held = ask.send(method, path, body)?;
   Ok(ok(message::message(&held, &ask.state())))
}

/// Whether `body` is nothing but stickers of Discord's own, as its wave buttons
/// send.
fn only_discords_stickers(ask: &Ask, body: &Value) -> bool {
   let mut stickers = items(body, "sticker_ids").filter_map(id).peekable();
   let bare = text(body, "content").is_none_or(str::is_empty) && items(body, "attachments").next().is_none();
   let state = ask.state();
   let known = |sticker| {
      state.guilds.values().any(|guild| guild.stickers.iter().any(|held| id_at(held, "id") == Some(sticker)))
   };
   bare && stickers.peek().is_some() && !stickers.any(known)
}

/// `body` as a waving hand in words.
fn waved(body: &Value) -> Value {
   let mut up = message::message_up(body);
   if let Value::Object(up) = &mut up {
      up.remove("sticker_ids");
      up.insert("content".to_owned(), json!(WAVE));
   }
   up
}

fn greet(ask: &Ask) -> Reply {
   let path = format!("/channels/{}/messages", ask.part(0));
   changed(ask, "POST", &path, Some(&waved(&ask.call.body)))
}

fn send(ask: &Ask) -> Reply {
   let body = &ask.call.body;
   if !body.is_object() || message::lost_upload(body) {
      return Err(said(LOST));
   }
   if website(ask).is_some() {
      return Err(said(ONLY_A_LINK));
   }
   let mut fresh = body.clone();
   if let Some(link) = text(body, "content").and_then(|content| favorites::signed_again(ask, content)) {
      fresh["content"] = link;
   }
   let body = &fresh;
   let mut answer = match changed(ask, "POST", &ask.call.path, Some(&message::message_up(body))) {
      // the sticker may be from a server that hasn't loaded, so Fluxer is asked first
      Err(refused) if refused.body.pointer("/errors/sticker").is_some() && only_discords_stickers(ask, body) => {
         changed(ask, "POST", &ask.call.path, Some(&waved(body)))?
      },
      other => other?,
   };
   // Phoenix finds the message it shows as being sent by this
   if let Some(nonce) = body.get("nonce").filter(|nonce| !nonce.is_null()) {
      answer.body["nonce"] = nonce.clone();
   }
   Ok(answer)
}

fn edit(ask: &Ask) -> Reply {
   if message::lost_upload(&ask.call.body) {
      return Err(said(LOST));
   }
   changed(ask, "PATCH", &ask.call.path, Some(&message::edit_up(&ask.call.body)))
}

fn delete_many(ask: &Ask) -> Reply {
   let ids: Vec<Value> =
      items(&ask.call.body, "messages").filter_map(id).map(|id| json!(id.to_string())).collect();
   for some in ids.chunks(100) {
      ask.send("POST", &ask.call.path, Some(&json!({ "message_ids": some })))?;
   }
   Ok(Answer::empty())
}

fn typing(ask: &Ask) -> Reply {
   let told = ask.send("POST", &ask.call.path, None)?;
   Ok(if told.is_object() { ok(told) } else { Answer::empty() })
}

/// Fluxer's path to an emoji below a message.
fn reaction(ask: &Ask) -> String {
   format!("/channels/{}/messages/{}/reactions/{}", ask.part(0), ask.part(1), ask.part(2))
}

fn react(ask: &Ask, whose: &str) -> Reply {
   ask.send(&ask.call.method, &format!("{}{whose}", reaction(ask)), None)?;
   Ok(Answer::empty())
}

fn reacted(ask: &Ask) -> Reply {
   // nobody has super reactions
   if ask.call.param("type") == Some("1") {
      return Ok(ok(json!([])));
   }
   let list = ask.get(&format!("{}{}", reaction(ask), ask.query(100, &["after"])))?;
   Ok(ok(each(&list, user::user)))
}

fn pins(ask: &Ask, change: fn(&Value, &crate::state::State) -> Value) -> Reply {
   let query = ask.query(50, &["before"]);
   let list = ask.get(&format!("/channels/{}/messages/pins{query}", ask.part(0)))?;
   Ok(ok(change(&list, &ask.state())))
}

fn pin(ask: &Ask) -> Reply {
   ask.send(&ask.call.method, &format!("/channels/{}/pins/{}", ask.part(0), ask.part(1)), None)?;
   Ok(Answer::empty())
}

fn search(ask: &Ask) -> Reply {
   let wanted = message::search_up(ask.call).ok_or_else(Answer::unknown)?;
   let found = ask.send("POST", "/search/messages", Some(&wanted))?;
   Ok(message::search(&found, &ask.state()))
}

/// The older kind of search that asks for the same as `tab`, one part of the
/// newer kind.
fn as_search(path: &str, tab: &Value) -> Call {
   let mut query = Vec::new();
   for (key, value) in tab.as_object().into_iter().flatten() {
      let values = value.as_array().map_or_else(|| std::slice::from_ref(value), Vec::as_slice);
      for value in values {
         match value {
            Value::String(value) => query.push((key.clone(), value.clone())),
            Value::Bool(_) | Value::Number(_) => query.push((key.clone(), value.to_string())),
            _ => {},
         }
      }
   }
   // the next page starts at the last message of the one before
   if let Some(last) = tab.get("cursor").and_then(|cursor| id_at(cursor, "timestamp")) {
      let bound = if text(tab, "sort_order") == Some("asc") { "min_id" } else { "max_id" };
      query.retain(|(key, _)| key != bound);
      query.push((bound.to_owned(), last.to_string()));
   }
   Call {
      method: "GET".to_owned(),
      path: path.to_owned(),
      query,
      body: Value::Null,
   }
}

fn search_tabs(ask: &Ask) -> Reply {
   let place = ask.call.path.trim_end_matches("/tabs");
   let everywhere = place.starts_with("/users/");
   let mut tabs = serde_json::Map::new();
   for (name, tab) in ask.call.body.get("tabs").and_then(Value::as_object).into_iter().flatten() {
      let wanted = as_search(if everywhere { "/channels/0/messages/search" } else { place }, tab);
      let mut wanted = message::search_up(&wanted).ok_or_else(Answer::unknown)?;
      if everywhere && let Value::Object(wanted) = &mut wanted {
         wanted.remove("context_channel_id");
         wanted.insert("scope".to_owned(), json!("all_dms"));
      }
      let found = ask.send("POST", "/search/messages", Some(&wanted))?;
      let answer = message::search(&found, &ask.state());
      // not ready to search yet
      if answer.status != 200 {
         return Err(answer);
      }
      let hits = answer.body.get("messages").and_then(Value::as_array);
      let last = hits.and_then(|hits| id_at(hits.last()?.get(0)?, "id"));
      tabs.insert(name.clone(), json!({
         "messages": answer.body["messages"],
         "total_results": answer.body["total_results"],
         "time_spent_ms": 0,
         "channels": [],
         "threads": [],
         "members": [],
         "cursor": last.map(|last| json!({ "type": "timestamp", "timestamp": last.to_string() })),
      }));
   }
   Ok(ok(json!({ "tabs": tabs })))
}

fn vote(ask: &Ask) -> Reply {
   let answers = json!({ "answer_ids": items(&ask.call.body, "answer_ids").cloned().collect::<Vec<_>>() });
   ask.send("PUT", &ask.call.path, Some(&answers))?;
   Ok(Answer::empty())
}

fn voted(ask: &Ask) -> Reply {
   let list = ask.get(&format!("{}{}", ask.call.path, ask.query(100, &["after"])))?;
   Ok(ok(json!({ "users": crate::json::mapped(&list, "users", user::user) })))
}

fn upload(ask: &Ask) -> Reply {
   let plan = &ask.call.body;
   let relay = ask.api.upload_relay();
   if relay.is_none() && message::too_big(plan) {
      return Err(Answer::of(413, json!({ "code": 40_005, "message": TOO_BIG })));
   }
   let answer = ask.send("POST", &ask.call.path, Some(&message::uploads_up(plan)))?;
   if relay.is_some() {
      for upload in message::in_parts(&answer, ask.account.user, ask.id(0)) {
         message::await_upload(upload);
      }
   }
   let places = message::uploads(&answer, relay.as_deref());
   if items(&places, "attachments").count() < items(plan, "files").count() {
      return Err(said(LOST));
   }
   Ok(ok(places))
}

/// Phoenix took a file back. Fluxer forgets uploads that no message names by
/// itself, apart from the parts of a big one.
fn drop_upload(ask: &Ask) -> Answer {
   let name = crate::json::unescape(ask.part(0));
   if let Some(upload) = message::waiting_upload(&name).filter(|held| held.user == ask.account.user) {
      let (path, up) = upload.abort();
      let _ = ask.send("POST", &path, Some(&up));
      message::forget_upload(&name);
   }
   Answer::empty()
}

fn refresh(ask: &Ask) -> Reply {
   let files: Vec<&Value> = items(&ask.call.body, "attachment_urls").filter(|url| url.is_string()).collect();
   let mut out = Vec::new();
   for some in files.chunks(50) {
      let told = ask.send("POST", &ask.call.path, Some(&json!({ "attachment_urls": some })))?;
      out.extend(items(&told, "refreshed_urls").filter_map(|pair| {
         Some(json!({ "original": text(pair, "original")?, "refreshed": text(pair, "refreshed")? }))
      }));
   }
   Ok(ok(json!({ "refreshed_urls": out })))
}

/// The picker's first page. Phoenix shows no favourites without one, so it is
/// empty on a server that has no GIFs to look for.
fn gif_home(ask: &Ask) -> Reply {
   gifs(ask, "featured", message::gif_home)
      .or_else(|refused| if refused.status == 403 { Ok(ok(message::gif_home(&Value::Null, None))) } else { Err(refused) })
}

fn gifs(ask: &Ask, path: &str, change: fn(&Value, Option<&str>) -> Value) -> Reply {
   let locale = message::gif_locale(ask.call.param("locale").unwrap_or_default());
   let words = ask.call.param("q").map_or_else(String::new, |words| format!("&q={}", escape(words)));
   let found = ask.get(&format!("/gifs/{path}?locale={locale}{words}"))?;
   Ok(ok(change(&found, ask.call.param("media_format"))))
}

fn share_gif(ask: &Ask) -> Answer {
   let locale = text(&ask.state().settings, "locale").unwrap_or_default().to_owned();
   // only counts how often a GIF is used, so nobody has to hear of a failure
   if let Some(shared) = message::gif_share_up(&ask.call.body, &locale) {
      let _ = ask.send("POST", "/gifs/register-share", Some(&shared));
   }
   Answer::empty()
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use crate::rest::testing::{Fake, call};

   #[test]
   fn a_website_is_a_channel_with_one_message() {
      let fake = Fake::new(&[]);
      let link = json!({ "id": "18", "type": 998, "guild_id": "10", "name": "shop", "url": "https://a.test" });
      fake.account.state().apply("CHANNEL_CREATE", &link);
      let out = fake.serve(&call("GET", "/channels/18/messages?limit=50", &Value::Null)).body;
      assert_eq!((&out[0]["content"], &out[0]["author"]["username"]), (&json!("https://a.test"), &json!("ten")));
      assert_eq!(fake.serve(&call("GET", "/channels/18/messages?limit=50&before=18", &Value::Null)).body, json!([]));
      assert_eq!(fake.serve(&call("POST", "/channels/18/messages", &json!({ "content": "x" }))).status, 400);
      assert_eq!(fake.asked().len(), 0);
   }

   fn held(id: &str) -> Value {
      json!({
         "id": id, "channel_id": "11", "type": 0, "flags": 0, "content": "hi", "tts": false, "pinned": false,
         "timestamp": "2026-01-01T00:00:00.000Z", "edited_timestamp": null, "mention_everyone": false,
         "author": { "id": "2", "username": "two", "avatar_color": null, "flags": 0 }, "stickers": [],
         "mentions": [], "mention_roles": [], "attachments": [], "embeds": [],
      })
   }

   #[test]
   fn loads_messages() {
      let fake = Fake::new(&[("GET /channels/11/messages?limit=100&before=9", 200, json!([held("8"), held("7")]))]);
      let answer = fake.serve(&call("GET", "/channels/11/messages?limit=500&before=9&with_x=1", &Value::Null));
      assert_eq!((answer.status, answer.body.as_array().unwrap().len()), (200, 2));
      assert_eq!(answer.body[0]["sticker_items"], json!([]));
      assert!(answer.body[0]["author"].get("avatar_color").is_none());
   }

   #[test]
   fn sends_messages() {
      let fake = Fake::new(&[("POST /channels/11/messages", 200, held("8"))]);
      let sent = json!({ "content": "hi", "nonce": "77", "tts": false, "flags": 0, "mobile_network_type": "x" });
      let answer = fake.serve(&call("POST", "/channels/11/messages", &sent));
      assert_eq!((answer.status, &answer.body["nonce"]), (200, &json!("77")));
      assert_eq!(fake.only().1, json!({ "content": "hi", "nonce": "77", "tts": false }));
      let lost = json!({ "content": "", "attachments": [{ "id": "0", "filename": "a", "uploaded_filename": "never seen" }] });
      assert_eq!(fake.serve(&call("POST", "/channels/11/messages", &lost)).status, 400);
      assert_eq!(fake.serve(&call("POST", "/channels/11/messages", &Value::Null)).status, 400);
      assert_eq!(fake.asked().len(), 1);
   }

   #[test]
   fn waves_in_words() {
      let fake = Fake::new(&[("POST /channels/11/messages", 200, held("8"))]);
      let body = json!({ "sticker_ids": ["749054660769218631"], "message_reference": { "message_id": "7" } });
      assert_eq!(fake.serve(&call("POST", "/channels/11/greet", &body)).status, 200);
      assert_eq!(fake.only().1, json!({ "content": "\u{1f44b}", "message_reference": { "message_id": "7" } }));
      let unknown = json!({ "code": "INVALID_FORM_BODY", "errors": [{ "path": "sticker", "code": "CUSTOM_STICKER_NOT_FOUND" }] });
      let fake = Fake::new(&[("POST /channels/11/messages", 400, unknown)]);
      // Discord's is tried again as words, one of a server isn't
      for (sticker, asks) in [("749054660769218631", 2), ("30", 1)] {
         let before = fake.asked().len();
         let answer = fake.serve(&call("POST", "/channels/11/messages", &json!({ "content": "", "sticker_ids": [sticker] })));
         assert_eq!((answer.status, fake.asked().len() - before), (400, asks), "{sticker}");
      }
      assert_eq!(fake.asked()[1].1, json!({ "content": "\u{1f44b}" }));
   }

   #[test]
   fn edits_and_deletes() {
      let fake = Fake::new(&[("PATCH /channels/11/messages/8", 200, held("8"))]);
      let answer = fake.serve(&call("PATCH", "/channels/11/messages/8", &json!({ "content": "new" })));
      assert_eq!(answer.body["id"], "8");
      assert_eq!(fake.serve(&call("DELETE", "/channels/11/messages/8", &Value::Null)).status, 204);
      let many: Vec<String> = (1..=101).map(|id| id.to_string()).collect();
      fake.serve(&call("POST", "/channels/11/messages/bulk-delete", &json!({ "messages": many })));
      let asked = fake.asked();
      assert_eq!(asked[1].0, "DELETE /channels/11/messages/8");
      assert_eq!((asked.len(), &asked[3].1), (4, &json!({ "message_ids": ["101"] })));
   }

   #[test]
   fn reacts_on_every_path() {
      let fake = Fake::new(&[]);
      for (method, path, expected) in [
         ("PUT", "%F0%9F%91%8D/@me?location=Message&type=0", "%F0%9F%91%8D/@me"),
         ("PUT", "blob:50/0/@me", "blob%3A50/@me"),
         ("DELETE", "blob%3A50/0/@me", "blob%3A50/@me"),
         ("DELETE", "blob%3A50/0/2", "blob%3A50/2"),
         ("DELETE", "blob%3A50/2", "blob%3A50/2"),
         ("DELETE", "blob%3A50", "blob%3A50"),
      ] {
         let answer = fake.serve(&call(method, &format!("/channels/11/messages/8/reactions/{path}"), &Value::Null));
         assert_eq!(answer.status, 204);
         assert_eq!(fake.asked().last().unwrap().0, format!("{method} /channels/11/messages/8/reactions/{expected}"));
      }
      let before = fake.asked().len();
      let supers = fake.serve(&call("GET", "/channels/11/messages/8/reactions/x?limit=100&type=1", &Value::Null));
      assert_eq!((supers.body, fake.asked().len()), (json!([]), before));
   }

   #[test]
   fn pins_in_both_ways() {
      let page = json!({ "items": [{ "pinned_at": "2026-01-01T00:00:00.000Z", "message": held("8") }], "has_more": false });
      let fake = Fake::new(&[
         ("GET /channels/11/messages/pins?limit=50", 200, page.clone()),
         ("GET /channels/11/messages/pins", 200, page),
      ]);
      let new = fake.serve(&call("GET", "/channels/11/messages/pins?limit=99", &Value::Null));
      assert_eq!(new.body["items"][0]["message"]["pinned"], true);
      let old = fake.serve(&call("GET", "/channels/11/pins", &Value::Null));
      assert_eq!(old.body[0]["id"], "8");
      fake.serve(&call("PUT", "/channels/11/messages/pins/8", &Value::Null));
      fake.serve(&call("DELETE", "/channels/11/pins/8", &Value::Null));
      let asked = fake.asked();
      assert_eq!((asked[2].0.as_str(), asked[3].0.as_str()), ("PUT /channels/11/pins/8", "DELETE /channels/11/pins/8"));
   }

   #[test]
   fn searches() {
      let fake = Fake::new(&[("POST /search/messages", 200, json!({ "messages": [held("8")], "channels": [], "total": 40 }))]);
      let answer = fake.serve(&call("GET", "/guilds/10/messages/search?content=hi&offset=25", &Value::Null));
      assert_eq!((&answer.body["total_results"], &answer.body["messages"][0][0]["hit"]), (&json!(40), &json!(true)));
      assert_eq!((&fake.only().1["context_guild_id"], &fake.only().1["page"]), (&json!("10"), &json!(2)));
      let tabs = json!({ "tabs": { "media": {
         "content": "hi", "has": ["image", "video"], "limit": 25, "sort_order": "desc",
         "cursor": { "type": "timestamp", "timestamp": "90" },
      } } });
      let answer = fake.serve(&call("POST", "/users/@me/messages/search/tabs", &tabs));
      let media = &answer.body["tabs"]["media"];
      assert_eq!((&media["total_results"], &media["cursor"]["timestamp"]), (&json!(40), &json!("8")));
      let up = &fake.asked()[1].1;
      assert_eq!((&up["scope"], &up["max_id"], &up["has"]), (&json!("all_dms"), &json!("90"), &json!(["image", "video"])));
      assert!(up.get("context_channel_id").is_none());
      let busy = Fake::new(&[("POST /search/messages", 200, json!({ "indexing": true }))]);
      assert_eq!(busy.serve(&call("POST", "/channels/11/messages/search/tabs", &tabs)).status, 202);
   }

   #[test]
   fn plans_uploads() {
      let place = json!({ "attachments": [{
         "upload_mode": "singlepart", "id": 0, "filename": "a.png", "upload_filename": "rest-test-1",
         "upload_url": "https://up.example.test/1", "file_size": 5, "content_type": "image/png",
      }] });
      let fake = Fake::new(&[("POST /channels/11/attachments", 200, place)]);
      let plan = json!({ "files": [{ "id": "0", "filename": "a.png", "file_size": 5, "is_clip": false }] });
      let answer = fake.serve(&call("POST", "/channels/11/attachments", &plan));
      assert_eq!(answer.body["attachments"][0]["upload_url"], "https://up.example.test/1");
      let sent = json!({ "attachments": [{ "id": "0", "filename": "a.png", "uploaded_filename": "rest-test-1" }] });
      fake.serve(&call("POST", "/channels/11/messages", &sent));
      assert_eq!(fake.asked()[1].1["attachments"][0]["file_size"], 5);
      let big = json!({ "files": [{ "id": "0", "filename": "a.png", "file_size": 20 << 20 }] });
      assert_eq!(fake.serve(&call("POST", "/channels/11/attachments", &big)).status, 413);
      assert_eq!(fake.serve(&call("DELETE", "/attachments/rest-test-1", &Value::Null)).status, 204);
      assert_eq!(fake.asked().len(), 2);
   }

   #[test]
   fn plans_big_uploads_for_a_relay() {
      let place = json!({ "attachments": [{
         "upload_mode": "multipart", "id": 0, "filename": "a.mp4", "upload_filename": "rest-test-big",
         "file_size": "20000000", "content_type": "video/mp4", "upload_id": "u", "part_size": 10_485_760,
         "parts": [{ "part_number": 1, "upload_url": "p1" }, { "part_number": 2, "upload_url": "p2" }],
      }] });
      let mut fake = Fake::new(&[("POST /channels/11/attachments", 200, place)]);
      fake.relay = Some("http://127.0.0.1:9/u".to_owned());
      let plan = json!({ "files": [{ "id": "0", "filename": "a.mp4", "file_size": 20_000_000 }] });
      let answer = fake.serve(&call("POST", "/channels/11/attachments", &plan));
      assert_eq!(answer.body["attachments"][0]["upload_url"], "http://127.0.0.1:9/u/rest-test-big");
      let held = crate::convert::message::waiting_upload("rest-test-big").unwrap();
      assert_eq!((held.user, held.channel, held.parts.len(), held.file_size), (1, 11, 2, 20_000_000));
      assert_eq!(fake.serve(&call("DELETE", "/attachments/rest-test-big", &Value::Null)).status, 204);
      let asked = fake.asked();
      assert_eq!(asked[1].0, "POST /channels/11/attachments/abort");
      assert_eq!(asked[1].1, json!({ "uploads": [{ "upload_filename": "rest-test-big", "upload_id": "u" }] }));
      assert!(crate::convert::message::waiting_upload("rest-test-big").is_none());
   }

   #[test]
   fn finds_gifs() {
      let fake = Fake::new(&[("GET /gifs/search?locale=en-US&q=a%20b", 200, json!([]))]);
      assert_eq!(fake.serve(&call("GET", "/gifs/search?q=a+b&media_format=mp4&locale=xx", &Value::Null)).body, json!([]));
      fake.serve(&call("GET", "/gifs/trending?locale=de", &Value::Null));
      assert_eq!(fake.asked()[1].0, "GET /gifs/featured?locale=de");
      let none = Fake::new(&[("GET /gifs/featured?locale=de", 403, json!({ "code": "FEATURE_TEMPORARILY_DISABLED" }))]);
      let home = none.serve(&call("GET", "/gifs/trending?locale=de", &Value::Null));
      assert_eq!((home.status, &home.body["gifs"]), (200, &json!([])));
      fake.serve(&call("POST", "/gifs/select", &json!({ "id": "x", "q": "a" })));
      assert_eq!(fake.asked()[2].1, json!({ "id": "x", "locale": "de", "q": "a" }));
   }

   #[test]
   fn signs_links_again() {
      let told = json!({ "refreshed_urls": [{ "original": "a", "refreshed": "b" }, { "original": "c", "refreshed": null }] });
      let fake = Fake::new(&[("POST /attachments/refresh-urls", 200, told)]);
      let answer = fake.serve(&call("POST", "/attachments/refresh-urls", &json!({ "attachment_urls": ["a", "c"] })));
      assert_eq!(answer.body, json!({ "refreshed_urls": [{ "original": "a", "refreshed": "b" }] }));
   }
}
