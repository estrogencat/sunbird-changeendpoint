//! Voice: who is where, and what lets a call connect.
//!
//! Fluxer numbers voice connections and lets a user have several, while
//! Discord has one per user and server. Phoenix gets the one that counts.

use std::{
   collections::{BTreeMap, HashMap},
   sync::{
      Mutex, MutexGuard, PoisonError,
      atomic::{AtomicU64, Ordering},
   },
   time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};

use crate::{
   convert::guild,
   gateway::Event,
   json::{id, id_at, items, text},
   state::State,
};

/// What opens the way to a call's voice server. The token in it is as good as
/// a password for the call, so none of it is ever logged.
#[derive(Clone)]
pub struct Grant {
   pub user:     u64,
   pub channel:  u64,
   /// The number of our voice connection.
   pub line:     String,
   pub endpoint: String,
   pub token:    String,
   /// Whether the voice server let us in.
   pub joined:   bool,
}

/// What one of Phoenix's voice connections may do.
#[derive(Clone)]
pub enum Pass {
   Call(Grant),
   /// A screen in the call that our connection `line` is in: that of the
   /// connection `of`, or our own.
   Screen { line: String, of: Option<String> },
}

/// By the key that Phoenix gets as its token.
static PASSES: Mutex<Vec<(String, Pass)>> = Mutex::new(Vec::new());
const MAX_PASSES: usize = 32;

fn passes() -> MutexGuard<'static, Vec<(String, Pass)>> {
   PASSES.lock().unwrap_or_else(PoisonError::into_inner)
}

#[must_use]
pub fn pass(key: &str) -> Option<Pass> {
   passes().iter().find(|(held, _)| held == key).map(|(_, pass)| pass.clone())
}

/// Keeps a newer token for the grant `key`, as the first one runs out.
pub fn renew(key: &str, token: String) {
   if let Some((_, Pass::Call(grant))) = passes().iter_mut().find(|(held, _)| held == key) {
      grant.token = token;
   }
}

/// Notes whether the call with the grant `key` is running.
pub fn note_joined(key: &str, joined: bool) {
   if let Some((_, Pass::Call(grant))) = passes().iter_mut().find(|(held, _)| held == key) {
      grant.joined = joined;
   }
}

/// Whether the call of our connection `line` is running.
fn runs(line: &str) -> bool {
   passes().iter().any(|(_, pass)| matches!(pass, Pass::Call(grant) if grant.line == line && grant.joined))
}

/// Keeps `pass` and gives its key.
fn keep(pass: Pass) -> String {
   let mut held = passes();
   if let Pass::Call(new) = &pass {
      // one way into a connection replaces the last
      held.retain(|(_, old)| !matches!(old, Pass::Call(old) if old.line == new.line));
   }
   if held.len() >= MAX_PASSES {
      held.remove(0);
   }
   let key = unguessable();
   held.push((key.clone(), pass));
   key
}

/// Nobody but Phoenix has a use for the key, as only this device can be asked
/// for it.
fn unguessable() -> String {
   use std::hash::{BuildHasher, Hasher, RandomState};
   let part = || {
      let mut hasher = RandomState::new().build_hasher();
      hasher.write_u128(SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_nanos()));
      hasher.finish()
   };
   format!("{:016x}{:016x}", part(), part())
}

/// Where Phoenix finds a call: under the relay on this device, or at a name
/// that only stands for it where Phoenix's websockets are taken before they
/// leave.
#[must_use]
pub fn address(relay: &str, key: &str) -> String {
   relay.strip_suffix("/g").map_or_else(|| format!("{key}{STANDS_FOR}"), |base| format!("{base}/l/{key}"))
}

const STANDS_FOR: &str = ".sunbird.invalid";

/// The key in a host made by [`address`].
#[must_use]
pub fn key_of(host: &str) -> Option<&str> {
   host.split(':').next()?.strip_suffix(STANDS_FOR)
}

/// The voice connections that are known, by their number and as Fluxer sent
/// them.
#[derive(Default, Debug)]
pub struct Lines(BTreeMap<String, Value>);

/// Where a connection is: a server, or a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Place {
   Guild(u64),
   Call(u64),
}

impl Place {
   fn of(line: &Value) -> Option<Self> {
      id_at(line, "guild_id").map(Self::Guild).or_else(|| id_at(line, "channel_id").map(Self::Call))
   }
}

fn since(line: &Value) -> u64 {
   line.get("sunbird_since").and_then(Value::as_u64).unwrap_or(0)
}

impl Lines {
   fn put(&mut self, line: &Value) -> Option<Value> {
      let number = text(line, "connection_id")?;
      if id_at(line, "channel_id").is_none() {
         return self.0.remove(number);
      }
      let newest = self.0.values().map(since).max().unwrap_or(0);
      let before = self.0.get(number).cloned();
      let mut held = line.clone();
      held["sunbird_since"] = json!(before.as_ref().map_or(newest + 1, since));
      self.0.insert(number.to_owned(), held);
      before
   }

   /// The one of `user` that counts there: this session's own, or the newest.
   fn shown(&self, place: Place, user: u64, session: &str) -> Option<&Value> {
      self
         .0
         .values()
         .filter(|line| id_at(line, "user_id") == Some(user) && Place::of(line) == Some(place))
         .max_by_key(|line| (text(line, "session_id") == Some(session), since(line)))
   }

   /// Everyone in the voice channels of `guild`.
   fn there(&self, place: Place, session: &str) -> Vec<&Value> {
      let mut users: Vec<u64> = self
         .0
         .values()
         .filter(|line| Place::of(line) == Some(place))
         .filter_map(|line| id_at(line, "user_id"))
         .collect();
      users.sort_unstable();
      users.dedup();
      users.into_iter().filter_map(|user| self.shown(place, user, session)).collect()
   }

   /// Takes the voice states that came with a server, which are all of them.
   pub fn arrived(&mut self, guild: u64, states: &Value) {
      let Some(states) = states.as_array() else {
         return;
      };
      self.0.retain(|_, line| Place::of(line) != Some(Place::Guild(guild)));
      for state in states {
         let mut state = state.clone();
         if state.is_object() {
            state["guild_id"] = json!(guild.to_string());
            self.put(&state);
         }
      }
   }

   /// The voice connection `number` in the server or call it is in.
   #[must_use]
   pub fn line(&self, number: &str) -> Option<&Value> {
      self.0.get(number)
   }

   /// The connection from which `user` shares a screen in `channel`.
   fn sharing(&self, user: u64, channel: u64) -> Option<&str> {
      self.0.iter().find(|(number, line)| id_at(line, "user_id") == Some(user) && self.shares(number, channel)).map(|(number, _)| number.as_str())
   }

   /// Whether the connection `number` shares a screen in `channel`.
   fn shares(&self, number: &str, channel: u64) -> bool {
      self.line(number).is_some_and(|line| {
         id_at(line, "channel_id") == Some(channel) && line.get("self_stream").and_then(Value::as_bool) == Some(true)
      })
   }

   /// Who watches the screen that Fluxer calls `name`.
   fn watching(&self, name: &str) -> Vec<u64> {
      let mut users: Vec<u64> = self
         .0
         .values()
         .filter(|line| items(line, "viewer_stream_keys").any(|key| key.as_str() == Some(name)))
         .filter_map(|line| id_at(line, "user_id"))
         .collect();
      users.sort_unstable();
      users.dedup();
      users
   }

   pub fn forget(&mut self, guild: u64) {
      self.0.retain(|_, line| Place::of(line) != Some(Place::Guild(guild)));
   }
}

/// Discord's voice state for Fluxer's `line`.
#[must_use]
pub fn state(line: &Value, state: &State) -> Value {
   let is = |key: &str| line.get(key).and_then(Value::as_bool) == Some(true);
   let named = |key: &str| id_at(line, key).map(|id| id.to_string());
   let mut out = json!({
      "channel_id": named("channel_id"),
      "user_id": named("user_id"),
      "session_id": text(line, "session_id").unwrap_or_default(),
      "deaf": is("deaf"),
      "mute": is("mute"),
      "self_deaf": is("self_deaf"),
      "self_mute": is("self_mute"),
      "self_video": is("self_video"),
      "self_stream": is("self_stream"),
      "suppress": is("suppress"),
      "request_to_speak_timestamp": text(line, "request_to_speak_timestamp"),
   });
   if let Some(guild) = named("guild_id") {
      out["guild_id"] = json!(guild);
   }
   if let Some(member) = line.get("member").filter(|member| member.get("user").is_some()) {
      out["member"] = guild::member(member, state);
   }
   out
}

/// Fluxer's name for the screen that Discord calls `key`, and its channel.
#[must_use]
pub fn screen_of(key: &str, held: &State) -> Option<(String, u64)> {
   let (place, user) = key.rsplit_once(':')?;
   let (place, channel) = place.rsplit_once(':')?;
   let channel = channel.parse().ok()?;
   let line = held.voices.sharing(user.parse().ok()?, channel)?;
   let guild = place.strip_prefix("guild:").and_then(|guild| guild.parse().ok());
   Some((Wish { guild, channel, ..Wish::default() }.screen(line), channel))
}

/// Everyone in the voice channels of `guild`.
#[must_use]
pub fn states(guild: u64, held: &State, session: &str) -> Vec<Value> {
   held.voices.there(Place::Guild(guild), session).into_iter().map(|line| state(line, held)).collect()
}

/// Discord's call for Fluxer's.
#[must_use]
pub fn call(data: &Value, held: &State) -> Option<Value> {
   let channel = id_at(data, "channel_id")?;
   Some(json!({
      "channel_id": channel.to_string(),
      "message_id": id_at(data, "message_id").unwrap_or(0).to_string(),
      "region": text(data, "region").unwrap_or("automatic"),
      "ringing": items(data, "ringing").filter_map(id).map(|user| user.to_string()).collect::<Vec<_>>(),
      "voice_states": items(data, "voice_states").map(|line| state(line, held)).collect::<Vec<_>>(),
      "embedded_activities": [],
   }))
}

/// What Phoenix asks of its own connection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[expect(clippy::struct_excessive_bools, reason = "they are the flags of a voice state")]
struct Wish {
   guild:    Option<u64>,
   channel:  u64,
   mute:     bool,
   deaf:     bool,
   video:    bool,
   /// Whether our screen is shared.
   shares:   bool,
   /// Fluxer's names for the screens we watch.
   watching: Vec<String>,
}

impl Wish {
   /// Fluxer's name for the screen of the connection `line` in this place.
   fn screen(&self, line: &str) -> String {
      let place = self.guild.map_or_else(|| "dm".to_owned(), |guild| guild.to_string());
      format!("{place}:{}:{line}", self.channel)
   }

   /// Discord's name for the screen of `user` there.
   fn stream(&self, user: u64) -> String {
      let channel = self.channel;
      self.guild.map_or_else(|| format!("call:{channel}:{user}"), |guild| format!("guild:{guild}:{channel}:{user}"))
   }
}

/// A screen that Phoenix has open.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Screen {
   /// Discord's name for it.
   key:     String,
   /// Whose connection it comes from, unless it is ours.
   of:      Option<String>,
   viewers: Vec<u64>,
}

/// This session's own connection, which Phoenix has no number for.
#[derive(Default, Debug)]
pub struct Own {
   pub session: String,
   wish:        Option<Wish>,
   /// The number of the connection, and what Fluxer was last told of it.
   line:        Option<(String, Wish)>,
   /// When a new one was asked for, whose number isn't known yet.
   asked:       Option<(Instant, Wish)>,
   screens:     Vec<Screen>,
}

/// What comes of something: what Phoenix hears, and what Fluxer is asked for.
pub type Outcome = (Vec<Event>, Vec<Value>);

/// How long Fluxer takes at most to say yes or no.
const ANSWER: Duration = Duration::from_secs(10);

impl Own {
   #[must_use]
   pub fn of(session: &str) -> Self {
      Self {
         session: session.to_owned(),
         ..Self::default()
      }
   }

   /// Fluxer's op 4 for Discord's.
   pub fn wants(&mut self, asked: &Value) -> Vec<Value> {
      let is = |key: &str| asked.get(key).and_then(Value::as_bool) == Some(true);
      let before = self.wish.take();
      self.wish = id_at(asked, "channel_id").map(|channel| {
         // screens stay in the channel they were in
         let (shares, watching) = before
            .filter(|before| before.channel == channel)
            .map_or_else(Default::default, |before| (before.shares, before.watching));
         Wish {
            guild: id_at(asked, "guild_id"),
            channel,
            mute: is("self_mute"),
            deaf: is("self_deaf"),
            video: is("self_video"),
            shares,
            watching,
         }
      });
      if let Some((line, told)) = &self.line
         && self.wish.as_ref() == Some(told)
         && !runs(line)
      {
         // Phoenix asks for a new way in like this when it can't get through
         let out = left(line, told);
         self.line = None;
         return std::iter::once(out).chain(self.settle()).collect();
      }
      self.settle()
   }

   /// What Fluxer has to be told so that things are as Phoenix wants them.
   fn settle(&mut self) -> Vec<Value> {
      if self.asked.as_ref().is_some_and(|(at, _)| at.elapsed() < ANSWER) {
         return Vec::new();
      }
      self.asked = None;
      let mut out = Vec::new();
      if let Some((line, told)) = &mut self.line {
         match &self.wish {
            Some(wish) if wish.guild == told.guild => {
               if wish != told {
                  told.clone_from(wish);
                  out.push(joined(wish, Some(line)));
               }
               return out;
            },
            _ => {
               out.push(left(line, told));
               self.line = None;
            },
         }
      }
      if let Some(wish) = &self.wish {
         self.asked = Some((Instant::now(), wish.clone()));
         out.push(joined(wish, None));
      }
      out
   }

   /// A grant came. Gives what Phoenix hears and what Fluxer is asked for.
   pub fn granted(&mut self, data: &Value, held: &State, relay: &str) -> Outcome {
      let named = |key: &str| text(data, key).filter(|value| !value.is_empty());
      let (Some(line), Some(endpoint), Some(token), Some(channel)) =
         (named("connection_id"), named("endpoint"), named("token"), id_at(data, "channel_id"))
      else {
         log::warn!("fluxer: a call came without a way to it");
         return (Vec::new(), Vec::new());
      };
      let (guild, user) = (id_at(data, "guild_id"), id_at(&held.me, "id").unwrap_or(0));
      let told = match (self.asked.take(), &self.line) {
         (_, Some((known, told))) if known == line => told.clone(),
         (Some((_, asked)), _) => asked,
         // of a connection that was given up
         (None, _) => Wish::default(),
      };
      self.line = Some((line.to_owned(), Wish { guild, channel, ..told }));
      let asks = self.settle();
      if self.line.as_ref().is_none_or(|(known, _)| known != line) {
         return (Vec::new(), asks);
      }
      let key = keep(Pass::Call(Grant {
         user,
         channel,
         line: line.to_owned(),
         endpoint: endpoint.to_owned(),
         token: token.to_owned(),
         joined: false,
      }));
      let mut events = Vec::new();
      let known = held.voices.line(line).is_some_and(|state| id_at(state, "channel_id") == Some(channel));
      if !known {
         events.push(("VOICE_STATE_UPDATE", self.made_up(user, Some(channel), guild, held)));
      }
      let mut server = json!({
         "token": key,
         "endpoint": address(relay, &key),
         "guild_id": guild.map(|guild| guild.to_string()),
      });
      if guild.is_none() {
         server["channel_id"] = json!(channel.to_string());
      }
      events.push(("VOICE_SERVER_UPDATE", server));
      (events, asks)
   }

   /// Our own voice state, before Fluxer says it.
   fn made_up(&self, user: u64, channel: Option<u64>, guild: Option<u64>, held: &State) -> Value {
      let wish = self.wish.clone().unwrap_or_default();
      let mut line = json!({
         "user_id": user.to_string(),
         "session_id": self.session,
         "channel_id": channel.map(|channel| channel.to_string()),
         "self_mute": wish.mute,
         "self_deaf": wish.deaf,
         "self_video": wish.video,
      });
      if let Some(guild) = guild {
         line["guild_id"] = json!(guild.to_string());
         if let Some(member) = held.guilds.get(&guild).map(|guild| &guild.me).filter(|member| member.is_object()) {
            line["member"] = member.clone();
         }
      }
      state(&line, held)
   }

   /// Fluxer said no. Phoenix hears where it is instead.
   pub fn refused(&mut self, held: &State) -> Vec<Event> {
      let Some(wish) = self.wish.take() else {
         return Vec::new();
      };
      self.asked = None;
      let user = id_at(&held.me, "id").unwrap_or(0);
      let still = self.line.as_ref().and_then(|(line, _)| held.voices.line(line)).cloned();
      if let (Some(state), Some((_, told))) = (&still, &mut self.line) {
         let is = |key: &str| state.get(key).and_then(Value::as_bool) == Some(true);
         told.channel = id_at(state, "channel_id").unwrap_or(told.channel);
         (told.mute, told.deaf, told.video) = (is("self_mute"), is("self_deaf"), is("self_video"));
         self.wish = Some(told.clone());
      }
      let place = still.as_ref().and_then(|state| id_at(state, "channel_id"));
      vec![("VOICE_STATE_UPDATE", self.made_up(user, place, wish.guild, held))]
   }

   /// Asks once more for what Fluxer had no time for.
   pub fn asks_again(&mut self) -> Vec<Value> {
      if self.asked.take().is_none() {
         return Vec::new();
      }
      self.settle()
   }

   /// Whether `line` is this session's connection.
   #[must_use]
   pub fn is(&self, line: &str) -> bool {
      self.line.as_ref().is_some_and(|(own, _)| own == line)
   }

   /// Our connection ended without Phoenix asking for it.
   fn ended(&mut self) {
      self.line = None;
      self.wish = None;
   }

   /// Phoenix starts, watches or ends a screen share, with an op of Discord's
   /// that Fluxer has in its voice states.
   pub fn screen(&mut self, op: u64, asked: &Value, held: &State, relay: &str) -> Outcome {
      let me = id_at(&held.me, "id").unwrap_or(0);
      let named = text(asked, "stream_key").unwrap_or_default().to_owned();
      let Some((line, told)) = &self.line else {
         return (vec![over(&named, "unauthorized")], Vec::new());
      };
      let screen = match op {
         SHARE => Screen { key: told.stream(me), of: None, viewers: Vec::new() },
         WATCH => {
            let user = named.rsplit(':').next().and_then(|user| user.parse().ok()).unwrap_or(0);
            let Some(of) = held.voices.sharing(user, told.channel) else {
               return (vec![over(&named, "stream_ended")], Vec::new());
            };
            Screen { key: named, of: Some(of.to_owned()), viewers: Vec::new() }
         },
         STOP => {
            self.screens.retain(|screen| screen.key != named);
            return (vec![over(&named, "user_requested")], self.watch());
         },
         _ => return (Vec::new(), Vec::new()),
      };
      let pass = keep(Pass::Screen { line: line.clone(), of: screen.of.clone() });
      let guild = told.guild.map(|guild| guild.to_string());
      let events = vec![
         ("STREAM_CREATE", json!({
            "stream_key": screen.key,
            "rtc_server_id": made_up_id(),
            "rtc_channel_id": told.channel.to_string(),
            "region": "automatic",
            "viewer_ids": screen.viewers.iter().map(u64::to_string).collect::<Vec<_>>(),
            "paused": false,
         })),
         ("STREAM_SERVER_UPDATE", json!({
            "stream_key": screen.key,
            "guild_id": guild,
            "token": pass,
            "endpoint": address(relay, &pass),
         })),
      ];
      self.screens.retain(|held| held.key != screen.key);
      self.screens.push(screen);
      (events, self.watch())
   }

   /// Tells Fluxer which screens are open here.
   fn watch(&mut self) -> Vec<Value> {
      let Some(wish) = &mut self.wish else {
         return Vec::new();
      };
      wish.shares = self.screens.iter().any(|screen| screen.of.is_none());
      wish.watching = self.screens.iter().filter_map(|screen| Some(wish.screen(screen.of.as_ref()?))).collect();
      self.settle()
   }

   /// Follows the screens that are open here after a voice state changed.
   fn follow(&mut self, held: &State) -> Outcome {
      let mut events = Vec::new();
      let place = self.line.as_ref().map(|(line, told)| (told.screen(line), told.channel));
      self.screens.retain_mut(|screen| {
         let Some((ours, channel)) = &place else {
            events.push(over(&screen.key, "stream_ended"));
            return false;
         };
         let there = match &screen.of {
            Some(of) => held.voices.shares(of, *channel),
            None => screen.key.rsplit(':').nth(1) == Some(channel.to_string().as_str()),
         };
         if !there {
            events.push(over(&screen.key, "stream_ended"));
            return false;
         }
         let name = screen.of.as_ref().map_or_else(|| ours.clone(), |of| {
            let place = ours.rsplit_once(':').map_or("", |(place, _)| place);
            format!("{place}:{of}")
         });
         let owner = screen.key.rsplit(':').next().and_then(|user| user.parse().ok());
         let mut viewers = held.voices.watching(&name);
         // Fluxer counts whoever looks at their own
         viewers.retain(|viewer| Some(*viewer) != owner);
         if viewers != screen.viewers {
            screen.viewers = viewers;
            events.push(("STREAM_UPDATE", json!({
               "stream_key": screen.key,
               "region": "automatic",
               "viewer_ids": screen.viewers.iter().map(u64::to_string).collect::<Vec<_>>(),
               "paused": false,
            })));
         }
         true
      });
      (events, self.watch())
   }

   /// Someone's connection changed. `state` doesn't hold it yet.
   pub fn changed(&mut self, data: &Value, held: &mut State) -> Outcome {
      let mut events = self.moved(data, held);
      let (more, asks) = self.follow(held);
      events.extend(more);
      (events, asks)
   }

   fn moved(&mut self, data: &Value, held: &mut State) -> Vec<Event> {
      let (Some(user), Some(number)) = (id_at(data, "user_id"), text(data, "connection_id")) else {
         return Vec::new();
      };
      if let Some(user) = data.get("member").and_then(|member| member.get("user")) {
         held.meet(user);
      }
      let gone = id_at(data, "channel_id").is_none();
      let before = held.voices.put(data);
      let place = Place::of(data).or_else(|| before.as_ref().and_then(Place::of));
      let Some(place) = place else {
         return Vec::new();
      };
      if self.is(number) && gone {
         self.ended();
      } else if gone && self.wish.is_some() && text(data, "session_id") == Some(&self.session) {
         // our last one, which made way for the next
         return Vec::new();
      }
      let mut out = held.voices.shown(place, user, &self.session).map_or_else(
         || {
            let mut left = state(data, held);
            left["channel_id"] = Value::Null;
            left
         },
         |line| state(line, held),
      );
      if let Place::Guild(guild) = place {
         out["guild_id"] = json!(guild.to_string());
      }
      vec![("VOICE_STATE_UPDATE", out)]
   }
}

/// What the person is told when Fluxer refuses a call with `error`, or nothing
/// when that isn't about voice.
#[must_use]
pub fn refusal(error: &Value) -> Option<&'static str> {
   let new = error.get("fluxer_voice").and_then(Value::as_bool) == Some(true);
   Some(match text(error, "code")? {
      "VOICE_E2EE_REQUIRED" if !new => "This call is encrypted, which only works in Fluxer's own app.",
      "VOICE_PERMISSION_DENIED" => "You don't have permission to join this voice channel.",
      "VOICE_MEMBER_TIMED_OUT" => "You can't join voice while you're timed out.",
      "VOICE_CHANNEL_FULL" => "This voice channel is full.",
      "STAGE_FULL" => "This stage is full.",
      "VOICE_CONNECTION_LIMIT_REACHED" => "You're already in this voice channel on too many devices.",
      "VOICE_CAMERA_USER_LIMIT" => "There are too many people here to turn on your camera.",
      "VOICE_UNCLAIMED_ACCOUNT" => "Claim your account on Fluxer to join voice.",
      "VOICE_ACCOUNT_VERIFICATION_REQUIRED" => "Verify your email address on Fluxer to join voice.",
      "VOICE_AGE_RESTRICTED" => "You must be 18 or older to join this channel.",
      "VOICE_E2EE_REQUIRED" | "VOICE_ENGINE_UNAVAILABLE" => "This call uses Fluxer's new voice system, which only works in Fluxer's own app.",
      "VOICE_P2P_CONSENT_REQUIRED" | "VOICE_P2P_UNAVAILABLE" => "This call connects people directly, which only works in Fluxer's own app.",
      "VOICE_NOT_CONFIGURED" => "Voice isn't set up on this server.",
      code if code.starts_with("VOICE_") || code.starts_with("STAGE_") => "Couldn't join this call. Try again in a moment.",
      _ => return None,
   })
}

/// Discord's ops for screen shares.
pub const SHARE: u64 = 18;
pub const STOP: u64 = 19;
pub const WATCH: u64 = 20;

/// The end of the screen share that Discord calls `key`.
fn over(key: &str, why: &str) -> Event {
   ("STREAM_DELETE", json!({ "stream_key": key, "reason": why }))
}

/// An id for something that only exists here.
fn made_up_id() -> String {
   static LAST: AtomicU64 = AtomicU64::new(0);
   const EPOCH: u64 = 1_420_070_400_000;
   let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_millis());
   let since = u64::try_from(now).unwrap_or(0).saturating_sub(EPOCH);
   ((since << 22) | (LAST.fetch_add(1, Ordering::Relaxed) & 0xFFF)).to_string()
}

fn left(line: &str, told: &Wish) -> Value {
   let guild = told.guild.map(|guild| guild.to_string());
   json!({ "op": 4, "d": { "guild_id": guild, "channel_id": null, "connection_id": line } })
}

fn joined(wish: &Wish, line: Option<&str>) -> Value {
   let mut out = json!({
      "guild_id": wish.guild.map(|guild| guild.to_string()),
      "channel_id": wish.channel.to_string(),
      "self_mute": wish.mute,
      "self_deaf": wish.deaf,
      "self_video": wish.video,
      "self_stream": wish.shares,
      "viewer_stream_keys": wish.watching,
      "is_mobile": cfg!(any(target_os = "android", target_os = "ios")),
   });
   if let Some(line) = line {
      out["connection_id"] = json!(line);
   }
   json!({ "op": 4, "d": out })
}

/// The differences between two moments of a server's voice channels.
#[must_use]
pub fn since_then(guild: u64, before: &[Value], held: &State, session: &str) -> Vec<Event> {
   let now = states(guild, held, session);
   let by_user = |list: &[Value]| -> HashMap<u64, Value> {
      list.iter().filter_map(|state| Some((id_at(state, "user_id")?, state.clone()))).collect()
   };
   let (old, new) = (by_user(before), by_user(&now));
   let left = before.iter().filter(|state| id_at(state, "user_id").is_some_and(|user| !new.contains_key(&user)));
   let left = left.map(|state| {
      let mut state = state.clone();
      state["channel_id"] = Value::Null;
      state
   });
   let changed = now.iter().filter(|state| id_at(state, "user_id").and_then(|user| old.get(&user)) != Some(*state));
   left.chain(changed.cloned()).map(|state| ("VOICE_STATE_UPDATE", state)).collect()
}
