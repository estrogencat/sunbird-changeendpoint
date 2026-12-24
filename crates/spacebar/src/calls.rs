//! How long calls have been going.
//!
//! Spacebar doesn't keep when a call began. It gives the current time as text
//! instead, where Phoenix reads seconds, and never says when a call begins or
//! ends. So that is followed here, and a call that began before nobody saw it
//! has no time.

use std::{
   collections::HashMap,
   sync::{
      Mutex,
      PoisonError,
   },
   time::{
      SystemTime,
      UNIX_EPOCH,
   },
};

use serde::Deserialize;
use serde_json::{
   Map,
   Value,
   json,
};

use crate::sanitise;

#[derive(Default)]
struct State {
   /// The channel of everyone in a call, by server and user.
   places: HashMap<(String, String), String>,
   /// When the calls that began since then did.
   began:  HashMap<String, u64>,
}

/// One connection's calls.
#[derive(Default)]
pub struct Calls(Mutex<State>);

#[derive(Deserialize)]
struct Ready {
   #[serde(default)]
   guilds: Vec<Guild>,
}

#[derive(Deserialize)]
struct Guild {
   id:           Option<String>,
   properties:   Option<Properties>,
   voice_states: Option<Vec<Place>>,
}

#[derive(Deserialize)]
struct Properties {
   id: Option<String>,
}

#[derive(Deserialize)]
struct Place {
   #[serde(rename = "guild_id")]
   guild:   Option<String>,
   #[serde(rename = "user_id")]
   user:    Option<String>,
   #[serde(rename = "channel_id")]
   channel: Option<String>,
}

#[derive(Deserialize)]
struct Dispatch<T> {
   s: Option<u64>,
   d: T,
}

fn parse<T: for<'a> Deserialize<'a>>(frame: &[u8]) -> Option<Dispatch<T>> {
   serde_json::from_slice(frame).ok()
}

fn now() -> u64 {
   SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

/// What Discord sends when a call begins, or ends without `began`.
fn told(guild: &str, channel: &str, began: Option<u64>, seq: Option<u64>) -> Vec<u8> {
   json!({
      "op": 0,
      "t": "VOICE_CHANNEL_START_TIME_UPDATE",
      "s": seq,
      "d": { "guild_id": guild, "id": channel, "voice_start_time": began },
   })
   .to_string()
   .into_bytes()
}

impl Calls {
   fn with<T>(&self, run: impl FnOnce(&mut State) -> T) -> T {
      run(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
   }

   /// What Phoenix hears after `frame`.
   pub fn follow(&self, frame: &[u8]) -> Vec<Vec<u8>> {
      let is = |name: &str| sanitise::is(frame, format!("\"t\":\"{name}\"").as_bytes());
      if is("VOICE_STATE_UPDATE") {
         return parse::<Place>(frame).map_or_else(Vec::new, |frame| self.moved(frame.d, frame.s));
      }
      if is("READY") || is("READY_SUPPLEMENTAL") {
         if let Some(frame) = parse::<Ready>(frame) {
            frame.d.guilds.into_iter().for_each(|guild| self.began_before(guild));
         }
      } else if is("GUILD_CREATE")
         && let Some(frame) = parse::<Guild>(frame)
      {
         self.began_before(frame.d);
      }
      Vec::new()
   }

   fn began_before(&self, guild: Guild) {
      let Some(id) = guild.id.or_else(|| guild.properties?.id) else {
         return;
      };
      self.with(|state| {
         for place in guild.voice_states.into_iter().flatten() {
            if let (Some(user), Some(channel)) = (place.user, place.channel) {
               state.places.insert((id.clone(), user), channel);
            }
         }
      });
   }

   fn moved(&self, place: Place, seq: Option<u64>) -> Vec<Vec<u8>> {
      let (Some(guild), Some(user)) = (place.guild, place.user) else {
         return Vec::new();
      };
      self.with(|state| {
         let key = (guild.clone(), user);
         let old = state.places.remove(&key);
         let taken = |state: &State, channel: &str| {
            state.places.iter().any(|((own, _), at)| *own == guild && at == channel)
         };
         let mut out = Vec::new();
         if old != place.channel {
            if let Some(old) = old.filter(|old| !taken(state, old)) {
               state.began.remove(&old);
               out.push(told(&guild, &old, None, seq));
            }
            if let Some(new) = place.channel.as_ref().filter(|new| !taken(state, new)) {
               let began = now();
               state.began.insert(new.clone(), began);
               out.push(told(&guild, new, Some(began), seq));
            }
         }
         if let Some(channel) = place.channel {
            state.places.insert(key, channel);
         }
         out
      })
   }

   /// A `CHANNEL_INFO` with the times known here, `None` for any other frame.
   pub fn timed(&self, frame: &[u8]) -> Option<Vec<u8>> {
      if !sanitise::is(frame, b"\"t\":\"CHANNEL_INFO\"") {
         return None;
      }
      let mut payload = serde_json::from_slice::<Map<String, Value>>(frame).ok()?;
      let channels = payload.get_mut("d")?.get_mut("channels")?.as_array_mut()?;
      self.with(|state| {
         for channel in channels {
            let began = channel
               .get("id")
               .and_then(Value::as_str)
               .and_then(|id| state.began.get(id))
               .map_or(Value::Null, |began| Value::from(*began));
            // Other servers may know it.
            if let Some(time) = channel.get_mut("voice_start_time").filter(|time| time.is_string()) {
               *time = began;
            }
         }
      });
      serde_json::to_vec(&payload).ok()
   }
}

#[cfg(test)]
mod tests {
   use serde_json::Value;

   use super::Calls;

   #[test]
   fn times_calls_from_their_first_member() {
      let calls = Calls::default();
      let state = |user: &str, channel: &str| {
         let frame = format!(
            r#"{{"t":"VOICE_STATE_UPDATE","s":5,"op":0,"d":{{"guild_id":"1","user_id":"{user}","channel_id":{channel}}}}}"#
         );
         calls
            .follow(frame.as_bytes())
            .iter()
            .map(|frame| {
               let frame = serde_json::from_slice::<Value>(frame).unwrap();
               assert_eq!(frame["s"], 5);
               (frame["d"]["id"].as_str().unwrap().to_owned(), frame["d"]["voice_start_time"].is_u64())
            })
            .collect::<Vec<_>>()
      };
      let to = |channel: &str, begins| (channel.to_owned(), begins);
      calls.follow(br#"{"t":"READY","s":1,"op":0,"d":{"guilds":[{"properties":{"id":"1"},"voice_states":[{"user_id":"a","channel_id":"8"}]}]}}"#);
      // that call was there before.
      assert_eq!(state("b", "\"8\""), []);
      assert_eq!(state("c", "\"9\""), [to("9", true)]);
      assert_eq!(state("d", "\"9\""), []);
      // muting is no move.
      assert_eq!(state("d", "\"9\""), []);
      let info = br#"{"op":0,"t":"CHANNEL_INFO","d":{"guild_id":"1","channels":[{"id":"8","voice_start_time":"2026-12-24T00:00:00.000Z"},{"id":"9","status":null,"voice_start_time":"2026-12-24T00:00:00.000Z"}]}}"#;
      let info = serde_json::from_slice::<Value>(&calls.timed(info).unwrap()).unwrap();
      assert_eq!(info["d"]["channels"][0]["voice_start_time"], Value::Null);
      assert!(info["d"]["channels"][1]["voice_start_time"].is_u64());
      let known = br#"{"op":0,"t":"CHANNEL_INFO","d":{"guild_id":"1","channels":[{"id":"8","voice_start_time":5}]}}"#;
      assert_eq!(serde_json::from_slice::<Value>(&calls.timed(known).unwrap()).unwrap()["d"]["channels"][0]["voice_start_time"], 5);
      assert_eq!(state("c", "\"10\""), [to("10", true)]);
      assert_eq!(state("d", "\"10\""), [to("9", false)]);
      assert_eq!(state("c", "null"), []);
      assert_eq!(state("d", "null"), [to("10", false)]);
   }
}
