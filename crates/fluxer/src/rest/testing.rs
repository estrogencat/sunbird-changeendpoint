//! A Fluxer that answers from a table.

use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::serve;
use crate::{Answer, Api, Call, Told, state::Account};

/// Phoenix's request for `rest`, which may hold a query.
pub fn call(method: &str, rest: &str, body: &Value) -> Call {
   let body = if body.is_null() { String::new() } else { body.to_string() };
   Call::of(method, rest, body.as_bytes())
}

pub struct Fake {
   answers:     Vec<(String, u16, Value)>,
   asked:       Mutex<Vec<(String, Value)>>,
   offline:     bool,
   pub account: Arc<Account>,
   pub relay:   Option<String>,
}

impl Fake {
   /// `answers` are `METHOD /path?query`, a status and a body. Anything else
   /// gets an empty 204.
   pub fn new(answers: &[(&str, u16, Value)]) -> Self {
      let account = Arc::new(Account::new(1));
      account.state().apply("READY", &json!({
         "user": { "id": "1", "username": "me", "email": "a@b.test", "premium_type": 0 },
         "users": [{ "id": "2", "username": "two", "discriminator": "0002" }, { "id": "3", "username": "three" }],
         "user_settings": { "status": "online", "theme": "dark", "locale": "de", "guild_folders": [] },
         "private_channels": [{ "id": "20", "type": 1, "recipients": [{ "id": "2", "username": "two" }] }],
         "relationships": [{ "id": "3", "type": 3 }],
         "guilds": [{
            "id": "10",
            "member_count": 3,
            "online_count": 2,
            "properties": { "id": "10", "name": "ten", "owner_id": "1", "features": ["INVITES_DISABLED"], "banner": "abcd" },
            "roles": [
               { "id": "10", "name": "@everyone", "position": 0, "permissions": "1024" },
               { "id": "12", "name": "mod", "position": 1, "permissions": (1_u64 << 54).to_string() },
               { "id": "13", "name": "admin", "position": 2, "permissions": "8" },
            ],
            "channels": [
               { "id": "11", "type": 0, "name": "general", "position": 1, "last_message_id": "500" },
               { "id": "14", "type": 0, "name": "other", "position": 2, "last_message_id": null },
               { "id": "15", "type": 2, "name": "voice", "position": 3 },
            ],
            "stickers": [{ "id": "30", "name": "wave", "tags": ["a"], "animated": false }],
         }],
         "user_guild_settings": [{ "guild_id": "10", "muted": false, "channel_overrides": {
            "14": { "collapsed": false, "message_notifications": 3, "muted": true },
         } }],
      }));
      Self {
         answers: answers.iter().map(|(what, status, body)| ((*what).to_owned(), *status, body.clone())).collect(),
         asked: Mutex::default(),
         offline: false,
         account,
         relay: None,
      }
   }

   pub fn offline() -> Self {
      Self {
         offline: true,
         ..Self::new(&[])
      }
   }

   pub fn serve(&self, call: &Call) -> Answer {
      serve(self, &self.account, call)
   }

   /// What went out, in order.
   pub fn asked(&self) -> Vec<(String, Value)> {
      self.asked.lock().unwrap().clone()
   }

   /// The only thing that went out.
   pub fn only(&self) -> (String, Value) {
      let asked = self.asked();
      assert_eq!(asked.len(), 1, "{asked:?}");
      asked[0].clone()
   }
}

impl Api for Fake {
   fn upload_relay(&self) -> Option<String> {
      self.relay.clone()
   }

   fn ask(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Told, String> {
      // hangs when the state is still held
      drop(self.account.state());
      if self.offline {
         return Err("offline".to_owned());
      }
      let what = format!("{method} {path}");
      let found = self.answers.iter().find(|(known, ..)| *known == what);
      self.asked.lock().unwrap().push((what, body.cloned().unwrap_or_default()));
      let (status, body) = found.map_or((204, Value::Null), |(_, status, body)| (*status, body.clone()));
      Ok(Told { status, body })
   }
}
