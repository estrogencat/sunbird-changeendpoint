//! Leaving voice while streaming.
//!
//! Phoenix ends the stream and leaves right after, and Spacebar's stream delete
//! saves the voice state it read before the leave, putting the user back in the
//! channel. So the leave waits for the server's `STREAM_DELETE`.

use std::{
   sync::{Arc, Mutex, MutexGuard, PoisonError},
   thread,
   time::Duration,
};

use serde_json::Value;

use crate::sanitise;

const WAIT: Duration = Duration::from_secs(3);

struct Held {
   key: String,
   update: Vec<u8>,
   generation: u64,
}

#[derive(Default)]
struct State {
   own: Option<String>,
   creating: Option<String>,
   deleting: Option<String>,
   held: Option<Held>,
   generation: u64,
}

/// One connection's stream and leave.
pub struct Leave {
   /// Sends a frame that was held.
   send: Box<dyn Fn(Vec<u8>) + Send + Sync>,
   state: Mutex<State>,
}

#[derive(serde::Deserialize)]
struct Frame {
   op: u8,
   #[serde(default)]
   d: Value,
}

impl Leave {
   pub fn new(send: impl Fn(Vec<u8>) + Send + Sync + 'static) -> Arc<Self> {
      Arc::new(Self {
         send: Box::new(send),
         state: Mutex::new(State::default()),
      })
   }

   fn state(&self) -> MutexGuard<'_, State> {
      self.state.lock().unwrap_or_else(PoisonError::into_inner)
   }

   /// Phoenix to the server: whether `payload` goes now. Otherwise `update`,
   /// what it is sent as, goes later.
   pub fn up(self: &Arc<Self>, payload: &[u8], update: impl FnOnce() -> Vec<u8>) -> bool {
      let Ok(frame) = serde_json::from_slice::<Frame>(payload) else {
         return true;
      };
      let mut state = self.state();
      match frame.op {
         18 => {
            state.creating = stream_prefix(&frame.d);
            true
         },
         19 => {
            let key = frame.d.get("stream_key").and_then(Value::as_str);
            if key.is_some() && key == state.own.as_deref() {
               state.deleting = state.own.take();
            }
            true
         },
         4 => {
            if let Some(held) = state.held.as_mut() {
               held.update = update();
               return false;
            }
            let Some(key) = state.deleting.clone() else {
               return true;
            };
            let channel = frame.d.get("channel_id").and_then(Value::as_str);
            if channel.is_some() && channel == stream_channel(&key) {
               return true;
            }
            state.generation += 1;
            let generation = state.generation;
            state.held = Some(Held {
               key,
               update: update(),
               generation,
            });
            drop(state);
            let leave = self.clone();
            let _ = thread::Builder::new().name("sunbird-leave".to_owned()).spawn(move || {
               thread::sleep(WAIT);
               leave.release(|held| held.generation == generation);
            });
            false
         },
         _ => true,
      }
   }

   /// Server to Phoenix: follows our own stream and lets a held update go
   /// once the stream is gone.
   pub fn down(&self, frame: &[u8]) {
      let created = sanitise::is(frame, b"\"t\":\"STREAM_CREATE\"");
      if !created && !sanitise::is(frame, b"\"t\":\"STREAM_DELETE\"") {
         return;
      }
      let Ok(payload) = serde_json::from_slice::<Value>(frame) else {
         return;
      };
      let Some(key) = payload.pointer("/d/stream_key").and_then(Value::as_str) else {
         return;
      };
      if created {
         let mut state = self.state();
         if let Some(prefix) = state.creating.take() {
            if key.starts_with(&prefix) {
               state.own = Some(key.to_owned());
            } else {
               state.creating = Some(prefix);
            }
         }
         drop(state);
         return;
      }
      {
         let mut state = self.state();
         if state.own.as_deref() == Some(key) {
            state.own = None;
         }
         if state.deleting.as_deref() == Some(key) {
            state.deleting = None;
         }
      }
      self.release(|held| held.key == key);
   }

   fn release(&self, matches: impl FnOnce(&Held) -> bool) {
      let held = {
         let mut state = self.state();
         if !state.held.as_ref().is_some_and(matches) {
            return;
         }
         state.held.take()
      };
      if let Some(held) = held {
         (self.send)(held.update);
      }
   }
}

/// The start of the stream key a Go Live request (op 18) will get.
fn stream_prefix(d: &Value) -> Option<String> {
   let text = |name: &str| d.get(name).and_then(Value::as_str);
   let channel = text("channel_id")?;
   match text("type")? {
      "guild" => Some(format!("guild:{}:{channel}:", text("guild_id")?)),
      "call" => Some(format!("call:{channel}:")),
      _ => None,
   }
}

fn stream_channel(key: &str) -> Option<&str> {
   key.rsplit(':').nth(1)
}

#[cfg(test)]
mod tests {
   use serde_json::json;

   use super::*;

   #[test]
   fn leaves_once_the_stream_is_gone() {
      let sent = Arc::new(Mutex::new(Vec::new()));
      let leave = Leave::new({
         let sent = sent.clone();
         move |frame| sent.lock().unwrap().push(frame)
      });
      let up = |payload: &str, name: &str| leave.up(payload.as_bytes(), || name.as_bytes().to_vec());
      let away = r#"{"op":4,"d":{"guild_id":null,"channel_id":null}}"#;
      assert!(up(away, "without a stream"));
      assert!(up(r#"{"op":18,"d":{"type":"guild","guild_id":"1","channel_id":"2"}}"#, "start"));
      leave.down(br#"{"t":"STREAM_CREATE","s":1,"op":0,"d":{"stream_key":"guild:1:2:3"}}"#);
      assert!(up(r#"{"op":19,"d":{"stream_key":"guild:1:2:3"}}"#, "stop"));
      // staying in the channel is no leave.
      assert!(up(r#"{"op":4,"d":{"guild_id":"1","channel_id":"2"}}"#, "mute"));
      assert!(!up(away, "leave"));
      assert!(!up(r#"{"op":4,"d":{"guild_id":"1","channel_id":"9"}}"#, "switch"));
      leave.down(br#"{"t":"STREAM_DELETE","s":2,"op":0,"d":{"stream_key":"guild:1:2:4"}}"#);
      assert!(sent.lock().unwrap().is_empty());
      leave.down(br#"{"op":0,"d":{"stream_key":"guild:1:2:3"},"s":3,"t":"STREAM_DELETE"}"#);
      assert_eq!(*sent.lock().unwrap(), [b"switch".to_vec()]);
      assert!(up(away, "after it"));
   }

   #[test]
   fn reads_stream_keys() {
      let d = json!({ "type": "guild", "guild_id": "1", "channel_id": "2" });
      assert_eq!(stream_prefix(&d).as_deref(), Some("guild:1:2:"));
      assert_eq!(stream_prefix(&json!({ "type": "call", "channel_id": "5" })).as_deref(), Some("call:5:"));
      assert_eq!(stream_channel("guild:1:2:3"), Some("2"));
      assert_eq!(stream_channel("call:5:3"), Some("5"));
   }
}
