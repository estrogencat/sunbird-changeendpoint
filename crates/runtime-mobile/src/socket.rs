//! `READY`, which Phoenix's gateway session applies itself and never passes
//! through the registry, and `READY_SUPPLEMENTAL`. Both are read off the
//! host's `@ws` events, where Java hands Rust each inflated gateway message.
//! [`deliver`] adds events of our own to those.

use std::{
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
   },
   time::Instant,
};

use memchr::memmem;
use phoenix_runtime::gateway;
use phoenix_sigs::registry::EventId;
use phoenix_wire::{
   DispatchEvent,
   HostCall,
   Key,
   decode_dispatch,
   edit_frames,
};
use serde::{
   Deserialize,
   Serialize,
};
use serde_json::{
   Map,
   Value,
   value::RawValue,
};

use crate::{
   bridge::{
      self,
      Action,
      Sink,
   },
   host::{
      Event,
      Field,
      Method,
   },
};

/// Discord's gateway JSON is compact, so `READY` and `READY_SUPPLEMENTAL` hold
/// this prefix.
const READY_PREFIX: &[u8] = br#""t":"READY"#;
/// The message with which a socket takes up its session again.
const RESUMED_TAG: &[u8] = br#""t":"RESUMED""#;
/// What an `@ws` event is named in its frame once its socket closed or failed.
/// The frame of any other holds no such text ahead of its message.
const ENDS: [&[u8]; 2] = [b"\x06\x05\0\0\0close", b"\x06\x05\0\0\0error"];

// The host stamps each message with its delivery time, so compare socket ids,
// not the whole header. Never retain the gateway payload.
#[derive(Default)]
struct Sockets(Vec<(i32, Vec<u8>)>);

static SOCKETS: Mutex<Sockets> = Mutex::new(Sockets(Vec::new()));

impl Sockets {
   fn forget(&mut self, id: i32) {
      self.0.retain(|(known, _)| *known != id);
   }

   fn observe(
      &mut self,
      frame: &[u8],
      item: &phoenix_wire::Dispatch<'_>,
      key: Option<Key>,
      tag: Option<&str>,
   ) {
      let DispatchEvent::Host {
         args: phoenix_wire::Value::Obj(fields),
         body,
         ..
      } = &item.event
      else {
         return;
      };
      // Before the host names load, the first i32 in @ws is the socket id.
      let Some(id) = fields.iter().find_map(|(k, v)| {
         if key.is_none_or(|key| key == *k) {
            v.as_i32()
         } else {
            None
         }
      }) else {
         return;
      };
      if matches!(tag, Some("READY" | "READY_SUPPLEMENTAL" | "RESUMED")) {
         self.forget(id);
         let header = &frame[item.offset..item.offset + item.len - body.len()];
         self.0.push((id, header.to_vec()));
      } else if fields
         .iter()
         .any(|(_, v)| matches!(v.as_str(), Some("close" | "error")))
      {
         self.forget(id);
      }
   }

   fn frames(&self, message: &[u8]) -> impl Iterator<Item = Vec<u8>> {
      self
         .0
         .iter()
         .rev()
         .map(move |(_, header)| [header.as_slice(), message].concat())
   }
}

/// A local event has no gateway sequence number. Try the newest socket first
/// because the previous account can remain connected during an account switch.
pub fn deliver(event: &str, data: &str, expires: Instant) {
   #[derive(Serialize)]
   struct Delivered<'a> {
      op: u8,
      s:  Option<u64>,
      t:  &'a str,
      d:  &'a RawValue,
   }
   let Ok(data) = serde_json::from_str::<&RawValue>(data) else {
      return;
   };
   let Ok(message) = serde_json::to_vec(&Delivered {
      op: 0,
      s:  None,
      t:  event,
      d:  data,
   }) else {
      return;
   };
   let sockets = SOCKETS.lock().unwrap_or_else(PoisonError::into_inner);
   if sockets.0.is_empty() {
      return;
   }
   for frame in sockets.frames(&message) {
      bridge::defer(frame, Some(expires));
   }
   drop(sockets);
   bridge::wake();
}

/// A local close on a dead connection need not produce an @ws close event.
/// Opening a socket also retires a previous connection that used its id.
pub fn observe_call(head: &[u8], frame: impl FnOnce() -> Vec<u8>) {
   let Some(host) = crate::host::table() else {
      return;
   };
   let Some(target) = HostCall::target(head) else {
      return;
   };
   let lifecycle = [
      Method::WebSocketClose,
      Method::WebSocketDropEarly,
      Method::WebSocketOpen,
   ]
   .into_iter()
   .any(|method| host.call(method) == Some(target));
   if lifecycle
      && let Some(key) = host.key(Field::Id)
      && let Ok(call) = HostCall::decode(&frame())
      && let Some(id) = call.args.field(key).and_then(phoenix_wire::Value::as_i32)
   {
      SOCKETS
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .forget(id);
   }
}

#[derive(Deserialize)]
struct Message<'a> {
   #[serde(borrow)]
   t: Option<&'a str>,
   #[serde(borrow)]
   d: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Ready<'a> {
   #[serde(borrow)]
   user: &'a RawValue,
}

#[derive(Deserialize, Serialize)]
struct User {
   #[serde(default)]
   flags:        u64,
   #[serde(default)]
   public_flags: u64,
   #[serde(flatten)]
   rest:         Map<String, Value>,
}

fn with_staff(data: &str) -> Option<String> {
   const STAFF: u64 = 1;

   let user = serde_json::from_str::<Ready<'_>>(data).ok()?.user.get();
   let mut parsed = serde_json::from_str::<User>(user).ok()?;
   parsed.flags |= STAFF;
   parsed.public_flags |= STAFF;
   let marked = serde_json::to_string(&parsed).ok()?;

   let start = user.as_ptr().addr() - data.as_ptr().addr();
   Some([&data[..start], &marked, &data[start + user.len()..]].concat())
}

pub struct Socket;

impl Sink for Socket {
   fn ops(&self, _batch: &[u8]) -> Action {
      Action::Pass
   }

   fn dispatch(&self, frame: &[u8]) -> Action {
      static READY: OnceLock<Option<EventId>> = OnceLock::new();
      static READY_SUPPLEMENTAL: OnceLock<Option<EventId>> = OnceLock::new();

      let ready = *READY.get_or_init(|| gateway::event("READY"));
      let supplemental = *READY_SUPPLEMENTAL.get_or_init(|| gateway::event("READY_SUPPLEMENTAL"));
      // iOS has no native staff hook, so the flag rides in on READY instead.
      let staff = cfg!(target_os = "ios") && phoenix_runtime::staff_enabled();
      let want_ready = staff || ready.is_some_and(gateway::listened);
      let want_supplemental = supplemental.is_some_and(gateway::listened);
      let holds = |text: &[u8]| memmem::find(frame, text).is_some();
      if !holds(READY_PREFIX) && !holds(RESUMED_TAG) && !ENDS.into_iter().any(holds) {
         return Action::Pass;
      }
      let Ok(items) = decode_dispatch(frame) else {
         return Action::Pass;
      };
      // Before the host names load, the body alone tells a gateway message.
      let host = crate::host::table();
      let ws = host.and_then(|host| host.event(Event::Ws));
      let key = host.and_then(|host| host.key(Field::Id));
      let edits = items
         .iter()
         .filter_map(|item| {
            let DispatchEvent::Host { event, body, .. } = item.event else {
               return None;
            };
            if ws.is_some_and(|number| event != number) {
               return None;
            }
            let message = serde_json::from_slice::<Message<'_>>(body).ok();
            SOCKETS
               .lock()
               .unwrap_or_else(PoisonError::into_inner)
               .observe(frame, item, key, message.as_ref().and_then(|m| m.t));
            let message = message?;
            let (event, is_ready) = match message.t {
               Some("READY") if want_ready => (ready?, true),
               Some("READY_SUPPLEMENTAL") if want_supplemental => (supplemental?, false),
               _ => return None,
            };
            let data = message.d?.get();
            let intercepted = gateway::intercept_ahead(event, data);
            let marked = (is_ready && staff)
               .then(|| with_staff(intercepted.as_deref().unwrap_or(data)))
               .flatten();
            let json = marked.or(intercepted)?;
            let start = data.as_ptr().addr() - body.as_ptr().addr();
            let head = &frame[item.offset..item.offset + item.len - body.len()];
            let mut out = Vec::with_capacity(head.len() + body.len() - data.len() + json.len());
            out.extend_from_slice(head);
            out.extend_from_slice(&body[..start]);
            out.extend_from_slice(json.as_bytes());
            out.extend_from_slice(&body[start + data.len()..]);
            Some((item.offset, Some(out)))
         })
         .collect::<Vec<_>>();
      if edits.is_empty() {
         return Action::Pass;
      }
      Action::Replace(edit_frames(frame, &edits))
   }
}

#[cfg(test)]
mod tests {
   use phoenix_wire::{
      DispatchEvent,
      HostCall,
      Key,
      Value,
      decode_dispatch,
   };

   use super::Sockets;

   // As Discord 356.7 numbers them.
   const WS: u16 = 378;
   const ID: Key = Key::new(417);
   const EVENT: Key = Key::new(443);
   const DELIVERED_AT: Key = Key::new(446);

   fn event(socket: i32, name: &str, at: i64, body: &str) -> Vec<u8> {
      let mut frame = HostCall {
         module: 63,
         method: WS,
         args:   Value::Obj(vec![
            (ID, Value::I32(socket)),
            (EVENT, Value::Str(name.to_owned())),
            (DELIVERED_AT, Value::I64(at)),
         ]),
         body:   body.as_bytes().to_vec(),
      }
      .encode();
      frame[0] = 3;
      frame
   }

   #[test]
   fn sockets_survive_reconnects_and_host_name_loading() {
      let mut sockets = Sockets::default();
      let ready = r#"{"t":"READY","s":1,"op":0,"d":{}}"#;
      let resumed = r#"{"t":"RESUMED","s":2,"op":0,"d":{}}"#;
      let hear = |sockets: &mut Sockets, frame: Vec<u8>, key| {
         let items = decode_dispatch(&frame).unwrap();
         let DispatchEvent::Host { body, .. } = &items[0].event else {
            panic!()
         };
         let tag = serde_json::from_slice::<super::Message<'_>>(body)
            .ok()
            .and_then(|m| m.t);
         sockets.observe(&frame, &items[0], key, tag);
      };
      hear(&mut sockets, event(1, "binary", 1, ready), None);
      hear(&mut sockets, event(2, "binary", 2, ready), None);
      hear(&mut sockets, event(2, "close", 3, ""), None);
      hear(
         &mut sockets,
         event(1, "binary", 4, r#"{"t":"READY_SUPPLEMENTAL"}"#),
         Some(ID),
      );
      hear(&mut sockets, event(3, "binary", 5, resumed), Some(ID));
      hear(
         &mut sockets,
         event(3, "binary", 6, r#"{"op":11,"d":"close"}"#),
         Some(ID),
      );
      hear(
         &mut sockets,
         event(4, "binary", 7, r#"{"t":"OTHER","d":{"t":"READY"}}"#),
         Some(ID),
      );
      let ours = br#"{"op":0,"s":null,"t":"MESSAGE_CREATE","d":{}}"#;
      let ids = sockets
         .frames(ours)
         .map(|frame| {
            let items = decode_dispatch(&frame).unwrap();
            let DispatchEvent::Host { args, body, event } = &items[0].event else {
               panic!("a host event");
            };
            assert_eq!((*event, *body), (WS, &ours[..]));
            args.field(ID).unwrap().as_i32().unwrap()
         })
         .collect::<Vec<_>>();
      assert_eq!(ids, [3, 1]);
      hear(&mut sockets, event(3, "error", 8, ""), Some(ID));
      sockets.forget(1);
      assert_eq!(sockets.0.len(), 0);
   }
}
