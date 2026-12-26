//! One connection between Phoenix and Fluxer's gateway.

mod changes;
mod dispatch;

use std::{
   collections::VecDeque,
   sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak},
   thread,
   time::Duration,
};

use serde::Deserialize;
use serde_json::{Map, Value, json};

pub(crate) use self::dispatch::{Event, hidden};
use crate::{
   convert::people,
   favorites,
   json::{id, id_at, items, text},
   members::Members,
   state::Account,
   voice::{self, Own},
};

/// What the connection to Fluxer asks for in its address. Fluxer closes over
/// any other version, and it is read here, so it comes uncompressed.
pub const QUERY: &str = "?v=1&encoding=json";

/// Fluxer closes the connection over a longer frame.
const LONGEST: usize = 16_384;
/// How many people one request for members may name.
const NAMED: usize = 100;
/// How long Fluxer counts sign-ins for.
const PAUSE: Duration = Duration::from_secs(60);
/// How soon a full stage is asked again at the earliest.
const SHORTEST: Duration = Duration::from_millis(100);
/// How many frames wait for [`Link::up`] when nobody else sends them.
const WAITING: usize = 64;
/// What Fluxer is asked to send besides the usual.
const THREADS: u64 = 1 << 2;
const STAGES: u64 = 1 << 4;
const FAVORITES: u64 = 1 << 5;
/// How many posts one question about unread ones may name.
const POSTS: usize = 40;
/// How many sessions are remembered for a connection that resumes one.
const SESSIONS: usize = 16;

const NO_SESSION: &[u8] = b"{\"op\":9,\"d\":false}";

/// What becomes of a close.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Closed {
   /// Frames for Phoenix ahead of it.
   pub first: Vec<Vec<u8>>,
   pub code:  u16,
   /// How long to stay away from Fluxer, which counts every new try too.
   pub wait:  Option<Duration>,
}

type Say = Box<dyn Fn(Vec<u8>) + Send + Sync>;
type Notice = Box<dyn Fn(&str) + Send + Sync>;

/// What a session asked for, which Fluxer still knows when it is resumed.
#[derive(Clone, Default)]
struct Session {
   members: Arc<Mutex<Members>>,
   voice:   Arc<Mutex<Own>>,
}

/// How this connection last asked for a session.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Start {
   #[default]
   Nothing,
   Identify,
   Resume,
}

#[derive(Default)]
struct Inner {
   start:    Start,
   /// Whether Fluxer took it.
   ready:    bool,
   session:  Session,
   /// The status that was last sent.
   presence: Value,
   /// The last change to the favourite GIFs that Phoenix heard of here.
   gifs:     u64,
   seq:      Option<u64>,
   /// Frames for Fluxer that Phoenix didn't ask for.
   waiting:  VecDeque<Vec<u8>>,
   /// Frames for Phoenix that Fluxer didn't send.
   answers:  Vec<Vec<u8>>,
}

struct Shared {
   account: Arc<Account>,
   inner:   Mutex<Inner>,
   say:     OnceLock<Say>,
   notice:  OnceLock<Notice>,
   /// Held while sending, so that frames keep their order.
   turn:    Mutex<()>,
}

pub struct Link {
   shared: Arc<Shared>,
   /// Where Phoenix connects again.
   relay:  String,
}

/// The open connections.
static LIVE: Mutex<Vec<Weak<Shared>>> = Mutex::new(Vec::new());

/// What each session asked for, as Fluxer remembers it when one is resumed.
static KNOWN: Mutex<VecDeque<(String, Session)>> = Mutex::new(VecDeque::new());

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
   mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Tells the connection of `user` that Phoenix shows `channel`: it asked for
/// the messages in it, or typed there. Never call this while holding the
/// account's state.
pub fn opened(user: u64, channel: u64) {
   let live: Vec<Arc<Shared>> =
      lock(&LIVE).iter().filter_map(Weak::upgrade).filter(|shared| shared.account.user == user).collect();
   if let Some(shared) = live.iter().rev().find(|shared| lock(&shared.inner).ready) {
      shared.opened(channel);
   }
}

impl Shared {
   fn opened(&self, channel: u64) {
      let mut inner = lock(&self.inner);
      let asks = lock(&inner.session.members).opened(channel, &self.account.state());
      inner.wait_with(&asks);
      drop(inner);
      self.flush();
   }

   /// Sends what waits, once there is a way to.
   fn flush(&self) {
      if let Some(say) = self.say.get() {
         let _turn = lock(&self.turn);
         loop {
            let next = lock(&self.inner).waiting.pop_front();
            let Some(frame) = next else {
               break;
            };
            say(frame);
         }
      }
   }
}

impl Shared {
   /// Joins a stage once more after `wait`, as Fluxer has a line for it.
   fn joins_later(self: &Arc<Self>, wait: Duration) {
      let shared = Arc::downgrade(self);
      let later = move || {
         thread::sleep(wait);
         let Some(shared) = shared.upgrade() else {
            return;
         };
         let mut inner = lock(&shared.inner);
         let asks = lock(&inner.session.voice).asks_again();
         inner.wait_with(&asks);
         drop(inner);
         shared.flush();
      };
      if let Err(err) = thread::Builder::new().name("sunbird-fluxer-queue".to_owned()).spawn(later) {
         log::warn!("fluxer: {err}");
      }
   }
}

impl Inner {
   fn wait_with(&mut self, asks: &[Value]) {
      self.waiting.extend(asks.iter().filter_map(packed));
      let over = self.waiting.len().saturating_sub(WAITING);
      self.waiting.drain(..over);
   }

   fn identify(&mut self, asked: &Value) -> Value {
      self.begin(Start::Identify);
      self.session = Session::default();
      let told = |key: &str| asked.pointer(&format!("/properties/{key}")).and_then(Value::as_str).unwrap_or_default();
      let mut out = json!({
         "token": asked.get("token"),
         "properties": { "os": told("os"), "browser": "Sunbird", "device": told("device") },
         "flags": THREADS | STAGES | FAVORITES,
      });
      if let Some(presence) = asked.get("presence").and_then(people::presence_up) {
         out["presence"] = presence.clone();
         self.presence = presence;
      }
      let first = asked
         .pointer("/client_state/initial_guild_id")
         .or_else(|| asked.get("initial_guild_id"))
         .and_then(id);
      if let Some(guild) = first {
         out["initial_guild_id"] = json!(guild.to_string());
         lock(&self.session.members).starts_with(guild);
      }
      out
   }

   fn resume(&mut self, asked: &Value) -> Value {
      self.begin(Start::Resume);
      let session = text(asked, "session_id").unwrap_or_default();
      self.session = lock(&KNOWN)
         .iter()
         .find(|(known, _)| known == session)
         .map_or_else(Session::default, |(_, kept)| kept.clone());
      session.clone_into(&mut lock(&self.session.voice).session);
      // over a wrong type Fluxer closes, while an old number only ends the session
      let seq = asked.get("seq").and_then(Value::as_u64).unwrap_or(0);
      let seq = lock(&self.session.members).after(seq);
      json!({
         "token": asked.get("token"),
         "session_id": session,
         "seq": seq,
      })
   }

   fn begin(&mut self, start: Start) {
      self.start = start;
      self.ready = false;
      self.presence = Value::Null;
      self.waiting.clear();
      self.answers.clear();
   }

   /// Remembers what this session asks for.
   fn remember(&self, session: &str) {
      let mut known = lock(&KNOWN);
      known.retain(|(held, _)| held != session);
      known.push_back((session.to_owned(), self.session.clone()));
      if known.len() > SESSIONS {
         known.pop_front();
      }
   }
}

/// `payload` for Fluxer, unless it is one it would close over.
fn packed(payload: &Value) -> Option<Vec<u8>> {
   let frame = payload.to_string().into_bytes();
   if frame.len() > LONGEST {
      log::warn!("fluxer: not sending {} bytes for op {}", frame.len(), payload["op"]);
      return None;
   }
   Some(frame)
}

fn beat(seq: Option<&Value>) -> Value {
   json!({ "op": 1, "d": seq.and_then(Value::as_u64) })
}

/// A string or a list of them.
fn listed(value: Option<&Value>) -> Vec<String> {
   let ids = |value: &Value| id(value).map(|found| found.to_string());
   match value {
      Some(Value::Array(list)) => list.iter().filter_map(ids).collect(),
      Some(one) => ids(one).into_iter().collect(),
      None => Vec::new(),
   }
}

/// Fluxer's requests for Discord's op 8, which may name more people than one
/// of them can.
fn members_wanted(asked: &Value) -> Vec<Value> {
   let guilds = listed(asked.get("guild_id").or_else(|| asked.get("guild_ids")));
   if guilds.is_empty() {
      return Vec::new();
   }
   let mut base = Map::new();
   match guilds.as_slice() {
      [guild] => base.insert("guild_id".to_owned(), json!(guild)),
      _ => base.insert("guild_ids".to_owned(), json!(guilds)),
   };
   if let Some(presences) = asked.get("presences").and_then(Value::as_bool) {
      base.insert("presences".to_owned(), json!(presences));
   }
   if let Some(nonce) = text(asked, "nonce").filter(|nonce| nonce.encode_utf16().count() <= 32) {
      base.insert("nonce".to_owned(), json!(nonce));
   }
   let users = listed(asked.get("user_ids"));
   if users.is_empty() {
      // an empty list of people means nobody, not everybody
      if asked.get("user_ids").is_some_and(|users| !users.is_null()) && text(asked, "query").is_none() {
         return Vec::new();
      }
      base.insert("query".to_owned(), json!(text(asked, "query").unwrap_or_default()));
      base.insert("limit".to_owned(), json!(asked.get("limit").and_then(Value::as_u64).unwrap_or(0).min(100)));
      return vec![json!({ "op": 8, "d": base })];
   }
   users
      .chunks(NAMED)
      .map(|users| {
         let mut one = base.clone();
         one.insert("user_ids".to_owned(), json!(users));
         json!({ "op": 8, "d": one })
      })
      .collect()
}

/// The posts of a forum that Phoenix wants to know what is unread in.
fn posts_wanted(asked: &Value) -> Vec<Value> {
   let (Some(guild), Some(channel)) = (id_at(asked, "guild_id"), id_at(asked, "channel_id")) else {
      return Vec::new();
   };
   let posts: Vec<Value> = items(asked, "threads")
      .filter_map(|post| {
         let mut out = json!({ "thread_id": id_at(post, "thread_id")?.to_string() });
         if let Some(read) = id_at(post, "ack_message_id") {
            out["ack_message_id"] = json!(read.to_string());
         }
         Some(out)
      })
      .collect();
   posts
      .chunks(POSTS)
      .map(|posts| {
         let asked = json!({ "guild_id": guild.to_string(), "channel_id": channel.to_string(), "threads": posts });
         json!({ "op": 28, "d": asked })
      })
      .collect()
}

/// A frame for Phoenix. Its name comes first, as others look for it there.
fn framed(name: &str, seq: Option<u64>, data: &Value) -> Vec<u8> {
   let seq = seq.map_or_else(String::new, |seq| format!("\"s\":{seq},"));
   format!("{{\"t\":\"{name}\",{seq}\"op\":0,\"d\":{data}}}").into_bytes()
}

#[derive(Deserialize)]
struct Frame {
   op: u64,
   #[serde(default)]
   t:  Option<String>,
   #[serde(default)]
   s:  Option<u64>,
   #[serde(default)]
   d:  Value,
}

impl Link {
   #[must_use]
   pub fn new(account: Arc<Account>, relay: &str) -> Self {
      let shared = Arc::new(Shared {
         account,
         inner: Mutex::default(),
         say: OnceLock::new(),
         notice: OnceLock::new(),
         turn: Mutex::new(()),
      });
      let mut live = lock(&LIVE);
      live.retain(|link| link.strong_count() > 0);
      live.push(Arc::downgrade(&shared));
      drop(live);
      Self {
         shared,
         relay: relay.to_owned(),
      }
   }

   /// Gives the link a way to send Fluxer a frame by itself, which it does
   /// after some of Fluxer's own and when a channel is [`opened`]. Without one
   /// they go along with Phoenix's next frame.
   pub fn sends_with(&self, say: impl Fn(Vec<u8>) + Send + Sync + 'static) {
      let _ = self.shared.say.set(Box::new(say));
      self.shared.flush();
   }

   /// Gives the link a way to tell the person something, such as why a call
   /// didn't start.
   pub fn tells_with(&self, notice: impl Fn(&str) + Send + Sync + 'static) {
      let _ = self.shared.notice.set(Box::new(notice));
   }

   /// Phoenix to Fluxer: what to send for `payload`, whose token is the real
   /// one already. Nothing when Fluxer has no use for it.
   pub fn up(&self, payload: &[u8]) -> Vec<Vec<u8>> {
      let mut inner = lock(&self.shared.inner);
      let mut out = Vec::new();
      match serde_json::from_slice::<Frame>(payload) {
         Ok(frame) => out.extend(self.translated(&mut inner, &frame).iter().filter_map(packed)),
         Err(err) => log::debug!("fluxer: a frame from Phoenix is unreadable: {err}"),
      }
      if self.shared.say.get().is_none() {
         out.extend(inner.waiting.drain(..));
      }
      drop(inner);
      self.shared.flush();
      out
   }

   /// What Phoenix gets for the last [`Link::up`], from here rather than from
   /// Fluxer.
   #[must_use]
   pub fn answers(&self) -> Vec<Vec<u8>> {
      std::mem::take(&mut lock(&self.shared.inner).answers)
   }

   fn translated(&self, inner: &mut Inner, frame: &Frame) -> Vec<Value> {
      let asked = &frame.d;
      match frame.op {
         1 => vec![beat(Some(asked))],
         40 => vec![beat(asked.get("seq"))],
         2 => vec![json!({ "op": 2, "d": inner.identify(asked) })],
         6 => vec![json!({ "op": 6, "d": inner.resume(asked) })],
         3 if inner.start != Start::Nothing => {
            let presence = people::presence_up(asked).filter(|presence| *presence != inner.presence);
            presence.map_or_else(Vec::new, |presence| {
               inner.presence = presence.clone();
               vec![json!({ "op": 3, "d": presence })]
            })
         },
         4 if inner.start != Start::Nothing => lock(&inner.session.voice).wants(asked),
         op @ (voice::SHARE | voice::STOP | voice::WATCH) if inner.start != Start::Nothing => {
            let state = self.shared.account.state();
            let (events, asks) = lock(&inner.session.voice).screen(op, asked, &state, &self.relay);
            drop(state);
            let seq = inner.seq;
            inner.answers.extend(events.iter().map(|(name, data)| framed(name, seq, data)));
            asks
         },
         8 if inner.start != Start::Nothing => members_wanted(asked),
         28 if inner.start != Start::Nothing => posts_wanted(asked),
         14 | 37 if inner.start != Start::Nothing => {
            // these wait with the link's own, so that the last one stays the last
            let asks = lock(&inner.session.members).wanted(frame.op, asked, &self.shared.account.state());
            inner.wait_with(&asks);
            Vec::new()
         },
         op => {
            log::debug!("fluxer: op {op} from Phoenix has no use");
            Vec::new()
         },
      }
   }

   /// Fluxer to Phoenix: what `frame` becomes.
   #[must_use]
   pub fn down(&self, frame: &[u8]) -> Vec<Vec<u8>> {
      let read = match serde_json::from_slice::<Frame>(frame) {
         Ok(read) => read,
         Err(err) => {
            log::debug!("fluxer: a frame is unreadable: {err}");
            return Vec::new();
         },
      };
      match read.op {
         0 => self.dispatched(&read),
         11 => std::iter::once(frame.to_vec()).chain(self.favorites()).collect(),
         1 | 7 | 10 => vec![frame.to_vec()],
         9 => {
            lock(&self.shared.inner).begin(Start::Nothing);
            vec![NO_SESSION.to_vec()]
         },
         12 => self.refused(&read.d),
         op => {
            log::debug!("fluxer: op {op} has no meaning to Phoenix");
            Vec::new()
         },
      }
   }

   /// The favourite GIFs, when Phoenix hasn't heard of a change to them here.
   fn favorites(&self) -> Option<Vec<u8>> {
      let mut inner = lock(&self.shared.inner);
      let mut state = self.shared.account.state();
      if !inner.ready || state.favorites.changes == inner.gifs {
         return None;
      }
      inner.gifs = state.favorites.changes;
      let data = json!({ "settings": { "type": favorites::KIND, "proto": state.tell_gifs() }, "partial": false });
      drop(state);
      Some(framed("USER_SETTINGS_PROTO_UPDATE", inner.seq, &data))
   }

   /// Fluxer didn't do what it was asked for. Only voice waits for an answer.
   fn refused(&self, error: &Value) -> Vec<Vec<u8>> {
      let code = text(error, "code").unwrap_or_default();
      log::info!("fluxer: the gateway refused something ({code})");
      let Some(why) = voice::refusal(error) else {
         return Vec::new();
      };
      if let Some(notice) = self.shared.notice.get() {
         notice(why);
      }
      let inner = lock(&self.shared.inner);
      let (voice, seq) = (inner.session.voice.clone(), inner.seq);
      drop(inner);
      let events = lock(&voice).refused(&self.shared.account.state());
      events.iter().map(|(name, data)| framed(name, seq, data)).collect()
   }

   fn dispatched(&self, frame: &Frame) -> Vec<Vec<u8>> {
      let Some(event) = frame.t.as_deref() else {
         return Vec::new();
      };
      if event == "VOICE_JOIN_QUEUED" {
         let wait = frame.d.get("retry_after_ms").and_then(Value::as_u64).unwrap_or(0);
         self.shared.joins_later(Duration::from_millis(wait).clamp(SHORTEST, PAUSE));
         return Vec::new();
      }
      let mut inner = lock(&self.shared.inner);
      let sent = {
         let mut members = lock(&inner.session.members);
         members.heard(frame.s);
         let sent = dispatch::dispatch(
            event,
            &frame.d,
            &mut self.shared.account.state(),
            &mut members,
            &mut lock(&inner.session.voice),
            &self.relay,
         );
         if !sent.events.is_empty() {
            members.pass(frame.s);
         }
         sent
      };
      if matches!(event, "READY" | "RESUMED") {
         inner.ready = true;
      }
      inner.seq = frame.s.or(inner.seq);
      if event == "READY"
         && let Some(session) = text(&frame.d, "session_id")
      {
         inner.remember(session);
      }
      inner.wait_with(&sent.asks);
      drop(inner);
      self.shared.flush();
      if sent.events.is_empty() {
         log::debug!("fluxer: nothing to pass on for {event}");
      }
      sent.events.iter().map(|(name, data)| framed(name, frame.s, data)).chain(self.favorites()).collect()
   }

   /// What Phoenix gets when Fluxer closes with `code`.
   #[must_use]
   pub fn closed(&self, code: u16) -> Closed {
      self.closed_over(code, "")
   }

   /// The same with Fluxer's `reason`, which tells limits apart.
   #[must_use]
   pub fn closed_over(&self, code: u16, reason: &str) -> Closed {
      let inner = lock(&self.shared.inner);
      let (start, ready) = (inner.start, inner.ready);
      drop(inner);
      let mut closed = Closed {
         code: 4000,
         ..Closed::default()
      };
      match code {
         // only a refused sign-in means the account is signed out
         4004 if ready || start == Start::Identify => closed.code = 4004,
         // Phoenix would resume the same way again
         4004 | 4007 => closed.first.push(NO_SESSION.to_vec()),
         4005 | 4009 => closed.code = code,
         4008 => {
            closed.code = code;
            let starts = ["Identify", "Resume", "Session", "Too many"].iter().any(|limit| reason.starts_with(limit));
            closed.wait = (!ready || starts).then_some(PAUSE);
         },
         _ => {},
      }
      closed
   }

   /// What Fluxer is closed with when Phoenix closes with `code`. Fluxer
   /// forgets a session closed with 1000 or 1001.
   #[must_use]
   pub const fn left(code: u16) -> u16 {
      match code {
         1000 | 1001 | 4000..=4999 => code,
         _ => 4000,
      }
   }
}

#[cfg(test)]
mod tests;
