//! Accounts on other servers on mobile: every request goes to its account's
//! server, and answers are fixed up for Phoenix. Fluxer's are answered before
//! they get here ([`crate::discord`]).
//!
//! Phoenix reads an account's id out of its token, which only works for
//! Discord's. So it gets a Spacebar token dressed up as one of those, and the
//! real one goes back in on the way out.

use std::{
   collections::HashMap,
   sync::{
      LazyLock,
      Mutex,
      PoisonError,
      atomic::{
         AtomicU64,
         Ordering,
      },
   },
};

use phoenix_spacebar::{
   Host,
   attachments::{
      self,
      Fix,
   },
   servers::{
      self,
      Identity,
      Route,
   },
};
use phoenix_wire::{
   HostCall,
   Value,
};

use crate::{
   bridge::Action,
   host::{
      self,
      Field,
      Method,
   },
};

/// Where a request that must not leave goes instead, so Phoenix still gets an
/// answer.
pub const NOWHERE: &str = "https://blocked.invalid/";

pub fn start() {
   phoenix_spacebar::start(Host {
      home:           || {
         phoenix_runtime::state().map_or_else(Default::default, |state| state.home.clone())
      },
      session:        || None,
      #[cfg(target_os = "android")]
      fetch:          crate::fetch::send,
      #[cfg(target_os = "ios")]
      fetch:          crate::foundation::send,
      front,
      history_loaded: |_| {},
      changed:        || {
         #[cfg(target_arch = "aarch64")]
         crate::theme_perk::changed();
      },
      send_as:        crate::discord::send_holding,
      channel:        |_| {},
      open:           |page| {
         if let Err(err) = crate::picker::open(page) {
            log::warn!("servers: could not open the browser: {err}");
         }
      },
   });
}

/// Where Phoenix saves the id of the account on screen.
const ACCOUNT: &str = "account";
/// The gateway the host connects to at the next start, ahead of Phoenix. It is
/// always Discord's, which an account elsewhere has no use for.
const EARLY_GATEWAY: &str = "early_gateway";

/// The account on screen, once Phoenix saved one since it started, or 0.
static FRONT: AtomicU64 = AtomicU64::new(0);

fn front() -> Option<Identity> {
   let user = FRONT.load(Ordering::Acquire);
   // Accounts elsewhere are linked as they log in, so any other is Discord's.
   (user != 0).then(|| servers::identity_of_user(user).unwrap_or(Identity::Discord))
}

/// Whether `who` is on a server other than Discord's.
const fn elsewhere(who: Identity) -> bool {
   matches!(who, Identity::Jwt(_) | Identity::Fluxer(_))
}

/// Whether an `invoke` frame starting with `head` saves a setting.
pub fn saves(head: &[u8]) -> bool {
   HostCall::target(head)
      .zip(host::table().and_then(|host| host.call(Method::StorageSet)))
      .is_some_and(|(target, set)| target == set)
}

/// Follows the account on screen, which Phoenix saves on each switch, and
/// keeps the host from connecting ahead for one that isn't Discord's.
pub fn saved(frame: &[u8]) -> Action {
   let Ok(mut call) = HostCall::decode(frame) else {
      return Action::Pass;
   };
   match host::field(&call.args, Field::Key).and_then(Value::as_str) {
      Some(ACCOUNT) => {},
      Some(EARLY_GATEWAY)
         if front().or_else(servers::viewing).is_some_and(elsewhere) =>
      {
         let Some((module, method)) = host::table().and_then(|host| host.call(Method::StorageRemove))
         else {
            return Action::Drop;
         };
         (call.module, call.method) = (module, method);
         call.body.clear();
         return Action::Replace(call.encode());
      },
      _ => return Action::Pass,
   }
   let user = std::str::from_utf8(&call.body).ok().and_then(|id| id.parse().ok());
   FRONT.store(user.unwrap_or(0), Ordering::Release);
   if let Some(front) = front() {
      servers::set_viewer(front);
      if elsewhere(front) {
         forget_early_gateway();
      }
   }
   Action::Pass
}

/// Phoenix leaves the one it saved for good, so it is taken away here.
fn forget_early_gateway() {
   let key = (Field::Key, Value::Str(EARLY_GATEWAY.to_owned()));
   if let Err(err) = host::send_ahead(Method::StorageRemove, &[key], Vec::new()) {
      log::warn!("servers: could not remove the early gateway: {err}");
   }
}

/// What an answer needs once it comes.
pub struct Answer {
   /// The server a login went to.
   login: Option<String>,
   fix:   Option<Fix>,
   /// Whether it may hold a new token.
   token: bool,
   /// What a refusal is logged as.
   what:  Option<String>,
}

impl Answer {
   fn needed(self) -> Option<Self> {
      (self.login.is_some() || self.fix.is_some() || self.token || self.what.is_some())
         .then_some(self)
   }

   /// The answer as Phoenix should read it, or `None` to leave it.
   fn apply(&self, body: &[u8]) -> Option<Vec<u8>> {
      let fixed = self.fix.as_ref().and_then(|fix| fix.apply(body));
      if !self.token {
         return fixed;
      }
      let mut value = serde_json::from_slice::<serde_json::Value>(fixed.as_deref().unwrap_or(body)).ok()?;
      let Some(token) = value.get("token").and_then(serde_json::Value::as_str).map(str::to_owned) else {
         return fixed;
      };
      if let Some(server) = &self.login {
         servers::record_login(&token, server);
      }
      let Some(disguised) = servers::disguise(&token) else {
         return fixed;
      };
      value["token"] = serde_json::Value::String(disguised);
      serde_json::to_vec(&value).ok()
   }
}

/// `method path` without its ids, or `None` for a request that only reads.
fn described(method: &str, path: &str) -> Option<String> {
   if method == "GET" {
      return None;
   }
   let path = path.split('/').skip(3).map(|part| {
      // Names and one-time codes sit in paths too, always with a digit or sign.
      if part.bytes().all(|byte| byte.is_ascii_lowercase() || b"-@".contains(&byte)) {
         part
      } else {
         "*"
      }
   });
   Some(format!("{method} /{}", path.collect::<Vec<_>>().join("/")))
}

/// Logs that a server refused `what`, with the names of the fields it didn't
/// like and none of what was in them.
fn refused(what: &str, status: i32, body: &[u8]) {
   let value = serde_json::from_slice::<serde_json::Value>(body).unwrap_or_default();
   let mut fields = value["errors"]
      .as_object()
      .map_or_else(Vec::new, |errors| errors.keys().cloned().collect());
   fields.extend(value["_ajvErrors"].as_array().into_iter().flatten().filter_map(|error| {
      error["params"]["additionalProperty"].as_str().map(str::to_owned)
   }));
   log::warn!("servers: {what} was refused with {status}, code {}, fields {fields:?}", value["code"]);
}

/// A request as it should leave.
#[derive(Default)]
pub struct Outgoing {
   pub url:           Option<String>,
   pub authorization: Option<String>,
   pub body:          Option<Vec<u8>>,
   pub answer:        Option<Answer>,
   /// Whether it is a message that has to wait for its spoilers.
   pub spoilers:      bool,
}

/// Logs each server the first time a request goes to it, signed in or not.
fn note(url: &str, signed_in: bool) {
   static SEEN: Mutex<Vec<(String, bool)>> = Mutex::new(Vec::new());
   let host = url.split('/').nth(2).unwrap_or_default();
   let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
   let new = !seen.iter().any(|(known, with)| known == host && *with == signed_in);
   if new {
      seen.push((host.to_owned(), signed_in));
   }
   drop(seen);
   if new {
      log::info!(
         "servers: requests {} go to {host}",
         if signed_in { "of an account" } else { "without an account" }
      );
   }
}

/// Whether `authorization` is a Fluxer account's.
pub fn of_fluxer(authorization: &str) -> bool {
   matches!(servers::identity(authorization), Identity::Fluxer(_))
}

/// Where Phoenix's request goes and what changes about it.
pub fn outgoing(
   method: &str,
   url: &str,
   headers: &[(String, String)],
   body: &[u8],
) -> Outgoing {
   let given = headers
      .iter()
      .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
      .map(|(_, value)| value.as_str());
   let real = given.and_then(servers::undisguised);
   let authorization = real.as_deref().or(given);
   let login = servers::login_target(method, url, authorization);
   let next = match servers::route(method, url, authorization) {
      Route::Keep => None,
      Route::Rewrite(next) => Some(next),
      Route::Block => {
         return Outgoing {
            url: Some(NOWHERE.to_owned()),
            authorization: Some(String::new()),
            ..Outgoing::default()
         };
      },
   };
   let to = next.as_deref().unwrap_or(url);
   note(to, authorization.is_some());
   if !servers::is_spacebar(to) {
      // A Fluxer login has no business at any other address.
      let kept = !given.is_some_and(of_fluxer);
      return Outgoing {
         url: next,
         authorization: if kept { real } else { Some(String::new()) },
         ..Outgoing::default()
      };
   }
   let path = to.split('?').next().unwrap_or(to);
   let answer = Answer {
      token: path.contains("/auth/") || path.ends_with("/users/@me"),
      fix: Fix::of(method, to, body),
      what: described(method, path),
      login,
   };
   Outgoing {
      spoilers: authorization.is_some() && phoenix_spacebar::spoilers::needs(method, to, body),
      body: attachments::rewrite_request(method, to, body),
      answer: answer.needed(),
      url: next,
      authorization: real,
   }
}

static ANSWERS: LazyLock<Mutex<HashMap<i32, Answer>>> = LazyLock::new(Mutex::default);

/// Keeps what the answer to Phoenix's request `id` needs.
pub fn expect(id: i32, answer: Answer) {
   ANSWERS.lock().unwrap_or_else(PoisonError::into_inner).insert(id, answer);
}

/// Forgets that, for an answer that is Phoenix's already.
pub fn forget(id: i32) {
   ANSWERS.lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
}

/// Whether any request waits for an answer that needs something.
pub fn expecting() -> bool {
   !ANSWERS.lock().unwrap_or_else(PoisonError::into_inner).is_empty()
}

/// The new body of the answer to request `id`, or `None` to leave it.
pub fn answered(id: i32, status: i32, body: &[u8]) -> Option<Vec<u8>> {
   let answer = ANSWERS.lock().unwrap_or_else(PoisonError::into_inner).remove(&id)?;
   if status >= 400
      && let Some(what) = &answer.what
   {
      refused(what, status, body);
   }
   let wanted = (200..300).contains(&status) || answer.fix.as_ref().is_some_and(Fix::on_refusal);
   wanted.then(|| answer.apply(body)).flatten()
}
