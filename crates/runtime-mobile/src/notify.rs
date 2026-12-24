//! Notifications for Spacebar accounts, which their servers never push.
//!
//! Phoenix leaves its gateway as the app leaves the screen, and only ever
//! connects one account. [`phoenix_spacebar::notify`] watches the others, and
//! this decides when, which the user picks as a [`Mode`]. What it finds goes
//! through Phoenix's own notifications ([`crate::push`]).

use std::{
   collections::{
      HashMap,
      HashSet,
   },
   fs,
   io,
   path::PathBuf,
   sync::{
      Arc,
      Mutex,
      MutexGuard,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
      mpsc::{
         self,
         Sender,
      },
   },
   thread,
   time::{
      Duration,
      Instant,
   },
};

use phoenix_spacebar::{
   notify::{
      self,
      Account,
      End,
      Follower,
      News,
      Platform,
      Push,
      Stream,
   },
   servers::{
      self,
      Kind,
   },
};
use phoenix_wire::Value;
use serde::{
   Deserialize,
   Serialize,
};

use crate::{
   alive,
   host::{
      self,
      Field,
      Method,
   },
   push,
   tls::Tls,
};

/// How the user wants to hear about messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
   Off,
   /// Look for new messages every now and then.
   Check,
   /// Keep a connection of our own while Phoenix has none.
   #[default]
   Stay,
}

impl Mode {
   pub const ALL: [Self; 3] = [Self::Stay, Self::Check, Self::Off];

   pub const fn label(self) -> &'static str {
      match self {
         Self::Stay => "Stay connected",
         Self::Check => "Check now and then",
         Self::Off => "Off",
      }
   }

   pub const fn description(self) -> &'static str {
      match self {
         Self::Stay => {
            "Messages show up right away. Android always shows a small Sunbird notification for \
             this, and it uses some battery."
         },
         Self::Check => {
            "Sunbird looks for new messages about every 15 minutes, sometimes later when your \
             phone is asleep. This barely uses any battery."
         },
         Self::Off => "You won't get notifications from your Spacebar servers.",
      }
   }
}

#[derive(Default, Serialize, Deserialize)]
struct Config {
   #[serde(default)]
   mode: Mode,
}

/// How long after Phoenix left an account it is watched. A server waits 10
/// seconds to show an account offline, and a new connection before that would
/// keep it online.
const LEFT: Duration = Duration::from_secs(12);
/// The start of the app is busy enough without this.
const SETTLE: Duration = Duration::from_secs(10);
/// Between attempts to connect, doubling up to the last.
const RETRY: Duration = Duration::from_secs(5);
const MOST_RETRY: Duration = Duration::from_secs(300);
/// A connection that held this long starts over with [`RETRY`].
const HELD: Duration = Duration::from_secs(120);
/// Longest a check may take.
const CHECK: Duration = Duration::from_secs(60);

#[derive(Default)]
struct State {
   mode:    Option<Mode>,
   /// Phoenix's own gateways to Spacebar servers.
   phoenix: HashMap<i32, (u64, Follower)>,
   /// When Phoenix last left each account.
   left:    HashMap<u64, Instant>,
   watched: HashMap<u64, Arc<Watch>>,
   /// Each account's token, as Phoenix's storage goes away with its screen.
   tokens:  HashMap<u64, String>,
   /// Accounts whose login ended, until Phoenix signs in to them again.
   ended:   HashSet<u64>,
   /// Whether the service that keeps the app running is on.
   alive:   bool,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
enum Task {
   Decide,
   /// Write the logins down.
   Remember,
}

/// Wakes the thread that decides what to watch.
static WAKER: OnceLock<Sender<Task>> = OnceLock::new();

fn with<R>(work: impl FnOnce(&mut State) -> R) -> R {
   let mut state = STATE.lock().unwrap_or_else(PoisonError::into_inner);
   work(state.get_or_insert_default())
}

fn config_file() -> PathBuf {
   phoenix_runtime::state().map_or_default(|state| state.home.join("notifications.json"))
}

pub fn mode() -> Mode {
   with(|state| {
      *state.mode.get_or_insert_with(|| {
         fs::read(config_file())
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Config>(&bytes).ok())
            .unwrap_or_default()
            .mode
      })
   })
}

pub fn set_mode(mode: Mode) {
   with(|state| state.mode = Some(mode));
   let file = config_file();
   let saved = serde_json::to_vec(&Config { mode }).unwrap_or_default();
   if let Err(err) = fs::write(&file, saved) {
      log::warn!("notifications: {}: {err}", file.display());
   }
   log::info!("notifications: now {mode:?}");
   if mode != Mode::Off {
      ask();
   }
   wake_to(Task::Remember);
}

/// Has Phoenix ask whether the app may show notifications, which Android wants
/// since 13. It does nothing once the user said so.
fn ask() {
   if let Err(err) = host::send(Method::PushRequestToken, &[], Vec::new()) {
      log::warn!("notifications: can't ask to show them: {err}");
   }
}

fn wake() {
   wake_to(Task::Decide);
}

fn wake_to(task: Task) {
   if let Some(waker) = WAKER.get() {
      let _ = waker.send(task);
   }
}

/// Starts deciding.
pub fn start() {
   let (sender, receiver) = mpsc::channel();
   if WAKER.set(sender).is_err() {
      return;
   }
   let started = thread::Builder::new()
      .name("sunbird-notify".to_owned())
      .spawn(move || {
         if let Err(err) = alive::listen() {
            log::warn!("notifications: no regular check: {err}");
         }
         recall();
         thread::sleep(SETTLE);
         if mode() != Mode::Off && !accounts().is_empty() && alive::visible() {
            ask();
         }
         loop {
            let next = decide();
            match receiver.recv_timeout(next) {
               Ok(Task::Remember) => remember(),
               Ok(Task::Decide) | Err(mpsc::RecvTimeoutError::Timeout) => {},
               Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
         }
      });
   if let Err(err) = started {
      log::warn!("notifications: no thread: {err}");
   }
}

/// Phoenix is about to connect `user` through `socket` with `token`, so nothing
/// else may hold that account from here on.
pub fn opens(socket: i32, user: u64, token: &str) {
   learn(user, Some(servers::undisguised(token).unwrap_or_else(|| token.to_owned())));
   let watch = with(|state| {
      state.phoenix.insert(socket, (user, Follower::default()));
      state.left.remove(&user);
      state.ended.remove(&user);
      state.watched.remove(&user)
   });
   if let Some(watch) = watch {
      watch.stop();
   }
}

/// Phoenix's gateway `socket` ended.
pub fn left(socket: i32) {
   let known = with(|state| {
      let (user, _) = state.phoenix.remove(&socket)?;
      state.left.insert(user, Instant::now());
      Some(user)
   });
   if known.is_some() {
      wake();
   }
}

/// What Phoenix's own gateway `socket` heard. In a call it stays connected in
/// the background, where Phoenix shows nothing itself.
pub fn heard(socket: i32, text: &[u8]) {
   if mode() == Mode::Off {
      return;
   }
   let news = with(|state| {
      state
         .phoenix
         .get_mut(&socket)
         .map_or(News::Nothing, |(_, follower)| follower.hear(text))
   });
   match news {
      News::Push(push) => show(push, true),
      News::Read(user, channel, message) => clear(user, channel, message),
      News::Nothing | News::Ready => {},
   }
}

/// Takes away the notifications of `channel`, which was read up to `message`
/// on another device.
fn clear(user: u64, channel: u64, message: u64) {
   show(
      Push {
         fields: vec![
            ("type", "CHANNEL_ACK".to_owned()),
            ("receiving_user_id", user.to_string()),
            ("channel_id", channel.to_string()),
            ("channel_ids", format!("[\"{channel}\"]")),
            ("message_id", message.to_string()),
         ],
         channel,
         message,
      },
      false,
   );
}

/// Shows `push`, on a thread of its own as Phoenix takes a moment. `only_away`
/// leaves out what Phoenix shows itself while it is on screen.
fn show(push: Push, only_away: bool) {
   static SHOWER: OnceLock<Sender<(Push, bool)>> = OnceLock::new();
   let shower = SHOWER.get_or_init(|| {
      let (sender, receiver) = mpsc::channel::<(Push, bool)>();
      let started = thread::Builder::new()
         .name("sunbird-push".to_owned())
         .spawn(move || {
            for (push, only_away) in receiver {
               if only_away && alive::visible() {
                  continue;
               }
               if let Err(err) = push::hand(&push.fields, notify::made(push.message)) {
                  log::warn!("notifications: Phoenix did not take one: {err}");
               }
            }
         });
      if let Err(err) = started {
         log::warn!("notifications: no thread: {err}");
      }
      sender
   });
   let _ = shower.send((push, only_away));
}

/// One watched account.
struct Watch {
   user:    u64,
   stopped: AtomicBool,
   line:    Mutex<Option<Tls>>,
}

impl Watch {
   fn new(user: u64) -> Arc<Self> {
      Arc::new(Self {
         user,
         stopped: AtomicBool::new(false),
         line: Mutex::new(None),
      })
   }

   fn line(&self) -> MutexGuard<'_, Option<Tls>> {
      self.line.lock().unwrap_or_else(PoisonError::into_inner)
   }

   /// Ends the connection before it returns.
   fn stop(&self) {
      self.stopped.store(true, Ordering::Release);
      let line = self.line().take();
      if let Some(line) = line {
         line.close();
      }
   }
}

impl Platform for Watch {
   fn connect(&self, host: &str, port: u16) -> io::Result<Box<dyn Stream>> {
      let line = Tls::connect(host, port)?;
      let mut held = self.line();
      if !self.wanted() {
         line.close();
         return Err(io::Error::other("stopped"));
      }
      *held = Some(line.clone());
      drop(held);
      Ok(Box::new(line))
   }

   fn show(&self, push: Push) {
      if self.wanted() {
         show(push, false);
      }
   }

   fn read(&self, user: u64, channel: u64, message: u64) {
      if self.wanted() {
         clear(user, channel, message);
      }
   }

   fn wanted(&self) -> bool {
      !self.stopped.load(Ordering::Acquire)
   }
}

/// Every account this can look after. It speaks Spacebar's protocol, so none
/// on Fluxer.
pub fn accounts() -> Vec<u64> {
   let routes = servers::routes();
   routes
      .linked()
      .iter()
      .map(|(user, _)| *user)
      .filter(|user| routes.fluxer_home(*user).is_none())
      .collect()
}

/// `user` with its login, or `None` when Phoenix isn't signed in to it.
fn account(user: u64) -> Option<Account> {
   let server = servers::routes().of_user(user).filter(|server| server.kind == Kind::Spacebar)?.clone();
   if let Some(token) = with(|state| state.tokens.get(&user).cloned()) {
      return Some(Account {
         user,
         token,
         server,
      });
   }
   let args = [
      (Field::Key, Value::Str(format!("{user}:token"))),
      (Field::Secure, Value::Bool(true)),
   ];
   // The error names the call and never what it answered.
   let saved = host::read(Method::StorageGet, &args)
      .inspect_err(|err| log::warn!("notifications: a login: {err}"))
      .ok()?;
   let saved = String::from_utf8(saved).ok().filter(|saved| !saved.is_empty())?;
   let token = servers::undisguised(&saved).unwrap_or(saved);
   learn(user, Some(token.clone()));
   Some(Account {
      user,
      token,
      server,
   })
}

/// Accounts to look after: every Spacebar one Phoenix isn't connected to.
fn alone(state: &State) -> Vec<u64> {
   let connected = state.phoenix.values().map(|(user, _)| *user).collect::<HashSet<_>>();
   accounts()
      .into_iter()
      .filter(|user| !connected.contains(user) && !state.ended.contains(user))
      .collect()
}

/// Watches what should be watched, stops the rest, and says when to look
/// again.
fn decide() -> Duration {
   const LATER: Duration = Duration::from_secs(600);
   let mode = mode();
   schedule(mode);
   if mode != Mode::Stay {
      let (watched, alive) = with(|state| {
         (std::mem::take(&mut state.watched), std::mem::take(&mut state.alive))
      });
      for watch in watched.values() {
         watch.stop();
      }
      if alive && let Err(err) = alive::leave() {
         log::warn!("notifications: the app still stays running: {err}");
      }
      return LATER;
   }
   let mut next = LATER;
   let users = with(|state| {
      let mut users = alone(state);
      users.retain(|user| {
         if state.watched.contains_key(user) {
            return false;
         }
         let wait = state
            .left
            .get(user)
            .map_or(Duration::ZERO, |left| LEFT.saturating_sub(left.elapsed()));
         if !wait.is_zero() {
            next = next.min(wait);
         }
         wait.is_zero()
      });
      users
   });
   for user in users {
      let watch = Watch::new(user);
      with(|state| state.watched.insert(user, Arc::clone(&watch)));
      let started = thread::Builder::new()
         .name("sunbird-watch".to_owned())
         .spawn(move || follow(&watch));
      if let Err(err) = started {
         log::warn!("notifications: no thread: {err}");
         with(|state| state.watched.remove(&user));
      }
   }
   let any = with(|state| !accounts().is_empty() && !state.alive);
   if any {
      match alive::stay() {
         Ok(()) => {
            log::info!("notifications: the app stays running");
            with(|state| state.alive = true);
         },
         Err(err) => log::warn!("notifications: the app can't stay running: {err}"),
      }
   }
   next
}

/// Keeps `watch`'s account connected until it is stopped or signed out.
fn follow(watch: &Arc<Watch>) {
   let mut retry = RETRY;
   while watch.wanted() {
      let Some(account) = account(watch.user) else {
         // Signed out, or Phoenix's storage isn't there yet.
         pause(watch, MOST_RETRY);
         continue;
      };
      let begun = Instant::now();
      let end = notify::watch(&account, true, watch.as_ref());
      drop(account);
      watch.line().take();
      match end {
         End::Done | End::Stopped => break,
         End::SignedOut => {
            log::info!("notifications: an account's login ended");
            learn(watch.user, None);
            with(|state| state.ended.insert(watch.user));
            break;
         },
         End::Lost(why) => log::info!("notifications: connection lost: {why}"),
      }
      if begun.elapsed() >= HELD {
         retry = RETRY;
      }
      pause(watch, retry);
      retry = (retry * 2).min(MOST_RETRY);
   }
   notify::save();
   with(|state| {
      if state
         .watched
         .get(&watch.user)
         .is_some_and(|current| Arc::ptr_eq(current, watch))
      {
         state.watched.remove(&watch.user);
      }
   });
}

/// Waits `time`, less when `watch` stops meanwhile.
fn pause(watch: &Watch, time: Duration) {
   let until = Instant::now() + time;
   while watch.wanted() && Instant::now() < until {
      thread::sleep(Duration::from_millis(500).min(until.saturating_duration_since(Instant::now())));
   }
}

/// Has Android wake the app now and then, or not. That also brings back a
/// connection which ended along with the app.
fn schedule(mode: Mode) {
   static ASKED: Mutex<Option<bool>> = Mutex::new(None);
   let on = mode != Mode::Off && !accounts().is_empty();
   let mut asked = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
   if *asked == Some(on) {
      return;
   }
   match alive::check_often(on) {
      Ok(()) => *asked = Some(on),
      Err(err) => log::warn!("notifications: no regular check: {err}"),
   }
}

/// The logins kept for when the app runs without its screen, as Phoenix's
/// storage isn't there then.
fn logins_file() -> PathBuf {
   phoenix_runtime::state().map_or_default(|state| state.home.join("logins"))
}

/// Reads them into `tokens`. Nothing here may say what they hold.
fn recall() {
   let Ok(sealed) = fs::read(logins_file()) else {
      return;
   };
   let known = alive::vault(&sealed, false)
      .inspect_err(|err| log::warn!("notifications: the logins don't open: {err}"))
      .ok()
      .and_then(|plain| serde_json::from_slice::<HashMap<u64, String>>(&plain).ok())
      .unwrap_or_default();
   with(|state| {
      for (user, token) in known {
         state.tokens.entry(user).or_insert(token);
      }
   });
}

/// Writes down `tokens`, or forgets them all when notifications are off.
fn remember() {
   let file = logins_file();
   if mode() == Mode::Off {
      let _ = fs::remove_file(file);
      return;
   }
   let plain = with(|state| serde_json::to_vec(&state.tokens).unwrap_or_default());
   let saved = alive::vault(&plain, true).and_then(|sealed| {
      let next = file.with_extension("new");
      fs::write(&next, sealed)
         .and_then(|()| fs::rename(&next, &file))
         .map_err(|err| err.to_string())
   });
   if let Err(err) = saved {
      log::warn!("notifications: the logins were not kept: {err}");
   }
}

/// Keeps `token` for `user`, or forgets it.
fn learn(user: u64, token: Option<String>) {
   let changed = with(|state| {
      match token {
         Some(token) => state.tokens.insert(user, token.clone()) != Some(token),
         None => state.tokens.remove(&user).is_some(),
      }
   });
   if changed {
      wake_to(Task::Remember);
   }
}

/// Android gave the app a moment in the background: looks through every
/// account nothing is connected to.
///
/// With [`Mode::Stay`] the watches are only waited for, since they start as
/// Sunbird does.
pub fn check() {
   log::info!("notifications: Android woke the app to look for messages");
   match mode() {
      Mode::Off => return,
      Mode::Stay => {
         wake();
         thread::sleep(CHECK);
         return;
      },
      Mode::Check => {},
   }
   let users = with(|state| alone(state));
   let checks = users
      .into_iter()
      .filter_map(|user| {
         let watch = Watch::new(user);
         let running = Arc::clone(&watch);
         let started = thread::Builder::new()
            .name("sunbird-check".to_owned())
            .spawn(move || {
               let end = account(user).map(|account| notify::watch(&account, false, running.as_ref()));
               if let Some(End::Lost(why)) = end {
                  log::info!("notifications: a check failed: {why}");
               }
            });
         started.ok().map(|thread| (watch, thread))
      })
      .collect::<Vec<_>>();
   log::info!("notifications: checking {} accounts", checks.len());
   let until = Instant::now() + CHECK;
   for (watch, running) in checks {
      while !running.is_finished() && Instant::now() < until {
         thread::sleep(Duration::from_millis(100));
      }
      watch.stop();
   }
}
