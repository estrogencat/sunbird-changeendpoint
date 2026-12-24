//! A Fluxer server's addresses, which it lists at `/.well-known/fluxer`.

use serde_json::Value;

use crate::json::{id_at, items, text};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Instance {
   pub name:       String,
   /// With `/v1`.
   pub api:        String,
   pub gateway:    String,
   /// Pictures and files.
   pub media:      String,
   /// Default avatars and badges.
   pub static_cdn: String,
   /// The web page people sign in on.
   pub webapp:     String,
}

const WEB: [&str; 2] = ["https://", "http://"];
const SOCKET: [&str; 2] = ["wss://", "ws://"];

/// Where the server at `origin` lists its addresses.
#[must_use]
pub fn address(origin: &str) -> String {
   format!("{}/.well-known/fluxer", origin.trim_end_matches('/'))
}

/// The first of `keys` that holds a usable address.
fn endpoint(endpoints: &Value, keys: &[&str], schemes: [&str; 2]) -> Option<String> {
   keys.iter().find_map(|key| {
      let url = text(endpoints, key)?.trim().trim_end_matches('/');
      let host = schemes.iter().find_map(|scheme| url.strip_prefix(scheme))?;
      let plain = !host.is_empty()
         && !host.starts_with('/')
         && !url.contains(|letter: char| letter.is_whitespace() || letter == '?' || letter == '#');
      plain.then(|| url.to_owned())
   })
}

/// Reads that list. `None` when it isn't one.
#[must_use]
pub fn read(list: &Value) -> Option<Instance> {
   let endpoints = list.get("endpoints")?;
   // the public address is the one meant for other apps
   let mut api = endpoint(endpoints, &["api_public", "api_client", "api"], WEB)?;
   if !api.ends_with("/v1") {
      api.push_str("/v1");
   }
   let webapp = endpoint(endpoints, &["webapp"], WEB)?;
   let name = list
      .get("app_public")
      .and_then(|app| text(app.get("branding")?, "product_name"))
      .map(str::trim)
      .filter(|name| !name.is_empty())
      .unwrap_or("Fluxer");
   Some(Instance {
      name: name.to_owned(),
      api,
      gateway: endpoint(endpoints, &["gateway"], SOCKET)?,
      media: endpoint(endpoints, &["media"], WEB)?,
      static_cdn: endpoint(endpoints, &["static_cdn"], WEB).unwrap_or_else(|| webapp.clone()),
      webapp,
   })
}

/// The largest file in bytes and the longest message, which the same list says.
/// `paid` is whether the account has Fluxer's paid perks.
#[must_use]
pub fn limits(list: &Value, paid: bool) -> (u64, u32) {
   // what goes unless a rule says more
   const FILE: u64 = 25 << 20;
   const LENGTH: u32 = 2000;

   let rules = items(list.get("limits").unwrap_or(&Value::Null), "rules").filter(|rule| {
      let filters = rule.get("filters").and_then(Value::as_object);
      filters.is_none_or(|filters| {
         filters.iter().all(|(what, wanted)| {
            what == "traits" && wanted.as_array().is_some_and(|wanted| wanted.iter().all(|one| paid && one == "premium"))
         })
      })
   });
   rules.filter_map(|rule| rule.get("overrides")).fold((FILE, LENGTH), |(file, length), rule| {
      let more = |key: &str| id_at(rule, key);
      (
         more("max_attachment_file_size").map_or(file, |more| more.max(file)),
         more("max_message_length").and_then(|more| u32::try_from(more).ok()).map_or(length, |more| more.max(length)),
      )
   })
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use super::{address, limits, read};

   #[test]
   fn knows_the_limits() {
      let paid = json!({ "id": "premium", "filters": { "traits": ["premium"] },
         "overrides": { "max_attachment_file_size": 524_288_000, "max_message_length": 4000 } });
      let guild = json!({ "id": "big", "filters": { "guildFeatures": ["X"] }, "overrides": { "max_message_length": 9000 } });
      let list = json!({ "limits": { "rules": [paid, guild, { "id": "default", "overrides": { "max_guilds": 5 } }] } });
      assert_eq!(limits(&list, false), (26_214_400, 2000));
      assert_eq!(limits(&list, true), (524_288_000, 4000));
      let open = json!({ "limits": { "rules": [{ "id": "default", "overrides": { "max_message_length": 4000 } }] } });
      assert_eq!((limits(&open, false), limits(&Value::Null, true)), ((26_214_400, 4000), (26_214_400, 2000)));
   }

   fn list() -> Value {
      json!({
         "api_code_version": 1,
         "endpoints": {
            "api": "https://internal.example.test",
            "api_client": "https://client.example.test",
            "api_public": "https://chat.example.test/api/",
            "gateway": "wss://chat.example.test/gateway",
            "media": "https://chat.example.test/media",
            "static_cdn": "https://static.example.test",
            "webapp": "https://web.example.test",
         },
         "app_public": { "branding": { "product_name": "Mine" } },
      })
   }

   #[test]
   fn reads_the_list() {
      let read = read(&list()).unwrap();
      assert_eq!(read.name, "Mine");
      assert_eq!(read.api, "https://chat.example.test/api/v1");
      assert_eq!(read.gateway, "wss://chat.example.test/gateway");
      assert_eq!(read.media, "https://chat.example.test/media");
      assert_eq!(read.static_cdn, "https://static.example.test");
      assert_eq!(read.webapp, "https://web.example.test");
   }

   #[test]
   fn falls_back() {
      let mut less = list();
      less["endpoints"]["api_public"] = Value::Null;
      less["endpoints"]["static_cdn"] = json!("");
      less["app_public"] = json!(null);
      let found = read(&less).unwrap();
      assert_eq!(found.api, "https://client.example.test/v1");
      assert_eq!(found.static_cdn, "https://web.example.test");
      assert_eq!(found.name, "Fluxer");
      // a test server on this computer has no https
      less["endpoints"]["media"] = json!("http://localhost:8080/media");
      less["endpoints"]["gateway"] = json!("ws://localhost:8080/gateway");
      assert!(read(&less).is_some());
   }

   #[test]
   fn refuses_a_list_without_what_it_needs() {
      for key in ["gateway", "media", "webapp"] {
         for bad in [Value::Null, json!(1), json!("ftp://x.test"), json!("https://"), json!("https://a b")] {
            let mut broken = list();
            broken["endpoints"][key] = bad.clone();
            assert!(read(&broken).is_none(), "{key} {bad}");
         }
      }
      let mut broken = list();
      for key in ["api", "api_client", "api_public"] {
         broken["endpoints"][key] = Value::Null;
      }
      assert!(read(&broken).is_none());
      assert!(read(&json!({})).is_none());
      assert!(read(&json!("<html>")).is_none());
      assert_eq!(address("https://fluxer.example.test/"), "https://fluxer.example.test/.well-known/fluxer");
   }
}
