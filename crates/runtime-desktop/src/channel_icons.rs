//! Custom channel icons on Spacebar servers. Spacebar lets any channel carry
//! its own picture, which Phoenix only draws for group DMs. This keeps which
//! channels have one, and [`crate::elements`] draws them in the channel list.

use std::{
   collections::HashMap,
   sync::{
      PoisonError,
      RwLock,
   },
};

use serde_json::Value;

/// Threads, which have no icon in the list that a picture could replace.
const THREADS: std::ops::RangeInclusive<u64> = 10..=12;

/// The picture's hash of each channel whose server gave it one.
static ICONS: RwLock<Option<HashMap<u64, String>>> = RwLock::new(None);

fn with_icons<T>(f: impl FnOnce(&HashMap<u64, String>) -> T) -> Option<T> {
   ICONS
      .read()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()
      .map(f)
}

/// Notes whether a channel the gateway described has a picture.
pub fn note(channel: &Value) {
   if record(channel) {
      crate::elements::insert::changed();
   }
}

/// Whether `channel` got, changed or lost its picture.
fn record(channel: &Value) -> bool {
   let text = |field| channel.get(field).and_then(Value::as_str);
   let Some(id) = text("id").and_then(|id| id.parse::<u64>().ok()) else {
      return false;
   };
   let thread = channel
      .get("type")
      .and_then(Value::as_u64)
      .is_some_and(|kind| THREADS.contains(&kind));
   // the hash goes into an address.
   let icon = text("icon").filter(|icon| {
      !icon.is_empty() && !thread && icon.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
   });
   let mut guard = ICONS.write().unwrap_or_else(PoisonError::into_inner);
   let icons = guard.get_or_insert_default();
   let old = match icon {
      Some(icon) => icons.insert(id, icon.to_owned()),
      None => icons.remove(&id),
   };
   drop(guard);
   old.as_deref() != icon
}

/// Whether any channel has a picture.
pub fn any() -> bool {
   with_icons(|icons| !icons.is_empty()).unwrap_or(false)
}

pub fn has(channel: u64) -> bool {
   with_icons(|icons| icons.contains_key(&channel)).unwrap_or(false)
}

/// Where a channel's picture is, in Discord's place for a group DM's, which
/// `endpoints` points at the server of the account on screen.
pub fn url(channel: u64) -> Option<String> {
   let icon = with_icons(|icons| icons.get(&channel).cloned())??;
   let kind = if icon.starts_with("a_") { "gif" } else { "png" };
   Some(format!("https://cdn.discordapp.com/channel-icons/{channel}/{icon}.{kind}?size=64"))
}

#[cfg(test)]
mod tests {
   use serde_json::json;

   use super::*;

   #[test]
   fn a_channel_keeps_its_newest_picture() {
      let channel = |icon: Value| json!({ "id": "71", "type": 0, "icon": icon });
      assert!(!record(&channel(Value::Null)), "had none before");
      assert!(record(&channel("ab12".into())));
      assert!(!record(&channel("ab12".into())), "the same again");
      assert!(record(&channel("a_ab12".into())));
      let icon = || with_icons(|icons| icons.get(&71).cloned()).flatten();
      assert_eq!(icon().as_deref(), Some("a_ab12"));
      assert!(record(&channel("../x".into())), "no address part, so none");
      assert_eq!(icon(), None);
      assert!(!record(&json!({ "id": "72", "type": 11, "icon": "ab12" })), "a thread");
   }

   #[test]
   fn an_animated_picture_is_asked_for_as_one() {
      record(&json!({ "id": "81", "icon": "cd34" }));
      record(&json!({ "id": "82", "icon": "a_cd34" }));
      let ends = |channel, end: &str| url(channel).is_some_and(|url| url.contains(end));
      assert!(ends(81, "/81/cd34.png?") && ends(82, "/82/a_cd34.gif?"));
      assert_eq!(url(83), None);
   }
}
