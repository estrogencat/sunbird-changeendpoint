//! Discord's HTTP API hooks and client requests.
//!
//! Everything but the transport lives here for every platform: the session
//! Discord's own requests carry, `onRequest` filters and hooks, the requests
//! whose responses `onResponse` hooks wait for, and a plugin request's URL and
//! headers. A platform reads Discord's requests and responses, hands them to
//! [`observe_request`], [`watch_response`], [`track_response`] and
//! [`take_response`], and sends plugin requests through [`crate::Platform`].

use std::{
   collections::{
      BTreeMap,
      HashMap,
   },
   future::poll_fn,
   mem,
   pin::Pin,
   sync::{
      Arc,
      Condvar,
      LazyLock,
      Mutex,
      MutexGuard,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicU64,
         AtomicUsize,
         Ordering,
      },
      mpsc,
   },
   task::{
      Context,
      Poll,
      Wake,
      Waker,
   },
   thread,
   time::{
      Duration,
      Instant,
   },
};

use futures::{
   channel::oneshot,
   executor::block_on,
};

use crate::{
   fetch::Response,
   permissions::{
      Permission,
      Permissions,
   },
};

pub const TIMEOUT: Duration = Duration::from_secs(30);
pub const AUTHORIZE_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Debug, flub::Error)]
pub enum DiscordError {
   #[error("Phoenix has not made an API request as this account yet, so there is no session")]
   NoSession,
   #[error("{path}: not a path under the API base")]
   Path { path: String },
   #[error("Phoenix's bridge is not up yet")]
   NoBridge,
   #[error("this platform cannot reach Phoenix's session yet")]
   Unsupported,
   #[error("Phoenix's host names are not read yet")]
   NoHostNames,
   #[error("{path}: no answer in {} seconds", TIMEOUT.as_secs())]
   Timeout { path: String },
   #[error("{path}: {message}")]
   Network { path: String, message: String },
   #[error("authorize: could not open Phoenix's authorize screen: {message}")]
   Open { message: String },
   #[error("authorize: the user did not authorize in {} minutes", AUTHORIZE_TIMEOUT.as_secs() / 60)]
   NotAuthorized,
   #[error("authorize: the user declined")]
   Declined,
   #[error("phoenix has not started")]
   NotStarted,
   #[error("not on this platform")]
   NotOnThisPlatform,
   #[error("{what} is not found in this Discord build")]
   NotInBuild { what: &'static str },
   #[error("Discord refused the {setting} setting")]
   SettingRefused { setting: String },
   #[error("Discord's window has not drawn yet")]
   NoWindow,
   #[error("{path}: Discord did not send it")]
   NotSent { path: &'static str },
   #[error("{id:?} is not a screen-handle:, window: or camera: id")]
   UnknownSource { id: String },
   #[error("{key:?} is not a guild:<guild>:<channel>:<user> or call:<channel>:<user> stream key")]
   UnknownStream { key: String },
}

/// Validate before sending an identifier to Discord's stream operations.
pub fn check_share_source(id: &str) -> Result<(), DiscordError> {
   match id.split_once(':') {
      Some(("screen-handle" | "window", n)) if n.parse::<usize>().is_ok_and(|n| n != 0) => Ok(()),
      Some(("camera", path)) if !path.is_empty() && !path.contains('\0') => Ok(()),
      _ => Err(DiscordError::UnknownSource { id: id.to_owned() }),
   }
}

pub fn check_stream_key(key: &str) -> Result<(), DiscordError> {
   let mut parts = key.split(':');
   let count = match parts.next() {
      Some("guild") => 3,
      Some("call") => 2,
      _ => 0,
   };
   if count > 0
      && (0..count).all(|_| {
         parts
            .next()
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
      })
      && parts.next().is_none()
   {
      Ok(())
   } else {
      Err(DiscordError::UnknownStream {
         key: key.to_owned(),
      })
   }
}

/// Rust-side filter for `phoenix.discord.onRequest` and `onResponse` so
/// non-matching API calls never enter `QuickJS`.
#[derive(Clone, Default)]
pub struct RequestFilter {
   pub method:        Option<String>,
   pub path_prefix:   Option<String>,
   pub path_suffix:   Option<String>,
   pub path_includes: Option<String>,
}

impl RequestFilter {
   #[must_use]
   pub fn matches(&self, method: &str, path: &str) -> bool {
      if let Some(expected) = &self.method
         && !method.eq_ignore_ascii_case(expected)
      {
         return false;
      }
      let clean = path.split(['?', '#']).next().unwrap_or(path);
      if let Some(prefix) = &self.path_prefix
         && !clean.starts_with(prefix.as_str())
      {
         return false;
      }
      if let Some(suffix) = &self.path_suffix
         && !clean.ends_with(suffix.as_str())
      {
         return false;
      }
      if let Some(needle) = &self.path_includes
         && !path.contains(needle.as_str())
      {
         return false;
      }
      true
   }
}

struct RequestHook {
   id:          u64,
   plugin:      String,
   filter:      RequestFilter,
   permissions: Arc<Permissions>,
   /// `DiscordWrite` for request hooks, which can change what goes out, and
   /// `DiscordRead` for response hooks.
   needs:       Permission,
}

impl RequestHook {
   fn matches(&self, method: &str, path: &str) -> bool {
      !private(path) && self.filter.matches(method, path) && self.permissions.allows(self.needs)
   }
}

/// Paths whose bodies carry passwords, MFA codes and tokens, which no
/// request or response hook sees.
#[must_use]
pub fn private(path: &str) -> bool {
   [
      "/auth/",
      "/mfa/",
      "/oauth2/",
      "/phone-verifications/",
      "/users/@me/delete",
      "/users/@me/disable",
      "/users/@me/email/",
      "/users/@me/mfa/",
      "/users/@me/phone",
   ]
   .iter()
   .any(|prefix| path.starts_with(prefix))
}

/// Whether `body` is an account edit carrying the password, or the reply
/// with the token a password change returns. Avatar and banner edits share
/// the path, and hooks still see those.
fn private_edit(path: &str, body: &[u8]) -> bool {
   path.split(['?', '#']).next() == Some("/users/@me")
      && crate::traffic::secret(path, &String::from_utf8_lossy(body))
}

static REQUEST_HOOKS: LazyLock<Mutex<Vec<RequestHook>>> = LazyLock::new(Mutex::default);
static REQUEST_HOOK_COUNT: AtomicUsize = AtomicUsize::new(0);
static RESPONSE_HOOKS: LazyLock<Mutex<Vec<RequestHook>>> = LazyLock::new(Mutex::default);
static RESPONSE_HOOK_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Outcome of running matching `phoenix.discord.onRequest` hooks.
pub enum RequestAction {
   Pass,
   Drop,
   Replace(Vec<u8>),
   /// Answer the request with this status and body instead of sending it.
   Respond { status: u16, body: Vec<u8> },
   /// Send the request to `path` under the same API base, with `body`.
   Rewrite { path: String, body: Vec<u8> },
}

/// The longest path an `onRequest` hook may send a request to.
const MAX_REWRITE: usize = 2048;

/// `path` with its `%XX` escapes decoded, for checks a server would make
/// after decoding.
fn unescaped(path: &str) -> String {
   let bytes = path.as_bytes();
   let mut out = Vec::with_capacity(bytes.len());
   let mut at = 0;
   while at < bytes.len() {
      let escaped = (bytes[at] == b'%')
         .then(|| bytes.get(at + 1..at + 3))
         .flatten()
         .and_then(|hex| u8::from_str_radix(str::from_utf8(hex).ok()?, 16).ok());
      if let Some(byte) = escaped {
         out.push(byte);
         at += 3;
      } else {
         out.push(bytes[at]);
         at += 1;
      }
   }
   String::from_utf8_lossy(&out).to_ascii_lowercase()
}

/// Whether an `onRequest` hook may send a request for `from` to `to` under
/// the same API base instead.
///
/// `to` must be an absolute path with no host, fragment, backslash, white
/// space, dot segment or escaped slash, and neither path a private one. The
/// host stays the API's, whatever the path holds.
#[must_use]
pub fn rewrite_allowed(from: &str, to: &str) -> bool {
   let route = to.split('?').next().unwrap_or(to);
   let plain = unescaped(route);
   to.len() <= MAX_REWRITE
      && route.starts_with('/')
      && !route.starts_with("//")
      && !to.contains(|char: char| {
         matches!(char, '#' | '\\') || char.is_whitespace() || char.is_control()
      })
      && !plain.contains('\\')
      && plain.matches('/').count() == route.matches('/').count()
      && !plain
         .split('/')
         .any(|segment| matches!(segment, "." | ".."))
      && !private(&unescaped(from))
      && !private(&plain)
}

/// `url` with its path under the API base swapped for `path`, or `None` when
/// `url` is not an API URL.
#[must_use]
pub fn rewritten_url(url: &str, path: &str) -> Option<String> {
   Some(format!("{}{path}", api_base(url)?))
}

/// How long a request waits for `onRequest` promises before it is dropped.
const REQUEST_HOOK_TIMEOUT: Duration = Duration::from_secs(60);
/// How long a response waits for its `onResponse` hooks before it goes on as it
/// came.
const RESPONSE_HOOK_TIMEOUT: Duration = Duration::from_secs(4);
const STATUS_TIMEOUT: Duration = Duration::from_secs(2);

/// An invalid hook status leaves the previous status in place.
pub(crate) fn hook_status(status: i32) -> Option<i32> {
   (100..=599).contains(&status).then_some(status)
}

/// What [`observe_request`] makes of a request: the hooks' action, or one
/// still to come when a hook returned a promise.
pub enum Observed {
   Now(RequestAction),
   Later(Later),
}

impl Observed {
   /// The action now, for platforms that can't hold a request back. A
   /// request with JS promises still pending goes on as the wasm hooks
   /// leave it.
   #[must_use]
   pub fn now_or_pass(self) -> RequestAction {
      match self {
         Self::Now(action) => action,
         Self::Later(later) => {
            crate::after_js_hooks(
               RequestAction::Pass,
               &later.wasm,
               &later.method,
               &later.path,
               &later.body,
            )
         },
      }
   }
}

impl Later {
   /// The action for a request nothing can wait on: the hooks' if they
   /// settled, else what a held request goes out as at its deadline.
   #[must_use]
   pub fn ended(self) -> RequestAction {
      let js = {
         let mut slot = self.verdict.lock();
         let settled = slot.action.take();
         let ended = settled.or_else(|| slot.expired.take());
         drop(slot);
         ended.unwrap_or(RequestAction::Pass)
      };
      crate::after_js_hooks(js, &self.wasm, &self.method, &self.path, &self.body)
   }
}

#[derive(Default)]
struct Slot {
   action:    Option<RequestAction>,
   settled:   bool,
   /// Nothing waits for the action anymore.
   abandoned: bool,
   waker:     Option<Waker>,
   /// The action a request still waiting at its deadline takes, `None` for
   /// [`RequestAction::Drop`].
   expired:   Option<RequestAction>,
}

/// The JS hooks' action on a request, settled once.
#[derive(Default)]
pub struct Verdict {
   slot:    Mutex<Slot>,
   preview: Option<Condvar>,
}

impl Verdict {
   fn lock(&self) -> MutexGuard<'_, Slot> {
      self.slot.lock().unwrap_or_else(PoisonError::into_inner)
   }

   /// A verdict that takes `expired` if nothing settles it in time, so a
   /// request a plugin holds goes out rather than failing.
   #[must_use]
   pub fn expiring_as(expired: RequestAction) -> Self {
      Self {
         slot: Mutex::new(Slot {
            expired: Some(expired),
            ..Slot::default()
         }),
         preview: None,
      }
   }

   /// Whether the request is dropped where nothing can wait for the hooks,
   /// instead of sent as it was.
   pub(crate) fn drop_unless_settled(&self, needed: bool) {
      self.lock().expired = needed.then_some(RequestAction::Drop);
   }

   /// Settles the action, unless it already is.
   pub fn settle(&self, action: RequestAction) {
      let mut slot = self.lock();
      if slot.settled {
         return;
      }
      slot.settled = true;
      slot.action = Some(action);
      let waker = slot.waker.take();
      drop(slot);
      if let Some(ready) = &self.preview {
         ready.notify_one();
      }
      if let Some(waker) = waker {
         waker.wake();
      }
   }

   /// The synchronous part of the chain is still useful if a promise stalls.
   pub(crate) fn before_promise(&self, body: &[u8]) {
      if self.preview.is_some() {
         self
            .lock()
            .action
            .get_or_insert_with(|| RequestAction::Replace(body.to_vec()));
      }
   }

   fn answer(&self, wait: Duration) -> Option<RequestAction> {
      let mut slot = self.lock();
      if let Some(ready) = &self.preview {
         (slot, _) = ready
            .wait_timeout_while(slot, wait, |slot| !slot.settled)
            .unwrap_or_else(PoisonError::into_inner);
         let unanswered = !slot.settled && matches!(slot.expired, Some(RequestAction::Drop));
         slot.settled = true;
         let action = slot.action.take().unwrap_or(RequestAction::Pass);
         return Some(if unanswered {
            RequestAction::Drop
         } else {
            action
         });
      }
      slot.action.take()
   }

   pub(crate) fn expired(&self) -> bool {
      self.preview.is_some() && self.lock().settled
   }

   pub(crate) fn waiting(&self) -> bool {
      let slot = self.lock();
      !slot.settled && !slot.abandoned
   }

   /// Drops the request if the hooks haven't settled by
   /// [`REQUEST_HOOK_TIMEOUT`], false when the thread that would drop it can't
   /// start.
   pub(crate) fn expire_later(self: &Arc<Self>) -> bool {
      let verdict = Arc::downgrade(self);
      end_after(REQUEST_HOOK_TIMEOUT, move || {
         let Some(verdict) = verdict.upgrade().filter(|verdict| verdict.waiting()) else {
            return;
         };
         let expired = verdict.lock().expired.take();
         if let Some(expired) = expired.filter(|action| !matches!(action, RequestAction::Drop)) {
            log::warn!("onRequest: a held request waited over 60s, sending it as it was");
            verdict.settle(expired);
         } else {
            log::warn!("onRequest: a hook's promise took over 60s, dropping the request");
            verdict.settle(RequestAction::Drop);
         }
      })
   }
}

/// What ends the waits on hooks, by when it does.
#[derive(Default)]
struct Pending {
   queue: Mutex<BTreeMap<(Instant, u64), crate::wasm::session::Work>>,
   added: Condvar,
}

static PENDING: LazyLock<Pending> = LazyLock::new(Pending::default);

/// Runs `end` after `wait`, on a thread no hook runs on, so none can delay it.
/// False when that thread can't start, which the next call tries again.
fn end_after(wait: Duration, end: impl FnOnce() + Send + 'static) -> bool {
   static STARTED: Mutex<bool> = Mutex::new(false);
   static NEXT: AtomicU64 = AtomicU64::new(0);
   let mut started = STARTED.lock().unwrap_or_else(PoisonError::into_inner);
   if !*started {
      *started = thread::Builder::new()
         .name("sunbird-hook-timeout".to_owned())
         .spawn(end_waits)
         .is_ok();
   }
   if !*started {
      return false;
   }
   drop(started);
   let at = (Instant::now() + wait, NEXT.fetch_add(1, Ordering::Relaxed));
   PENDING
      .queue
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .insert(at, Box::new(end));
   PENDING.added.notify_one();
   true
}

fn end_waits() {
   let added = &PENDING.added;
   let mut queue = PENDING.queue.lock().unwrap_or_else(PoisonError::into_inner);
   loop {
      let Some(first) = queue.first_entry() else {
         queue = added.wait(queue).unwrap_or_else(PoisonError::into_inner);
         continue;
      };
      let left = first.key().0.saturating_duration_since(Instant::now());
      if !left.is_zero() {
         queue = added
            .wait_timeout(queue, left)
            .unwrap_or_else(PoisonError::into_inner)
            .0;
         continue;
      }
      let end = first.remove();
      drop(queue);
      end();
      queue = PENDING.queue.lock().unwrap_or_else(PoisonError::into_inner);
   }
}

/// A request whose `onRequest` promises are still pending.
pub struct Later {
   verdict: Arc<Verdict>,
   /// The wasm hooks, which run on what the JS hooks leave.
   wasm:    Vec<u64>,
   method:  String,
   path:    String,
   body:    Vec<u8>,
}

impl Later {
   /// The final action once the JS hooks settle, else `None`, and `waker` is
   /// woken when they do.
   #[must_use]
   pub fn poll(&self, waker: &Waker) -> Option<RequestAction> {
      let js = {
         let mut slot = self.verdict.lock();
         if !slot.settled {
            if !slot
               .waker
               .as_ref()
               .is_some_and(|kept| kept.will_wake(waker))
            {
               slot.waker = Some(waker.clone());
            }
            return None;
         }
         slot.action.take()?
      };
      Some(crate::after_js_hooks(
         js,
         &self.wasm,
         &self.method,
         &self.path,
         &self.body,
      ))
   }
}

#[cfg(test)]
impl Later {
   /// A request with no hooks beyond the hold `verdict` settles.
   pub(crate) const fn held(verdict: Arc<Verdict>) -> Self {
      Self {
         verdict,
         wasm: Vec::new(),
         method: String::new(),
         path: String::new(),
         body: Vec::new(),
      }
   }
}

impl Drop for Later {
   fn drop(&mut self) {
      self.verdict.lock().abandoned = true;
      crate::wasm::imports::forget_ended();
   }
}

/// Headers Discord sets per request, or the transport sets itself, which a
/// plugin's request must not inherit.
const PER_REQUEST: [&str; 8] = [
   "accept-encoding",
   "connection",
   "content-length",
   "content-type",
   "host",
   "transfer-encoding",
   "x-audit-log-reason",
   "x-context-properties",
];

/// What Discord's own API requests carry, in memory only.
#[derive(Clone)]
struct Session {
   /// Up to and including the version, like `https://discord.com/api/v9`.
   base:    String,
   headers: Vec<(String, String)>,
}

impl Session {
   fn authorization(&self) -> Option<&str> {
      authorization(&self.headers)
   }
}

fn authorization(headers: &[(String, String)]) -> Option<&str> {
   headers
      .iter()
      .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
      .map(|(_, value)| value.as_str())
}

/// Sessions kept, the least recently used dropped first. A credential only
/// changes on sign-in, so this is many sign-ins per launch.
const MAX_SESSIONS: usize = 16;

/// Whose session a plugin's request goes out with.
#[derive(Clone, Copy)]
pub enum Account<'a> {
   /// The one Discord's latest request carried, on a platform that signs one
   /// account in at a time or can't tell which is in front.
   Latest,
   /// The one whose credential this says its account's client holds, and
   /// never another account's. Desktop signs several accounts in at once, and
   /// every client's requests pass the same transport, so a request carries
   /// nothing but its credential to say which account sent it. The platform
   /// compares it with the one the account's own client holds in memory,
   /// never reading into either.
   Holding(&'a dyn Fn(&str) -> bool),
}

/// Discord's sessions by credential, most recently used last.
#[derive(Default)]
struct Sessions {
   list: Vec<Session>,
}

impl Sessions {
   /// Keeps `base` and `headers` as the session of their credential, or
   /// returns false for a request that carries none.
   fn record(&mut self, base: &str, headers: Vec<(String, String)>) -> bool {
      let Some(credential) = authorization(&headers) else {
         return false;
      };
      if let Some(at) = self
         .list
         .iter()
         .position(|session| session.authorization() == Some(credential))
      {
         self.list.remove(at);
      } else if self.list.len() >= MAX_SESSIONS {
         self.list.remove(0);
      }
      self.list.push(Session {
         base: base.to_owned(),
         headers,
      });
      true
   }

   fn latest(&self) -> Option<&Session> {
      self.list.last()
   }

   /// The session `account` sends with.
   fn of(&self, account: Account<'_>) -> Option<&Session> {
      match account {
         Account::Latest => self.latest(),
         Account::Holding(holds) => {
            self
               .list
               .iter()
               .rev()
               .find(|session| session.authorization().is_some_and(holds))
         },
      }
   }
}

static SESSIONS: LazyLock<Mutex<Sessions>> = LazyLock::new(Mutex::default);

/// A request whose response `onResponse` hooks wait for.
pub struct InFlight {
   method:  String,
   path:    String,
   hooks:   Vec<u64>,
   at:      Instant,
   /// Its id in the debug shell's network log.
   logged:  Option<u64>,
   /// Callers of [`await_response`] it answers.
   awaited: Vec<mpsc::Sender<i32>>,
   /// How Free Listen Along answers it, when it is a Spotify request.
   spotify: SpotifyAnswer,
}

impl InFlight {
   /// Whether [`run_response_hooks`] may change the response.
   #[must_use]
   pub fn answers(&self) -> bool {
      !self.hooks.is_empty() || self.spotify != SpotifyAnswer::Untouched
   }

   /// Discord can retry after three seconds without a status. Include transit
   /// and the time spent reading the body in the budget for changing it.
   #[must_use]
   pub fn status_deadline(&self) -> Option<ResponseDeadline> {
      self
         .answers()
         .then(|| ResponseDeadline::after(STATUS_TIMEOUT.saturating_sub(self.at.elapsed())))
   }
}

/// What Free Listen Along does to the answer of one of Discord's Spotify
/// requests.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SpotifyAnswer {
   Untouched,
   /// The profile, read as a Premium account's.
   Premium,
   /// Setting repeat, answered with `204` and no body.
   Empty,
}

/// Where Discord reads the connected Spotify account's profile, whose
/// `product` decides whether it offers Listen Along.
const SPOTIFY_PROFILE: &str = "https://api.spotify.com/v1/me";
/// Where Discord turns repeat off before following the host.
const SPOTIFY_REPEAT: &str = "https://api.spotify.com/v1/me/player/repeat";

static SPOTIFY_PREMIUM: AtomicBool = AtomicBool::new(false);

/// Answers Discord's reads of the Spotify profile as a Premium account's.
///
/// Discord then offers Listen Along on a free account, as Vencord's
/// `SpotifyCrack` makes it. It reads the profile at start, so a change shows
/// from the next one.
pub fn premium_spotify(on: bool) {
   SPOTIFY_PREMIUM.store(on, Ordering::Relaxed);
}

/// How Free Listen Along answers `method url`, when it is on and that is one
/// of the Spotify requests it changes.
fn spotify_answer(method: &str, url: &str) -> Option<SpotifyAnswer> {
   if !SPOTIFY_PREMIUM.load(Ordering::Relaxed) {
      return None;
   }
   match (method, url.split(['?', '#']).next()?) {
      ("GET", SPOTIFY_PROFILE) => Some(SpotifyAnswer::Premium),
      ("PUT", SPOTIFY_REPEAT) => Some(SpotifyAnswer::Empty),
      _ => None,
   }
}

/// `profile` with its `product` set to `premium`, or `None` when it isn't a
/// profile.
fn premium_profile(profile: &[u8]) -> Option<Vec<u8>> {
   let mut profile =
      serde_json::from_slice::<serde_json::Map<String, serde_json::Value>>(profile).ok()?;
   *profile.get_mut("product")? = "premium".into();
   serde_json::to_vec(&profile).ok()
}

/// Callers of [`await_response`] whose request has not gone out yet.
static AWAITED: Mutex<Vec<Awaited>> = Mutex::new(Vec::new());

struct Awaited {
   method: &'static str,
   path:   &'static str,
   status: mpsc::Sender<i32>,
}

/// The status of the next of Discord's own `method path` requests, which
/// tells a caller that Discord's code it ran did send it.
pub fn await_response(method: &'static str, path: &'static str) -> mpsc::Receiver<i32> {
   let (status, receiver) = mpsc::channel();
   let mut awaited = AWAITED.lock().unwrap_or_else(PoisonError::into_inner);
   awaited.push(Awaited {
      method,
      path,
      status,
   });
   receiver
}

/// By the platform's id for the request.
static IN_FLIGHT: LazyLock<Mutex<HashMap<u64, InFlight>>> = LazyLock::new(Mutex::default);
static IN_FLIGHT_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Keeps the base and session headers of one of Discord's own API requests.
/// Never logs them.
fn record_session(url: &str, headers: &[(String, String)]) {
   let Some(base) = api_base(url) else {
      return;
   };
   let headers = headers
      .iter()
      .filter(|(name, _)| !PER_REQUEST.contains(&name.to_ascii_lowercase().as_str()))
      .cloned()
      .collect::<Vec<_>>();
   let mut sessions = SESSIONS.lock().unwrap_or_else(PoisonError::into_inner);
   let first = sessions.latest().is_none();
   if sessions.record(base, headers) && first {
      log::info!("discord: API session found at {base}");
   }
}

/// Whether one of Discord's own API requests has carried a session yet.
#[must_use]
pub fn signed_in() -> bool {
   SESSIONS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .latest()
      .is_some()
}

/// Keeps the session of one of Discord's own API requests and runs matching
/// `phoenix.discord.onRequest` hooks on it, filtered here so other requests
/// never enter `QuickJS`. Session headers never reach JS.
#[must_use]
pub fn observe_request(
   method: &str,
   url: &str,
   headers: &[(String, String)],
   body: &[u8],
) -> Observed {
   record_session(url, headers);
   let Some(path) = api_path(url) else {
      return Observed::Now(RequestAction::Pass);
   };
   // The query can hold search terms, so the trace keeps the path only.
   crate::remote::record(&crate::remote::Trace::Http {
      method,
      path: path.split('?').next().unwrap_or(path),
      bytes: body.len(),
   });
   hooked(method, path, body, None)
}

/// Runs the request hooks without sending anything or recording a session.
pub(crate) fn rehearse_request(path: &str, body: Vec<u8>) -> Option<Vec<u8>> {
   hooked("POST", path, &body, Some(Duration::from_secs(15)))
      .now_or_pass()
      .outgoing(body)
}

impl RequestAction {
   /// The outbound body, unless a hook cancelled or answered the request.
   #[must_use]
   pub fn outgoing(self, body: Vec<u8>) -> Option<Vec<u8>> {
      match self {
         Self::Pass => Some(body),
         Self::Replace(body) | Self::Rewrite { body, .. } => Some(body),
         Self::Drop | Self::Respond { .. } => None,
      }
   }
}

/// What the request of `later`, which a plugin holds, goes out as: waited for
/// on this thread for `wait` at most, then as at its deadline.
fn awaited(later: Later, wait: Duration) -> RequestAction {
   struct Unpark(thread::Thread);

   impl Wake for Unpark {
      fn wake(self: Arc<Self>) {
         self.0.unpark();
      }
   }

   let waker = Waker::from(Arc::new(Unpark(thread::current())));
   let deadline = Instant::now() + wait;
   loop {
      if let Some(action) = later.poll(&waker) {
         return action;
      }
      let left = deadline.saturating_duration_since(Instant::now());
      if left.is_zero() {
         return later.ended();
      }
      thread::park_timeout(left);
   }
}

fn hooked(method: &str, path: &str, body: &[u8], wait: Option<Duration>) -> Observed {
   let matched = matching_request_hooks(method, path);
   if matched.is_empty() || private_edit(path, body) {
      return Observed::Now(RequestAction::Pass);
   }
   let (wasm, js) = matched
      .into_iter()
      .partition::<Vec<u64>, _>(|id| *id & crate::wasm::OWNED != 0);
   let verdict = Arc::new(Verdict {
      preview: wait.map(|_| Condvar::new()),
      ..Verdict::default()
   });
   if js.is_empty() {
      // Only the wasm hooks, which may hold the request for the plugin to
      // release once its async work is done.
      return match crate::wasm::imports::intercept_request_holding(&wasm, method, path, body, true)
      {
         crate::wasm::imports::Intercepted::Now(action) => Observed::Now(action),
         crate::wasm::imports::Intercepted::Held(held) => {
            if let Some(wait) = wait {
               return Observed::Now(awaited(
                  Later {
                     verdict: held,
                     wasm:    Vec::new(),
                     method:  method.to_owned(),
                     path:    path.to_owned(),
                     body:    body.to_vec(),
                  },
                  wait,
               ));
            }
            if !held.expire_later() {
               // Nothing can end the hold at its deadline, so it ends now.
               // A release that already came is what it goes with.
               let mut slot = held.lock();
               slot.abandoned = true;
               let settled = slot.action.take();
               let unheld = settled.or_else(|| slot.expired.take());
               drop(slot);
               crate::wasm::imports::forget_ended();
               return Observed::Now(unheld.unwrap_or(RequestAction::Pass));
            }
            Observed::Later(Later {
               verdict: held,
               wasm:    Vec::new(),
               method:  method.to_owned(),
               path:    path.to_owned(),
               body:    body.to_vec(),
            })
         },
      };
   } else if let Some(engine) = crate::engine() {
      engine.intercept_request(&js, method, path, body, &verdict);
   } else {
      verdict.settle(RequestAction::Pass);
   }
   if let Some(js) = verdict.answer(wait.unwrap_or_default()) {
      return Observed::Now(crate::after_js_hooks(js, &wasm, method, path, body));
   }
   if !verdict.expire_later() {
      return Observed::Now(RequestAction::Drop);
   }
   Observed::Later(Later {
      verdict,
      wasm,
      method: method.to_owned(),
      path: path.to_owned(),
      body: body.to_vec(),
   })
}

/// The `onResponse` hooks waiting for the response to `method url`, if any.
#[must_use]
pub fn watch_response(method: &str, url: &str) -> Option<InFlight> {
   if let Some(spotify) = spotify_answer(method, url) {
      return Some(InFlight {
         method: method.to_owned(),
         path: url.to_owned(),
         hooks: Vec::new(),
         at: Instant::now(),
         logged: None,
         awaited: Vec::new(),
         spotify,
      });
   }
   let path = api_path(url)?;
   let hooks = matching_response_hooks(method, path);
   let bare = path.split('?').next().unwrap_or(path);
   let mut waiting = AWAITED.lock().unwrap_or_else(PoisonError::into_inner);
   let (answered, left) = mem::take(&mut *waiting)
      .into_iter()
      .partition::<Vec<_>, _>(|awaited| awaited.method == method && awaited.path == bare);
   *waiting = left;
   drop(waiting);
   let awaited = answered
      .into_iter()
      .map(|awaited| awaited.status)
      .collect::<Vec<_>>();
   (!hooks.is_empty() || !awaited.is_empty()).then(|| {
      InFlight {
         method: method.to_owned(),
         path: path.to_owned(),
         hooks,
         at: Instant::now(),
         logged: None,
         awaited,
         spotify: SpotifyAnswer::Untouched,
      }
   })
}

/// Logs one of Discord's own requests in the debug shell's network log.
///
/// While the shell listens, logs the headers and body it goes out with (the
/// credential headers masked) and ties it to `watched`, or a watch with no
/// hooks, so its response is logged too.
#[must_use]
pub fn watch_logged(
   method: &str,
   url: &str,
   headers: &[(String, String)],
   body: &[u8],
   watched: Option<InFlight>,
) -> Option<InFlight> {
   let Some(path) = api_path(url) else {
      return watched;
   };
   let Some(id) = crate::traffic::start(method, url, headers, body) else {
      return watched;
   };
   let mut in_flight = watched.unwrap_or_else(|| {
      InFlight {
         method:  method.to_owned(),
         path:    path.to_owned(),
         hooks:   Vec::new(),
         at:      Instant::now(),
         logged:  None,
         awaited: Vec::new(),
         spotify: SpotifyAnswer::Untouched,
      }
   });
   in_flight.logged = Some(id);
   Some(in_flight)
}

/// Logs the response headers of a request [`watch_logged`] logged, which
/// `read` copies out of the response only then.
pub fn log_response_headers(in_flight: &InFlight, read: impl FnOnce() -> Vec<(String, String)>) {
   if let Some(id) = in_flight.logged {
      crate::traffic::response_headers(id, &read());
   }
}

/// Holds `in_flight` until [`take_response`] asks for request `id`.
pub fn track_response(id: u64, in_flight: InFlight) {
   let mut tracked = IN_FLIGHT.lock().unwrap_or_else(PoisonError::into_inner);
   if tracked.len() >= 64 {
      tracked.retain(|_, entry| entry.at.elapsed() < Duration::from_secs(60));
   }
   tracked.insert(id, in_flight);
   IN_FLIGHT_COUNT.store(tracked.len(), Ordering::Relaxed);
}

/// Whether any request waits for [`take_response`].
pub fn responses_pending() -> bool {
   IN_FLIGHT_COUNT.load(Ordering::Relaxed) > 0
}

/// The hooks tracked for request `id`, once its response arrives.
pub fn take_response(id: u64) -> Option<InFlight> {
   if !responses_pending() {
      return None;
   }
   let mut tracked = IN_FLIGHT.lock().unwrap_or_else(PoisonError::into_inner);
   let in_flight = tracked.remove(&id);
   IN_FLIGHT_COUNT.store(tracked.len(), Ordering::Relaxed);
   in_flight
}

/// Takes the status and body a response goes on with.
pub type Deliver = Box<dyn FnOnce(i32, Vec<u8>) + Send>;

/// Runs `in_flight`'s `onResponse` hooks on `body` and hands `done` the status
/// and body to deliver, later and on another thread when a hook takes its time.
fn start_response_hooks(in_flight: InFlight, status: i32, body: Vec<u8>, done: Deliver) {
   if let Some(id) = in_flight.logged {
      crate::traffic::finish(id, status, &body, in_flight.at.elapsed());
   }
   match in_flight.spotify {
      SpotifyAnswer::Premium => return done(status, premium_profile(&body).unwrap_or(body)),
      // A free account's repeat change came back as 200 with a body, and
      // Listen Along then did not follow the host, so it gets the empty 204
      // Spotify documents.
      SpotifyAnswer::Empty if status == 200 => return done(204, Vec::new()),
      SpotifyAnswer::Empty | SpotifyAnswer::Untouched => {},
   }
   if in_flight.hooks.is_empty() || private_edit(&in_flight.path, &body) {
      return done(status, body);
   }
   crate::intercept_response(
      in_flight.hooks,
      in_flight.method,
      in_flight.path,
      status,
      body,
      done,
   );
}

/// Runs `in_flight`'s `onResponse` hooks on `body` and returns the status and
/// body to deliver, the originals when they take longer than 4 seconds. Blocks.
#[must_use]
pub fn run_response_hooks(in_flight: InFlight, status: i32, body: Vec<u8>) -> (i32, Vec<u8>) {
   let (response, start) =
      HookedResponse::within(RESPONSE_HOOK_TIMEOUT, None, in_flight, status, body);
   start();
   response.wait()
}

/// [`run_response_hooks`] for a caller on one of the threads Discord's network
/// runs on, which must not block: a request a plugin makes in its hook can wait
/// for that very thread.
#[must_use]
pub fn hook_response(in_flight: InFlight, status: i32, body: Vec<u8>) -> HookedResponse {
   let until = in_flight.at + STATUS_TIMEOUT;
   let (response, start) =
      HookedResponse::within(RESPONSE_HOOK_TIMEOUT, Some(until), in_flight, status, body);
   crate::wasm::session::response_job(start);
   response
}

/// Wakes a response's poller even if neither the body nor a hook makes progress.
pub struct ResponseDeadline(oneshot::Receiver<()>);

impl ResponseDeadline {
   fn after(wait: Duration) -> Self {
      let (over, deadline) = oneshot::channel();
      // Without a thread to keep it, the deadline is now.
      if !wait.is_zero() {
         end_after(wait, move || drop(over));
      }
      Self(deadline)
   }

   /// Whether time remains, registering the caller to wake when it runs out.
   pub fn pending(&mut self, cx: &mut Context<'_>) -> bool {
      Pin::new(&mut self.0).poll(cx).is_pending()
   }
}

/// A response waiting for its `onResponse` hooks.
pub struct HookedResponse {
   hooked:   oneshot::Receiver<(i32, Vec<u8>)>,
   /// Canceled once the hooks took too long.
   deadline: ResponseDeadline,
   /// What to deliver when the hooks were cut short.
   original: (i32, Vec<u8>),
   request:  String,
}

impl HookedResponse {
   /// One that waits for `wait` at most, counted from now, and what starts its
   /// hooks.
   fn within(
      wait: Duration,
      status_until: Option<Instant>,
      in_flight: InFlight,
      status: i32,
      body: Vec<u8>,
   ) -> (Self, impl FnOnce() + Send) {
      let started = Instant::now();
      // Mark As Read needs the server's status even if no worker can run the hooks.
      for awaited in &in_flight.awaited {
         let _ = awaited.send(status);
      }
      let (sender, hooked) = oneshot::channel();
      let response = Self {
         hooked,
         deadline: ResponseDeadline::after(wait),
         original: (status, body.clone()),
         request: format!("{} {}", in_flight.method, in_flight.path),
      };
      let done = Box::new(move |replacement, body| {
         // A delayed poll can find both timers and the answer ready.
         let now = Instant::now();
         if now.duration_since(started) < wait {
            let code = if status_until.is_some_and(|until| now >= until) {
               status
            } else {
               replacement
            };
            let _ = sender.send((code, body));
         }
      });
      let start = move || start_response_hooks(in_flight, status, body, done);
      (response, start)
   }

   /// The status and body to deliver once the hooks are done or took too long,
   /// else `None`, and `waker` is woken when they are.
   #[must_use]
   pub fn poll(&mut self, waker: &Waker) -> Option<(i32, Vec<u8>)> {
      let mut cx = Context::from_waker(waker);
      match Pin::new(&mut self.hooked).poll(&mut cx) {
         Poll::Ready(Ok(hooked)) => return Some(hooked),
         Poll::Pending if self.deadline.pending(&mut cx) => return None,
         Poll::Pending | Poll::Ready(Err(oneshot::Canceled)) => {},
      }
      log::warn!(
         "discord onResponse: {} timed out, delivering original",
         self.request
      );
      Some(mem::take(&mut self.original))
   }

   /// Blocks the caller until the hooks answer or their deadline passes.
   #[must_use]
   pub fn wait(mut self) -> (i32, Vec<u8>) {
      block_on(poll_fn(|cx| {
         self.poll(cx.waker()).map_or(Poll::Pending, Poll::Ready)
      }))
   }
}

/// The URL and headers of a plugin's request to `path` as `account`.
///
/// They are its session headers, any of them replaced by `headers`. An
/// account none of Discord's requests has signed in as yet has no session,
/// and never borrows another account's.
pub fn session_request(
   account: Account<'_>,
   path: &str,
   headers: Vec<(String, String)>,
) -> Result<(String, Vec<(String, String)>), DiscordError> {
   if !path.starts_with('/') {
      return Err(DiscordError::Path {
         path: path.to_owned(),
      });
   }
   let Session {
      base,
      headers: mut merged,
   } = SESSIONS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .of(account)
      .cloned()
      .ok_or(DiscordError::NoSession)?;
   merged.retain(|(name, _)| {
      !headers
         .iter()
         .any(|(own, _)| own.eq_ignore_ascii_case(name))
   });
   merged.extend(headers);
   Ok((format!("{base}{path}"), merged))
}

/// What [`authorize`] asks Discord for.
pub struct Authorization {
   pub client_id:     String,
   pub redirect_uri:  String,
   pub scopes:        Vec<String>,
   pub response_type: String,
}

pub fn add_request_hook(
   id: u64,
   plugin: String,
   filter: RequestFilter,
   permissions: Arc<Permissions>,
) {
   let mut hooks = REQUEST_HOOKS.lock().unwrap_or_else(PoisonError::into_inner);
   hooks.push(RequestHook {
      id,
      plugin,
      filter,
      permissions,
      needs: Permission::DiscordWrite,
   });
   REQUEST_HOOK_COUNT.store(hooks.len(), Ordering::Relaxed);
}

pub fn remove_request_hook(id: u64) {
   let mut hooks = REQUEST_HOOKS.lock().unwrap_or_else(PoisonError::into_inner);
   hooks.retain(|hook| hook.id != id);
   REQUEST_HOOK_COUNT.store(hooks.len(), Ordering::Relaxed);
}

pub fn forget_request_hooks(plugin: &str) {
   let mut hooks = REQUEST_HOOKS.lock().unwrap_or_else(PoisonError::into_inner);
   hooks.retain(|hook| hook.plugin != plugin);
   REQUEST_HOOK_COUNT.store(hooks.len(), Ordering::Relaxed);
}

pub fn add_response_hook(
   id: u64,
   plugin: String,
   filter: RequestFilter,
   permissions: Arc<Permissions>,
   needs: Permission,
) {
   let mut hooks = RESPONSE_HOOKS
      .lock()
      .unwrap_or_else(PoisonError::into_inner);
   hooks.push(RequestHook {
      id,
      plugin,
      filter,
      permissions,
      needs,
   });
   RESPONSE_HOOK_COUNT.store(hooks.len(), Ordering::Relaxed);
}

pub fn remove_response_hook(id: u64) {
   let mut hooks = RESPONSE_HOOKS
      .lock()
      .unwrap_or_else(PoisonError::into_inner);
   hooks.retain(|hook| hook.id != id);
   RESPONSE_HOOK_COUNT.store(hooks.len(), Ordering::Relaxed);
}

pub fn forget_response_hooks(plugin: &str) {
   let mut hooks = RESPONSE_HOOKS
      .lock()
      .unwrap_or_else(PoisonError::into_inner);
   hooks.retain(|hook| hook.plugin != plugin);
   RESPONSE_HOOK_COUNT.store(hooks.len(), Ordering::Relaxed);
}

/// Returns the registered `onRequest` hook ids matching `(method, path)`.
#[must_use]
pub fn matching_request_hooks(method: &str, path: &str) -> Vec<u64> {
   if REQUEST_HOOK_COUNT.load(Ordering::Relaxed) == 0 {
      return Vec::new();
   }
   let hooks = REQUEST_HOOKS.lock().unwrap_or_else(PoisonError::into_inner);
   hooks
      .iter()
      .filter(|hook| hook.matches(method, path))
      .map(|hook| hook.id)
      .collect()
}

/// Returns the registered `onResponse` hook ids matching `(method, path)`.
#[must_use]
pub fn matching_response_hooks(method: &str, path: &str) -> Vec<u64> {
   if RESPONSE_HOOK_COUNT.load(Ordering::Relaxed) == 0 {
      return Vec::new();
   }
   let hooks = RESPONSE_HOOKS
      .lock()
      .unwrap_or_else(PoisonError::into_inner);
   hooks
      .iter()
      .filter(|hook| hook.matches(method, path))
      .map(|hook| hook.id)
      .collect()
}

/// `https://host/api/v9` out of an API URL.
#[must_use]
pub fn api_base(url: &str) -> Option<&str> {
   let after = url.find("/api/v")? + "/api/v".len();
   let digits = url[after..]
      .find(|char: char| !char.is_ascii_digit())
      .unwrap_or(url.len() - after);
   (url.starts_with("https://") && digits > 0).then(|| &url[..after + digits])
}

/// Relative path under the API base (e.g. `https://discord.com/api/v9/foo` -> `/foo`).
#[must_use]
pub fn api_path(url: &str) -> Option<&str> {
   let base = api_base(url)?;
   let rest = &url[base.len()..];
   rest.starts_with('/').then_some(rest)
}

/// Sends `method path` with Phoenix's session headers and waits for the answer.
pub fn send(
   method: &str,
   path: &str,
   headers: Vec<(String, String)>,
   body: Vec<u8>,
) -> Result<Response, DiscordError> {
   crate::platform()
      .ok_or(DiscordError::NotStarted)?
      .discord(method, path, headers, body)
}

/// Opens Phoenix's `OAuth2` authorize flow for `request` and returns the
/// redirect URL.
pub fn authorize(request: &Authorization) -> Result<String, DiscordError> {
   crate::platform()
      .ok_or(DiscordError::NotStarted)?
      .authorize(request)
}

#[cfg(test)]
mod tests {
   use rquickjs::{
      CatchResultExt,
      Function,
   };

   use super::*;
   use crate::permissions::Permissions;

   #[test]
   fn a_failed_request_hook_drops_the_request_only_when_it_asked_to() {
      let engine =
         crate::js::Engine::new(&phoenix_sigs::registry::GatewayRegistry::default()).unwrap();
      let verdict = |handler: &str, options: &str| {
         let path = "/cancel-on-error";
         let code = format!("(discord) => discord.onRequest({{ pathPrefix: '{path}' }}, {handler}, {options})");
         engine.with(|ctx| {
            let console = Arc::new(Permissions::Console);
            let discord = crate::js::http::discord_object(&ctx, "test", &console).unwrap();
            ctx.eval::<Function<'_>, _>(code)
               .and_then(|register| register.call::<_, Function<'_>>((discord,)))
               .catch(&ctx)
               .unwrap();
         });
         let matched = matching_request_hooks("POST", path);
         let verdict = Arc::new(Verdict::default());
         engine.intercept_request(&matched, "POST", path, b"{}", &verdict);
         forget_request_hooks("test");
         verdict.answer(Duration::ZERO)
      };
      let throws = "() => { throw new Error('boom'); }";
      let rejects = "() => Promise.reject(new Error('boom'))";
      for fails in [throws, rejects] {
         assert!(matches!(verdict(fails, "undefined"), Some(RequestAction::Pass)));
         assert!(matches!(
            verdict(fails, "{ cancelOnError: true }"),
            Some(RequestAction::Drop)
         ));
      }
      assert!(matches!(
         verdict("() => {}", "{ cancelOnError: true }"),
         Some(RequestAction::Pass)
      ));
   }

   #[test]
   fn a_request_nothing_can_wait_on_goes_out_unless_its_hook_is_required() {
      let ended = |required: bool| {
         let verdict = Arc::new(Verdict::default());
         verdict.drop_unless_settled(required);
         Later::held(verdict).ended()
      };
      assert!(matches!(ended(false), RequestAction::Pass));
      assert!(matches!(ended(true), RequestAction::Drop));
   }

   #[test]
   fn a_pending_hook_does_not_let_a_required_one_be_skipped() {
      let engine =
         crate::js::Engine::new(&phoenix_sigs::registry::GatewayRegistry::default()).unwrap();
      let path = "/pending-hooks";
      let ended = |hooks: &str| {
         let code = format!(
            "(discord) => {{ const required = {{ cancelOnError: true }};
             const never = new Promise(() => {{}}), pending = () => never;
             for (const [hook, options] of {hooks})
               discord.onRequest({{ pathPrefix: '{path}' }}, hook, options); }}"
         );
         engine.with(|ctx| {
            let console = Arc::new(Permissions::Console);
            let discord = crate::js::http::discord_object(&ctx, "pending", &console).unwrap();
            ctx.eval::<Function<'_>, _>(code)
               .and_then(|register| register.call::<_, ()>((discord,)))
               .catch(&ctx)
               .unwrap();
         });
         let matched = matching_request_hooks("POST", path);
         let verdict = Arc::new(Verdict::default());
         engine.intercept_request(&matched, "POST", path, b"{}", &verdict);
         forget_request_hooks("pending");
         Later::held(verdict).ended()
      };
      let behind = ended("[[pending], [() => {}, required]]");
      assert!(matches!(behind, RequestAction::Drop));
      let collected = ended("[[() => new Promise(() => {}), required]]");
      assert!(matches!(collected, RequestAction::Drop));
      let done = ended("[[() => Promise.resolve(), required], [pending]]");
      assert!(matches!(done, RequestAction::Pass));
   }

   #[test]
   fn a_preview_cancels_what_a_required_hook_never_settled() {
      let verdict = Verdict {
         preview: Some(Condvar::new()),
         ..Verdict::default()
      };
      verdict.before_promise(b"first");
      verdict.drop_unless_settled(true);
      assert!(matches!(
         verdict.answer(Duration::ZERO),
         Some(RequestAction::Drop)
      ));
   }

   #[test]
   fn a_preview_keeps_the_first_rewrite_if_a_later_hook_times_out() {
      let verdict = Verdict {
         preview: Some(Condvar::new()),
         ..Verdict::default()
      };
      verdict.before_promise(b"first");
      verdict.before_promise(b"later");
      assert!(
         matches!(verdict.answer(Duration::ZERO), Some(RequestAction::Replace(body)) if body == b"first")
      );
      assert!(verdict.expired());
   }

   #[test]
   fn a_preview_waits_for_a_late_cancellation() {
      let verdict = Arc::new(Verdict {
         preview: Some(Condvar::new()),
         ..Verdict::default()
      });
      verdict.before_promise(b"first");
      let answer = Arc::clone(&verdict);
      let hook = thread::spawn(move || answer.settle(RequestAction::Drop));
      assert!(matches!(
         verdict.answer(Duration::from_secs(1)),
         Some(RequestAction::Drop)
      ));
      hook.join().unwrap();
   }

   #[test]
   fn spotify_profiles_read_as_premium() {
      let profile = premium_profile(br#"{"id":"a","product":"free","country":"TR"}"#).unwrap();
      let profile = serde_json::from_slice::<serde_json::Value>(&profile).unwrap();
      assert_eq!(profile["product"], "premium");
      assert_eq!(profile["country"], "TR");
      assert_eq!(premium_profile(br#"{"error":{"status":401}}"#), None);
      assert_eq!(premium_profile(b"not json"), None);
   }

   #[test]
   fn a_preview_waits_for_the_plugin_holding_its_request() {
      let held = |expired: &[u8]| Arc::new(Verdict::expiring_as(RequestAction::Replace(expired.to_vec())));
      let verdict = held(b"as it was");
      let settles = Arc::clone(&verdict);
      let plugin = thread::spawn(move || {
         thread::sleep(Duration::from_millis(20));
         settles.settle(RequestAction::Replace(b"translated".to_vec()));
      });
      let action = awaited(Later::held(verdict), Duration::from_secs(30));
      assert!(matches!(action, RequestAction::Replace(body) if body == b"translated"));
      plugin.join().expect("the plugin settles it");

      let action = awaited(Later::held(held(b"as it was")), Duration::ZERO);
      assert!(matches!(action, RequestAction::Replace(body) if body == b"as it was"));
   }

   #[test]
   fn a_held_request_waits_for_its_verdict() {
      let verdict = Arc::new(Verdict::default());
      let later = Later {
         verdict: Arc::clone(&verdict),
         wasm:    Vec::new(),
         method:  "POST".to_owned(),
         path:    "/channels/1/messages".to_owned(),
         body:    Vec::new(),
      };
      assert!(later.poll(Waker::noop()).is_none());
      verdict.settle(RequestAction::Drop);
      verdict.settle(RequestAction::Pass);
      assert!(matches!(
         later.poll(Waker::noop()),
         Some(RequestAction::Drop)
      ));
   }

   #[test]
   fn a_response_goes_on_though_no_thread_starts_its_hooks() {
      // A held request, which has a minute, is ahead of it.
      let held = Arc::new(Verdict::default());
      assert!(held.expire_later());
      let status = await_response("POST", "/test/ack");
      let in_flight = watch_response("POST", "https://example.org/api/v9/test/ack").unwrap();
      let wait = Duration::from_millis(50);
      let handed_over = Instant::now();
      let (response, start) = HookedResponse::within(wait, None, in_flight, 200, b"[]".to_vec());
      assert_eq!(status.try_recv(), Ok(200));
      assert_eq!(response.wait(), (200, b"[]".to_vec()));
      let took = handed_over.elapsed();
      assert!(took >= wait && took < REQUEST_HOOK_TIMEOUT / 2, "{took:?}");
      drop(start);
   }

   #[test]
   fn hook_status_accepts_only_http_codes() {
      for status in [0, 99, 600, 1000, i32::from(u16::MAX)] {
         assert_eq!(hook_status(status), None);
      }
      for status in [100, 200, 599] {
         assert_eq!(hook_status(status), Some(status));
      }
   }

   #[test]
   fn a_late_status_still_delivers_the_body() {
      let _status = await_response("PUT", "/test/late-status");
      let mut flight =
         watch_response("PUT", "https://example.org/api/v9/test/late-status").unwrap();
      flight.spotify = SpotifyAnswer::Empty;
      flight.at -= STATUS_TIMEOUT;
      let answer = hook_response(flight, 200, b"{}".to_vec()).wait();
      assert_eq!(answer, (200, Vec::new()));
   }

   #[test]
   fn a_late_answer_is_discarded_before_the_first_poll() {
      let _status = await_response("GET", "/test/late");
      let in_flight = watch_response("GET", "https://example.org/api/v9/test/late").unwrap();
      let (mut response, start) =
         HookedResponse::within(Duration::ZERO, None, in_flight, 200, Vec::new());
      start();
      assert!(response.hooked.try_recv().is_err());
   }

   #[test]
   fn a_hook_may_send_a_request_to_another_api_path() {
      let from = "/channels/1/messages/2/reactions/%F0%9F%91%8D/@me";
      for to in [
         "/channels/3/messages/2/reactions/%F0%9F%91%8D/@me",
         "/channels/3/messages/2/reactions/blob:4/@me",
         "/channels/3/messages?limit=50",
      ] {
         assert!(rewrite_allowed(from, to), "{to}");
      }
      for to in [
         "channels/3",
         "//evil.example/channels/3",
         "/channels/3#x",
         "/channels/3/../../users/@me",
         "/channels/3/%2E%2E/users/@me",
         "/channels/3%2Fmessages",
         "/channels\\3",
         "/channels/3 /messages",
         "/channels/3\n",
         "/auth/login",
         "/%61uth/login",
         "/OAuth2/authorize",
      ] {
         assert!(!rewrite_allowed(from, to), "{to}");
      }
      assert!(!rewrite_allowed("/auth/login", "/channels/3/messages"));
      assert!(!rewrite_allowed(
         from,
         &format!("/{}", "a".repeat(MAX_REWRITE))
      ));
      assert_eq!(
         rewritten_url(
            "https://discord.com/api/v9/channels/1/messages",
            "/channels/3/messages"
         )
         .as_deref(),
         Some("https://discord.com/api/v9/channels/3/messages")
      );
      assert_eq!(rewritten_url("https://example.com/x", "/channels/3"), None);
   }

   const BASE: &str = "https://discord.com/api/v9";

   fn headers(credential: &str) -> Vec<(String, String)> {
      vec![
         ("Authorization".to_owned(), credential.to_owned()),
         ("x-super-properties".to_owned(), "props".to_owned()),
      ]
   }

   fn sessions(credentials: &[&str]) -> Mutex<Sessions> {
      let mut sessions = Sessions::default();
      for credential in credentials {
         assert!(sessions.record(BASE, headers(credential)));
      }
      Mutex::new(sessions)
   }

   fn credential(session: Option<&Session>) -> Option<&str> {
      session.and_then(Session::authorization)
   }

   #[test]
   fn each_account_gets_its_own_session_whoever_spoke_last() {
      let sessions = sessions(&["a-1", "b-1"]);
      let sessions = sessions.lock().unwrap();
      let first = |credential: &str| credential == "a-1";
      let second = |credential: &str| credential == "b-1";
      assert_eq!(
         credential(sessions.of(Account::Holding(&first))),
         Some("a-1")
      );
      assert_eq!(
         credential(sessions.of(Account::Holding(&second))),
         Some("b-1")
      );
      assert_eq!(credential(sessions.of(Account::Latest)), Some("b-1"));
   }

   #[test]
   fn an_account_without_a_session_never_borrows_another() {
      let sessions = sessions(&["b-1"]);
      let first = |credential: &str| credential == "a-1";
      assert!(
         sessions
            .lock()
            .unwrap()
            .of(Account::Holding(&first))
            .is_none()
      );
      assert!(Sessions::default().latest().is_none());
      // Once it signs in, its own requests give it one.
      sessions.lock().unwrap().record(BASE, headers("a-1"));
      let sessions = sessions.lock().unwrap();
      assert_eq!(
         credential(sessions.of(Account::Holding(&first))),
         Some("a-1")
      );
   }

   #[test]
   fn a_new_credential_for_the_same_account_takes_over() {
      let sessions = sessions(&["a-1"]);
      sessions.lock().unwrap().record(BASE, headers("a-2"));
      let sessions = sessions.lock().unwrap();
      // The client holds its newest credential once it has replaced one.
      let first = |credential: &str| credential == "a-2";
      assert_eq!(
         credential(sessions.of(Account::Holding(&first))),
         Some("a-2")
      );
   }

   #[test]
   fn requests_without_a_credential_keep_no_session() {
      let mut sessions = Sessions::default();
      assert!(!sessions.record(BASE, vec![(
         "x-super-properties".to_owned(),
         "p".to_owned()
      )]));
      assert!(sessions.latest().is_none());
      for at in 0..=MAX_SESSIONS {
         sessions.record(BASE, headers(&format!("a-{at}")));
      }
      assert_eq!(sessions.list.len(), MAX_SESSIONS);
      assert_eq!(sessions.list[0].authorization(), Some("a-1"));
   }

   #[test]
   fn parses_api_base_and_path() {
      assert_eq!(
         api_base("https://discord.com/api/v9/users/@me/badges"),
         Some("https://discord.com/api/v9")
      );
      assert_eq!(
         api_path("https://discord.com/api/v9/users/@me/badges"),
         Some("/users/@me/badges")
      );
      assert_eq!(api_path("https://example.com/users/1/badges"), None);
   }

   #[test]
   fn matches_request_filter() {
      let filter = RequestFilter {
         method:        Some("GET".to_owned()),
         path_prefix:   Some("/users/".to_owned()),
         path_suffix:   Some("/badges".to_owned()),
         path_includes: None,
      };
      assert!(filter.matches("get", "/users/@me/badges?with_hidden=true"));
      assert!(!filter.matches("POST", "/users/@me/badges"));
      assert!(!filter.matches("GET", "/users/@me/profile"));
   }

   #[test]
   fn only_account_edits_with_credentials_are_private() {
      for body in [
         r#"{"password":"a","new_password":"b"}"#,
         r#"{"username":"c","password":"a"}"#,
         r#"{"id":"1","token":"d"}"#,
      ] {
         assert!(private_edit("/users/@me", body.as_bytes()), "{body}");
      }
      assert!(!private_edit("/users/@me", br#"{"avatar":null,"banner":null}"#));
      assert!(!private_edit("/channels/1/webhooks", br#"{"token":"d"}"#));
   }

   #[test]
   fn hooks_never_see_credential_paths() {
      let permissions = Arc::new(Permissions::Declared(
         [Permission::DiscordRead, Permission::DiscordWrite].into(),
      ));
      let id = u64::MAX - 7;
      add_request_hook(
         id,
         "listener".to_owned(),
         RequestFilter::default(),
         Arc::clone(&permissions),
      );
      add_response_hook(
         id,
         "listener".to_owned(),
         RequestFilter::default(),
         permissions,
         Permission::DiscordRead,
      );
      for path in [
         "/auth/login",
         "/auth/mfa/totp",
         "/mfa/finish",
         "/oauth2/authorize?client_id=1",
         "/phone-verifications/verify",
         "/users/@me/delete",
         "/users/@me/disable",
         "/users/@me/email/verify-code",
         "/users/@me/mfa/totp/enable",
         "/users/@me/phone",
      ] {
         assert!(
            !matching_request_hooks("POST", path).contains(&id),
            "{path}"
         );
         assert!(
            !matching_response_hooks("POST", path).contains(&id),
            "{path}"
         );
      }
      assert!(matching_request_hooks("POST", "/channels/1/messages").contains(&id));
      assert!(matching_response_hooks("GET", "/users/@me").contains(&id));
      remove_request_hook(id);
      remove_response_hook(id);
   }
}

#[cfg(test)]
mod stream_tests {
   #[test]
   fn takes_only_stream_keys() {
      assert!(super::check_stream_key("guild:1:2:3").is_ok());
      assert!(super::check_stream_key("call:2:3").is_ok());
      for key in [
         "guild:1:2:",
         "guild:1:2",
         "call:2:3:4",
         "guild:1:2:x",
         "screen-handle:1",
         "",
      ] {
         assert!(super::check_stream_key(key).is_err(), "{key}");
      }
   }
}
