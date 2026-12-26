//! Voice on Spacebar and Fluxer servers ([`phoenix_spacebar::voice`]).
//!
//! Phoenix opens a voice websocket through the host like its gateway's. The
//! ones to servers a Spacebar gateway named connect as asked, but what goes
//! over them passes through a [`Call`], which speaks to both sides. A Fluxer
//! gateway names calls that only exist here, and a [`Leg`] speaks for them.

use std::{
   collections::HashMap,
   sync::{
      Mutex,
      MutexGuard,
      PoisonError,
   },
};

use phoenix_spacebar::{
   fluxer,
   sanitise,
   voice::{
      self,
      Call,
      Sockets,
      livekit::{
         self,
         Leg,
         Way,
      },
   },
};
use phoenix_wire::{
   HostCall,
   Value,
};

use crate::{
   bridge::Action,
   gateway,
   host::{
      self,
      Field,
      Method,
   },
};

/// What a websocket is for.
#[derive(Clone)]
enum Goal {
   /// The Spacebar server at this host.
   Spacebar(String),
   /// The Fluxer call with this key.
   Fluxer(String),
}

/// Who speaks for one.
#[derive(Clone)]
enum Voice {
   Spacebar(Call),
   Fluxer(Leg),
}

impl Voice {
   fn phoenix_sent(&self, text: &[u8]) {
      match self {
         Self::Spacebar(call) => call.phoenix_sent(text),
         Self::Fluxer(leg) => leg.phoenix_sent(text),
      }
   }

   fn server_sent(&self, frame: &[u8]) {
      match self {
         Self::Spacebar(call) => call.server_sent(frame),
         Self::Fluxer(leg) => leg.server_sent(frame),
      }
   }

   fn server_left(&self) {
      const WHY: &str = "voice server closed";
      match self {
         Self::Spacebar(call) => call.server_left(WHY),
         Self::Fluxer(leg) => leg.server_left(WHY),
      }
   }

   fn stop(&self) {
      match self {
         Self::Spacebar(call) => call.stop(),
         Self::Fluxer(leg) => leg.stop(),
      }
   }
}

enum Line {
   Opening(Goal),
   On(Voice),
   /// One that the host knows nothing of.
   Alone(Voice),
   /// Closed from here, and Phoenix already knows.
   Closing,
}

static LINES: Mutex<Option<HashMap<i32, Line>>> = Mutex::new(None);
/// The voice servers Spacebar gateways sent accounts to.
static SERVERS: Mutex<Vec<String>> = Mutex::new(Vec::new());
const MAX_SERVERS: usize = 64;

fn lines() -> MutexGuard<'static, Option<HashMap<i32, Line>>> {
   LINES.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether no voice connection goes through here.
pub fn idle() -> bool {
   lines().as_ref().is_none_or(HashMap::is_empty)
}

/// Notes the voice server a Spacebar gateway's dispatch names.
pub fn note_server(frame: &[u8]) {
   #[derive(serde::Deserialize)]
   struct Payload {
      d: Server,
   }
   #[derive(serde::Deserialize)]
   struct Server {
      endpoint: Option<String>,
   }
   let names: [&[u8]; 2] = [b"\"t\":\"VOICE_SERVER_UPDATE\"", b"\"t\":\"STREAM_SERVER_UPDATE\""];
   if !names.into_iter().any(|name| sanitise::is(frame, name)) {
      return;
   }
   let Some(endpoint) = serde_json::from_slice::<Payload>(frame)
      .ok()
      .and_then(|payload| payload.d.endpoint)
   else {
      return;
   };
   let Some(host) = voice::host_of(&endpoint) else {
      return;
   };
   let mut servers = SERVERS.lock().unwrap_or_else(PoisonError::into_inner);
   if !servers.iter().any(|known| known == host) {
      if servers.len() >= MAX_SERVERS {
         servers.remove(0);
      }
      servers.push(host.to_owned());
   }
}

/// Takes the open of a voice websocket to one of those servers.
pub fn open(id: i32, call: &mut HostCall) -> Option<Action> {
   let host = voice::host_of(host::field(&call.args, Field::Url)?.as_str()?)?.to_owned();
   if let Some(key) = fluxer::call_key(&host) {
      return Some(open_fluxer(id, call, key));
   }
   let known = SERVERS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .contains(&host);
   if !known || !gateway::connect_to(call, &voice::voice_url(&host)) {
      return None;
   }
   log::info!("voice: connecting to {host}");
   lines().get_or_insert_default().insert(id, Line::Opening(Goal::Spacebar(host)));
   Some(Action::Replace(call.encode()))
}

/// Opens the Fluxer call with this `key`. A screen in one needs no websocket of
/// its own.
fn open_fluxer(id: i32, call: &mut HostCall, key: &str) -> Action {
   match livekit::way(key) {
      Some(Way::Call(address)) if gateway::connect_to(call, &address) => {
         log::info!("voice: connecting to a Fluxer call");
         lines().get_or_insert_default().insert(id, Line::Opening(Goal::Fluxer(key.to_owned())));
         Action::Replace(call.encode())
      },
      Some(Way::Screen) => {
         gateway::tell(id, "open", None);
         match Leg::start(key, Box::new(Pair { id, frame: None })) {
            Ok(leg) => {
               lines().get_or_insert_default().insert(id, Line::Alone(Voice::Fluxer(leg)));
            },
            Err(err) => {
               log::warn!("voice: {err}");
               gateway::tell(id, "close", Some(4000));
            },
         }
         Action::Drop
      },
      _ => {
         gateway::tell(id, "close", Some(4006));
         Action::Drop
      },
   }
}

/// Takes what Phoenix sends or does on websocket `id`, or `None` when it isn't
/// one of these.
pub fn sent(id: i32, method: Method, body: &[u8]) -> Option<Action> {
   let mut held = lines();
   let lines = held.as_mut()?;
   let line = lines.get(&id)?;
   let alone = matches!(line, Line::Alone(_));
   let call = match line {
      Line::On(call) | Line::Alone(call) => Some(call.clone()),
      Line::Opening(_) => None,
      Line::Closing => return Some(Action::Drop),
   };
   if matches!(method, Method::WebSocketClose) {
      lines.remove(&id);
   }
   // A call answers through the same websockets, so nothing stays locked.
   drop(held);
   match method {
      Method::WebSocketClose => {
         if let Some(call) = call {
            call.stop();
         }
         return Some(if alone { Action::Drop } else { Action::Pass });
      },
      Method::WebSocketSendText => {
         if let Some(call) = call {
            call.phoenix_sent(body);
         }
      },
      _ => {},
   }
   Some(Action::Drop)
}

/// Whether websocket `id` is one of these, whose events [`received`] takes.
pub fn holds(id: i32) -> bool {
   lines().as_ref().is_some_and(|lines| lines.contains_key(&id))
}

/// Takes an event of websocket `id`. Phoenix hears of none of them from the
/// host, only from the call.
pub fn received(id: i32, kind: &str, body: &[u8]) {
   let mut held = lines();
   let Some(lines) = held.as_mut() else {
      return;
   };
   match (kind, lines.get(&id)) {
      ("open", Some(Line::Opening(goal))) => {
         let goal = goal.clone();
         drop(held);
         gateway::tell(id, "open", None);
         let started = match &goal {
            Goal::Spacebar(host) => {
               Call::start(host, Box::new(Pair { id, frame: Some(Method::WebSocketSendText) })).map(Voice::Spacebar)
            },
            Goal::Fluxer(key) => {
               Leg::start(key, Box::new(Pair { id, frame: Some(Method::WebSocketSendBinary) })).map(Voice::Fluxer)
            },
         };
         match started {
            Ok(call) => {
               if let Some(line) = self::lines().as_mut().and_then(|lines| lines.get_mut(&id)) {
                  *line = Line::On(call);
               } else {
                  call.stop();
               }
            },
            Err(err) => {
               log::warn!("voice: {err}");
               Pair { id, frame: None }.close_server();
               gateway::tell(id, "close", Some(4000));
            },
         }
      },
      ("close" | "error", _) => {
         let line = lines.remove(&id);
         drop(held);
         log::info!("voice: the server's connection ended ({kind})");
         match line {
            Some(Line::On(call)) => call.server_left(),
            Some(Line::Opening(_)) => gateway::tell(id, "close", Some(4015)),
            _ => {},
         }
      },
      // text from a Spacebar server, binary from a Fluxer one
      (_, Some(Line::On(call))) => {
         let call = call.clone();
         drop(held);
         call.server_sent(body);
      },
      _ => {},
   }
}

/// Both ends of websocket `id`: the host's connection and Phoenix.
struct Pair {
   id:    i32,
   /// How the server wants its messages, when there is one.
   frame: Option<Method>,
}

impl Sockets for Pair {
   fn to_phoenix(&self, text: Vec<u8>) {
      gateway::tell_text(self.id, &text);
   }

   fn close_phoenix(&self, code: u16, _reason: &str) {
      gateway::tell(self.id, "close", Some(i32::from(code)));
   }

   fn to_server(&self, text: Vec<u8>) {
      if let Some(frame) = self.frame
         && let Err(err) = host::send(frame, &[(Field::Id, Value::I32(self.id))], text)
      {
         log::warn!("voice: send to server: {err}");
      }
   }

   fn close_server(&self) {
      // Already gone when the server closed first.
      let mut held = lines();
      let Some(lines) = held.as_mut() else {
         return;
      };
      match lines.get_mut(&self.id) {
         Some(Line::Alone(_)) => {
            lines.remove(&self.id);
            return;
         },
         Some(line) => *line = Line::Closing,
         None => return,
      }
      drop(held);
      let args = [(Field::Id, Value::I32(self.id)), (Field::Code, Value::I32(1000))];
      if let Err(err) = host::send(Method::WebSocketClose, &args, Vec::new()) {
         log::warn!("voice: close: {err}");
      }
   }
}
