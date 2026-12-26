//! Fluxer for Phoenix: turns Discord's requests, answers and gateway payloads
//! into Fluxer's and back.
//!
//! Nothing here opens a connection. Whoever uses this crate sends the requests
//! ([`Api`]) and carries the frames ([`gateway::Link`]).
//!
//! What both sides know of an account sits in its [`state::Account`], as many
//! of Fluxer's payloads leave out things that Phoenix needs.

pub mod convert;
pub mod discovery;
pub mod errors;
pub mod favorites;
pub mod films;
pub mod gateway;
pub mod json;
pub mod kept;
pub mod login;
pub mod media;
pub mod members;
pub mod ready;
pub mod rest;
pub mod settings;
pub mod state;
pub mod voice;

use serde_json::Value;

/// What a server said to a request of ours. An empty body is `Null`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Told {
   pub status: u16,
   pub body:   Value,
}

impl Told {
   #[must_use]
   pub const fn ok(&self) -> bool {
      self.status >= 200 && self.status < 300
   }
}

/// Fluxer's API as one account. Waits out short rate limits by itself.
pub trait Api {
   /// Asks for `path`, which starts with `/` and holds the query, below `/v1`.
   /// `Err` when no answer came.
   fn ask(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Told, String>;

   /// An address that takes Phoenix's one upload of a file over 10 MB and
   /// sends it on in parts, see [`convert::message::Multipart`]. `None` when
   /// nothing here can, so such files are refused.
   fn upload_relay(&self) -> Option<String> {
      None
   }
}

/// One of Phoenix's requests, below `/api/v9`.
#[derive(Clone, Debug, Default)]
pub struct Call {
   pub method: String,
   /// `/channels/1/messages`, without the query.
   pub path:   String,
   /// Decoded, in the order they came.
   pub query:  Vec<(String, String)>,
   /// `Null` when it is empty or not JSON.
   pub body:   Value,
}

impl Call {
   /// Takes `rest`, what the address holds past `/api/v9`, apart.
   #[must_use]
   pub fn of(method: &str, rest: &str, body: &[u8]) -> Self {
      let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
      Self {
         method: method.to_ascii_uppercase(),
         path:   path.trim_end_matches('/').to_owned(),
         query:  query
            .split('&')
            .filter(|pair| !pair.is_empty())
            .map(|pair| {
               let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
               (json::unescape(key), json::unescape(value))
            })
            .collect(),
         body:   serde_json::from_slice(body).ok().or_else(|| rest::sticker_form(body)).unwrap_or(Value::Null),
      }
   }

   /// The first value of `key` in the query.
   #[must_use]
   pub fn param(&self, key: &str) -> Option<&str> {
      self.query.iter().find(|(name, _)| name == key).map(|(_, value)| value.as_str())
   }

   /// The path's parts: `["channels", "1", "messages"]`.
   #[must_use]
   pub fn parts(&self) -> Vec<&str> {
      self.path.split('/').filter(|part| !part.is_empty()).collect()
   }
}

/// What Phoenix gets for a [`Call`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
   pub status: u16,
   /// `Null` for an empty body.
   pub body:   Value,
}

impl Answer {
   #[must_use]
   pub const fn of(status: u16, body: Value) -> Self {
      Self { status, body }
   }

   /// Done, with nothing to say.
   #[must_use]
   pub const fn empty() -> Self {
      Self::of(204, Value::Null)
   }

   /// For something Fluxer doesn't have.
   #[must_use]
   pub fn unknown() -> Self {
      Self::of(404, serde_json::json!({ "message": "404: Not Found", "code": 0 }))
   }
}

#[cfg(test)]
mod tests {
   use super::Call;

   #[test]
   fn takes_a_call_apart() {
      let call = Call::of("get", "/channels/1/messages?limit=50&before=2&q=a%20b+c", b"");
      assert_eq!(call.parts(), ["channels", "1", "messages"]);
      assert_eq!((call.method.as_str(), call.param("limit")), ("GET", Some("50")));
      assert_eq!(call.param("q"), Some("a b c"));
      assert!(call.param("after").is_none() && call.body.is_null());
   }
}
