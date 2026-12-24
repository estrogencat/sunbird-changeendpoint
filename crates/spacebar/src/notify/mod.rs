//! Notices messages for accounts while Phoenix isn't connected, since Spacebar
//! servers have no push. [`watch`] follows one account over a connection of its
//! own, and the platform shows what it finds.
//!
//! A Spacebar server ties a connection to the login and not to itself: closing
//! one ends the calls of any other with the same token. So there must never be
//! one of these beside Phoenix's own for the same account.

mod line;
mod world;

use std::{
   collections::BTreeMap,
   fs,
   io,
   path::PathBuf,
   sync::{
      Mutex,
      PoisonError,
   },
   time::{
      Duration,
      Instant,
      SystemTime,
      UNIX_EPOCH,
   },
};

use line::Heard;
pub use line::{
   Line,
   Stream,
};
use phoenix_runtime::fetch::Request;
use serde::Deserialize;
use serde_json::value::RawValue;
use world::Message;
pub use world::{
   Push,
   World,
};

use crate::{
   sanitise,
   servers::Server,
};

const DISPATCH: u8 = 0;
const HEARTBEAT: u8 = 1;
const RECONNECT: u8 = 7;
const INVALID: u8 = 9;
const HELLO: u8 = 10;
/// The close code for a token the server doesn't take.
const UNKNOWN_ACCOUNT: u16 = 4004;

/// How long a server may take from the connection to `READY`.
const SIGN_IN: Duration = Duration::from_secs(40);
/// Channels looked through for missed messages, and messages in each.
const MOST_CHANNELS: usize = 10;
const MOST_MESSAGES: usize = 10;
/// Missed messages shown at most, the newest ones.
const MOST_MISSED: usize = 20;

/// The start of Discord's snowflakes, which Spacebar shares.
const EPOCH: u64 = 1_420_070_400_000;

/// An account to follow.
pub struct Account {
   pub user:   u64,
   pub token:  String,
   pub server: Server,
}

/// What the platform does for [`watch`].
pub trait Platform {
   /// An open TLS connection to `host`.
   fn connect(&self, host: &str, port: u16) -> io::Result<Box<dyn Stream>>;
   fn show(&self, push: Push);
   /// `channel` was read up to `message` elsewhere.
   fn read(&self, user: u64, channel: u64, message: u64);
   /// Whether to go on.
   fn wanted(&self) -> bool;
}

pub enum End {
   /// Everything missed was shown, for a watch that doesn't stay.
   Done,
   /// The platform wants no more.
   Stopped,
   /// The server doesn't know the account any more.
   SignedOut,
   /// The connection was lost, or never made.
   Lost(String),
}

#[derive(Deserialize)]
struct Frame<'a> {
   op: u8,
   s:  Option<u64>,
   #[serde(borrow)]
   t:  Option<&'a str>,
   #[serde(borrow)]
   d:  Option<&'a RawValue>,
}

/// Milliseconds since the epoch.
fn now() -> u64 {
   SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .map_or(0, |at| u64::try_from(at.as_millis()).unwrap_or(u64::MAX))
}

/// Now, as servers write it.
fn today() -> String {
   world::iso(now() / 1000)
}

/// When snowflake `id` was made, in milliseconds since the epoch.
#[must_use]
pub const fn made(id: u64) -> u64 {
   (id >> 22) + EPOCH
}

/// The newest message each account was told about, so none shows twice and
/// nothing from before notifications were on shows at all.
static SEEN: Mutex<Option<BTreeMap<u64, u64>>> = Mutex::new(None);

fn seen_file() -> Option<PathBuf> {
   Some((crate::host()?.home)().join("notified.json"))
}

fn with_seen<R>(work: impl FnOnce(&mut BTreeMap<u64, u64>) -> R) -> R {
   let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
   work(seen.get_or_insert_with(|| {
      seen_file()
         .and_then(|file| fs::read(file).ok())
         .and_then(|bytes| serde_json::from_slice(&bytes).ok())
         .unwrap_or_default()
   }))
}

/// Where `user`'s missed messages start.
fn since(user: u64) -> u64 {
   with_seen(|seen| *seen.entry(user).or_insert_with(|| now().saturating_sub(EPOCH) << 22))
}

/// Moves that past `message`, and whether it was new.
fn told(user: u64, message: u64) -> bool {
   let start = since(user);
   with_seen(|seen| seen.insert(user, message.max(start)));
   message > start
}

/// Writes down where every account is.
pub fn save() {
   let text = with_seen(|seen| serde_json::to_vec(seen).unwrap_or_default());
   if let Some(file) = seen_file()
      && let Err(err) = fs::write(&file, text)
   {
      log::warn!("notifications: {}: {err}", file.display());
   }
}

/// Follows what a gateway says to one account, Phoenix's own included, and
/// gives what to notify about.
#[derive(Default)]
pub struct Follower {
   world: Option<World>,
}

/// What a dispatch comes to.
pub enum News {
   Nothing,
   Ready,
   Push(Push),
   /// The account read the channel up to this message.
   Read(u64, u64, u64),
}

impl Follower {
   /// Takes one gateway message.
   pub fn hear(&mut self, text: &[u8]) -> News {
      serde_json::from_slice::<Frame<'_>>(text).map_or(News::Nothing, |frame| self.take(&frame))
   }

   fn take(&mut self, frame: &Frame<'_>) -> News {
      #[derive(Deserialize)]
      struct Ack {
         channel_id: world::Id,
         message_id: world::Id,
      }
      let (DISPATCH, Some(event), Some(data)) = (frame.op, frame.t, frame.d) else {
         return News::Nothing;
      };
      if event == "READY" {
         return match World::ready(data.get()) {
            Ok(world) => {
               self.world = Some(world);
               News::Ready
            },
            // The error could quote what it stopped at.
            Err(err) => {
               log::warn!("notifications: READY doesn't read at {}:{}", err.line(), err.column());
               News::Nothing
            },
         };
      }
      let Some(world) = &mut self.world else {
         return News::Nothing;
      };
      match event {
         "MESSAGE_CREATE" => {
            let Ok(message) = serde_json::from_str::<Message>(data.get()) else {
               return News::Nothing;
            };
            if !told(world.me(), message.id.0) {
               return News::Nothing;
            }
            world.push(&message, &today()).map_or(News::Nothing, News::Push)
         },
         "MESSAGE_ACK" => {
            match serde_json::from_str::<Ack>(data.get()) {
               Ok(ack) if world.acked(ack.channel_id.0, ack.message_id.0) => {
                  News::Read(world.me(), ack.channel_id.0, ack.message_id.0)
               },
               _ => News::Nothing,
            }
         },
         _ => {
            world.apply(event, data.get());
            News::Nothing
         },
      }
   }

   /// What came in while nothing listened, oldest first.
   fn missed(&self, account: &Account) -> Vec<Push> {
      let Some(world) = &self.world else {
         return Vec::new();
      };
      let start = since(account.user);
      let today = today();
      let mut found = Vec::new();
      for (channel, after) in world.unread(start, &today).into_iter().take(MOST_CHANNELS) {
         let messages = match messages(account, channel, after) {
            Ok(messages) => messages,
            Err(err) => {
               log::warn!("notifications: missed messages: {err}");
               continue;
            },
         };
         found.extend(
            messages
               .iter()
               .filter(|message| message.id.0 > after)
               .filter_map(|message| world.push(message, &today)),
         );
      }
      told(account.user, world.newest());
      found.sort_unstable_by_key(|push| push.message);
      found.split_off(found.len().saturating_sub(MOST_MISSED))
   }
}

/// The newest messages in `channel` after `after`.
fn messages(account: &Account, channel: u64, after: u64) -> Result<Vec<Message>, String> {
   let api = account.server.api.trim_end_matches('/');
   let request = Request {
      url:              format!("{api}/channels/{channel}/messages?limit={MOST_MESSAGES}&after={after}"),
      method:           "GET".to_owned(),
      headers:          vec![("Authorization".to_owned(), account.token.clone())],
      body:             None,
      follow_redirects: false,
   };
   let host = crate::host().ok_or("not started")?;
   let answer = (host.fetch)(&request).map_err(|err| err.to_string())?;
   if answer.status != 200 {
      return Err(format!("the server answered {}", answer.status));
   }
   serde_json::from_slice(&answer.body).map_err(|_| "the answer doesn't read".to_owned())
}

/// The host, port and path to open `gateway` with.
fn address(gateway: &str) -> Option<(String, u16, String)> {
   let rest = gateway.strip_prefix("wss://")?;
   let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
   let (host, port) = match authority.rsplit_once(':') {
      Some((host, port)) => (host, port.parse().ok()?),
      None => (authority, 443),
   };
   let path = path.split('?').next().unwrap_or_default();
   Some((
      host.to_owned(),
      port,
      format!("/{path}?encoding=json&v=9&compress=zlib-stream"),
   ))
}

/// Follows `account` until its connection ends. With `stay` that is as long as
/// the platform wants it, and otherwise only until what was missed is shown.
pub fn watch(account: &Account, stay: bool, platform: &dyn Platform) -> End {
   match follow(account, stay, platform) {
      Ok(end) => end,
      Err(_) if !platform.wanted() => End::Stopped,
      Err(err) => End::Lost(err.to_string()),
   }
}

fn follow(account: &Account, stay: bool, platform: &dyn Platform) -> io::Result<End> {
   let (host, port, path) = address(&account.server.gateway)
      .ok_or_else(|| io::Error::other("the server's gateway has no wss address"))?;
   let mut line = Line::open(platform.connect(&host, port)?, &host, &path)?;
   let mut follower = Follower::default();
   let mut last = None;
   let mut beat = Duration::from_secs(30);
   let mut next = Instant::now() + SIGN_IN;
   let mut ready = false;
   let end = loop {
      if !platform.wanted() {
         break End::Stopped;
      }
      let text = match line.hear(next.saturating_duration_since(Instant::now()))? {
         Heard::Text(text) => text,
         Heard::Closed(UNKNOWN_ACCOUNT, _) => return Ok(End::SignedOut),
         Heard::Closed(code, reason) if !ready && sanitise::refuses_token(code.into(), &reason) => {
            return Ok(End::SignedOut);
         },
         Heard::Closed(code, _) => return Ok(End::Lost(format!("closed with {code}"))),
         Heard::Silence if !ready => return Ok(End::Lost("no READY".to_owned())),
         Heard::Silence => {
            line.say(&format!(r#"{{"op":{HEARTBEAT},"d":{}}}"#, last.map_or_else(|| "null".to_owned(), |last: u64| last.to_string())))?;
            next = Instant::now() + beat;
            continue;
         },
      };
      let Ok(frame) = serde_json::from_slice::<Frame<'_>>(&text) else {
         continue;
      };
      last = frame.s.or(last);
      match frame.op {
         HELLO => {
            #[derive(Deserialize)]
            struct Hello {
               heartbeat_interval: u64,
            }
            if let Some(hello) = frame.d.and_then(|data| serde_json::from_str::<Hello>(data.get()).ok()) {
               // Servers give up soon after, so a little early.
               beat = Duration::from_millis(hello.heartbeat_interval.clamp(5_000, 60_000) * 9 / 10);
            }
            // No presence, which would show the account as online.
            line.say(
               &serde_json::json!({ "op": 2, "d": {
                  "token": account.token,
                  "capabilities": 0,
                  "properties": { "os": "Android", "browser": "Discord Android", "device": "Sunbird" },
               } })
               .to_string(),
            )?;
         },
         HEARTBEAT => next = Instant::now(),
         RECONNECT | INVALID => return Ok(End::Lost("asked to reconnect".to_owned())),
         _ => {
            match follower.take(&frame) {
               News::Nothing => {},
               News::Ready => {
                  ready = true;
                  next = Instant::now() + beat;
                  let missed = follower.missed(account);
                  log::info!("notifications: watching an account on {host}, {} missed", missed.len());
                  for push in missed {
                     platform.show(push);
                  }
                  save();
                  if !stay {
                     break End::Done;
                  }
               },
               News::Push(push) => {
                  platform.show(push);
                  save();
               },
               News::Read(user, channel, message) => platform.read(user, channel, message),
            }
         },
      }
   };
   line.close();
   Ok(end)
}

#[cfg(test)]
mod tests {
   use std::{
      collections::VecDeque,
      io,
      sync::{
         Arc,
         Mutex,
      },
   };

   use super::{
      Account,
      End,
      Platform,
      Push,
      Stream,
      address,
      line::tests::{
         Script,
         WELCOME,
         frame,
      },
      made,
      watch,
   };
   use crate::servers::Server;

   struct Phone {
      script: Script,
      shown:  Mutex<Vec<Push>>,
      read:   Mutex<Vec<(u64, u64, u64)>>,
   }

   impl Platform for Phone {
      fn connect(&self, host: &str, port: u16) -> io::Result<Box<dyn Stream>> {
         assert_eq!((host, port), ("gateway.test", 8443));
         Ok(Box::new(self.script.clone()))
      }

      fn show(&self, push: Push) {
         self.shown.lock().unwrap().push(push);
      }

      fn read(&self, user: u64, channel: u64, message: u64) {
         self.read.lock().unwrap().push((user, channel, message));
      }

      fn wanted(&self) -> bool {
         true
      }
   }

   fn phone(says: &[&str], close: u16) -> Phone {
      let mut all = VecDeque::from([WELCOME.to_vec()]);
      all.extend(says.iter().map(|text| frame(0x81, text.as_bytes())));
      all.push_back(frame(0x88, &close.to_be_bytes()));
      Phone {
         script: Script {
            says: Arc::new(Mutex::new(all)),
            ..Script::default()
         },
         shown:  Mutex::default(),
         read:   Mutex::default(),
      }
   }

   fn account(user: u64) -> Account {
      Account {
         user,
         token: "secret".to_owned(),
         server: serde_json::from_str(r#"{"api":"https://api.test/api/v9","gateway":"wss://gateway.test:8443"}"#).unwrap(),
      }
   }

   const HELLO: &str = r#"{"op":10,"d":{"heartbeat_interval":30000}}"#;

   fn ready(user: u64) -> String {
      format!(
         r#"{{"op":0,"s":1,"t":"READY","d":{{"user":{{"id":"{user}","username":"me"}},"private_channels":[{{"id":"5","type":1}}]}}}}"#
      )
   }

   fn message(id: u64) -> String {
      format!(
         r#"{{"op":0,"s":2,"t":"MESSAGE_CREATE","d":{{"id":"{id}","channel_id":"5","content":"hi","author":{{"id":"9","username":"ann"}}}}}}"#
      )
   }

   #[test]
   fn shows_a_message_once() {
      let new = message(u64::MAX / 4);
      let ack = format!(r#"{{"op":0,"t":"MESSAGE_ACK","d":{{"channel_id":"5","message_id":"{}"}}}}"#, u64::MAX / 4);
      let phone = phone(&[HELLO, &ready(71), &message(8), &new, &new, &ack], 1001);
      let end = watch(&account(71), true, &phone);
      assert!(matches!(end, End::Lost(why) if why == "closed with 1001"));
      assert_eq!(phone.shown.lock().unwrap().len(), 1);
      assert_eq!(*phone.read.lock().unwrap(), [(71, 5, u64::MAX / 4)]);
   }

   #[test]
   fn a_check_ends_once_signed_in() {
      let phone = phone(&[HELLO, &ready(72), &message(u64::MAX / 4)], 1000);
      assert!(matches!(watch(&account(72), false, &phone), End::Done));
      assert!(phone.shown.lock().unwrap().is_empty());
   }

   #[test]
   fn knows_a_login_that_ended() {
      assert!(matches!(watch(&account(73), true, &phone(&[HELLO], 4004)), End::SignedOut));
   }

   #[test]
   fn reads_addresses() {
      let path = "/?encoding=json&v=9&compress=zlib-stream".to_owned();
      assert_eq!(address("wss://a.b"), Some(("a.b".to_owned(), 443, path.clone())));
      assert_eq!(address("wss://a.b:81/?x=1"), Some(("a.b".to_owned(), 81, path)));
      assert_eq!(address("ws://a.b"), None);
      assert_eq!(made(1), 1_420_070_400_000);
   }
}
