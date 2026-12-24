//! Signing out, and where else the account is signed in.

use serde_json::{Value, json};

use super::{Ask, Reply, Route, each, ok};
use crate::{
   Answer,
   convert::guild,
   json::{items, text},
   login::time,
};

pub(super) const ROUTES: &[Route] = &[
   ("POST", "/auth/logout", sign_out),
   ("GET", "/auth/sessions", sessions),
   ("POST", "/auth/sessions/logout", end_sessions),
];

fn sign_out(ask: &Ask) -> Reply {
   match ask.send("POST", "/auth/logout", None) {
      // it was signed out already
      Err(refused) if refused.status != 401 => Err(refused),
      _ => Ok(Answer::empty()),
   }
}

fn session(held: &Value) -> Value {
   let null = Value::Null;
   let client = held.get("client_info").unwrap_or(&null);
   let place = client.get("location").unwrap_or(&null);
   let place: Vec<&str> = ["city", "region", "country"].iter().filter_map(|part| text(place, part)).collect();
   let mut info = json!({
      "os": text(client, "os").unwrap_or("Unknown"),
      "platform": text(client, "platform").or_else(|| text(client, "browser")).unwrap_or("Unknown"),
   });
   if !place.is_empty() {
      info["location"] = json!(place.join(", "));
   }
   json!({
      "id_hash": text(held, "id_hash").unwrap_or_default(),
      "approx_last_used_time":
         text(held, "approx_last_used_at").map_or_else(|| time::iso(time::now_ms()), str::to_owned),
      "client_info": info,
   })
}

fn sessions(ask: &Ask) -> Reply {
   Ok(ok(json!({ "user_sessions": each(&ask.get("/auth/sessions")?, session) })))
}

fn end_sessions(ask: &Ask) -> Reply {
   // the password and code go along the way they do with a server
   let mut up = guild::guild_up(&ask.call.body);
   up["session_id_hashes"] = items(&ask.call.body, "session_id_hashes").cloned().collect();
   ask.send("POST", "/auth/sessions/logout", Some(&up))?;
   Ok(Answer::empty())
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use crate::rest::testing::{Fake, call};

   #[test]
   fn signs_out() {
      for (status, expected) in [(204, 204), (401, 204), (500, 500)] {
         let fake = Fake::new(&[("POST /auth/logout", status, Value::Null)]);
         let answer = fake.serve(&call("POST", "/auth/logout", &json!({ "provider": null, "voip_provider": null })));
         assert_eq!((answer.status, fake.only().1), (expected, Value::Null));
      }
   }

   #[test]
   fn lists_sessions() {
      let fake = Fake::new(&[("GET /auth/sessions", 200, json!([
         {
            "id_hash": "h", "masked_ip": "1.2.*", "approx_last_used_at": "2026-01-01T00:00:00.000Z", "current": true,
            "client_info": { "platform": "Sunbird", "os": null, "browser": null, "device": "desktop",
               "location": { "city": "Leeds", "region": null, "country": "UK" } },
         },
         { "id_hash": "i", "client_info": null, "approx_last_used_at": null },
      ]))]);
      let out = fake.serve(&call("GET", "/auth/sessions", &Value::Null)).body;
      assert_eq!(out["user_sessions"][0], json!({
         "id_hash": "h", "approx_last_used_time": "2026-01-01T00:00:00.000Z",
         "client_info": { "os": "Unknown", "platform": "Sunbird", "location": "Leeds, UK" },
      }));
      assert!(out["user_sessions"][1]["approx_last_used_time"].is_string());
      let body = json!({ "session_id_hashes": ["h"], "password": "example-pass" });
      fake.serve(&call("POST", "/auth/sessions/logout", &body));
      assert_eq!(fake.asked()[1].1, body);
   }
}
