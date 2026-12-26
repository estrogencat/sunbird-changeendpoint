//! Fluxer's link channels, which lead to a website. Discord has none, so each
//! is a text channel with a button in it.

use serde_json::{Map, Value, json};

use super::user::put;
use crate::{
   json::{id_at, text},
   login::time,
};

pub(super) const KIND: u64 = 998;
const TEXT: u64 = 0;
/// Stands before the name, as Discord has no picture for one.
const MARK: &str = "\u{1f517} ";

/// Whether `held` is Fluxer's channel for a website.
#[must_use]
pub fn is_link(held: &Value) -> bool {
   id_at(held, "type") == Some(KIND)
}

/// Where the link `held` leads.
fn address(held: &Value) -> Option<&str> {
   text(held, "url").filter(|url| ["https://", "http://"].iter().any(|scheme| url.starts_with(scheme)))
}

/// Turns `out`, already Discord's channel, into the text channel for `held`.
pub(super) fn show(out: &mut Map<String, Value>, held: &Value) {
   put(out, "type", TEXT);
   put(out, "name", format!("{MARK}{}", text(held, "name").unwrap_or("link")));
   put(out, "topic", address(held));
   put(out, "last_message_id", Value::Null);
}

/// A change to the text channel, for the link.
pub(super) fn change_up(out: &mut Map<String, Value>) {
   out.remove("type");
   out.remove("rate_limit_per_user");
   if let Some(name) = out.get("name").and_then(Value::as_str) {
      let name = name.strip_prefix(MARK).unwrap_or(name).to_owned();
      put(out, "name", name);
   }
   if let Some(topic) = out.remove("topic") {
      put(out, "url", topic);
   }
}

/// The only message in it, from the server called `server`.
#[must_use]
pub fn message(held: &Value, server: &str) -> Option<Value> {
   /// When ids begin, in milliseconds.
   const EPOCH: u64 = 1_420_070_400_000;
   let own = id_at(held, "id")?;
   let made = time::iso((own >> 22) + EPOCH);
   let own = own.to_string();
   let url = address(held)?;
   Some(json!({
      "id": own,
      "channel_id": own,
      "type": 0,
      "content": url,
      "timestamp": made,
      "edited_timestamp": null,
      // without a preview, which nobody made
      "flags": 1 << 2,
      "author": { "id": own, "username": server, "discriminator": "0000", "avatar": null, "bot": true },
      "webhook_id": own,
      "mentions": [],
      "mention_roles": [],
      "mention_everyone": false,
      "attachments": [],
      "embeds": [],
      "pinned": false,
      "tts": false,
      "components": [{ "type": 1, "id": 1, "components": [
         { "type": 2, "id": 2, "style": 5, "label": "Open Website", "url": url },
      ] }],
   }))
}

/// Fluxer's `read` mark of the link `held`, with that message as seen.
#[must_use]
pub fn seen(held: &Value) -> Option<Value> {
   let own = id_at(held, "id")?.to_string();
   Some(json!({ "id": own, "last_message_id": own, "mention_count": 0 }))
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use super::message;
   use crate::{
      convert::channel::{channel, channel_up},
      state::State,
   };

   #[test]
   fn becomes_a_text_channel_and_back() {
      let held = json!({ "id": "12", "type": 998, "guild_id": "10", "name": "shop", "url": "https://a.test/x", "position": 1 });
      let out = channel(&held, &State::default()).unwrap();
      assert_eq!((&out["type"], &out["position"], &out["topic"]), (&json!(0), &json!(1), &json!("https://a.test/x")));
      assert!(out["name"].as_str().unwrap().ends_with(" shop") && out["last_message_id"].is_null());
      let change = json!({ "name": out["name"], "type": 0, "topic": "https://b.test", "rate_limit_per_user": 0 });
      assert_eq!(channel_up(&change, Some(&held)), json!({ "name": "shop", "url": "https://b.test" }));
   }

   #[test]
   fn holds_a_button() {
      let held = |url: &str| json!({ "id": "12", "type": 998, "url": url });
      let out = message(&held("https://a.test"), "ten").unwrap();
      assert_eq!((&out["components"][0]["components"][0]["url"], &out["id"]), (&json!("https://a.test"), &json!("12")));
      // nothing but websites
      assert!(message(&held("javascript:alert(1)"), "ten").is_none());
      assert_eq!(channel(&held("file:///c"), &State::default()).unwrap()["topic"], Value::Null);
   }
}
