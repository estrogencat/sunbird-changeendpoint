//! Reactions with an emoji that has no id.
//!
//! Some apps add a server's emoji by its id alone. Spacebar takes that for the
//! emoji's name, and Phoenix writes the number out. They get their id back
//! here, and what Phoenix asks about them goes by the number, the only name
//! the server knows them by.

use std::{
   collections::BTreeSet,
   sync::{
      Mutex,
      MutexGuard,
      PoisonError,
   },
};

use serde_json::Value;

/// Stands in for the name, which nobody has.
const NAME: &str = "emoji";
/// How many are kept before they start over.
const MOST: usize = 4096;

/// The message and emoji of each one that was mended.
static MENDED: Mutex<BTreeSet<(String, String)>> = Mutex::new(BTreeSet::new());

fn mended() -> MutexGuard<'static, BTreeSet<(String, String)>> {
   MENDED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The id that `emoji` has for a name.
fn misplaced(emoji: &Value) -> Option<String> {
   let name = emoji.get("name")?.as_str()?;
   let is_id = (17..=20).contains(&name.len()) && name.bytes().all(|byte| byte.is_ascii_digit());
   (is_id && emoji.get("id").is_none_or(Value::is_null)).then(|| name.to_owned())
}

fn put_back(emoji: &mut Value, id: String, message: &str) {
   emoji["name"] = Value::from(NAME);
   emoji["id"] = Value::from(id.as_str());
   let mut mended = mended();
   if mended.len() >= MOST {
      mended.clear();
   }
   mended.insert((message.to_owned(), id));
}

/// Mends the reactions of `message`, and says whether there were any to mend.
pub fn mend(message: &mut Value) -> bool {
   let Some(on) = message.get("id").and_then(Value::as_str).map(str::to_owned) else {
      return false;
   };
   let Some(Value::Array(reactions)) = message.get_mut("reactions") else {
      return false;
   };
   let whole: Vec<String> = reactions
      .iter()
      .filter_map(|reaction| Some(reaction.pointer("/emoji/id")?.as_str()?.to_owned()))
      .collect();
   let mut changed = false;
   for emoji in reactions.iter_mut().filter_map(|reaction| reaction.get_mut("emoji")) {
      // one that is there twice stays, as Phoenix tells them apart by the id
      if let Some(id) = misplaced(emoji).filter(|id| !whole.contains(id)) {
         put_back(emoji, id, &on);
         changed = true;
      }
   }
   changed
}

/// The same for a reaction that comes or goes.
pub fn mend_event(event: &mut Value) -> bool {
   let Some(on) = event.get("message_id").and_then(Value::as_str).map(str::to_owned) else {
      return false;
   };
   let Some(emoji) = event.get_mut("emoji") else {
      return false;
   };
   let Some(id) = misplaced(emoji) else {
      return false;
   };
   put_back(emoji, id, &on);
   true
}

/// Where a request about a mended reaction at `rest` goes instead.
#[must_use]
pub fn moved(rest: &str) -> Option<String> {
   let (message, reaction) = rest.split_once("/reactions/")?;
   let (_, on) = message.rsplit_once("/messages/")?;
   let end = reaction.find(['/', '?']).unwrap_or(reaction.len());
   let (emoji, after) = reaction.split_at(end);
   let (_, id) = emoji.rsplit_once(':').or_else(|| emoji.rsplit_once("%3A"))?;
   mended()
      .contains(&(on.to_owned(), id.to_owned()))
      .then(|| format!("{message}/reactions/{id}{after}"))
}

#[cfg(test)]
mod tests {
   use serde_json::json;

   use super::{
      mend,
      mend_event,
      moved,
   };

   #[test]
   fn gives_emoji_their_id_back() {
      let mut message = json!({"id": "71", "reactions": [
         {"count": 8, "emoji": {"name": "1531356696143163196"}},
         {"count": 2, "emoji": {"name": "a", "id": "1531356696143163197"}},
         {"count": 1, "emoji": {"name": "1531356696143163197", "id": null}},
         {"count": 3, "emoji": {"name": "\u{1f525}"}},
         {"count": 3, "emoji": {"name": "123"}},
      ]});
      assert!(mend(&mut message));
      assert_eq!(message["reactions"][0], json!({"count": 8, "emoji": {"name": "emoji", "id": "1531356696143163196"}}));
      assert_eq!(message["reactions"][2]["emoji"]["name"], "1531356696143163197");
      assert_eq!(message["reactions"][4]["emoji"], json!({"name": "123"}));
      assert!(!mend(&mut json!({"id": "72", "reactions": [{"emoji": {"name": "\u{1f525}"}}]})));
      assert!(!mend(&mut json!({"id": "72"})));

      // asked about by its number from here on, but only on that message
      let at = |message: u8, emoji: &str| format!("/channels/5/messages/{message}/reactions/{emoji}");
      assert_eq!(moved(&at(71, "emoji:1531356696143163196/@me")), Some(at(71, "1531356696143163196/@me")));
      assert_eq!(moved(&at(71, "x%3A1531356696143163196?limit=3")), Some(at(71, "1531356696143163196?limit=3")));
      assert_eq!(moved(&at(71, "a:1531356696143163197/@me")), None);
      assert_eq!(moved(&at(72, "emoji:1531356696143163196/@me")), None);
      assert_eq!(moved(&at(71, "%F0%9F%94%A5/@me")), None);
   }

   #[test]
   fn follows_reactions_as_they_come() {
      let mut event = json!({"message_id": "73", "emoji": {"name": "1531356696143163198"}});
      assert!(mend_event(&mut event));
      assert_eq!(event["emoji"], json!({"name": "emoji", "id": "1531356696143163198"}));
      assert!(moved("/channels/5/messages/73/reactions/emoji:1531356696143163198").is_some());
      assert!(!mend_event(&mut event));
   }
}
