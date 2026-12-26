//! Phoenix's requests, asked in Fluxer's way.
//!
//! Each area has a table of [`Route`]s. What is in none of them is Discord's
//! alone: [`stubs`] answers it, and it never goes out.

mod account;
mod calls;
mod channels;
mod expressions;
mod favorites;
mod form;
mod guilds;
mod invites;
mod members;
mod messages;
mod order;
mod people;
mod reading;
mod settings;
mod stages;
mod stubs;
#[cfg(test)]
mod testing;
mod threads;

use std::sync::MutexGuard;

pub use form::sticker_form;
use serde_json::{Value, json};

use crate::{
   Answer,
   Api,
   Call,
   errors,
   json::{escape, unescape},
   state::{Account, State},
};

/// How it went. Both sides are for Phoenix, `Err` ends a request early.
type Reply = Result<Answer, Answer>;

/// A method, a path and what answers it. In the path `{id}` stands for a
/// number and `{word}` for anything.
type Route = (&'static str, &'static str, fn(&Ask) -> Reply);

const AREAS: [&[Route]; 13] = [
   messages::ROUTES,
   reading::ROUTES,
   channels::ROUTES,
   calls::ROUTES,
   threads::ROUTES,
   stages::ROUTES,
   people::ROUTES,
   settings::ROUTES,
   guilds::ROUTES,
   members::ROUTES,
   expressions::ROUTES,
   invites::ROUTES,
   account::ROUTES,
];

/// One request while it is worked on.
struct Ask<'a> {
   api:     &'a dyn Api,
   account: &'a Account,
   call:    &'a Call,
   /// What stood at each `{id}` and `{word}`, fit to be put in a path.
   parts:   Vec<String>,
}

impl Ask<'_> {
   /// The account's state. Asking while it is held would block the gateway.
   fn state(&self) -> MutexGuard<'_, State> {
      self.account.state()
   }

   fn with<T>(&self, then: impl FnOnce(&mut State) -> T) -> T {
      then(&mut self.state())
   }

   fn part(&self, at: usize) -> &str {
      self.parts.get(at).map_or("", String::as_str)
   }

   fn id(&self, at: usize) -> u64 {
      self.part(at).parse().unwrap_or(0)
   }

   /// Asks Fluxer. What goes wrong is ready for Phoenix.
   fn send(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, Answer> {
      match self.api.ask(method, path, body) {
         Ok(told) if told.ok() => Ok(told.body),
         Ok(told) => Err(errors::refused(&told)),
         Err(err) => {
            log::warn!("fluxer: no answer: {err}");
            Err(errors::unreachable())
         },
      }
   }

   fn get(&self, path: &str) -> Result<Value, Answer> {
      self.send("GET", path, None)
   }

   /// Sends the request on as it came, without its body and query. Fluxer has
   /// the same path and says nothing back.
   fn same(&self) -> Reply {
      self.send(&self.call.method, &self.call.path, None).map(|_| Answer::empty())
   }

   /// The query for Fluxer with its `?`: a `limit` up to `most`, as Fluxer
   /// refuses more, and `keys` as they came.
   fn query(&self, most: u64, keys: &[&str]) -> String {
      let limit = self
         .call
         .param("limit")
         .and_then(|limit| limit.parse::<u64>().ok())
         .map(|limit| format!("limit={}", limit.clamp(1, most)));
      let kept = keys.iter().filter_map(|key| {
         let value = self.call.param(key).filter(|value| !value.is_empty())?;
         Some(format!("{key}={}", escape(value)))
      });
      let all: Vec<String> = limit.into_iter().chain(kept).collect();
      if all.is_empty() { String::new() } else { format!("?{}", all.join("&")) }
   }
}

const fn ok(body: Value) -> Answer {
   Answer::of(200, body)
}

/// Each item of a list Fluxer answered with.
fn each(list: &Value, change: impl FnMut(&Value) -> Value) -> Value {
   list.as_array().into_iter().flatten().map(change).collect()
}

/// A refusal of our own, for people.
fn said(message: &str) -> Answer {
   Answer::of(400, json!({ "code": 0, "message": message }))
}

/// What the placeholders of `pattern` stand for in `path`, when it fits.
fn matched(pattern: &str, path: &[&str]) -> Option<Vec<String>> {
   let mut parts = Vec::new();
   let mut wanted = pattern.split('/').skip(1);
   for &part in path {
      match wanted.next()? {
         "{id}" => {
            // a number that fits no id would become 0 later on
            part.parse::<u64>().ok()?;
            parts.push(part.to_owned());
         },
         "{word}" => {
            let word = unescape(part);
            if matches!(word.as_str(), "." | "..") {
               return None;
            }
            parts.push(escape(&word));
         },
         literal if literal == part => {},
         _ => return None,
      }
   }
   wanted.next().is_none().then_some(parts)
}

/// Does what `call` asks for and gives what Phoenix expects back. Requests for
/// things Fluxer doesn't have are answered here and never go out.
#[must_use]
pub fn serve(api: &dyn Api, account: &Account, call: &Call) -> Answer {
   let path = call.parts();
   let found = AREAS
      .iter()
      .copied()
      .flatten()
      .filter(|(method, ..)| *method == call.method)
      .find_map(|&(_, pattern, answer)| Some((matched(pattern, &path)?, answer)));
   let Some((parts, answer)) = found else {
      return stubs::answer(call);
   };
   let ask = Ask {
      api,
      account,
      call,
      parts,
   };
   let answer = answer(&ask).unwrap_or_else(|refused| refused);
   favorites::catch_up(&ask);
   answer
}

/// The answer to a request without an account, while new logins go to Fluxer.
/// None of them go out.
#[must_use]
pub fn signed_out(call: &Call) -> Answer {
   stubs::signed_out(call)
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use super::{
      AREAS,
      matched,
      testing::{Fake, call},
   };

   #[test]
   fn fits_paths() {
      assert_eq!(matched("/a/{id}/b", &["a", "12", "b"]), Some(vec!["12".to_owned()]));
      for path in [&["a", "x", "b"][..], &["a", "12"], &["a", "12", "b", "c"], &["a", "99999999999999999999", "b"]] {
         assert_eq!(matched("/a/{id}/b", path), None);
      }
      assert_eq!(matched("/i/{word}", &["i", "a%3a1"]), Some(vec!["a%3A1".to_owned()]));
      assert_eq!(matched("/i/{word}", &["i", "%2E%2e"]), None);
   }

   #[test]
   fn has_every_route_once() {
      let mut all: Vec<(&str, &str)> =
         AREAS.iter().copied().flatten().map(|&(method, pattern, _)| (method, pattern)).collect();
      let count = all.len();
      all.sort_unstable();
      all.dedup();
      assert_eq!(all.len(), count);
   }

   #[test]
   fn says_why_not() {
      let fake = Fake::new(&[("GET /users/@me", 403, json!({ "code": "MISSING_ACCESS", "message": "No." }))]);
      let answer = fake.serve(&call("GET", "/users/@me", &Value::Null));
      assert_eq!((answer.status, &answer.body["code"]), (403, &json!(50001)));
      let answer = Fake::offline().serve(&call("GET", "/users/@me", &Value::Null));
      assert_eq!(answer.status, 503);
   }

   #[test]
   fn sends_nothing_unknown() {
      let fake = Fake::new(&[]);
      for (method, path) in [
         ("GET", "/users/@me/something/new"),
         ("POST", "/science"),
         ("DELETE", "/channels/1/messages/x"),
         ("PUT", "/users/@me"),
         ("GET", ""),
      ] {
         let _ = fake.serve(&call(method, path, &Value::Null));
      }
      assert_eq!(fake.asked().len(), 0);
   }
}
