//! Files, embeds, stickers, reactions and polls.

use serde_json::{
   Map,
   Value,
   json,
};

use super::{
   Kind,
   picked,
};
use crate::{
   films,
   json::{
      id_at,
      items,
      text,
   },
};

/// Spoiler, explicit and animated, which mean the same on both.
const FILE_FLAGS: u64 = 1 << 3 | 1 << 4 | 1 << 5;
/// Explicit and animated.
const MEDIA_FLAGS: u64 = 1 << 4 | 1 << 5;

/// The parts of an embed, each with what it is nothing without.
const PARTS: &[Part] = &[
   ("author", "name", &[
      ("name", Kind::Text),
      ("url", Kind::Text),
      ("icon_url", Kind::Text),
      ("proxy_icon_url", Kind::Text),
   ]),
   ("footer", "text", &[("text", Kind::Text), ("icon_url", Kind::Text), ("proxy_icon_url", Kind::Text)]),
   ("provider", "name", &[("name", Kind::Text), ("url", Kind::Text)]),
];
type Part = (&'static str, &'static str, &'static [(&'static str, Kind)]);

/// The `placeholder` is a `ThumbHash`, which Discord calls version 1, and the
/// flags only keep what both know.
fn preview(from: &Value, flags: u64, out: &mut Map<String, Value>) {
   if let Some(hash) = text(from, "placeholder") {
      out.insert("placeholder".to_owned(), json!(hash));
      out.insert("placeholder_version".to_owned(), json!(1));
   }
   if let Some(held) = from.get("flags").and_then(Value::as_u64) {
      out.insert("flags".to_owned(), json!(held & flags));
   }
}

/// A file, or `None` for one that expired: it has no address left, and Phoenix
/// refuses a message over that.
pub(super) fn attachment(file: &Value) -> Option<Value> {
   id_at(file, "id")?;
   let url = text(file, "url").filter(|url| !url.is_empty())?;
   let mut out = picked(file, &[
      ("id", Kind::Id),
      ("filename", Kind::Text),
      ("title", Kind::Text),
      ("description", Kind::Text),
      ("content_type", Kind::Text),
      ("size", Kind::Count),
      ("width", Kind::Small),
      ("height", Kind::Small),
      ("waveform", Kind::Text),
   ]);
   out.insert("url".to_owned(), json!(url));
   out.insert("proxy_url".to_owned(), json!(text(file, "proxy_url").unwrap_or(url)));
   if let Some(seconds) = file.get("duration").and_then(Value::as_f64).filter(|seconds| *seconds >= 0.0) {
      out.insert("duration_secs".to_owned(), json!(seconds));
   }
   preview(file, FILE_FLAGS, &mut out);
   Some(Value::Object(out))
}

/// An embed, with whatever doesn't fit taken out.
pub(super) fn embed(embed: &Value) -> Option<Value> {
   if !embed.is_object() {
      return None;
   }
   let mut out = picked(embed, &[
      ("title", Kind::Text),
      ("description", Kind::Text),
      ("url", Kind::Text),
      ("timestamp", Kind::Text),
      ("color", Kind::Small),
   ]);
   if let Some(kind) = text(embed, "type") {
      // Discord has no types of their own for these two
      let kind = match kind {
         "audio" => "link",
         "bluesky" => "rich",
         other => other,
      };
      out.insert("type".to_owned(), json!(kind));
   }
   for (key, needed, fields) in PARTS {
      if let Some(part) = embed.get(key).filter(|part| text(part, needed).is_some()) {
         out.insert((*key).to_owned(), Value::Object(picked(part, fields)));
      }
   }
   for key in ["image", "thumbnail", "video"] {
      if let Some(media) = embed.get(key).and_then(media) {
         out.insert(key.to_owned(), media);
      }
   }
   films::meet(embed);
   if embed.get("fields").is_some_and(Value::is_array) {
      let fields: Vec<Value> = items(embed, "fields")
         .filter(|field| text(field, "name").is_some() && text(field, "value").is_some())
         .map(|field| {
            Value::Object(picked(field, &[("name", Kind::Text), ("value", Kind::Text), ("inline", Kind::Bool)]))
         })
         .collect();
      out.insert("fields".to_owned(), Value::Array(fields));
   }
   Some(Value::Object(out))
}

/// The picture or video of an embed.
fn media(media: &Value) -> Option<Value> {
   text(media, "url")?;
   let mut out = picked(media, &[
      ("url", Kind::Text),
      ("proxy_url", Kind::Text),
      ("content_type", Kind::Text),
      ("description", Kind::Text),
      ("width", Kind::Small),
      ("height", Kind::Small),
   ]);
   preview(media, MEDIA_FLAGS, &mut out);
   Some(Value::Object(out))
}

/// A sticker on a message. Fluxer only says whether it moves, so it is a GIF
/// or a PNG as far as Phoenix goes.
pub(super) fn sticker(sticker: &Value) -> Option<Value> {
   id_at(sticker, "id")?;
   let name = text(sticker, "name")?;
   let moves = sticker.get("animated").and_then(Value::as_bool) == Some(true);
   Some(json!({ "id": sticker["id"], "name": name, "format_type": if moves { 4 } else { 1 } }))
}

/// An emoji of a reaction or poll. Unicode ones get the null id Discord has.
pub(super) fn emoji(emoji: &Value) -> Option<Value> {
   let custom = id_at(emoji, "id").is_some();
   let name = text(emoji, "name");
   if !custom && name.is_none() {
      return None;
   }
   let mut out = picked(emoji, &[("animated", Kind::Bool)]);
   out.insert("id".to_owned(), if custom { emoji["id"].clone() } else { Value::Null });
   out.insert("name".to_owned(), json!(name));
   Some(Value::Object(out))
}

/// One emoji's reactions on a message.
pub(super) fn reaction(reaction: &Value) -> Option<Value> {
   let emoji = reaction.get("emoji").and_then(emoji)?;
   let count = reaction.get("count").filter(|count| Kind::Small.fits(count))?;
   Some(json!({
      "emoji": emoji,
      "count": count,
      "count_details": { "normal": count, "burst": 0 },
      "me": reaction.get("me").and_then(Value::as_bool) == Some(true),
      "me_burst": false,
      "burst_count": 0,
      "burst_colors": [],
   }))
}

/// The words and emoji of a question or an answer.
fn said(media: &Value) -> Value {
   let mut out = picked(media, &[("text", Kind::Text)]);
   if let Some(emoji) = media.get("emoji").and_then(emoji) {
      out.insert("emoji".to_owned(), emoji);
   }
   Value::Object(out)
}

/// A poll. Without counts Fluxer hides them, so Phoenix is told none.
pub(super) fn poll(poll: &Value) -> Value {
   let mut out = picked(poll, &[
      ("expiry", Kind::Text),
      ("allow_multiselect", Kind::Bool),
      ("layout_type", Kind::Small),
   ]);
   if let Some(question) = poll.get("question").filter(|found| found.is_object()) {
      out.insert("question".to_owned(), said(question));
   }
   if poll.get("answers").is_some_and(Value::is_array) {
      let answers: Vec<Value> = items(poll, "answers")
         .filter_map(|answer| {
            let words = answer.get("poll_media").filter(|found| found.is_object())?;
            let mut out = picked(answer, &[("answer_id", Kind::Small)]);
            out.insert("poll_media".to_owned(), said(words));
            Some(Value::Object(out))
         })
         .collect();
      out.insert("answers".to_owned(), Value::Array(answers));
   }
   if let Some(results) = poll.get("results")
      && results.get("answer_counts").is_some_and(Value::is_array)
   {
      let counts: Vec<Value> = items(results, "answer_counts")
         .map(|count| {
            picked(count, &[("id", Kind::Small), ("count", Kind::Small), ("me_voted", Kind::Bool)])
         })
         .filter(|count| count.contains_key("id"))
         .map(Value::Object)
         .collect();
      let mut shown = picked(results, &[("is_finalized", Kind::Bool)]);
      shown.insert("answer_counts".to_owned(), Value::Array(counts));
      out.insert("results".to_owned(), Value::Object(shown));
   }
   Value::Object(out)
}

#[cfg(test)]
mod tests {
   use serde_json::{
      Value,
      json,
   };

   use super::{
      attachment,
      embed,
      poll,
      reaction,
      sticker,
   };

   #[test]
   fn takes_files() {
      let out = attachment(&json!({
         "id": "5", "filename": "a.ogg", "title": null, "description": null, "content_type": "audio/ogg",
         "content_hash": "x", "size": 9, "url": "https://m.test/a.ogg?ex=1", "proxy_url": null,
         "width": -1, "height": 1.5, "flags": 0x1_0000_0007_u64 | 8, "duration": 3, "nsfw": false,
         "placeholder": "abc", "waveform": "AAAA", "expires_at": null,
      }))
      .unwrap();
      assert_eq!(out, json!({
         "id": "5", "filename": "a.ogg", "content_type": "audio/ogg", "size": 9,
         "url": "https://m.test/a.ogg?ex=1", "proxy_url": "https://m.test/a.ogg?ex=1",
         "flags": 8, "duration_secs": 3.0, "placeholder": "abc", "placeholder_version": 1, "waveform": "AAAA",
      }));
   }

   #[test]
   fn leaves_out_expired_files() {
      let gone = json!({ "id": "5", "filename": "a", "size": 1, "url": null, "proxy_url": null, "expired": true });
      assert!(attachment(&gone).is_none());
      assert!(attachment(&json!({ "url": "https://m.test/a" })).is_none());
   }

   #[test]
   fn cleans_embeds() {
      let out = embed(&json!({
         "type": "bluesky", "title": null, "color": 1.5, "timestamp": null, "nsfw": true, "children": [{}],
         "author": { "url": "https://x.test" },
         "footer": { "text": "foot", "icon_url": null },
         "image": { "url": "https://x.test/a.png", "width": "10", "height": 20, "flags": 32 },
         "video": { "proxy_url": "https://x.test/v" },
         "fields": [{ "name": "n", "value": "v", "inline": null }, { "name": "n", "value": null }],
      }))
      .unwrap();
      assert_eq!(out, json!({
         "type": "rich",
         "footer": { "text": "foot" },
         "image": { "url": "https://x.test/a.png", "height": 20, "flags": 32 },
         "fields": [{ "name": "n", "value": "v" }],
      }));
      assert!(embed(&Value::Null).is_none());
   }

   #[test]
   fn takes_stickers_and_reactions() {
      let still = sticker(&json!({ "id": "8", "name": "s", "animated": false })).unwrap();
      assert_eq!(still["format_type"], 1);
      assert!(sticker(&json!({ "id": "8" })).is_none());
      let emoji = json!({ "id": null, "name": "x", "animated": null });
      let out = reaction(&json!({ "emoji": emoji, "count": 2, "me": true })).unwrap();
      assert_eq!(out["emoji"], json!({ "id": null, "name": "x" }));
      assert_eq!((&out["count_details"], &out["me"]), (&json!({ "normal": 2, "burst": 0 }), &json!(true)));
      assert!(reaction(&json!({ "emoji": { "name": "x" }, "count": "2" })).is_none());
   }

   #[test]
   fn takes_polls() {
      let mut sent = json!({
         "question": { "text": "q" },
         "answers": [{ "answer_id": 1, "poll_media": { "text": "a", "emoji": { "id": null, "name": "x" } } }],
         "expiry": "2026-01-02T00:00:00.000Z", "allow_multiselect": false, "anonymous_voting": false,
         "moderators_see_votes": false, "results_visibility": 0, "layout_type": 1,
         "results": { "is_finalized": false, "total_votes": 1, "answer_counts": [{ "id": 1, "count": 1 }] },
      });
      let out = poll(&sent);
      assert_eq!(out["answers"][0]["poll_media"]["emoji"], json!({ "id": null, "name": "x" }));
      assert_eq!(out["results"], json!({ "is_finalized": false, "answer_counts": [{ "id": 1, "count": 1 }] }));
      assert!(out.get("anonymous_voting").is_none());
      sent["results"] = json!({ "is_finalized": false, "total_votes": 1, "me_answer_ids": [1] });
      assert!(poll(&sent).get("results").is_none());
   }
}
