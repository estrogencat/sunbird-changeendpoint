//! Signing in on Fluxer's own page.
//!
//! Fluxer lets an app sign in through a browser: the app asks for a code, the
//! person approves it on Fluxer's page, and the app gets a login of its own.
//! So no password, captcha or second factor ever comes by here. That page asks
//! whether its code is the one the app shows, so it has to be shown.

pub mod time;

use serde_json::{Value, json};

use crate::{
   Api,
   Told,
   json::{escape, id_at, text},
};

/// A sign-in that waits for the person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handoff {
   /// What the person compares, like `ABC123-DEF456`.
   pub code:   String,
   /// What proves that the login is ours. Never logged.
   pub secret: String,
   /// The page to open.
   pub page:   String,
   /// For how many seconds from now it can be approved.
   pub lasts:  u64,
}

/// What became of a sign-in. The token comes only once.
#[derive(Clone, PartialEq, Eq)]
pub enum Outcome {
   Waiting,
   Done { user: u64, token: String },
   /// Cancelled on the page.
   Denied,
   /// Not approved in time.
   Expired,
}

/// Fluxer's sign-ins last five minutes.
const LASTS: u64 = 300;

const UNREACHABLE: &str = "Couldn't reach Fluxer. Check your internet and try again.";
const UNCLEAR: &str = "Fluxer's answer didn't make sense. Try again in a bit.";
const UNFINISHED: &str = "Fluxer didn't finish signing you in. Start again for a new code.";

/// Starts a sign-in with the page at `webapp`. `Err` says why not, for people.
pub fn start(api: &dyn Api, webapp: &str) -> Result<Handoff, String> {
   // it gets opened by the system, so nothing but a web page
   if !(webapp.starts_with("https://") || webapp.starts_with("http://")) {
      return Err("This server has no sign-in page.".to_owned());
   }
   let told = api
      .ask("POST", "/auth/handoff/initiate", None)
      .map_err(|_| UNREACHABLE.to_owned())?;
   if !told.ok() {
      return Err(failed(&told));
   }
   let code = text(&told.body, "code").and_then(shown).ok_or_else(|| UNCLEAR.to_owned())?;
   let secret = text(&told.body, "poll_secret")
      .filter(|secret| !secret.is_empty())
      .ok_or_else(|| UNCLEAR.to_owned())?;
   // no `api` in the address: it is optional, and the page refuses one that it
   // spells differently
   let page = format!("{}/login?handoff=1&code={code}", webapp.trim_end_matches('/'));
   Ok(Handoff {
      lasts: left(text(&told.body, "expires_at"), time::now_ms()),
      code,
      secret: secret.to_owned(),
      page,
   })
}

/// Asks how far it is. At most every two seconds.
pub fn check(api: &dyn Api, handoff: &Handoff) -> Result<Outcome, String> {
   let path = format!("/auth/handoff/{}/status", escape(&handoff.code));
   let told = api
      .ask("POST", &path, Some(&json!({ "poll_secret": handoff.secret })))
      .map_err(|_| UNREACHABLE.to_owned())?;
   // asking too often says nothing about the sign-in
   if told.status == 429 && text(&told.body, "code") != Some("HANDOFF_ATTEMPTS_EXCEEDED") {
      return Ok(Outcome::Waiting);
   }
   if !told.ok() {
      return Err(failed(&told));
   }
   match text(&told.body, "status") {
      Some("pending") => Ok(Outcome::Waiting),
      Some("completed") => done(&told.body),
      Some("denied") => Ok(Outcome::Denied),
      Some("expired") => Ok(Outcome::Expired),
      _ => Err(UNCLEAR.to_owned()),
   }
}

/// Takes it back, when the person gave up here.
pub fn cancel(api: &dyn Api, handoff: &Handoff) {
   let path = format!("/auth/handoff/{}", escape(&handoff.code));
   if api.ask("DELETE", &path, Some(&json!({ "poll_secret": handoff.secret }))).is_err() {
      log::debug!("fluxer: couldn't take a sign-in back, it runs out by itself");
   }
}

/// The user in Phoenix's own login request, for a token pasted instead of an
/// email: `flx_...`.
#[must_use]
pub fn is_token(text: &str) -> bool {
   text.strip_prefix("flx_").is_some_and(|rest| {
      rest.len() == 36 && rest.bytes().all(|byte| byte.is_ascii_alphanumeric())
   })
}

/// Phoenix's answer to a login as `user` with `token`.
#[must_use]
pub fn answer(user: u64, token: &str) -> Value {
   serde_json::json!({ "user_id": user.to_string(), "token": token })
}

/// The code the way Fluxer's page shows it.
fn shown(code: &str) -> Option<String> {
   let plain: String = code
      .chars()
      .filter(char::is_ascii_alphanumeric)
      .map(|found| found.to_ascii_uppercase())
      .collect();
   match plain.len() {
      0 => None,
      12 => Some(format!("{}-{}", &plain[..6], &plain[6..])),
      _ => Some(plain),
   }
}

/// Seconds until `expires`. A clock that is far off doesn't count.
fn left(expires: Option<&str>, now: u64) -> u64 {
   expires
      .and_then(time::unix_ms)
      .map(|until| until.saturating_sub(now) / 1000)
      .filter(|seconds| (1..=LASTS * 2).contains(seconds))
      .unwrap_or(LASTS)
}

fn done(body: &Value) -> Result<Outcome, String> {
   let token = text(body, "token")
      .filter(|token| !token.is_empty() && token.bytes().all(|byte| byte.is_ascii_graphic()));
   let user = id_at(body, "user_id").or_else(|| id_at(body.get("user")?, "id"));
   match (user, token) {
      (Some(user), Some(token)) => Ok(Outcome::Done { user, token: token.to_owned() }),
      _ => Err(UNFINISHED.to_owned()),
   }
}

/// Why Fluxer refused, for people.
fn failed(told: &Told) -> String {
   let why = match text(&told.body, "code").unwrap_or_default() {
      "GLOBAL_IP_BANNED" | "GLOBAL_IP_TEMPORARILY_BANNED" | "GLOBAL_NETWORK_NOT_ALLOWED" => {
         "Fluxer doesn't allow signing in from your network."
      },
      "INVALID_HANDOFF_CODE" | "HANDOFF_CODE_EXPIRED" => "That code ran out. Start again for a new one.",
      _ if told.status == 429 => return wait(&told.body),
      _ if told.status == 404 => "This server doesn't let apps sign in this way.",
      _ if told.status >= 500 => "Fluxer is having trouble right now. Try again in a bit.",
      _ => text(&told.body, "message")
         .filter(|message| !message.is_empty())
         .unwrap_or("Fluxer didn't let you sign in. Try again in a bit."),
   };
   why.to_owned()
}

fn wait(body: &Value) -> String {
   // whole seconds are all a person needs
   let seconds = body.get("retry_after").and_then(Value::as_f64).unwrap_or(60.0).clamp(1.0, 3600.0).ceil();
   let (amount, unit) = if seconds > 90.0 { ((seconds / 60.0).ceil(), "minutes") } else { (seconds, "seconds") };
   let unit = if amount < 2.0 { "second" } else { unit };
   format!("Too many tries. Wait {amount} {unit} and try again.")
}

#[cfg(test)]
mod tests {
   use std::cell::RefCell;

   use serde_json::{Value, json};

   use super::{Handoff, Outcome, answer, cancel, check, is_token, left, start, time};
   use crate::{Api, Told};

   struct Fake {
      says:  Result<(u16, Value), ()>,
      asked: RefCell<Vec<(String, String, Value)>>,
   }

   impl Fake {
      fn new(status: u16, body: Value) -> Self {
         Self { says: Ok((status, body)), asked: RefCell::default() }
      }
   }

   impl Api for Fake {
      fn ask(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Told, String> {
         let body = body.cloned().unwrap_or(Value::Null);
         self.asked.borrow_mut().push((method.to_owned(), path.to_owned(), body));
         match &self.says {
            Ok((status, body)) => Ok(Told { status: *status, body: body.clone() }),
            Err(()) => Err("dns error".to_owned()),
         }
      }
   }

   fn handoff() -> Handoff {
      Handoff {
         code:   "ABC234-DEF567".to_owned(),
         secret: "shh".to_owned(),
         page:   String::new(),
         lasts:  300,
      }
   }

   #[test]
   fn starts_a_sign_in() {
      let until = time::iso(time::now_ms() + 299_000);
      let api = Fake::new(200, json!({
         "code": "abc234def567", "expires_at": until, "poll_secret": "shh", "return_method": "code",
      }));
      let started = start(&api, "https://web.example/").unwrap();
      assert_eq!(started.code, "ABC234-DEF567");
      assert_eq!(started.secret, "shh");
      assert_eq!(started.page, "https://web.example/login?handoff=1&code=ABC234-DEF567");
      assert!((295..=299).contains(&started.lasts), "{}", started.lasts);
      assert_eq!(api.asked.borrow()[0].0, "POST");
      assert_eq!(api.asked.borrow()[0].1, "/auth/handoff/initiate");
   }

   #[test]
   fn says_why_a_sign_in_cannot_start() {
      let limited = Fake::new(429, json!({ "code": "RATE_LIMITED", "retry_after": 12.4 }));
      assert_eq!(start(&limited, "https://w").unwrap_err(), "Too many tries. Wait 13 seconds and try again.");
      let long = Fake::new(429, json!({ "code": "HANDOFF_ATTEMPTS_EXCEEDED", "retry_after": 900 }));
      assert_eq!(start(&long, "https://w").unwrap_err(), "Too many tries. Wait 15 minutes and try again.");
      let down = Fake::new(502, Value::Null);
      assert!(start(&down, "https://w").unwrap_err().contains("having trouble"));
      let odd = Fake::new(200, json!({ "code": 5 }));
      assert!(start(&odd, "https://w").is_err());
      let secretless = Fake::new(200, json!({ "code": "ABC234DEF567", "expires_at": null }));
      assert!(start(&secretless, "https://w").is_err());
      let gone = Fake { says: Err(()), asked: RefCell::default() };
      assert!(start(&gone, "https://w").unwrap_err().contains("Couldn't reach Fluxer"));
      let other = Fake::new(200, Value::Null);
      assert!(start(&other, "file:///c").is_err());
      assert!(other.asked.borrow().is_empty());
   }

   #[test]
   fn counts_the_seconds_left() {
      let now = 1_767_225_600_000;
      assert_eq!(left(Some("2026-01-01T00:04:00.000Z"), now), 240);
      assert_eq!(left(Some("2025-12-31T23:00:00.000Z"), now), 300);
      assert_eq!(left(Some("2030-01-01T00:00:00.000Z"), now), 300);
      assert_eq!(left(Some("x"), now), 300);
      assert_eq!(left(None, now), 300);
   }

   #[test]
   fn follows_a_sign_in() {
      let cases = [
         (200, json!({ "status": "pending" }), Some(Outcome::Waiting)),
         (200, json!({ "status": "denied" }), Some(Outcome::Denied)),
         (200, json!({ "status": "expired" }), Some(Outcome::Expired)),
         (429, json!({ "code": "RATE_LIMITED", "retry_after": 1 }), Some(Outcome::Waiting)),
         (429, json!({ "code": "HANDOFF_ATTEMPTS_EXCEEDED" }), None),
         (200, json!({ "status": "completed", "user_id": "7" }), None),
         (200, json!({ "status": "completed", "token": null, "user_id": "7" }), None),
         (200, json!({ "status": "new" }), None),
         (500, Value::Null, None),
      ];
      for (status, body, expected) in cases {
         let api = Fake::new(status, body.clone());
         assert!(check(&api, &handoff()).ok() == expected, "{body}");
      }
   }

   #[test]
   fn takes_the_token() {
      let api = Fake::new(200, json!({
         "status": "completed", "token": "flx_abc", "user_id": "200000000000000001",
         "user": { "id": "200000000000000001", "username": "me", "avatar": null },
      }));
      let done = check(&api, &handoff()).unwrap();
      assert!(done == Outcome::Done { user: 200_000_000_000_000_001, token: "flx_abc".to_owned() });
      let asked = api.asked.borrow();
      assert_eq!(asked[0].1, "/auth/handoff/ABC234-DEF567/status");
      assert_eq!(asked[0].2, json!({ "poll_secret": "shh" }));
      let inside = Fake::new(200, json!({ "status": "completed", "token": "flx_abc", "user": { "id": 9 } }));
      assert!(check(&inside, &handoff()).unwrap() == Outcome::Done { user: 9, token: "flx_abc".to_owned() });
   }

   #[test]
   fn takes_a_sign_in_back() {
      let api = Fake::new(204, Value::Null);
      cancel(&api, &handoff());
      let asked = api.asked.borrow();
      assert_eq!((asked[0].0.as_str(), asked[0].1.as_str()), ("DELETE", "/auth/handoff/ABC234-DEF567"));
      assert_eq!(asked[0].2["poll_secret"], "shh");
   }

   #[test]
   fn knows_a_token() {
      assert!(is_token(&format!("flx_{}", "a1".repeat(18))));
      assert!(!is_token("flx_short"));
      assert!(!is_token("someone@example.com"));
      assert_eq!(answer(5, "t"), json!({ "user_id": "5", "token": "t" }));
   }
}
