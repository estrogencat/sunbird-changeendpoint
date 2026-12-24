//! Requests Sunbird answers itself, as the server an account is on can't.
//!
//! - Bots log in with their token ([`crate::bots`]).
//! - A server that is closed to new accounts lets in whoever has a sign-up
//!   token, which it reads from the page the request came from. The sign up page
//!   has no field for one, so it is typed after the email.
//! - Programs that show an activity, and the names and pictures of such
//!   activities, are looked up at Discord. Spacebar knows no apps but its own.
//!   What is public there needs no account, so none is named.

use std::{
   collections::HashMap,
   panic::{
      self,
      AssertUnwindSafe,
   },
   sync::{
      Arc,
      Mutex,
      PoisonError,
   },
   task::Waker,
   thread,
};

use phoenix_runtime::fetch::Request;
use serde_json::{
   Value,
   json,
};

use crate::{
   bots,
   fluxer::{
      self,
      Claim,
   },
   servers::{
      self,
      DISCORD_API,
      Identity,
      Route,
   },
};

#[derive(Clone)]
pub struct Answer {
   pub status: u16,
   pub body:   Vec<u8>,
}

impl Answer {
   fn of(status: u16, body: &Value) -> Self {
      Self {
         status,
         body: body.to_string().into_bytes(),
      }
   }

   /// When something of ours went wrong.
   fn failed() -> Self {
      Self::of(500, &json!({ "code": 0, "message": "Something went wrong. Try again in a bit." }))
   }
}

/// A request to answer here.
pub enum Own {
   Fluxer(Box<Claim>),
   Bot {
      server: String,
      bot:    Result<bots::Bot, String>,
   },
   SignUp {
      server:  String,
      request: Request,
   },
   /// One thing Discord knows.
   Lookup(String),
   /// Several apps by id, in one list.
   Apps(Vec<String>),
   /// A login that must not go out, and why, for people.
   Refused(&'static str),
}

/// What tells a sign-up token from the email before it.
const TOKEN: &str = "token=";

/// The email and token typed into the email field, which takes the whole link
/// that holds a token too.
fn typed(email: &str) -> Option<(Option<&str>, &str)> {
   let (before, token) = email.split_once(TOKEN)?;
   let token = token.split(|c: char| c.is_whitespace() || c == '&').next()?;
   let email = before.split_whitespace().next().filter(|email| email.contains('@') && !email.contains('/'));
   (!token.is_empty()).then_some((email, token))
}

fn sign_up(url: &str, headers: &[(String, String)], body: &[u8]) -> Option<Own> {
   let server = servers::login_target("POST", url, None)?;
   let mut form = serde_json::from_slice::<Value>(body).ok()?;
   let field = form.get("email")?.as_str()?.to_owned();
   let (email, token) = typed(&field)?;
   form["email"] = email.map_or(Value::Null, Value::from);
   let routes = servers::routes();
   let found = routes.server(&server)?;
   let site = found.origin.as_deref().unwrap_or(&found.api);
   let mut headers: Vec<(String, String)> = headers
      .iter()
      .filter(|(name, _)| {
         !["referer", "origin", "host", "content-length", "accept-encoding", "connection"]
            .iter()
            .any(|own| name.eq_ignore_ascii_case(own))
      })
      .cloned()
      .collect();
   headers.push(("Referer".to_owned(), format!("{}/register?{TOKEN}{token}", site.trim_end_matches('/'))));
   Some(Own::SignUp {
      request: Request {
         url: format!("{}/auth/register", found.api),
         method: "POST".to_owned(),
         headers,
         body: serde_json::to_vec(&form).ok(),
         follow_redirects: false,
      },
      server,
   })
}

/// What Discord is asked for at `rest` of its API.
fn lookup(rest: &str) -> Option<Own> {
   let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
   let is_id = |id: &str| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit());
   if path == "/applications/public" {
      let ids = query
         .split('&')
         .filter_map(|pair| pair.strip_prefix("application_ids="))
         .flat_map(|ids| ids.replace("%2C", ",").replace("%2c", ",").split(',').map(str::to_owned).collect::<Vec<_>>())
         .filter(|id| is_id(id))
         .collect();
      return Some(Own::Apps(ids));
   }
   let app = path.strip_prefix("/oauth2/applications/").and_then(|path| path.split_once('/'));
   let known = path == "/games/detectable/exclusions"
      || app.is_some_and(|(id, what)| is_id(id) && matches!(what, "rpc" | "assets"));
   known.then(|| Own::Lookup(path.to_owned()))
}

/// The request to answer here, `None` for one that goes out.
#[must_use]
pub fn asked(method: &str, url: &str, headers: &[(String, String)], body: &[u8]) -> Option<Own> {
   let path = url.split('?').next()?;
   let authorization = headers
      .iter()
      .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
      .map(|(_, value)| value.as_str());
   if method == "POST" && path.ends_with("/auth/login") && !fluxer::chosen() && fluxer::is_pasted(body) {
      return Some(Own::Refused("This is a Fluxer token. Pick Fluxer above first, then log in."));
   }
   if method == "POST" && path.ends_with("/auth/login") && bots::on() {
      return Some(Own::Bot {
         server: servers::login_target(method, url, authorization)?,
         bot:    bots::typed(body),
      });
   }
   if method == "POST" && path.ends_with("/auth/register") && authorization.is_none() {
      return sign_up(url, headers, body);
   }
   if method != "GET" || !(path.contains("/applications/") || path.ends_with("/games/detectable/exclusions")) {
      return None;
   }
   let authorization = authorization?;
   if !matches!(servers::identity(authorization), Identity::Jwt(_) | Identity::Fluxer(_)) {
      return None;
   }
   let own = lookup(&servers::rest_of(url)?)?;
   if matches!(servers::identity(authorization), Identity::Fluxer(_)) {
      return Some(own);
   }
   // An account that can't go anywhere asks nobody.
   (!matches!(servers::route(method, url, Some(authorization)), Route::Block)).then_some(own)
}

/// What Discord said before, as every account asks the same.
static KNOWN: Mutex<Option<HashMap<String, Answer>>> = Mutex::new(None);

fn at_discord(path: &str) -> Answer {
   let known = || KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
   if let Some(answer) = known().as_ref().and_then(|known| known.get(path)) {
      return answer.clone();
   }
   let Some(host) = crate::host() else {
      return Answer::failed();
   };
   let answer = (host.fetch)(&Request {
      url:              format!("{DISCORD_API}{path}"),
      method:           "GET".to_owned(),
      headers:          vec![("Accept".to_owned(), "application/json".to_owned())],
      body:             None,
      follow_redirects: false,
   });
   match answer {
      Ok(answer) => {
         let answer = Answer {
            status: u16::try_from(answer.status).unwrap_or(500),
            body:   answer.body,
         };
         if answer.status == 200 {
            known().get_or_insert_default().insert(path.to_owned(), answer.clone());
         }
         answer
      },
      Err(err) => {
         log::warn!("answers: {path}: {err}");
         Answer::failed()
      },
   }
}

impl Own {
   /// The answer, which may take as long as a server does.
   #[must_use]
   pub fn answer(self) -> Answer {
      match self {
         Self::Fluxer(claim) => claim.serve(),
         Self::Refused(why) => Answer::of(400, &phoenix_fluxer::errors::login(why)),
         Self::Bot { server, bot } => {
            let (status, body) = bots::answer(bot.and_then(|bot| bots::ask(bot, &server)));
            logged_in(&body, &server);
            Answer::of(status, &body)
         },
         Self::SignUp { server, request } => {
            log::info!("answers: signing up at {server} with a token");
            let Some(Ok(answer)) = crate::host().map(|host| (host.fetch)(&request)) else {
               return Answer::failed();
            };
            if let Ok(body) = serde_json::from_slice(&answer.body) {
               logged_in(&body, &server);
            }
            Answer {
               status: u16::try_from(answer.status).unwrap_or(500),
               body:   answer.body,
            }
         },
         Self::Lookup(path) => at_discord(&path),
         Self::Apps(ids) => {
            let apps = ids
               .iter()
               .map(|id| at_discord(&format!("/oauth2/applications/{id}/rpc")))
               .filter(|answer| answer.status == 200)
               .filter_map(|answer| serde_json::from_slice(&answer.body).ok())
               .collect();
            Answer::of(200, &Value::Array(apps))
         },
      }
   }
}

fn logged_in(answer: &Value, server: &str) {
   if let Some(token) = answer.get("token").and_then(Value::as_str) {
      servers::record_login(token, server);
   }
}

#[derive(Default)]
struct State {
   answer: Option<Answer>,
   waker:  Option<Waker>,
}

/// An answer on its way.
#[derive(Default)]
pub struct Coming(Mutex<State>);

impl Coming {
   /// Answers `own` on a thread of its own.
   #[must_use]
   pub fn start(own: Own) -> Arc<Self> {
      let coming = Arc::new(Self::default());
      let settles = coming.clone();
      let started = thread::Builder::new().name("sunbird-answer".to_owned()).spawn(move || {
         // The request waits until this settles, so a panic must not skip it.
         let answer =
            panic::catch_unwind(AssertUnwindSafe(|| own.answer())).unwrap_or_else(|_| Answer::failed());
         settles.settle(answer);
      });
      if let Err(err) = started {
         log::warn!("answers: {err}");
         coming.settle(Answer::failed());
      }
      coming
   }

   fn settle(&self, answer: Answer) {
      let waker = {
         let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
         state.answer = Some(answer);
         state.waker.take()
      };
      if let Some(waker) = waker {
         waker.wake();
      }
   }

   /// The answer once it is there. `waker` is woken by then.
   #[must_use]
   pub fn poll(&self, waker: &Waker) -> Option<Answer> {
      let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
      if state.answer.is_none() {
         state.waker = Some(waker.clone());
      }
      state.answer.take()
   }
}

/// A refused sign-up that says how to use a token, or `None` for any other
/// answer.
#[must_use]
pub fn closed(body: &[u8]) -> Option<Vec<u8>> {
   let mut answer = serde_json::from_slice::<Value>(body).ok()?;
   let errors = answer.pointer_mut("/errors/email/_errors")?.as_array_mut()?;
   let closed = errors
      .iter_mut()
      .find(|error| error.get("code").and_then(Value::as_str) == Some("REGISTRATION_DISABLED"))?;
   closed["message"] = Value::from(
      "This server only takes new accounts with a sign-up token. If you have one, add it after your \
       email, like you@example.com token=ABC123",
   );
   serde_json::to_vec(&answer).ok()
}

#[cfg(test)]
mod tests {
   use super::{
      Own,
      closed,
      lookup,
      sign_up,
      typed,
   };

   #[test]
   fn reads_a_token_after_the_email() {
      assert_eq!(typed("a@b.test token=XY-1"), Some((Some("a@b.test"), "XY-1")));
      assert_eq!(typed("a@b.test  https://x.test/register?token=XY&a=b "), Some((Some("a@b.test"), "XY")));
      assert_eq!(typed("https://x.test/register?token=XY"), Some((None, "XY")));
      assert_eq!(typed("a@b.test"), None);
      assert_eq!(typed("a@b.test token="), None);
   }

   #[test]
   fn leaves_sign_ups_at_discord() {
      let form = br#"{"email":"a@b.test token=XY","username":"a"}"#;
      assert!(sign_up("https://discord.com/api/v9/auth/register", &[], form).is_none());
   }

   #[test]
   fn looks_up_only_what_is_public() {
      let path = |rest: &str| match lookup(rest) {
         Some(Own::Lookup(path)) => Some(path),
         Some(Own::Apps(ids)) => Some(ids.join(" ")),
         _ => None,
      };
      assert_eq!(path("/oauth2/applications/12/rpc").as_deref(), Some("/oauth2/applications/12/rpc"));
      assert_eq!(path("/oauth2/applications/12/assets?a=b").as_deref(), Some("/oauth2/applications/12/assets"));
      assert_eq!(path("/applications/public?application_ids=1%2C2&application_ids=3").as_deref(), Some("1 2 3"));
      for other in ["/oauth2/applications/@me/rpc", "/oauth2/applications/12/bot", "/applications/12", "/oauth2/applications/12/rpc/x"] {
         assert_eq!(path(other), None, "{other}");
      }
   }

   #[test]
   fn explains_a_closed_server() {
      let body = br#"{"code":50035,"errors":{"email":{"_errors":[{"code":"REGISTRATION_DISABLED","message":"x"}]}}}"#;
      assert!(String::from_utf8(closed(body).unwrap()).unwrap().contains("token=ABC123"));
      assert!(closed(br#"{"errors":{"email":{"_errors":[{"code":"EMAIL_INVALID"}]}}}"#).is_none());
   }
}
