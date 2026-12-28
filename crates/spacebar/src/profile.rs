//! A server's profile card.
//!
//! Phoenix reads and saves it at `/guilds/<id>/profile`. Spacebar answers that
//! with made-up values and saves nothing there, but keeps the name, icon and
//! description on the server itself, and has the discovery splash for the
//! card's banner. So both go to the server. A banner color, traits and games
//! have no place to go.
//!
//! And the theme colors of a person's profile, see [`numbers`].

use std::{
   collections::BTreeSet,
   sync::{
      Mutex,
      PoisonError,
   },
   thread,
};

use serde_json::{
   Map,
   Value,
   json,
};

/// Ends an address that stands for a profile's, which servers ignore.
const MARK: &str = "?profile";
/// What only a profile has.
const LOST: [&str; 3] = ["traits", "game_application_ids", "visibility"];
const COLOR: &str = "brand_color_primary";

/// The servers each account was in as it connected. Only members can read a
/// server.
static KNOWN: Mutex<BTreeSet<(u64, String)>> = Mutex::new(BTreeSet::new());

/// Notes the servers of a `READY`.
pub fn note(ready: &Value) {
   let user = ready.pointer("/user/id").and_then(Value::as_str).and_then(|id| id.parse().ok());
   let (Some(user), Some(guilds)) = (user, ready.get("guilds").and_then(Value::as_array)) else {
      return;
   };
   let ids = guilds
      .iter()
      .filter_map(|guild| guild.get("id").or_else(|| guild.pointer("/properties/id"))?.as_str())
      .map(|id| (user, id.to_owned()));
   KNOWN.lock().unwrap_or_else(PoisonError::into_inner).extend(ids);
}

/// Where a request of account `user` for the profile at `rest` goes instead.
#[must_use]
pub fn moved(user: u64, method: &str, rest: &str) -> Option<String> {
   let path = rest.split('?').next().unwrap_or(rest);
   let id = path.strip_prefix("/guilds/")?.strip_suffix("/profile")?;
   let goes = match method {
      "PATCH" => !id.contains('/'),
      "GET" => {
         KNOWN.lock().unwrap_or_else(PoisonError::into_inner).contains(&(user, id.to_owned()))
      },
      _ => false,
   };
   goes.then(|| format!("/guilds/{id}{MARK}"))
}

/// Whether `url` is one [`moved`] made.
#[must_use]
pub fn is(url: &str) -> bool {
   url.ends_with(MARK)
}

/// Makes the theme colors of `user` numbers. Older servers have them as text
/// after an edit of something else, and Phoenix takes that as a failed one.
pub fn numbers(user: &mut Value) -> bool {
   let Some(colors) = user.get_mut("theme_colors") else {
      return false;
   };
   let read = |color: &Value| color.as_u64().or_else(|| color.as_str()?.parse().ok());
   let shown = colors
      .as_array()
      .and_then(|colors| colors.iter().map(read).collect::<Option<Vec<u64>>>())
      .filter(|colors| colors.len() == 2)
      .map_or(Value::Null, Value::from);
   let changed = *colors != shown;
   *colors = shown;
   changed
}

fn fields(body: &[u8]) -> Option<Map<String, Value>> {
   serde_json::from_slice(body).ok()
}

/// The color a profile edit picks.
#[must_use]
pub fn color(body: &[u8]) -> Option<Value> {
   fields(body)?.remove(COLOR).filter(|color| !color.is_null())
}

/// A profile edit as an edit of the server.
#[must_use]
pub fn as_server(body: &[u8]) -> Option<Vec<u8>> {
   let mut fields = fields(body)?;
   for key in LOST {
      fields.remove(key);
   }
   let color = fields.remove(COLOR).is_some_and(|color| !color.is_null());
   if let Some(banner) = fields.remove("custom_banner") {
      if color && banner.is_null() {
         thread::spawn(|| phoenix_runtime::toast("This server can't save a banner color, only a picture"));
      }
      fields.insert("discovery_splash".to_owned(), banner);
   }
   serde_json::to_vec(&fields).ok()
}

/// The server's answer as a profile, with the `color` just picked, or the page
/// would take it as not saved.
#[must_use]
pub fn shown(body: &[u8], color: Option<&Value>) -> Option<Vec<u8>> {
   let mut guild = fields(body)?;
   let mut take = |key: &str| {
      guild.remove(key).filter(|value| !value.is_null() && value.as_str() != Some(""))
   };
   let members = take("member_count").unwrap_or_else(|| json!(0));
   serde_json::to_vec(&json!({
      "id": take("id")?,
      "name": take("name")?,
      "icon_hash": take("icon"),
      "description": take("description"),
      "online_count": take("presence_count").unwrap_or_else(|| members.clone()),
      "member_count": members,
      "custom_banner_hash": take("discovery_splash"),
      "banner_hash": null,
      "brand_color_primary": color,
      "features": take("features").unwrap_or_else(|| json!([])),
      "premium_tier": take("premium_tier").unwrap_or_else(|| json!(0)),
      "premium_subscription_count": take("premium_subscription_count").unwrap_or_else(|| json!(0)),
      "visibility": 1,
      "traits": [],
      "game_application_ids": [],
      "game_activity": {},
      "tag": null,
      "badge": 0,
      "badge_hash": "",
      "badge_color_primary": "#FF0000",
      "badge_color_secondary": "#800000",
   }))
   .ok()
}

#[cfg(test)]
mod tests {
   use serde_json::{
      Value,
      json,
   };

   use super::{
      as_server,
      color,
      is,
      moved,
      note,
      numbers,
      shown,
   };

   #[test]
   fn theme_colors_are_numbers() {
      for (sent, shown, changes) in [
         (json!(["1118481", "3355443"]), json!([1_118_481, 3_355_443]), true),
         (json!([1, 2]), json!([1, 2]), false),
         (json!([]), Value::Null, true),
         (Value::Null, Value::Null, false),
      ] {
         let mut user = json!({"bio": "hi", "theme_colors": sent});
         assert_eq!(numbers(&mut user), changes);
         assert_eq!(user, json!({"bio": "hi", "theme_colors": shown}));
      }
      assert!(!numbers(&mut json!({"bio": "hi"})));
   }

   #[test]
   fn moves_profiles_to_their_server() {
      note(&json!({ "user": { "id": "5" }, "guilds": [{ "properties": { "id": "71" } }] }));
      let to = moved(5, "GET", "/guilds/71/profile").unwrap();
      assert_eq!(to, "/guilds/71?profile");
      assert!(is(&to));
      // a server the account isn't in can only be read as a profile.
      assert_eq!(moved(5, "GET", "/guilds/72/profile"), None);
      assert_eq!(moved(6, "GET", "/guilds/71/profile"), None);
      assert!(moved(5, "PATCH", "/guilds/72/profile").is_some());
      assert_eq!(moved(5, "PATCH", "/guilds/72/profile/@me"), None);
      assert_eq!(moved(5, "PATCH", "/guilds/72/users/1/profile"), None);
   }

   #[test]
   fn saves_the_banner() {
      let edit = br##"{"custom_banner":"data:image/png;base64,AA","brand_color_primary":"#112233","traits":[],"name":"x"}"##;
      let sent = serde_json::from_slice::<Value>(&as_server(edit).unwrap()).unwrap();
      assert_eq!(sent, json!({ "discovery_splash": "data:image/png;base64,AA", "name": "x" }));
      let answer = br#"{"id":"1","name":"x","icon":"a","discovery_splash":"b","banner":"c","member_count":3,"features":["X"]}"#;
      let card = serde_json::from_slice::<Value>(&shown(answer, color(edit).as_ref()).unwrap()).unwrap();
      assert_eq!(card["custom_banner_hash"], "b");
      assert_eq!(card["brand_color_primary"], "#112233");
      assert_eq!((&card["icon_hash"], &card["online_count"]), (&json!("a"), &json!(3)));
      let bare = serde_json::from_slice::<Value>(&shown(br#"{"id":"1","name":"x","discovery_splash":""}"#, None).unwrap()).unwrap();
      assert_eq!(bare["custom_banner_hash"], Value::Null);
   }
}
