//! The Servers page's Spacebar tweaks, applied to what Spacebar servers send
//! and to what Phoenix sends back.
//!
//! Spacebar has no boosting, so every server sits at level 0 and Phoenix
//! hides the perks the server would allow anyway. Boosted servers show level
//! 3 with its perks, and edits Phoenix sends back drop the perks the server
//! never had, which Spacebar would refuse. Spacebar servers that can't send
//! emails also leave accounts unverified, which locks them out of servers
//! requiring it.

use std::{
   collections::HashMap,
   sync::{Mutex, PoisonError},
};

use serde_json::Value;

use crate::servers::Tweaks;

/// Boosts for level 3, where Discord unlocks every perk below.
const BOOSTS: u64 = 14;

/// Custom invite links aren't among them, as Spacebar checks that one itself.
const PERKS: [&str; 9] = [
   "ANIMATED_ICON",
   "ANIMATED_BANNER",
   "BANNER",
   "INVITE_SPLASH",
   "MORE_EMOJI",
   "MORE_STICKERS",
   "MORE_SOUNDBOARD",
   "ROLE_ICONS",
   "ROLE_SUBSCRIPTIONS_ENABLED",
];

/// Each boosted server's features as its server sent them, by id.
static REAL: Mutex<Option<HashMap<String, Vec<String>>>> = Mutex::new(None);

/// Shows `guild` at boost level 3, keeping a higher real boost count.
pub fn boost(guild: &mut Value) {
   let Value::Object(fields) = guild else {
      return;
   };
   let count = fields
      .get("premium_subscription_count")
      .and_then(Value::as_u64)
      .unwrap_or_default()
      .max(BOOSTS);
   fields.insert("premium_subscription_count".to_owned(), Value::from(count));
   let id = fields.get("id").and_then(Value::as_str).map(str::to_owned);
   let properties = if fields.get("properties").is_some_and(Value::is_object) {
      let Some(Value::Object(properties)) = fields.get_mut("properties") else {
         return;
      };
      properties
   } else {
      fields
   };
   properties.insert("premium_tier".to_owned(), Value::from(3));
   let mut features: Vec<String> = match properties.get("features") {
      Some(Value::Array(features)) => {
         features
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
      },
      _ => Vec::new(),
   };
   let id = id.or_else(|| properties.get("id").and_then(Value::as_str).map(str::to_owned));
   if let Some(id) = id {
      REAL
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .get_or_insert_default()
         .insert(id, features.clone());
   }
   for perk in PERKS {
      if !features.iter().any(|feature| feature == perk) {
         features.push(perk.to_owned());
      }
   }
   properties.insert(
      "features".to_owned(),
      Value::Array(features.into_iter().map(Value::String).collect()),
   );
}

/// An edit of server `id` without the perks [`boost`] added, or `None` to
/// send it as it is. Features of a server never seen go out without its perks
/// at all.
pub fn unboosted_edit(id: &str, body: &[u8]) -> Option<Vec<u8>> {
   if !body.windows(10).any(|window| window == b"\"features\"") {
      return None;
   }
   let mut value = serde_json::from_slice::<Value>(body).ok()?;
   let Some(Value::Array(features)) = value.get_mut("features") else {
      return None;
   };
   let real = REAL
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()
      .and_then(|real| real.get(id).cloned())
      .unwrap_or_default();
   let before = features.len();
   features.retain(|feature| {
      feature
         .as_str()
         .is_none_or(|feature| !PERKS.contains(&feature) || real.iter().any(|kept| kept == feature))
   });
   if features.len() == before {
      return None;
   }
   serde_json::to_vec(&value).ok()
}

/// Shows the account verified, and a bot claimed with a made-up email, as
/// `tweaks` say: Phoenix locks accounts without an email until they are
/// claimed, and bots start without one. Only Phoenix sees either.
pub fn account(user: &mut Value, tweaks: Tweaks) -> bool {
   let Value::Object(fields) = user else {
      return false;
   };
   let bot = tweaks.claimed && fields.get("bot").and_then(Value::as_bool).unwrap_or_default();
   if bot && fields.get("email").and_then(Value::as_str).is_none_or(str::is_empty) {
      let id = fields.get("id").and_then(Value::as_str).unwrap_or_default();
      fields.insert("email".to_owned(), Value::String(made_up_email(id)));
   }
   if bot || tweaks.verified {
      fields.insert("verified".to_owned(), Value::Bool(true));
      // The highest level asks for a phone number, and Spacebar takes none.
      if fields.get("phone").is_none_or(Value::is_null) {
         fields.insert("phone".to_owned(), Value::from("+10000000000"));
      }
   }
   bot || tweaks.verified
}

/// Random letters that stay the same for each account, at a domain that can
/// never exist.
fn made_up_email(id: &str) -> String {
   let mut seed = id.parse::<u64>().unwrap_or_default();
   let name: String = (0..12)
      .map(|_| {
         seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
         char::from(b'a' + (seed >> 33).to_le_bytes()[0] % 26)
      })
      .collect();
   format!("{name}@bot.invalid")
}

#[cfg(test)]
mod tests {
   use serde_json::json;

   use super::{account, boost, unboosted_edit};
   use crate::servers::Tweaks;

   #[test]
   fn claims_only_bots() {
      let tweaks = |verified, claimed| {
         Tweaks {
            verified,
            claimed,
            ..Tweaks::default()
         }
      };
      let mut left = json!({"id":"1234","bot":true,"email":null,"verified":false});
      assert!(!account(&mut left, tweaks(false, false)));
      assert_eq!(left["email"], json!(null));
      let mut bot = json!({"id":"1234","bot":true,"email":null,"verified":false});
      assert!(account(&mut bot, tweaks(false, true)));
      assert_eq!(bot["verified"], true);
      let email = bot["email"].as_str().unwrap().to_owned();
      assert!(email.ends_with("@bot.invalid"));
      let mut again = json!({"id":"1234","bot":true});
      account(&mut again, tweaks(false, true));
      assert_eq!(again["email"], email);
      let mut user = json!({"id":"5","bot":false,"email":null,"verified":false});
      assert!(!account(&mut user, tweaks(false, true)));
      assert_eq!(user["verified"], false);
      assert!(account(&mut user, tweaks(true, true)));
      assert_eq!((&user["email"], &user["verified"]), (&json!(null), &json!(true)));
   }

   #[test]
   fn boosts_and_unboosts() {
      let mut guild = json!({"id":"77","premium_subscription_count":1,"properties":{"premium_tier":0,"features":["COMMUNITY","BANNER"]}});
      boost(&mut guild);
      assert_eq!(guild["premium_subscription_count"], 14);
      assert_eq!(guild["properties"]["premium_tier"], 3);
      let features = guild["properties"]["features"].as_array().unwrap();
      assert!(features.contains(&json!("ROLE_ICONS")));
      assert_eq!(features.iter().filter(|f| *f == "BANNER").count(), 1);
      let edit = serde_json::to_vec(&json!({"features": features, "name":"x"})).unwrap();
      let out: serde_json::Value =
         serde_json::from_slice(&unboosted_edit("77", &edit).unwrap()).unwrap();
      assert_eq!(out["features"], json!(["COMMUNITY", "BANNER"]));
      assert!(unboosted_edit("77", br#"{"name":"x"}"#).is_none());
      let mut flat = json!({"id":"78","premium_subscription_count":20});
      boost(&mut flat);
      assert_eq!(flat["premium_subscription_count"], 20);
      assert_eq!(flat["premium_tier"], 3);
   }
}
