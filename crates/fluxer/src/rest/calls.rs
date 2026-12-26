//! Calls in DMs and groups, and the pictures of screen shares.

use serde_json::{Value, json};

use super::{Ask, Reply, Route, ok};
use crate::{
   Answer,
   json::{escape, id, items, text, unescape},
   voice,
};

pub(super) const ROUTES: &[Route] = &[
   ("GET", "/channels/{id}/call", ringable),
   ("PATCH", "/channels/{id}/call", |ask| {
      let region = text(&ask.call.body, "region").unwrap_or("automatic");
      tell(ask, &json!({ "region": region }))
   }),
   ("POST", "/channels/{id}/call/ring", ring),
   ("POST", "/channels/{id}/call/stop-ringing", ring),
   ("POST", "/streams/{word}/preview", preview),
];

/// The still picture of our screen that others see before they watch.
fn preview(ask: &Ask) -> Reply {
   let screen = ask.with(|state| voice::screen_of(&unescape(ask.part(0)), state));
   let picture = text(&ask.call.body, "thumbnail").and_then(|picture| picture.split_once(";base64,"));
   let (Some((screen, channel)), Some((kind, picture))) = (screen, picture) else {
      return Ok(Answer::unknown());
   };
   let body = json!({
      "channel_id": channel.to_string(),
      "thumbnail": picture,
      "content_type": kind.trim_start_matches("data:"),
   });
   ask.send("POST", &format!("/streams/{}/preview", escape(&screen)), Some(&body)).map(|_| Answer::empty())
}

fn tell(ask: &Ask, body: &Value) -> Reply {
   ask.send(&ask.call.method, &ask.call.path, Some(body)).map(|_| Answer::empty())
}

fn ringable(ask: &Ask) -> Reply {
   let held = ask.get(&ask.call.path)?;
   Ok(ok(json!({ "ringable": held.get("ringable").and_then(Value::as_bool) == Some(true) })))
}

/// Rings people, or stops ringing them. Without a list Fluxer takes everyone,
/// or only ourselves when it is to stop.
fn ring(ask: &Ask) -> Reply {
   let body = &ask.call.body;
   let mut up = json!({});
   if body.get("recipients").is_some_and(Value::is_array) {
      up["recipients"] = items(body, "recipients").filter_map(id).map(|user| json!(user.to_string())).collect();
   }
   tell(ask, &up)
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use crate::rest::testing::{Fake, call};

   #[test]
   fn rings_and_stops() {
      let fake = Fake::new(&[
         ("GET /channels/20/call", 200, json!({ "ringable": true, "silent": true })),
         ("POST /channels/20/call/ring", 204, Value::Null),
         ("POST /channels/20/call/stop-ringing", 204, Value::Null),
      ]);
      assert_eq!(fake.serve(&call("GET", "/channels/20/call", &Value::Null)).body, json!({ "ringable": true }));
      assert_eq!(fake.serve(&call("POST", "/channels/20/call/ring", &json!({ "recipients": null }))).status, 204);
      assert_eq!(fake.serve(&call("POST", "/channels/20/call/stop-ringing", &json!({ "recipients": ["2"] }))).status, 204);
      let sent: Vec<Value> = fake.asked().into_iter().map(|(_, body)| body).filter(|body| !body.is_null()).collect();
      assert_eq!(sent, [json!({}), json!({ "recipients": ["2"] })]);
   }
}
