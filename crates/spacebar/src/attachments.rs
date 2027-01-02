//! Spacebar answers that Phoenix reads differently from Discord's.
//!
//! Discord flags animated attachments, and Phoenix only plays a webp image
//! that carries the flag. Spacebar servers never set it, so their webp
//! attachments and linked webp images get it here before Phoenix reads the
//! message. Spacebar has no spoiler flag either, only the `SPOILER_` file
//! name, so received spoilers get the flag back, and [`crate::spoilers`] sees
//! to sent ones.
//! Spacebar also answers an attachment link refresh with bare links
//! where Discord pairs each with the one asked for, and Phoenix drops the
//! whole answer.

use serde::Deserialize;
use serde_json::Value;

use crate::spoilers::{self, PREFIX as SPOILER_PREFIX};

const IS_SPOILER: u64 = 1 << 3;
const IS_ANIMATED: u64 = 1 << 5;

/// A Spacebar request whose answer needs reshaping.
pub enum Fix {
   /// Message lists and sends, whose webp attachments need the flag.
   Messages,
   /// An attachment link refresh, with the links asked for in order.
   RefreshUrls(Vec<String>),
   /// GIF picker results, whose links need to be the GIF files.
   Gifs,
   /// The account, shown verified, and claimed when it's a bot.
   Me,
   /// The account's profile after an edit.
   Colors,
   /// A server, shown boosted.
   Guild,
   /// A server standing in for its profile card, and the color just picked.
   Profile(Option<Value>),
   /// A sign-up, which may need a token.
   SignUp,
   /// Uploads opened by a request to an address, and the files it named.
   Uploads(String, Vec<Value>),
}

impl Fix {
   #[must_use]
   pub fn of(method: &str, url: &str, body: &[u8]) -> Option<Self> {
      #[derive(Deserialize)]
      struct Refresh {
         attachment_urls: Vec<String>,
      }
      let path = spacebar_path(url)?;
      if crate::profile::is(url) {
         return Some(Self::Profile(crate::profile::color(body)));
      }
      if method == "GET" && crate::gifs::is_picker(path) {
         return Some(Self::Gifs);
      }
      if method == "GET" {
         let tweaks = crate::servers::routes().tweaks();
         if tweaks.boosts && guild_id(path).is_some() {
            return Some(Self::Guild);
         }
      }
      if matches!(method, "GET" | "PATCH") && path.ends_with("/users/@me") {
         return Some(Self::Me);
      }
      if method == "PATCH" && path.contains("/users/") && path.ends_with("/profile") {
         return Some(Self::Colors);
      }
      if method == "POST" && path.ends_with("/attachments/refresh-urls") {
         let refresh = serde_json::from_slice::<Refresh>(body).ok()?;
         return Some(Self::RefreshUrls(refresh.attachment_urls));
      }
      if method == "POST" && path.ends_with("/auth/register") {
         return Some(Self::SignUp);
      }
      if method == "POST" && path.contains("/channels/") && path.ends_with("/attachments") {
         return Some(Self::Uploads(url.to_owned(), spoilers::files(body)?));
      }
      (matches!(method, "GET" | "POST" | "PATCH")
         && (path.contains("/messages") || path.ends_with("/pins") || path.ends_with("/post-data")))
      .then_some(Self::Messages)
   }

   #[must_use]
   pub const fn on_refusal(&self) -> bool {
      matches!(self, Self::SignUp)
   }

   /// The reshaped answer, or `None` when it needs no change.
   pub fn apply(&self, body: &[u8]) -> Option<Vec<u8>> {
      if matches!(self, Self::Messages | Self::RefreshUrls(_)) {
         crate::links::remember(body);
      }
      match self {
         Self::Messages => flag_response(body),
         Self::RefreshUrls(asked) => paired_refresh(body, asked),
         Self::Gifs => crate::gifs::direct_links(body),
         Self::Me => {
            reshaped(body, |user| {
               crate::tweaks::account(user, crate::servers::routes().tweaks());
            })
         },
         Self::Colors => {
            reshaped(body, |user| {
               crate::profile::numbers(user);
            })
         },
         Self::Guild => reshaped(body, crate::tweaks::boost),
         Self::SignUp => crate::answers::closed(body),
         Self::Profile(color) => crate::profile::shown(body, color.as_ref()),
         Self::Uploads(opened, files) => {
            spoilers::note(opened, files, body);
            None
         },
      }
   }
}

fn reshaped(body: &[u8], change: fn(&mut Value)) -> Option<Vec<u8>> {
   let mut value = serde_json::from_slice::<Value>(body).ok()?;
   change(&mut value);
   serde_json::to_vec(&value).ok()
}

fn guild_id(path: &str) -> Option<&str> {
   path
      .rsplit_once("/guilds/")
      .map(|(_, id)| id)
      .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
}

/// The path of a request to a Spacebar server, without its query.
fn spacebar_path(url: &str) -> Option<&str> {
   let path = url.split(['?', '#']).next().unwrap_or(url);
   (!path.contains("discord.com/") && !path.contains("discordapp.com/")).then_some(path)
}

/// Everything Spacebar takes in a message. It refuses the whole message over
/// any other field, and phones add some about their connection.
const MESSAGE: [&str; 23] = [
   "type",
   "content",
   "mobile_network_type",
   "nonce",
   "channel_id",
   "tts",
   "flags",
   "embeds",
   "embed",
   "allowed_mentions",
   "message_reference",
   "payload_json",
   "file",
   "attachments",
   "sticker_ids",
   "components",
   "poll",
   "enforce_nonce",
   "applied_tags",
   "thread_name",
   "avatar_url",
   "interaction",
   "interaction_metadata",
];

/// What phones add to a forum post's first message, which takes less.
const PHONE: [&str; 3] = ["mobile_network_type", "signal_strength", "has_poggermode_enabled"];

/// A message body without the fields Spacebar refuses.
fn known_fields(body: &[u8]) -> Option<Vec<u8>> {
   let mut value = serde_json::from_slice::<Value>(body).ok()?;
   let fields = value.as_object_mut()?;
   let sent = fields.len();
   fields.retain(|key, _| {
      let known = MESSAGE.contains(&key.as_str());
      if !known {
         log::debug!("servers: left {key} out of a message");
      }
      known
   });
   (fields.len() != sent).then(|| serde_json::to_vec(&value).ok()).flatten()
}

/// A new forum post without what phones add to its message.
fn post(body: &[u8]) -> Option<Vec<u8>> {
   let mut value = serde_json::from_slice::<Value>(body).ok()?;
   let message = value.get_mut("message")?.as_object_mut()?;
   let sent = message.len();
   message.retain(|key, _| !PHONE.contains(&key.as_str()));
   (message.len() != sent).then(|| serde_json::to_vec(&value).ok()).flatten()
}

/// A request body to send in place of the one Phoenix built, for message
/// sends and edits, uploads, forum posts, server edits and channel moves to a
/// Spacebar server.
pub fn rewrite_request(method: &str, url: &str, body: &[u8]) -> Option<Vec<u8>> {
   let path = spacebar_path(url)?;
   if method == "PATCH" && crate::profile::is(url) {
      return crate::profile::as_server(body);
   }
   if method == "PATCH"
      && let Some(id) = path.strip_suffix("/channels").and_then(guild_id)
   {
      return crate::channel_order::reorder(id, body);
   }
   if method == "PATCH"
      && let Some(id) = guild_id(path)
   {
      return crate::servers::routes()
         .tweaks()
         .boosts
         .then(|| crate::tweaks::unboosted_edit(id, body))
         .flatten();
   }
   let sends = matches!(method, "POST" | "PATCH")
      && path
         .rsplit_once("/messages")
         .is_some_and(|(_, rest)| {
            rest.is_empty()
               || rest
                  .strip_prefix('/')
                  .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
         });
   if method == "POST" && path.contains("/channels/") {
      if path.ends_with("/attachments") {
         return crate::names::distinct(path, body);
      }
      if path.ends_with("/threads") {
         crate::names::free(path, body);
         return post(body);
      }
   }
   if !sends {
      return None;
   }
   crate::names::free(path, body);
   let known = known_fields(body);
   let placed = reply_place(known.as_deref().unwrap_or(body)).or(known);
   let spoilered = spoiler_names(placed.as_deref().unwrap_or(body)).or(placed);
   let gifs = crate::gifs::outgoing(spoilered.as_deref().unwrap_or(body)).or(spoilered);
   invites(gifs.as_deref().unwrap_or(body)).or(gifs)
}

/// A reply without the `guild_id: null` Phoenix sends in DMs, which Spacebar
/// keeps and hands on as an empty text.
fn reply_place(body: &[u8]) -> Option<Vec<u8>> {
   let mut value = serde_json::from_slice::<Value>(body).ok()?;
   let reference = value.get_mut("message_reference")?.as_object_mut()?;
   if !reference.get("guild_id")?.is_null() {
      return None;
   }
   reference.remove("guild_id");
   serde_json::to_vec(&value).ok()
}

fn invites(body: &[u8]) -> Option<Vec<u8>> {
   let mut value = serde_json::from_slice::<Value>(body).ok()?;
   let typed = crate::invites::typed(value.get("content")?.as_str()?)?;
   value["content"] = Value::String(typed);
   serde_json::to_vec(&value).ok()
}

/// A message body with spoilered attachments named `SPOILER_` instead of
/// flagged `is_spoiler`, the only way Spacebar stores a spoiler.
fn spoiler_names(body: &[u8]) -> Option<Vec<u8>> {
   let mut value = serde_json::from_slice::<Value>(body).ok()?;
   let Some(Value::Array(attachments)) = value.get_mut("attachments") else {
      return None;
   };
   let mut changed = false;
   for attachment in attachments {
      let Value::Object(fields) = attachment else {
         continue;
      };
      let Some(spoiler) = fields.remove("is_spoiler") else {
         continue;
      };
      changed = true;
      if spoiler.as_bool() == Some(true)
         && let Some(Value::String(name)) = fields.get_mut("filename")
         && !name.starts_with(SPOILER_PREFIX)
      {
         name.insert_str(0, SPOILER_PREFIX);
      }
   }
   changed.then(|| serde_json::to_vec(&value).ok()).flatten()
}

#[derive(serde::Serialize)]
struct RefreshedUrl {
   original:  String,
   refreshed: String,
}

/// A refresh answer of bare links, as `{original, refreshed}` pairs in the
/// order they were asked for.
fn paired_refresh(body: &[u8], asked: &[String]) -> Option<Vec<u8>> {
   #[derive(Deserialize)]
   struct Bare {
      refreshed_urls: Vec<String>,
   }
   #[derive(serde::Serialize)]
   struct Paired {
      refreshed_urls: Vec<RefreshedUrl>,
   }
   let bare = serde_json::from_slice::<Bare>(body).ok()?;
   let refreshed_urls = bare
      .refreshed_urls
      .into_iter()
      .enumerate()
      .map(|(at, refreshed)| RefreshedUrl {
         original: asked.get(at).cloned().unwrap_or_else(|| refreshed.clone()),
         refreshed,
      })
      .collect();
   serde_json::to_vec(&Paired { refreshed_urls }).ok()
}

fn is_webp_url(url: &str) -> bool {
   let path = url.split(['?', '#']).next().unwrap_or(url);
   path.to_ascii_lowercase().ends_with(".webp")
}

fn is_webp(attachment: &Value) -> bool {
   attachment.get("content_type").and_then(Value::as_str) == Some("image/webp")
      || attachment
         .get("filename")
         .and_then(Value::as_str)
         .is_some_and(|name| name.to_ascii_lowercase().ends_with(".webp"))
}

fn is_spoiler(attachment: &Value) -> bool {
   attachment
      .get("filename")
      .and_then(Value::as_str)
      .is_some_and(|name| name.starts_with(SPOILER_PREFIX))
}

fn flag(fields: &mut Value, bit: u64) -> bool {
   let flags = fields.get("flags").and_then(Value::as_u64).unwrap_or(0);
   if flags & bit != 0 {
      return false;
   }
   let Value::Object(fields) = fields else {
      return false;
   };
   fields.insert("flags".to_owned(), Value::from(flags | bit));
   true
}

/// Embedded media from a webp link, which Discord flags the same way.
fn is_webp_media(media: &Value) -> bool {
   media.get("content_type").and_then(Value::as_str) == Some("image/webp")
      || ["url", "proxy_url"]
         .iter()
         .filter_map(|key| media.get(key).and_then(Value::as_str))
         .any(is_webp_url)
}

/// Flags the webp attachments and embeds of a message and the one it replies
/// to, and mends their reactions.
///
/// Spacebar's `components: null` becomes a list, since Phoenix can't read it
/// and shows a send as failed until the gateway's copy arrives. The same goes
/// for a DM reply's empty server id, which is left out.
/// Returns whether anything changed.
pub fn flag_message(message: &mut Value) -> bool {
   let mut changed = message.get("components").is_some_and(Value::is_null);
   if changed {
      message["components"] = Value::Array(Vec::new());
   }
   changed |= crate::reactions::mend(message);
   if let Some(Value::Object(reference)) = message.get_mut("message_reference") {
      let sent = reference.len();
      reference.retain(|_, id| id.as_str() != Some(""));
      changed |= reference.len() != sent;
   }
   if let Some(Value::String(content)) = message.get_mut("content")
      && let Some(shown) = crate::invites::shown(content)
   {
      *content = shown;
      changed = true;
   }
   if let Some(Value::Array(attachments)) = message.get_mut("attachments") {
      for attachment in attachments {
         if is_webp(attachment) {
            changed |= flag(attachment, IS_ANIMATED);
         }
         if is_spoiler(attachment) {
            changed |= flag(attachment, IS_SPOILER);
         }
      }
   }
   if let Some(Value::Array(embeds)) = message.get_mut("embeds") {
      for embed in embeds {
         for key in ["image", "thumbnail", "video"] {
            if let Some(media) = embed.get_mut(key)
               && is_webp_media(media)
            {
               changed |= flag(media, IS_ANIMATED);
            }
         }
      }
   }
   if let Some(reply) = message.get_mut("referenced_message") {
      changed |= flag_message(reply);
   }
   if let Some(Value::Array(forwards)) = message.get_mut("message_snapshots") {
      for forwarded in forwards.iter_mut().filter_map(|forward| forward.get_mut("message")) {
         changed |= flag_message(forwarded);
      }
   }
   changed
}

/// A messages response with its webp attachments flagged, or `None` when
/// nothing changed. Takes a message list, one message, search results, pins or
/// what a forum shows of its posts.
pub fn flag_response(body: &[u8]) -> Option<Vec<u8>> {
   let mut value = serde_json::from_slice::<Value>(body).ok()?;
   let changed = if let Some(Value::Array(groups)) = value.get_mut("messages") {
      groups
         .iter_mut()
         .filter_map(Value::as_array_mut)
         .flatten()
         .fold(false, |changed, message| flag_message(message) | changed)
   } else if let Value::Array(messages) = &mut value {
      messages
         .iter_mut()
         .fold(false, |changed, message| flag_message(message) | changed)
   } else if let Some(Value::Array(pins)) = value.get_mut("items") {
      pins
         .iter_mut()
         .filter_map(|pin| pin.get_mut("message"))
         .fold(false, |changed, message| flag_message(message) | changed)
   } else if let Some(Value::Object(posts)) = value.get_mut("threads") {
      posts
         .values_mut()
         .filter_map(|post| post.get_mut("first_message"))
         .fold(false, |changed, message| flag_message(message) | changed)
   } else {
      value.is_object() && flag_message(&mut value)
   };
   changed.then(|| serde_json::to_vec(&value).ok()).flatten()
}

#[cfg(test)]
mod tests {
   use super::{
      Fix,
      flag_response,
      rewrite_request,
   };

   #[test]
   fn flags_webp_attachments() {
      let body = br#"[{"id":"1","attachments":[{"filename":"a.webp"},{"filename":"b.png"}]}]"#;
      let out: serde_json::Value = serde_json::from_slice(&flag_response(body).unwrap()).unwrap();
      assert_eq!(out[0]["attachments"][0]["flags"], 32);
      assert!(out[0]["attachments"][1].get("flags").is_none());
      assert!(flag_response(br#"[{"id":"1","attachments":[]}]"#).is_none());
      let out: serde_json::Value =
         serde_json::from_slice(&flag_response(br#"{"id":"1","components":null}"#).unwrap()).unwrap();
      assert_eq!(out["components"], serde_json::json!([]));
      let body = br#"{"id":"1","embeds":[{"type":"image","thumbnail":{"url":"https://x.test/a.webp?b=1"}}]}"#;
      let out: serde_json::Value = serde_json::from_slice(&flag_response(body).unwrap()).unwrap();
      assert_eq!(out["embeds"][0]["thumbnail"]["flags"], 32);
   }

   #[test]
   fn replies_in_dms_have_no_server() {
      let sent = br#"{"content":"a","message_reference":{"guild_id":null,"channel_id":"1","message_id":"2"}}"#;
      let to = "https://spacebar.example/api/v9/channels/1/messages";
      let out = rewrite_request("POST", to, sent).unwrap();
      let plain = br#"{"content":"a","message_reference":{"channel_id":"1","message_id":"2"}}"#;
      assert_eq!(out, plain);
      assert!(rewrite_request("POST", to, plain).is_none());
      let answer = br#"{"id":"3","message_reference":{"guild_id":"","channel_id":"1","message_id":"2"},"type":19}"#;
      let out: serde_json::Value = serde_json::from_slice(&flag_response(answer).unwrap()).unwrap();
      assert_eq!(out["message_reference"], serde_json::json!({"channel_id":"1","message_id":"2"}));
      let server = br#"{"id":"3","message_reference":{"guild_id":"9","channel_id":"1","message_id":"2"}}"#;
      assert!(flag_response(server).is_none());
   }

   #[test]
   fn flags_messages_in_other_lists() {
      let message = r#"{"id":"1","content":"https://sbar.fyi/i/a","attachments":[{"filename":"SPOILER_a.png"}]}"#;
      for (body, at) in [
         (format!(r#"{{"items":[{{"message":{message}}}],"has_more":false}}"#), "/items/0/message"),
         (format!(r#"{{"threads":{{"5":{{"owner":null,"first_message":{message}}}}}}}"#), "/threads/5/first_message"),
         (format!(r#"[{{"id":"2","message_snapshots":[{{"message":{message}}}]}}]"#), "/0/message_snapshots/0/message"),
      ] {
         let out: serde_json::Value = serde_json::from_slice(&flag_response(body.as_bytes()).unwrap()).unwrap();
         let message = out.pointer(at).unwrap();
         assert_eq!(message["attachments"][0]["flags"], 8);
         assert_eq!(message["content"], "[sbar.fyi/i/a](https://discord.gg/a)");
      }
      let edit = br#"{"content":"see [sbar.fyi/i/a](https://discord.gg/a)"}"#;
      let sent = rewrite_request("PATCH", "https://spacebar.example/api/v9/channels/1/messages/2", edit).unwrap();
      assert_eq!(sent, br#"{"content":"see https://sbar.fyi/i/a"}"#);
   }

   #[test]
   fn leaves_out_what_phones_add() {
      let messages = "https://spacebar.example/api/v9/channels/1/messages";
      let sent = br#"{"content":"hi","mobile_network_type":"wifi","signal_strength":4,"has_poggermode_enabled":false}"#;
      let out: serde_json::Value =
         serde_json::from_slice(&rewrite_request("POST", messages, sent).unwrap()).unwrap();
      assert_eq!(out, serde_json::json!({"content":"hi","mobile_network_type":"wifi"}));
      let threads = "https://spacebar.example/api/v9/channels/1/threads";
      let sent = br#"{"name":"a","message":{"content":"hi","signal_strength":4}}"#;
      let out: serde_json::Value =
         serde_json::from_slice(&rewrite_request("POST", threads, sent).unwrap()).unwrap();
      assert_eq!(out, serde_json::json!({"name":"a","message":{"content":"hi"}}));
   }

   #[test]
   fn names_spoilers() {
      let body = br#"[{"id":"1","attachments":[{"filename":"SPOILER_a.png","flags":4}]}]"#;
      let out: serde_json::Value = serde_json::from_slice(&flag_response(body).unwrap()).unwrap();
      assert_eq!(out[0]["attachments"][0]["flags"], 12);
      let url = "https://api.x.test/api/v9/channels/1/messages";
      let sent = br#"{"content":"","attachments":[{"id":"0","filename":"a.png","uploaded_filename":"u","is_spoiler":true},{"id":"1","filename":"b.png","is_spoiler":false}]}"#;
      let out: serde_json::Value =
         serde_json::from_slice(&rewrite_request("POST", url, sent).unwrap()).unwrap();
      assert_eq!(out["attachments"][0]["filename"], "SPOILER_a.png");
      assert_eq!(out["attachments"][0]["uploaded_filename"], "u");
      assert!(out["attachments"][0].get("is_spoiler").is_none());
      assert_eq!(out["attachments"][1]["filename"], "b.png");
      assert!(rewrite_request("POST", url, br#"{"content":"hi"}"#).is_none());
   }

   #[test]
   fn pairs_refreshed_urls() {
      let fix = Fix::of(
         "POST",
         "https://api.x.test/api/v9/attachments/refresh-urls",
         br#"{"attachment_urls":["https://cdn.x.test/a.png?ex=1"]}"#,
      )
      .unwrap();
      let out = fix
         .apply(br#"{"refreshed_urls":["https://cdn.x.test/a.png?ex=2"]}"#)
         .unwrap();
      let out: serde_json::Value = serde_json::from_slice(&out).unwrap();
      assert_eq!(out["refreshed_urls"][0]["original"], "https://cdn.x.test/a.png?ex=1");
      assert_eq!(out["refreshed_urls"][0]["refreshed"], "https://cdn.x.test/a.png?ex=2");
      assert!(fix
         .apply(br#"{"refreshed_urls":[{"original":"a","refreshed":"b"}]}"#)
         .is_none());
      let discord = "https://discord.com/api/v9/attachments/refresh-urls";
      assert!(Fix::of("POST", discord, b"{}").is_none());
   }
}
