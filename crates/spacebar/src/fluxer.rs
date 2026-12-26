//! Fluxer accounts: carries what [`phoenix_fluxer`] translates.
//!
//! Phoenix's requests for a Fluxer account never leave. Sunbird asks Fluxer
//! itself, under its own name, and answers Phoenix with what comes back. The
//! platforms call [`claim`] once their hooks are done with a request.

use std::{
   collections::{
      BTreeMap,
      BTreeSet,
   },
   sync::{
      Arc,
      Condvar,
      Mutex,
      OnceLock,
      PoisonError,
   },
   task::Waker,
   thread,
   time::{
      Duration,
      Instant,
   },
};

use phoenix_fluxer::{
   Api,
   Call,
   Told,
   convert::message::waiting_upload,
   discovery::{
      self,
      Instance,
   },
   errors,
   gateway,
   login::{
      self,
      Handoff,
      Outcome,
   },
   media,
   rest,
   state,
};
pub use phoenix_fluxer::{
   films,
   gateway::{
      Link,
      QUERY,
   },
   voice::key_of as call_key,
};
use phoenix_runtime::fetch::{
   Request,
   Response,
};
use serde_json::Value;

use crate::{
   answers::Answer,
   servers::{
      self,
      FluxerAsk,
      Identity,
      Kind,
      Server,
   },
};

#[cfg(windows)]
const SYSTEM: &str = "Windows NT 10.0; Win64; x64";
#[cfg(target_os = "android")]
const SYSTEM: &str = "Linux; Android";
#[cfg(target_os = "ios")]
const SYSTEM: &str = "iPhone; CPU iPhone OS like Mac OS X";
#[cfg(not(any(windows, target_os = "android", target_os = "ios")))]
const SYSTEM: &str = "X11; Linux x86_64";

/// What Sunbird calls itself to Fluxer, whose sign-in page shows it.
#[must_use]
pub fn agent() -> String {
   format!("Sunbird/{} ({SYSTEM})", env!("CARGO_PKG_VERSION"))
}

/// What Phoenix knows of besides the usual, as Fluxer leaves it out otherwise.
const FEATURES: &str = "channel_threads,stage_channels,polls";

/// The longest rate limit that is waited out, and how often.
const PATIENCE: f64 = 15.0;
const TRIES: u32 = 3;

/// Fluxer's API at one server, as one account or nobody.
struct Wire {
   base:  String,
   token: Option<String>,
}

impl Wire {
   fn send(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Told, String> {
      let mut headers = vec![
         ("Accept".to_owned(), "application/json".to_owned()),
         ("User-Agent".to_owned(), agent()),
         ("X-Fluxer-Features".to_owned(), FEATURES.to_owned()),
      ];
      if body.is_some() {
         headers.push(("Content-Type".to_owned(), "application/json".to_owned()));
      }
      if let Some(token) = &self.token {
         headers.push(("Authorization".to_owned(), token.clone()));
      }
      let host = crate::host().ok_or("nothing to send with")?;
      let answer = (host.fetch)(&Request {
         url: format!("{}{path}", self.base),
         method: method.to_owned(),
         headers,
         body: body.map(|body| body.to_string().into_bytes()),
         follow_redirects: false,
      })
      .map_err(|err| err.to_string())?;
      Ok(Told {
         status: u16::try_from(answer.status).unwrap_or(500),
         body:   serde_json::from_slice(&answer.body).unwrap_or(Value::Null),
      })
   }
}

/// Where Phoenix's uploads of big files go, see [`takes_uploads`].
static RELAY: OnceLock<fn() -> Option<String>> = OnceLock::new();

/// Sets where the platform takes in files that Fluxer wants in parts. It hands
/// them to [`upload`] with the name that followed that address.
pub fn takes_uploads(at: fn() -> Option<String>) {
   let _ = RELAY.set(at);
}

/// Sends the file `name`, of which `next` gives as many bytes as it is asked
/// for, on to Fluxer. Gives the status for Phoenix.
pub fn upload(name: &str, length: usize, next: impl FnMut(usize) -> Option<Vec<u8>>) -> u16 {
   let Some(held) = waiting_upload(name) else {
      return 404;
   };
   let Some((base, token)) = sessions().get(&held.user).cloned() else {
      return 401;
   };
   let wire = Wire {
      base,
      token: Some(token),
   };
   let status = held.send(&wire, length, next, |url, part, kind| {
      let host = crate::host().ok_or("nothing to send with")?;
      let answer = (host.fetch)(&Request {
         url:              url.to_owned(),
         method:           "PUT".to_owned(),
         headers:          vec![
            ("Content-Type".to_owned(), kind.to_owned()),
            ("User-Agent".to_owned(), agent()),
         ],
         body:             Some(part.to_vec()),
         follow_redirects: false,
      })
      .map_err(|err| err.to_string())?;
      Ok(u16::try_from(answer.status).unwrap_or(500))
   });
   log::info!("fluxer: a file of {length} bytes went out in parts and was answered with {status}");
   status
}

/// Whether `user` has Fluxer's paid perks.
#[must_use]
pub fn paid(user: u64) -> bool {
   phoenix_fluxer::convert::user::paid(&state::account(user).state().me).unwrap_or(false)
}

/// The largest file and longest message that `server` takes from an account.
#[must_use]
pub fn limits(server: &Server, paid: bool) -> Option<(u64, u32)> {
   listed(server.origin.as_deref()?).map(|list| discovery::limits(&list, paid))
}

impl Api for Wire {
   fn ask(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Told, String> {
      for _ in 1..TRIES {
         let told = self.send(method, path, body)?;
         let wait = told.body.get("retry_after").and_then(Value::as_f64).unwrap_or(1.0);
         if told.status != 429 || !(0.0..=PATIENCE).contains(&wait) {
            return Ok(told);
         }
         thread::sleep(Duration::from_secs_f64(wait + 0.1));
      }
      self.send(method, path, body)
   }

   fn upload_relay(&self) -> Option<String> {
      RELAY.get()?()
   }
}

/// One of Phoenix's requests that Fluxer has to answer.
pub struct Claim {
   ask:  FluxerAsk,
   call: Call,
}

/// The API and real token of each account that asked for something since the
/// start. Never logged or saved.
static SESSIONS: Mutex<BTreeMap<u64, (String, String)>> = Mutex::new(BTreeMap::new());

fn sessions() -> std::sync::MutexGuard<'static, BTreeMap<u64, (String, String)>> {
   SESSIONS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Has `server` sign the links to `files` again.
#[must_use]
pub fn signed_again(server: &Server, files: &[String]) -> Option<Vec<u8>> {
   let asked = serde_json::json!({ "attachment_urls": files });
   ask_as_any(server, "/attachments/refresh-urls", &asked).map(|told| told.to_string().into_bytes())
}

/// Posts `asked` to `server` as any account on it, the one on screen first.
fn ask_as_any(server: &Server, path: &str, asked: &Value) -> Option<Value> {
   let mut accounts: Vec<_> = sessions()
      .iter()
      .filter(|(_, (api, _))| *api == server.api)
      .map(|(user, (_, token))| (*user, token.clone()))
      .collect();
   let viewing = servers::viewing();
   accounts.sort_by_key(|(user, _)| viewing != Some(Identity::Fluxer(*user)));
   for (user, token) in accounts {
      let wire = Wire {
         base:  server.api.clone(),
         token: Some(token),
      };
      match wire.ask("POST", path, Some(asked)) {
         Ok(told) if told.ok() => return Some(told.body),
         Ok(told) => {
            log::warn!("fluxer: POST {path} was answered with {}", told.status);
            if told.status != 401 {
               return None;
            }
            sessions().remove(&user);
         },
         Err(err) => {
            log::warn!("fluxer: POST {path}: {err}");
            return None;
         },
      }
   }
   None
}

/// Whether the MP4 for the video at `url` is being looked up, which this
/// starts. `waker` hears of the end, and [`films::mp4`] has it then.
#[must_use]
pub fn finds_mp4(url: &str, waker: &Waker) -> bool {
   /// Whether a thread does that already.
   static LOOKING: Mutex<bool> = Mutex::new(false);
   /// How long it waits for more, as Fluxer takes many at once but not often.
   const GATHER: Duration = Duration::from_millis(60);
   if !films::ask(url) {
      return false;
   }
   let lock = || LOOKING.lock().unwrap_or_else(PoisonError::into_inner);
   if std::mem::replace(&mut *lock(), true) {
      return true;
   }
   let waker = waker.clone();
   let looks = move || {
      loop {
         thread::sleep(GATHER);
         let mut looking = lock();
         let wanted = films::waiting();
         *looking = !wanted.is_empty();
         drop(looking);
         if wanted.is_empty() {
            break;
         }
         look_up(&wanted);
         waker.wake_by_ref();
      }
   };
   if let Err(err) = thread::Builder::new().name("sunbird-fluxer-films".to_owned()).spawn(looks) {
      log::warn!("fluxer: {err}");
      *lock() = false;
      return false;
   }
   true
}

/// Asks each server about its videos in `wanted`, which come with their pages.
fn look_up(wanted: &[(String, String)]) {
   /// How many Fluxer takes at once.
   const MOST: usize = 200;
   let mut by_host: BTreeMap<&str, Vec<(String, String)>> = BTreeMap::new();
   for film in wanted {
      by_host.entry(crate::page::host(&film.0)).or_default().push(film.clone());
   }
   for (host, all) in by_host {
      let server = crate::links::server_of(host).filter(|server| server.kind == Kind::Fluxer);
      for some in all.chunks(MOST) {
         let pages: Vec<&str> = some.iter().map(|(_, page)| page.as_str()).collect();
         let asked = serde_json::json!({ "urls": pages });
         let told = server.as_ref().and_then(|server| ask_as_any(server, "/users/@me/favorite-gifs/resolve", &asked));
         films::answered(some, told.as_ref());
      }
   }
}

fn authorization(headers: &[(String, String)]) -> Option<&str> {
   headers
      .iter()
      .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
      .map(|(_, value)| value.as_str())
}

/// The request as one for Fluxer, `None` for any other server's.
#[must_use]
pub fn claim(method: &str, url: &str, headers: &[(String, String)], body: &[u8]) -> Option<Claim> {
   let ask = servers::fluxer_ask(method, url, authorization(headers))?;
   refresh(&ask.key, &ask.server);
   if let Some((user, token)) = &ask.account {
      signed_in(*user);
      sessions().insert(*user, (ask.server.api.clone(), token.clone()));
   }
   Some(Claim {
      call: Call::of(method, &ask.rest, body),
      ask,
   })
}

/// `method path` without its ids, names and codes.
fn described(call: &Call) -> String {
   let parts = call.parts().into_iter().map(|part| {
      if part.bytes().all(|byte| byte.is_ascii_lowercase() || b"-@".contains(&byte)) { part } else { "*" }
   });
   format!("{} /{}", call.method, parts.collect::<Vec<_>>().join("/"))
}

impl Claim {
   /// Asks Fluxer, which takes as long as it does.
   #[must_use]
   pub fn serve(self) -> Answer {
      let what = described(&self.call);
      let answer = match &self.ask.account {
         Some((user, token)) => {
            let wire = Wire {
               base:  self.ask.server.api.clone(),
               token: Some(token.clone()),
            };
            if let Some(channel) = opens(&self.call)
               && servers::viewing() == Some(Identity::Fluxer(*user))
            {
               gateway::opened(*user, channel);
            }
            let answer = rest::serve(&wire, &state::account(*user), &self.call);
            if answer.status == 401 || self.call.path == "/auth/logout" {
               sessions().remove(user);
            }
            answer
         },
         None if self.call.method == "POST" && self.call.path == "/auth/login" => sign_in(&self),
         None => rest::signed_out(&self.call),
      };
      if answer.status >= 400 {
         log::info!("fluxer: {what} was answered with {}", answer.status);
      }
      Answer {
         status: answer.status,
         body:   if answer.body.is_null() { Vec::new() } else { answer.body.to_string().into_bytes() },
      }
   }

   /// The same as a plain response, for requests that aren't Phoenix's.
   #[must_use]
   pub fn respond(self) -> Response {
      let answer = self.serve();
      Response {
         status:  i32::from(answer.status),
         headers: vec![("content-type".to_owned(), "application/json".to_owned())],
         body:    answer.body,
      }
   }
}

/// The connection of `user` between Phoenix and Fluxer. Phoenix connects again
/// at `relay`, and `say` sends Fluxer a frame. It must not keep the connection
/// itself alive.
#[must_use]
pub fn link(user: u64, relay: &str, say: impl Fn(Vec<u8>) + Send + Sync + 'static) -> Link {
   let link = Link::new(state::account(user), relay);
   link.sends_with(say);
   link.tells_with(phoenix_runtime::toast);
   link
}

/// Until when Fluxer wants no more connections of an account.
static RESTING: Mutex<BTreeMap<u64, Instant>> = Mutex::new(BTreeMap::new());

/// Keeps `user` from connecting again for `wait`.
pub fn rest_for(user: u64, wait: Duration) {
   RESTING.lock().unwrap_or_else(PoisonError::into_inner).insert(user, Instant::now() + wait);
}

/// How long `user` still has to wait before connecting.
#[must_use]
pub fn rests(user: u64) -> Duration {
   RESTING
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .get(&user)
      .map_or(Duration::ZERO, |until| until.saturating_duration_since(Instant::now()))
}

/// The channel `call` shows is on screen, when it asks for its messages or
/// types in it.
fn opens(call: &Call) -> Option<u64> {
   let parts = call.parts();
   match (call.method.as_str(), parts.as_slice()) {
      ("GET", ["channels", channel, "messages"]) | ("POST", ["channels", channel, "typing"]) => channel.parse().ok(),
      _ => None,
   }
}

/// `payload` with the real `token` in it, when it holds one.
#[must_use]
pub fn with_token(payload: &[u8], token: &str) -> Option<Vec<u8>> {
   let mut value = serde_json::from_slice::<Value>(payload).ok()?;
   if !matches!(value.get("op").and_then(Value::as_u64), Some(2 | 6)) {
      return None;
   }
   *value.get_mut("d")?.get_mut("token")? = Value::from(token);
   serde_json::to_vec(&value).ok()
}

/// `server` as Fluxer's crate knows one.
#[must_use]
pub fn instance(server: &Server) -> Instance {
   let site = server.origin.clone().unwrap_or_default();
   Instance {
      name:       server.name.clone().unwrap_or_default(),
      api:        server.api.clone(),
      gateway:    server.gateway.clone(),
      media:      server.cdn.clone().unwrap_or_default(),
      static_cdn: server.statics.clone().unwrap_or_else(|| site.clone()),
      webapp:     site,
   }
}

fn server(instance: Instance) -> Server {
   Server {
      name:    Some(instance.name).filter(|name| !name.is_empty()),
      api:     instance.api,
      gateway: instance.gateway,
      origin:  Some(instance.webapp),
      cdn:     Some(instance.media),
      media:   None,
      kind:    Kind::Fluxer,
      statics: Some(instance.static_cdn),
      edited:  false,
   }
}

/// What the Fluxer server at `origin` says about itself.
fn listed(origin: &str) -> Option<Value> {
   let answer = (crate::host()?.fetch)(&Request {
      url:              discovery::address(origin),
      method:           "GET".to_owned(),
      headers:          vec![
         ("Accept".to_owned(), "application/json".to_owned()),
         ("User-Agent".to_owned(), agent()),
      ],
      body:             None,
      follow_redirects: true,
   })
   .ok()?;
   (200..300).contains(&answer.status).then(|| serde_json::from_slice(&answer.body).ok())?
}

/// What it says its addresses are.
#[must_use]
pub fn discover(origin: &str) -> Option<Server> {
   discovery::read(&listed(origin)?).map(server)
}

/// Whether `host` has some Fluxer server's pictures and files.
#[must_use]
pub fn has_media(host: &str) -> bool {
   servers::routes().servers().any(|(_, server)| {
      server.kind == Kind::Fluxer
         && [&server.cdn, &server.statics].into_iter().flatten().any(|url| crate::page::host(url) == host)
   })
}

/// The picture or file at `url` on a Fluxer server's own host, by the address
/// that server knows it by. `None` for any other host.
#[must_use]
pub fn own_media(url: &str) -> Option<String> {
   let routes = servers::routes();
   let instance = routes
      .servers()
      .filter(|(_, server)| server.kind == Kind::Fluxer)
      .map(|(_, server)| instance(server))
      .find(|instance| media::is_own(url, instance))?;
   Some(media::on_server(url, &instance).unwrap_or_else(|| media::tidied(url)))
}

/// Asks the server once a start whether its addresses are still the same.
fn refresh(key: &str, known: &Server) {
   static ASKED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
   if known.edited || !ASKED.lock().unwrap_or_else(PoisonError::into_inner).insert(key.to_owned()) {
      return;
   }
   let (key, known) = (key.to_owned(), known.clone());
   let asks = move || {
      let Some(found) = known.origin.as_deref().and_then(discover) else {
         return;
      };
      let found = Server {
         name: known.name.clone(),
         ..found
      };
      if found == known {
         return;
      }
      log::info!("fluxer: {key} has new addresses, the API is at {}", crate::page::host(&found.api));
      let saved = servers::update(|config| {
         if servers::is_builtin(&key) {
            config.moved.insert(key.clone(), found);
         } else if let Some(held) = config.custom.get_mut(&key) {
            *held = found;
         }
      });
      if let Err(err) = saved {
         log::warn!("fluxer: {err}");
      }
   };
   if let Err(err) = thread::Builder::new().name("sunbird-fluxer-find".to_owned()).spawn(asks) {
      log::warn!("fluxer: {err}");
   }
}

/// How long a finished sign-in is kept for Phoenix, which may have stopped
/// waiting for it.
const KEPT: Duration = Duration::from_secs(120);
/// How often Fluxer is asked whether the person is done.
const EVERY: Duration = Duration::from_secs(2);

/// A sign-in in the browser.
struct Signing {
   server: String,
   code:   String,
   page:   String,
   state:  Mutex<Signed>,
   done:   Condvar,
}

enum Signed {
   Waiting,
   In { user: u64, token: String, at: Instant },
   Not(String),
}

static SIGNING: Mutex<Option<Arc<Signing>>> = Mutex::new(None);

fn signing() -> std::sync::MutexGuard<'static, Option<Arc<Signing>>> {
   SIGNING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The code of the sign-in that waits in the browser, which the person
/// compares with the one there.
#[must_use]
pub fn code() -> Option<String> {
   let signing = signing().clone()?;
   let waits = matches!(*signing.state.lock().unwrap_or_else(PoisonError::into_inner), Signed::Waiting);
   waits.then(|| signing.code.clone())
}

/// Whether new logins go to a Fluxer server, which needs no email or password.
#[must_use]
pub fn chosen() -> bool {
   servers::routes().login().is_some_and(|server| server.kind == Kind::Fluxer)
}

/// `user` made a request, so Phoenix has its login.
fn signed_in(user: u64) {
   let mut held = signing();
   let took = held.as_ref().is_some_and(|signing| {
      matches!(*signing.state.lock().unwrap_or_else(PoisonError::into_inner), Signed::In { user: who, .. } if who == user)
   });
   if took {
      *held = None;
   }
}

impl Signing {
   /// Asks until the person is done, on a thread of its own.
   fn follow(self: &Arc<Self>, wire: Wire, handoff: Handoff) {
      let signing = self.clone();
      let asks = move || {
         let ends = Instant::now() + Duration::from_secs(handoff.lasts);
         let mut failed = 0;
         let end = loop {
            thread::sleep(EVERY);
            match login::check(&wire, &handoff) {
               Ok(Outcome::Waiting) => failed = 0,
               Ok(Outcome::Done { user, token }) => {
                  break Signed::In {
                     user,
                     token,
                     at: Instant::now(),
                  };
               },
               Ok(Outcome::Denied) => break Signed::Not("You cancelled the sign-in in your browser.".to_owned()),
               Ok(Outcome::Expired) => break Signed::Not(LATE.to_owned()),
               Err(err) if failed >= 3 => break Signed::Not(err),
               Err(_) => failed += 1,
            }
            if Instant::now() >= ends {
               break Signed::Not(LATE.to_owned());
            }
         };
         log::info!("fluxer: the sign-in in the browser {}", if matches!(end, Signed::In { .. }) { "worked" } else { "ended" });
         *signing.state.lock().unwrap_or_else(PoisonError::into_inner) = end;
         signing.done.notify_all();
      };
      if let Err(err) = thread::Builder::new().name("sunbird-fluxer-login".to_owned()).spawn(asks) {
         log::warn!("fluxer: {err}");
         *self.state.lock().unwrap_or_else(PoisonError::into_inner) = Signed::Not(TRY_AGAIN.to_owned());
      }
   }

   /// Waits for the end. A finished sign-in stays, as Phoenix may not get this
   /// answer.
   fn wait(&self) -> Result<(u64, String), String> {
      let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
      let state = self
         .done
         .wait_while(state, |state| matches!(state, Signed::Waiting))
         .unwrap_or_else(PoisonError::into_inner);
      match &*state {
         Signed::In { user, token, .. } => Ok((*user, token.clone())),
         Signed::Not(why) => Err(why.clone()),
         Signed::Waiting => Err(TRY_AGAIN.to_owned()),
      }
   }

   /// Whether another login can still use it.
   fn usable(&self, server: &str) -> bool {
      self.server == server
         && match *self.state.lock().unwrap_or_else(PoisonError::into_inner) {
            Signed::Waiting => true,
            Signed::In { at, .. } => at.elapsed() < KEPT,
            Signed::Not(_) => false,
         }
   }
}

const TRY_AGAIN: &str = "Something went wrong. Try again in a bit.";
const LATE: &str = "The sign-in in your browser wasn't confirmed in time. Press Log In to try again.";

/// The sign-in that already waits, or a new one, with its page opened.
fn begin(ask: &FluxerAsk) -> Result<Arc<Signing>, String> {
   /// One login at a time. The page reads [`SIGNING`] as it draws, so that is
   /// never held while Fluxer is asked.
   static STARTING: Mutex<()> = Mutex::new(());
   let _starting = STARTING.lock().unwrap_or_else(PoisonError::into_inner);
   let held = signing().clone();
   if let Some(signing) = held.filter(|signing| signing.usable(&ask.key)) {
      // pressing Log In again brings back a page that was closed.
      if matches!(*signing.state.lock().unwrap_or_else(PoisonError::into_inner), Signed::Waiting)
         && let Some(host) = crate::host()
      {
         (host.open)(&signing.page);
      }
      return Ok(signing);
   }
   let wire = Wire {
      base:  ask.server.api.clone(),
      token: None,
   };
   let site = ask.server.origin.as_deref().unwrap_or_default();
   let handoff = login::start(&wire, site)?;
   let signing = Arc::new(Signing {
      server: ask.key.clone(),
      code:   handoff.code.clone(),
      page:   handoff.page.clone(),
      state:  Mutex::new(Signed::Waiting),
      done:   Condvar::new(),
   });
   if let Some(host) = crate::host() {
      (host.open)(&handoff.page);
   }
   log::info!("fluxer: signing in through the browser");
   *self::signing() = Some(signing.clone());
   signing.follow(wire, handoff);
   Ok(signing)
}

/// Whose `token` this is, for one that was pasted.
fn whose(server: &Server, token: &str) -> Result<(u64, String), String> {
   let wire = Wire {
      base:  server.api.clone(),
      token: Some(token.to_owned()),
   };
   let told = wire.ask("GET", "/users/@me", None).map_err(|_| TRY_AGAIN.to_owned())?;
   match told.body.get("id").and_then(Value::as_str).and_then(|id| id.parse().ok()) {
      Some(user) if told.ok() => Ok((user, token.to_owned())),
      _ => Err("Fluxer didn't accept this token. Check it and try again.".to_owned()),
   }
}

/// Whether a login form holds a Fluxer token as its email.
pub(crate) fn is_pasted(body: &[u8]) -> bool {
   serde_json::from_slice::<Value>(body)
      .ok()
      .and_then(|form| form.get("login")?.as_str().map(|typed| login::is_token(typed.trim())))
      .unwrap_or(false)
}

fn sign_in(claim: &Claim) -> phoenix_fluxer::Answer {
   let typed = claim.call.body.get("login").and_then(Value::as_str).unwrap_or_default().trim();
   let signed = if login::is_token(typed) {
      whose(&claim.ask.server, typed)
   } else {
      begin(&claim.ask).and_then(|signing| signing.wait())
   };
   let signed = signed.and_then(|(user, token)| {
      let same = |other| format!("This account has the same ID as yours on {other}, so Sunbird can't tell them apart.");
      servers::linked_elsewhere(user, &claim.ask.key).map(same).map_or(Ok((user, token)), Err)
   });
   match signed {
      Ok((user, token)) => {
         let token = servers::disguise_fluxer(user, &token);
         servers::record_login(&token, &claim.ask.key);
         phoenix_fluxer::Answer::of(200, login::answer(user, &token))
      },
      Err(why) => phoenix_fluxer::Answer::of(400, errors::login(&why)),
   }
}

#[cfg(test)]
mod tests {
   use phoenix_fluxer::Call;

   use super::{instance, opens, server, with_token};
   use crate::servers::{Kind, Server};

   #[test]
   fn puts_the_token_into_logins_only() {
      let identify = with_token(br#"{"op":2,"d":{"token":"a.b.c","properties":{}}}"#, "flx_x").unwrap();
      assert!(String::from_utf8(identify).unwrap().contains(r#""token":"flx_x""#));
      assert!(with_token(br#"{"op":1,"d":5}"#, "flx_x").is_none());
      assert!(with_token(br#"{"op":8,"d":{"token":"a"}}"#, "flx_x").is_none());
   }

   #[test]
   fn knows_what_opens_a_channel() {
      let opened = |method, rest| opens(&Call::of(method, rest, b""));
      assert_eq!(opened("GET", "/channels/12/messages?limit=50"), Some(12));
      assert_eq!(opened("POST", "/channels/12/typing"), Some(12));
      assert_eq!(opened("POST", "/channels/12/messages"), None);
      assert_eq!(opened("GET", "/channels/12/messages/pins"), None);
   }

   #[test]
   fn servers_and_instances_match() {
      let known = Server {
         name:    Some("Mine".to_owned()),
         api:     "https://chat.example.test/api/v1".to_owned(),
         gateway: "wss://chat.example.test/gateway".to_owned(),
         origin:  Some("https://chat.example.test".to_owned()),
         cdn:     Some("https://chat.example.test/media".to_owned()),
         media:   None,
         kind:    Kind::Fluxer,
         statics: Some("https://chat.example.test/static".to_owned()),
         edited:  false,
      };
      assert_eq!(server(instance(&known)), known);
   }
}
