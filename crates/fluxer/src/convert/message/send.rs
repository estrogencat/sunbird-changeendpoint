//! What goes to Fluxer: new and changed messages, and the plan for uploads.
//!
//! Fluxer wants a file's size and type again with the message that names it,
//! and silently drops a file that comes without them. So they are remembered
//! from the upload's plan.

use std::{
   collections::VecDeque,
   ops::Range,
   sync::{
      Mutex,
      PoisonError,
   },
   time::Duration,
};

use serde_json::{
   Map,
   Value,
   json,
};

use super::{
   Kind,
   ids,
   picked,
};
use crate::{
   Api,
   json::{
      escape,
      id,
      id_at,
      items,
      text,
   },
};

/// The most one request may carry to Fluxer. Bigger files go up in parts.
pub const SINGLE_UPLOAD_LIMIT: u64 = 10 << 20;
/// Suppressed embeds, silent and voice message: the flags a sender may set.
const SENDABLE: u64 = 1 << 2 | 1 << 12 | 1 << 13;
const SPOILER: u64 = 1 << 3;
/// The name Discord covers a file by.
const SPOILER_PREFIX: &str = "SPOILER_";
/// How many uploads are remembered, far more than wait for a message at once.
const REMEMBERED: usize = 512;

/// The size and type of uploaded files, oldest first, by their upload name.
struct Uploaded(VecDeque<(String, u64, String)>);

impl Uploaded {
   fn keep(&mut self, name: &str, size: u64, kind: &str) {
      self.0.retain(|(held, ..)| held != name);
      while self.0.len() >= REMEMBERED {
         self.0.pop_front();
      }
      self.0.push_back((name.to_owned(), size, kind.to_owned()));
   }

   fn find(&self, name: &str) -> Option<(u64, &str)> {
      self.0.iter().find(|(held, ..)| held == name).map(|(_, size, kind)| (*size, kind.as_str()))
   }
}

static UPLOADED: Mutex<Uploaded> = Mutex::new(Uploaded(VecDeque::new()));

/// Keeps what a message has to say about the file uploaded as `name`.
/// [`uploads`] does this for every file of Fluxer's plan.
pub fn remember_upload(name: &str, size: u64, content_type: &str) {
   UPLOADED.lock().unwrap_or_else(PoisonError::into_inner).keep(name, size, content_type);
}

fn recalled(name: &str) -> Option<(u64, String)> {
   let held = UPLOADED.lock().unwrap_or_else(PoisonError::into_inner);
   held.find(name).map(|(size, kind)| (size, kind.to_owned()))
}

/// Whether a message Phoenix sends names a file whose upload isn't remembered.
/// Fluxer would post it without that file, so it shouldn't be sent.
#[must_use]
pub fn lost_upload(message: &Value) -> bool {
   items(message, "attachments")
      .filter_map(|file| text(file, "uploaded_filename"))
      .any(|name| recalled(name).is_none())
}

/// A message to send.
#[must_use]
pub fn message_up(message: &Value) -> Value {
   let mut out = picked(message, &[("content", Kind::Text), ("tts", Kind::Bool)]);
   let nonce = message.get("nonce").filter(|nonce| {
      nonce.is_u64() || nonce.as_str().is_some_and(|text| (1..=32).contains(&text.len()))
   });
   if let Some(nonce) = nonce {
      out.insert("nonce".to_owned(), nonce.clone());
   }
   if let Some(flags) = flags_up(message).filter(|flags| *flags != 0) {
      out.insert("flags".to_owned(), json!(flags));
   }
   if items(message, "sticker_ids").next().is_some() {
      out.insert("sticker_ids".to_owned(), ids(&message["sticker_ids"]));
   }
   let mut forwarded = false;
   if let Some(reference) = message.get("message_reference").filter(|found| found.is_object()) {
      forwarded = reference.get("type").and_then(Value::as_u64) == Some(1);
      out.insert("message_reference".to_owned(), reference_up(reference, message));
   }
   if let Some(mentions) = message.get("allowed_mentions").filter(|found| found.is_object()) {
      out.insert("allowed_mentions".to_owned(), mentions_up(mentions));
   }
   if let Some(poll) = message.get("poll").filter(|found| found.is_object()) {
      out.insert("poll".to_owned(), poll_up(poll));
   }
   for key in ["attachments", "embeds"] {
      if items(message, key).next().is_some() {
         let list = if key == "embeds" {
            message[key].clone()
         } else {
            items(message, key).map(attachment_up).collect()
         };
         out.insert(key.to_owned(), list);
      }
   }
   // Fluxer refuses a forward with words of its own
   if forwarded && text(message, "content") == Some("") {
      out.remove("content");
   }
   Value::Object(out)
}

/// A change to a message.
#[must_use]
pub fn edit_up(change: &Value) -> Value {
   let mut out = picked(change, &[("content", Kind::Text)]);
   if let Some(flags) = flags_up(change) {
      out.insert("flags".to_owned(), json!(flags));
   }
   if let Some(mentions) = change.get("allowed_mentions").filter(|found| found.is_object()) {
      out.insert("allowed_mentions".to_owned(), mentions_up(mentions));
   }
   if let Some(embeds) = change.get("embeds").filter(|found| found.is_array()) {
      out.insert("embeds".to_owned(), embeds.clone());
   }
   if change.get("attachments").is_some_and(Value::is_array) {
      let files = items(change, "attachments")
         .map(|file| if file.get("uploaded_filename").is_some() { attachment_up(file) } else { kept_up(file) })
         .collect();
      out.insert("attachments".to_owned(), files);
   }
   Value::Object(out)
}

fn flags_up(message: &Value) -> Option<u64> {
   message.get("flags").and_then(Value::as_u64).map(|flags| flags & SENDABLE)
}

fn reference_up(reference: &Value, message: &Value) -> Value {
   let mut out = picked(reference, &[
      ("message_id", Kind::Id),
      ("channel_id", Kind::Id),
      ("guild_id", Kind::Id),
      ("type", Kind::Small),
   ]);
   // the parts of a message to forward, when not all of it
   let parts = reference.get("forward_only").or_else(|| message.get("forward_only"));
   for key in ["attachment_ids", "embed_indices"] {
      if let Some(list) = parts.and_then(|parts| parts.get(key)).filter(|list| list.is_array()) {
         out.insert(key.to_owned(), list.clone());
      }
   }
   Value::Object(out)
}

fn mentions_up(mentions: &Value) -> Value {
   let mut out = picked(mentions, &[("replied_user", Kind::Bool)]);
   if let Some(parse) = mentions.get("parse").filter(|found| found.is_array()) {
      out.insert("parse".to_owned(), parse.clone());
   }
   // an empty list next to `parse` says nothing, and Fluxer is picky about the two
   for key in ["users", "roles"] {
      if items(mentions, key).next().is_some() {
         out.insert(key.to_owned(), ids(&mentions[key]));
      }
   }
   Value::Object(out)
}

/// Discord's poll, without the emoji a question can't have on Fluxer.
fn poll_up(poll: &Value) -> Value {
   let mut out = poll.clone();
   if let Some(Value::Object(question)) = out.get_mut("question") {
      question.remove("emoji");
   }
   out
}

/// The id of a file: its place among new ones, or the id of one already there.
fn file_id(file: &Value) -> Option<Value> {
   let found = file.get("id")?;
   let number = id(found)?;
   // past 32 bits it names a file on the server, which Fluxer wants as text
   Some(if i32::try_from(number).is_ok() { json!(number) } else { json!(number.to_string()) })
}

/// The id, name and alt text of a file, empty ones left out.
fn described(file: &Value) -> Map<String, Value> {
   let mut out = picked(file, &[("title", Kind::Text), ("description", Kind::Text)]);
   out.retain(|_, held| held.as_str() != Some(""));
   if let Some(id) = file_id(file) {
      out.insert("id".to_owned(), id);
   }
   out
}

/// A file that stays on an edited message. Fluxer keeps what isn't named.
fn kept_up(file: &Value) -> Value {
   let mut out = described(file);
   for key in ["title", "description"] {
      // an emptied text clears it
      if text(file, key) == Some("") {
         out.insert(key.to_owned(), Value::Null);
      }
   }
   Value::Object(out)
}

/// A file a message brings along.
fn attachment_up(file: &Value) -> Value {
   let mut out = described(file);
   out.extend(picked(file, &[("filename", Kind::Text), ("waveform", Kind::Text)]));
   let covered = file.get("is_spoiler").and_then(Value::as_bool) == Some(true)
      || text(file, "filename").is_some_and(|name| name.starts_with(SPOILER_PREFIX))
      || file.get("flags").and_then(Value::as_u64).is_some_and(|flags| flags & SPOILER != 0);
   if covered {
      out.insert("flags".to_owned(), json!(SPOILER));
   }
   // whole seconds, and a short voice message still lasts one
   if let Some(length) = file
      .get("duration_secs")
      .and_then(Value::as_f64)
      .and_then(|seconds| Duration::try_from_secs_f64(seconds + 0.5).ok())
   {
      out.insert("duration".to_owned(), json!(length.as_secs().clamp(1, u64::from(u32::MAX >> 1))));
   }
   if let Some(name) = text(file, "uploaded_filename") {
      out.insert("upload_filename".to_owned(), json!(name));
      if let Some((size, kind)) = recalled(name) {
         out.insert("file_size".to_owned(), json!(size));
         out.insert("content_type".to_owned(), json!(kind));
      }
   }
   Value::Object(out)
}

/// The type a file's name says it is.
fn type_of(name: &str) -> &'static str {
   const TYPES: &[(&str, &str)] = &[
      ("apng", "image/apng"),
      ("avif", "image/avif"),
      ("flac", "audio/flac"),
      ("gif", "image/gif"),
      ("heic", "image/heic"),
      ("jpeg", "image/jpeg"),
      ("jpg", "image/jpeg"),
      ("json", "application/json"),
      ("m4a", "audio/mp4"),
      ("mkv", "video/x-matroska"),
      ("mov", "video/quicktime"),
      ("mp3", "audio/mpeg"),
      ("mp4", "video/mp4"),
      ("ogg", "audio/ogg"),
      ("opus", "audio/ogg"),
      ("pdf", "application/pdf"),
      ("png", "image/png"),
      ("svg", "image/svg+xml"),
      ("txt", "text/plain"),
      ("wav", "audio/wav"),
      ("webm", "video/webm"),
      ("webp", "image/webp"),
      ("zip", "application/zip"),
   ];
   let ending = name.rsplit_once('.').map_or("", |(_, ending)| ending);
   TYPES
      .iter()
      .find(|(known, _)| known.eq_ignore_ascii_case(ending))
      .map_or("application/octet-stream", |(_, kind)| kind)
}

/// Phoenix's plan to upload files, for `POST /channels/{id}/attachments`.
#[must_use]
pub fn uploads_up(plan: &Value) -> Value {
   let files: Vec<Value> = items(plan, "files")
      .map(|file| {
         let mut out = picked(file, &[("filename", Kind::Text), ("file_size", Kind::Count)]);
         if let Some(id) = file_id(file) {
            out.insert("id".to_owned(), id);
         }
         let kind = text(file, "original_content_type")
            .filter(|kind| !kind.is_empty())
            .unwrap_or_else(|| type_of(text(file, "filename").unwrap_or_default()));
         out.insert("content_type".to_owned(), json!(kind));
         Value::Object(out)
      })
      .collect();
   json!({ "attachments": files })
}

/// Whether the plan names a file too big to go up in one request.
#[must_use]
pub fn too_big(plan: &Value) -> bool {
   items(plan, "files")
      .any(|file| file.get("file_size").and_then(Value::as_u64).is_some_and(|size| size > SINGLE_UPLOAD_LIMIT))
}

/// Where the files go. One that Fluxer wants in parts has no single address, so
/// it goes to `relay`, or is left out without one.
#[must_use]
pub fn uploads(answer: &Value, relay: Option<&str>) -> Value {
   let files: Vec<Value> = items(answer, "attachments")
      .filter_map(|file| {
         let name = text(file, "upload_filename")?;
         if let Some(size) = file.get("file_size").and_then(|size| size.as_u64().or_else(|| id(size))) {
            let kind = text(file, "content_type")
               .unwrap_or_else(|| type_of(text(file, "filename").unwrap_or_default()));
            remember_upload(name, size, kind);
         }
         let url = text(file, "upload_url").map(str::to_owned).or_else(|| {
            let relay = relay.filter(|_| text(file, "upload_id").is_some())?;
            Some(format!("{}/{}", relay.trim_end_matches('/'), escape(name)))
         })?;
         Some(json!({ "id": id_at(file, "id")?, "upload_url": url, "upload_filename": name }))
      })
      .collect();
   json!({ "attachments": files })
}

/// A file that Fluxer takes in parts, while its bytes are still to come.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Multipart {
   /// Whose upload it is, and for which channel.
   pub user:         u64,
   pub channel:      u64,
   /// Fluxer's name for the file, the last part of the relay's address.
   pub name:         String,
   pub upload_id:    String,
   pub part_size:    u64,
   pub file_size:    u64,
   pub content_type: String,
   /// Where each part goes, in order.
   pub parts:        Vec<String>,
}

impl Multipart {
   /// Where each part of a file of `length` bytes goes. `None` when that is
   /// not the file that was planned.
   #[must_use]
   pub fn cut(&self, length: usize) -> Option<Vec<(&str, Range<usize>)>> {
      let size = usize::try_from(self.part_size).ok().filter(|&size| size > 0)?;
      if u64::try_from(length).ok() != Some(self.file_size) || length.div_ceil(size) != self.parts.len() {
         return None;
      }
      let parts = self.parts.iter().enumerate().map(|(at, url)| {
         let from = at * size;
         (url.as_str(), from..length.min(from.saturating_add(size)))
      });
      Some(parts.collect())
   }

   /// The request that puts the parts together, once all of them arrived.
   #[must_use]
   pub fn completion(&self) -> (String, Value) {
      self.request("complete")
   }

   /// The request that throws them away.
   #[must_use]
   pub fn abort(&self) -> (String, Value) {
      self.request("abort")
   }

   fn request(&self, what: &str) -> (String, Value) {
      (
         format!("/channels/{}/attachments/{what}", self.channel),
         json!({ "uploads": [{ "upload_filename": self.name, "upload_id": self.upload_id }] }),
      )
   }

   /// Takes what Phoenix puts at the relay, `length` bytes, on to Fluxer:
   /// `next` gives that many of them, `put` sends one part to its address with
   /// the content type and gives the status, and `api` is the account's. Gives
   /// the status Phoenix's upload gets.
   pub fn send(
      &self,
      api: &dyn Api,
      length: usize,
      mut next: impl FnMut(usize) -> Option<Vec<u8>>,
      put: impl Fn(&str, &[u8], &str) -> Result<u16, String>,
   ) -> u16 {
      let Some(parts) = self.cut(length) else {
         return 400;
      };
      for (url, range) in parts {
         let Some(part) = next(range.len()) else {
            return 400;
         };
         // a part can simply be sent again
         let stored = (0..3).any(|_| matches!(put(url, &part, &self.content_type), Ok(200..300)));
         if !stored {
            log::warn!("fluxer: a part of an upload didn't arrive");
            return 502;
         }
      }
      let (path, up) = self.completion();
      match api.ask("POST", &path, Some(&up)) {
         Ok(told) if told.ok() => {
            forget_upload(&self.name);
            200
         },
         Ok(told) => {
            log::warn!("fluxer: putting an upload together was answered with {}", told.status);
            told.status
         },
         Err(err) => {
            log::warn!("fluxer: putting an upload together: {err}");
            502
         },
      }
   }
}

/// The files of Fluxer's plan that it wants in parts.
#[must_use]
pub fn in_parts(answer: &Value, user: u64, channel: u64) -> Vec<Multipart> {
   items(answer, "attachments")
      .filter_map(|file| {
         let number = |key: &str| file.get(key).and_then(id);
         let mut parts: Vec<(u64, &str)> = items(file, "parts")
            .map(|part| Some((part.get("part_number").and_then(id)?, text(part, "upload_url")?)))
            .collect::<Option<_>>()?;
         parts.sort_unstable();
         Some(Multipart {
            user,
            channel,
            name: text(file, "upload_filename")?.to_owned(),
            upload_id: text(file, "upload_id")?.to_owned(),
            part_size: number("part_size")?,
            file_size: number("file_size")?,
            content_type: text(file, "content_type").unwrap_or("application/octet-stream").to_owned(),
            parts: parts.into_iter().map(|(_, url)| url.to_owned()).collect(),
         })
      })
      .collect()
}

/// The uploads in parts that wait for their bytes, oldest first.
static WAITING: Mutex<VecDeque<Multipart>> = Mutex::new(VecDeque::new());
/// Far more than one message can hold.
const WAIT_FOR: usize = 64;

/// Keeps `upload` until its bytes reach the relay.
pub fn await_upload(upload: Multipart) {
   let mut waiting = WAITING.lock().unwrap_or_else(PoisonError::into_inner);
   waiting.retain(|held| held.name != upload.name);
   while waiting.len() >= WAIT_FOR {
      waiting.pop_front();
   }
   waiting.push_back(upload);
}

/// The upload the relay was asked to take as `name`.
#[must_use]
pub fn waiting_upload(name: &str) -> Option<Multipart> {
   WAITING.lock().unwrap_or_else(PoisonError::into_inner).iter().find(|held| held.name == name).cloned()
}

/// `name` is done with.
pub fn forget_upload(name: &str) {
   WAITING.lock().unwrap_or_else(PoisonError::into_inner).retain(|held| held.name != name);
}

#[cfg(test)]
mod tests {
   use std::collections::VecDeque;

   use std::sync::Mutex;

   use serde_json::{
      Value,
      json,
   };

   use super::{
      Multipart,
      REMEMBERED,
      Uploaded,
      await_upload,
      edit_up,
      in_parts,
      lost_upload,
      message_up,
      too_big,
      uploads,
      uploads_up,
      waiting_upload,
   };

   #[test]
   fn sends_words_replies_and_stickers() {
      let out = message_up(&json!({
         "content": "hi", "nonce": "1300000000000000000", "tts": false, "flags": 4096 | 64,
         "mobile_network_type": "unknown", "components": [], "sticker_ids": ["8"],
         "message_reference": { "message_id": "9", "channel_id": "11", "guild_id": null, "fail_if_not_exists": false },
         "allowed_mentions": { "parse": ["users"], "users": [], "replied_user": false },
      }));
      assert_eq!(out, json!({
         "content": "hi", "nonce": "1300000000000000000", "tts": false, "flags": 4096, "sticker_ids": ["8"],
         "message_reference": { "message_id": "9", "channel_id": "11" },
         "allowed_mentions": { "parse": ["users"], "replied_user": false },
      }));
   }

   #[test]
   fn sends_forwards_bare() {
      let out = message_up(&json!({
         "content": "", "attachments": [], "flags": 0, "nonce": "2",
         "message_reference": {
            "type": 1, "message_id": "9", "channel_id": "11", "forward_only": { "attachment_ids": ["5"] },
         },
      }));
      assert_eq!(out, json!({
         "nonce": "2",
         "message_reference": { "type": 1, "message_id": "9", "channel_id": "11", "attachment_ids": ["5"] },
      }));
   }

   #[test]
   fn drops_a_question_emoji_from_polls() {
      let out = message_up(&json!({ "poll": { "question": { "text": "q", "emoji": null }, "duration": 24 } }));
      assert_eq!(out["poll"], json!({ "question": { "text": "q" }, "duration": 24 }));
   }

   #[test]
   fn uploads_and_names_files() {
      let plan = json!({ "files": [
         { "id": "0", "filename": "a.PNG", "file_size": 12, "is_clip": false },
         { "id": "1", "filename": "voice", "file_size": 7, "original_content_type": "audio/ogg" },
      ] });
      assert_eq!(uploads_up(&plan), json!({ "attachments": [
         { "id": 0, "filename": "a.PNG", "file_size": 12, "content_type": "image/png" },
         { "id": 1, "filename": "voice", "file_size": 7, "content_type": "audio/ogg" },
      ] }));
      assert!(!too_big(&plan) && too_big(&json!({ "files": [{ "file_size": 10_485_761 }] })));
      let places = json!({ "attachments": [
         { "upload_mode": "singlepart", "id": 0, "filename": "a.PNG", "upload_filename": "send-test-a",
           "upload_url": "https://u.test/a", "file_size": 12, "content_type": "image/png" },
         { "upload_mode": "multipart", "id": "1", "upload_filename": "send-test-b", "file_size": "20000000",
           "content_type": "video/mp4", "upload_id": "x", "part_size": 1, "parts": [] },
      ] });
      let out = uploads(&places, None);
      assert_eq!(uploads(&places, Some("http://127.0.0.1:1/u/"))["attachments"][1], json!(
         { "id": 1, "upload_url": "http://127.0.0.1:1/u/send-test-b", "upload_filename": "send-test-b" }));
      assert_eq!(out, json!({ "attachments": [
         { "id": 0, "upload_url": "https://u.test/a", "upload_filename": "send-test-a" },
      ] }));
      let sent = json!({ "content": "", "flags": 8192, "attachments": [
         { "id": "0", "filename": "a.png", "uploaded_filename": "send-test-a", "description": "",
           "is_spoiler": true, "duration_secs": 0.2, "waveform": "AAAA" },
      ] });
      assert!(!lost_upload(&sent));
      assert_eq!(message_up(&sent)["attachments"], json!([{
         "id": 0, "filename": "a.png", "upload_filename": "send-test-a", "file_size": 12,
         "content_type": "image/png", "flags": 8, "duration": 1, "waveform": "AAAA",
      }]));
      assert!(lost_upload(&json!({ "attachments": [{ "id": "0", "uploaded_filename": "send-test-never" }] })));
   }

   fn planned(name: &str) -> Multipart {
      let answer = json!({ "attachments": [
         { "upload_mode": "multipart", "id": 0, "filename": "a.mp4", "upload_filename": name, "file_size": 25,
           "content_type": "video/mp4", "upload_id": "up", "part_size": 10, "parts": [
              { "part_number": 3, "upload_url": "u3" }, { "part_number": 1, "upload_url": "u1" },
              { "part_number": 2, "upload_url": "u2" },
           ] },
         { "upload_mode": "singlepart", "id": 1, "upload_filename": "one", "upload_url": "u" },
         { "upload_filename": "broken", "upload_id": "x", "part_size": 1, "file_size": 1, "parts": [{}] },
      ] });
      let mut held = in_parts(&answer, 1, 11);
      assert_eq!(held.len(), 1);
      held.remove(0)
   }

   #[test]
   fn cuts_a_file_into_parts() {
      let held = planned("send-test-cut");
      assert_eq!(held.cut(25), Some(vec![("u1", 0..10), ("u2", 10..20), ("u3", 20..25)]));
      assert_eq!((held.cut(24), held.cut(35), held.cut(0)), (None, None, None));
      assert_eq!(held.completion(), (
         "/channels/11/attachments/complete".to_owned(),
         json!({ "uploads": [{ "upload_filename": "send-test-cut", "upload_id": "up" }] }),
      ));
      assert_eq!(held.abort().0, "/channels/11/attachments/abort");
      assert_eq!(Multipart { part_size: 0, ..held }.cut(25), None);
   }

   #[test]
   fn sends_parts_on() {
      struct Done(u16);
      impl crate::Api for Done {
         fn ask(&self, _: &str, _: &str, _: Option<&Value>) -> Result<crate::Told, String> {
            Ok(crate::Told { status: self.0, body: Value::Null })
         }
      }
      let held = planned("send-test-relay");
      await_upload(held.clone());
      assert_eq!(waiting_upload("send-test-relay"), Some(held.clone()));
      let body: Vec<u8> = (0..25).collect();
      let sent = Mutex::new(Vec::new());
      let put = |url: &str, part: &[u8], kind: &str| {
         let mut sent = sent.lock().unwrap();
         sent.push((url.to_owned(), part.to_vec(), kind.to_owned()));
         // the first try of all fails
         if sent.len() == 1 { Err("reset".to_owned()) } else { Ok(200) }
      };
      let from = || {
         let mut left = body.clone();
         move |length: usize| (length <= left.len()).then(|| left.drain(..length).collect())
      };
      assert_eq!(held.send(&Done(403), 25, from(), put), 403);
      assert!(waiting_upload("send-test-relay").is_some());
      sent.lock().unwrap().clear();
      assert_eq!(held.send(&Done(200), 25, from(), put), 200);
      let sent = sent.into_inner().unwrap();
      assert_eq!(sent.len(), 4);
      assert_eq!(sent[1], ("u1".to_owned(), body[..10].to_vec(), "video/mp4".to_owned()));
      assert_eq!(sent[3], ("u3".to_owned(), body[20..].to_vec(), "video/mp4".to_owned()));
      assert!(waiting_upload("send-test-relay").is_none());
      assert_eq!(held.send(&Done(200), 25, from(), |_, _, _| Ok(500)), 502);
      assert_eq!(held.send(&Done(200), 24, from(), put_nothing), 400);
      assert_eq!(held.send(&Done(200), 25, |_| None, put_nothing), 400);
   }

   fn put_nothing(_: &str, _: &[u8], _: &str) -> Result<u16, String> {
      Err("nothing was to be sent".to_owned())
   }

   #[test]
   fn edits_keep_files_without_renaming_them() {
      let out = edit_up(&json!({
         "content": "new", "flags": 4, "components": [],
         "attachments": [{ "id": "1300000000000000000", "filename": "a.png", "description": "" }],
      }));
      assert_eq!(out, json!({
         "content": "new", "flags": 4,
         "attachments": [{ "id": "1300000000000000000", "description": null }],
      }));
      assert_eq!(edit_up(&json!({ "flags": 0 })), json!({ "flags": 0 }));
      assert_eq!(edit_up(&json!({ "attachments": [] })), json!({ "attachments": [] }));
   }

   #[test]
   fn forgets_the_oldest_uploads() {
      let mut held = Uploaded(VecDeque::new());
      for number in 0..=REMEMBERED {
         held.keep(&number.to_string(), 1, "a/b");
      }
      held.keep("5", 2, "c/d");
      assert_eq!(held.0.len(), REMEMBERED);
      assert!(held.find("0").is_none());
      assert_eq!(held.find("5"), Some((2, "c/d")));
   }
}
