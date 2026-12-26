//! Sends each account's gateway to its own server.
//!
//! Phoenix opens every gateway at Discord's address, and only the identify or
//! resume it sends next says which account it is for. So an open is held and
//! answered as if it had worked, and the real connection starts at the right
//! server once the token is known. The host queues what is sent before it
//! connects, so nothing has to wait for it. Fluxer's frames are translated on
//! the way, both ways.

use std::{
   collections::HashMap,
   sync::{
      Arc,
      Mutex,
      MutexGuard,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
   thread,
   time::Duration,
};

use phoenix_spacebar::{
   fluxer::{
      self,
      Link,
   },
   sanitise,
   servers::{
      self,
      Identity,
      Takes,
      Tweaks,
   },
   session::Session,
};
use phoenix_wire::{
   DispatchEvent,
   HostCall,
   Value,
   decode_dispatch,
   edit_frames,
   encode_batch,
   encode_host_event,
};

use crate::{
   bridge::{
      self,
      Action,
   },
   host::{
      self,
      Event,
      Field,
      Method,
   },
   voice,
};

/// The close code Discord gives a token it doesn't know.
const UNKNOWN_ACCOUNT: i32 = 4004;
/// A close Phoenix resumes after.
const RESUME: i32 = 4000;
/// Where a Fluxer account's Phoenix connects again. Every gateway it opens is
/// held here, so any does, and Discord's never sees one of these.
const AGAIN: &str = "wss://gateway.discord.gg";

enum Socket {
   /// Not connected yet, with the call that opened it and what was sent since.
   Held { open: HostCall, sent: Vec<Vec<u8>> },
   /// Closed by [`stray`], until the host says so too.
   Closing,
   Connected {
      /// Whether Phoenix already took this one as open.
      opened: bool,
      /// Whether the server sent anything of the session.
      signed_in: bool,
      /// Set for a Spacebar server, whose payloads need fixing.
      fixes:  Option<Fixes>,
   },
   Fluxer {
      /// Whether Phoenix already took this one as open.
      opened: bool,
      line:   Line,
      /// What goes out once Fluxer lets the account connect again. The host
      /// knows nothing of the socket until then.
      rests:  Option<Vec<Vec<u8>>>,
   },
}

#[derive(Clone)]
struct Fixes {
   takes:   Takes,
   tweaks:  Tweaks,
   session: Arc<Session>,
}

/// A Fluxer account's connection, and the real token that signs it in.
#[derive(Clone)]
struct Line {
   user:  u64,
   link:  Arc<Link>,
   token: String,
}

impl Line {
   /// What Fluxer gets for Phoenix's `payload`.
   fn up(&self, payload: &[u8]) -> Vec<Vec<u8>> {
      let signs_in = fluxer::with_token(payload, &self.token);
      self.link.up(signs_in.as_deref().unwrap_or(payload))
   }
}

static SOCKETS: Mutex<Option<HashMap<i32, Socket>>> = Mutex::new(None);
/// Set by [`stray`], so the next open is held even without a linked account.
static STRAYED: AtomicBool = AtomicBool::new(false);

fn sockets() -> MutexGuard<'static, Option<HashMap<i32, Socket>>> {
   SOCKETS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn method_of(head: &[u8]) -> Option<Method> {
   let target = HostCall::target(head)?;
   let host = host::table()?;
   [
      Method::WebSocketOpen,
      Method::WebSocketAdopt,
      Method::WebSocketSendText,
      Method::WebSocketClose,
      Method::WebSocketSendBinary,
   ]
   .into_iter()
   .find(|method| host.call(*method) == Some(target))
}

/// Whether an `invoke` frame starting with `head` is one [`call`] reads.
pub fn wants(head: &[u8]) -> bool {
   method_of(head).is_some()
}

/// Whether `url` is a gateway and not the voice or QR login socket.
fn is_gateway(url: &str) -> bool {
   url.split_once('?')
      .is_some_and(|(_, query)| query.split('&').any(|param| param == "encoding=json"))
}

/// Takes one of Phoenix's `WebSocket` calls.
pub fn call(frame: &[u8]) -> Action {
   let (Some(method), Ok(call)) = (method_of(frame), HostCall::decode(frame)) else {
      return Action::Pass;
   };
   let Some(id) = host::field(&call.args, Field::Id).and_then(Value::as_i32) else {
      return Action::Pass;
   };
   if let Some(action) = voice::sent(id, method, &call.body) {
      return action;
   }
   match method {
      Method::WebSocketOpen | Method::WebSocketAdopt => open(id, call),
      Method::WebSocketSendText => send(id, call),
      Method::WebSocketClose => {
         let held = sockets().as_mut().and_then(|sockets| sockets.remove(&id));
         #[cfg(target_os = "android")]
         crate::notify::left(id);
         match held {
            Some(Socket::Held { .. } | Socket::Fluxer { rests: Some(_), .. }) => Action::Drop,
            Some(Socket::Fluxer { .. }) => leave(call),
            _ => Action::Pass,
         }
      },
      _ => Action::Pass,
   }
}

/// Closes Fluxer's end with a code it knows.
fn leave(mut call: HostCall) -> Action {
   let key = host::table().and_then(|host| host.key(Field::Code));
   if let Value::Obj(fields) = &mut call.args
      && let Some((_, value)) = fields.iter_mut().find(|(field, _)| Some(*field) == key)
      && let Some(code) = value.as_i32()
   {
      *value = Value::I32(i32::from(Link::left(u16::try_from(code).unwrap_or(0))));
      return Action::Replace(call.encode());
   }
   Action::Pass
}

fn open(id: i32, mut call: HostCall) -> Action {
   if let Some(action) = voice::open(id, &mut call) {
      return action;
   }
   let gateway = host::field(&call.args, Field::Url)
      .and_then(Value::as_str)
      .is_some_and(is_gateway);
   // Without an account elsewhere Discord's own connection is left alone.
   let elsewhere = || !servers::routes().linked().is_empty() || STRAYED.load(Ordering::Acquire);
   if !gateway || !elsewhere() {
      return Action::Pass;
   }
   sockets().get_or_insert_default().insert(id, Socket::Held {
      open: call,
      sent: Vec::new(),
   });
   tell(id, "open", None);
   Action::Drop
}

fn send(id: i32, mut call: HostCall) -> Action {
   let mut held = sockets();
   let Some(socket) = held.as_mut().and_then(|sockets| sockets.get_mut(&id)) else {
      drop(held);
      return stray(id, &call.body);
   };
   match socket {
      Socket::Closing => Action::Drop,
      Socket::Fluxer { line, .. } => {
         let line = line.clone();
         drop(held);
         let mut frames = line.up(&call.body);
         for frame in line.link.answers() {
            tell_text(id, &frame);
         }
         // One that still rests keeps them for later.
         if let Some(Socket::Fluxer { rests: Some(waiting), .. }) =
            sockets().as_mut().and_then(|sockets| sockets.get_mut(&id))
         {
            waiting.append(&mut frames);
            return Action::Drop;
         }
         pass_on(id, call, frames)
      },
      Socket::Connected { fixes, .. } => {
         let Some(fixes) = fixes.clone() else {
            return Action::Pass;
         };
         drop(held);
         let changed = outgoing(&mut call, &fixes);
         if fixes.session.up(&call.body, || call.encode()) {
            changed
         } else {
            Action::Drop
         }
      },
      Socket::Held { sent, .. } => {
         let Some(token) = session_token(&call.body) else {
            sent.push(call.encode());
            return Action::Drop;
         };
         let waiting = held.as_mut().and_then(|sockets| sockets.remove(&id));
         drop(held);
         match waiting {
            Some(Socket::Held { open, sent }) => connect(id, open, sent, call, &token),
            _ => Action::Pass,
         }
      },
   }
}

/// Sends Fluxer `frames` in place of the one in `call`.
fn pass_on(id: i32, mut call: HostCall, mut frames: Vec<Vec<u8>>) -> Action {
   let Some(last) = frames.pop() else {
      return Action::Drop;
   };
   for frame in frames {
      if let Err(err) = host::send_ahead(Method::WebSocketSendText, &[(Field::Id, Value::I32(id))], frame) {
         log::warn!("gateway: send: {err}");
      }
   }
   call.body = last;
   Action::Replace(call.encode())
}

/// Keeps an account from elsewhere off a gateway whose open was never seen
/// here, which can only be Discord's. Discord refuses the token, and Phoenix
/// takes that as a logout. After this close it opens another one instead.
fn stray(id: i32, body: &[u8]) -> Action {
   let discords =
      session_token(body).is_none_or(|token| matches!(servers::identity(&token), Identity::Discord));
   if discords {
      return Action::Pass;
   }
   log::warn!("gateway: an account from another server was about to sign in to Discord, connecting again");
   STRAYED.store(true, Ordering::Release);
   sockets().get_or_insert_default().insert(id, Socket::Closing);
   let args = [(Field::Id, Value::I32(id)), (Field::Code, Value::I32(1000))];
   if let Err(err) = host::send(Method::WebSocketClose, &args, Vec::new()) {
      log::warn!("gateway: close: {err}");
   }
   tell(id, "close", Some(RESUME));
   Action::Drop
}

/// The token of an identify (op 2) or resume (op 6). Never logged.
fn session_token(body: &[u8]) -> Option<String> {
   #[derive(serde::Deserialize)]
   struct Payload {
      op: u8,
      d:  Option<Data>,
   }
   #[derive(serde::Deserialize)]
   struct Data {
      token: Option<String>,
   }
   let payload = serde_json::from_slice::<Payload>(body).ok()?;
   matches!(payload.op, 2 | 6).then(|| payload.d.and_then(|data| data.token).unwrap_or_default())
}

/// Connects socket `id` to the server that holds `token`, then sends what
/// waited for it.
fn connect(
   id: i32,
   mut open: HostCall,
   sent: Vec<Vec<u8>>,
   mut identify: HostCall,
   token: &str,
) -> Action {
   let Some(gateway) = servers::gateway_for(token) else {
      log::warn!("gateway: the token belongs to no known server, refusing");
      tell(id, "close", Some(UNKNOWN_ACCOUNT));
      return Action::Drop;
   };
   if let Some((user, real)) = gateway.fluxer {
      return connect_fluxer(id, open, &sent, identify, &gateway.url, (user, real));
   }
   let fixes = gateway.spacebar.then(|| Fixes {
      takes:   gateway.takes,
      tweaks:  servers::routes().tweaks(),
      session: Session::new(
         |update| {
            if !bridge::invoke(&update) {
               log::warn!("gateway: leaving a call could not be sent");
            }
         },
         move |payload| {
            let args = [(Field::Id, Value::I32(id))];
            if let Err(err) = host::send(Method::WebSocketSendText, &args, payload) {
               log::warn!("gateway: send: {err}");
            }
         },
      ),
   });
   if fixes.is_some() && !point_at(&mut open, &gateway.url) {
      tell(id, "close", Some(RESUME));
      return Action::Drop;
   }
   log::info!("gateway: connecting to {}", host_of(&gateway.url));
   // Accounts in the background connect too, so this only counts until the
   // one on screen is known.
   if servers::viewing().is_none() {
      servers::set_viewer(servers::identity(token));
   }
   sockets().get_or_insert_default().insert(id, Socket::Connected {
      opened: false,
      signed_in: false,
      fixes: fixes.clone(),
   });
   #[cfg(target_os = "android")]
   if let servers::Identity::Jwt(user) = servers::identity(token) {
      crate::notify::opens(id, user, token);
   }
   // The identify goes on right after this, to a socket that must exist.
   if !bridge::invoke_ahead(&open.encode()) {
      sockets().get_or_insert_default().remove(&id);
      tell(id, "close", Some(RESUME));
      return Action::Drop;
   }
   for frame in sent {
      bridge::invoke_ahead(&frame);
   }
   fixes.map_or(Action::Pass, |fixes| outgoing(&mut identify, &fixes))
}

/// Connects socket `id` to Fluxer as `user`, whose real token is with it.
fn connect_fluxer(
   id: i32,
   mut open: HostCall,
   sent: &[Vec<u8>],
   identify: HostCall,
   gateway: &str,
   (user, token): (u64, String),
) -> Action {
   if !connect_to(&mut open, &format!("{}/{}", gateway.trim_end_matches('/'), fluxer::QUERY)) {
      tell(id, "close", Some(RESUME));
      return Action::Drop;
   }
   if servers::viewing().is_none() {
      servers::set_viewer(Identity::Fluxer(user));
   }
   let say = move |frame| {
      if let Err(err) = host::send(Method::WebSocketSendText, &[(Field::Id, Value::I32(id))], frame) {
         log::warn!("gateway: send: {err}");
      }
   };
   let line = Line {
      user,
      link: Arc::new(fluxer::link(user, AGAIN, say)),
      token,
   };
   let mut frames: Vec<_> = sent
      .iter()
      .filter_map(|frame| HostCall::decode(frame).ok())
      .flat_map(|call| line.up(&call.body))
      .collect();
   frames.extend(line.up(&identify.body));

   let wait = fluxer::rests(user);
   let resting = !wait.is_zero();
   sockets().get_or_insert_default().insert(id, Socket::Fluxer {
      opened: false,
      line: line.clone(),
      rests: resting.then(|| std::mem::take(&mut frames)),
   });
   if resting {
      log::info!("gateway: Fluxer wants {} seconds of peace first", wait.as_secs());
      let waits = thread::Builder::new()
         .name("sunbird-fluxer-rest".to_owned())
         .spawn(move || connect_later(id, &open, &line.link, wait));
      if waits.is_err() {
         sockets().get_or_insert_default().remove(&id);
         tell(id, "close", Some(RESUME));
      }
      return Action::Drop;
   }
   log::info!("gateway: connecting to {} for Fluxer", host_of(gateway));
   if !bridge::invoke_ahead(&open.encode()) {
      sockets().get_or_insert_default().remove(&id);
      tell(id, "close", Some(RESUME));
      return Action::Drop;
   }
   pass_on(id, identify, frames)
}

/// Opens socket `id` after `wait`, unless Phoenix left it by then.
fn connect_later(id: i32, open: &HostCall, link: &Arc<Link>, wait: Duration) {
   let ours = |socket: &Socket| matches!(socket, Socket::Fluxer { line, .. } if Arc::ptr_eq(&line.link, link));
   thread::sleep(wait);
   let frames = match sockets().as_mut().and_then(|sockets| sockets.get_mut(&id)) {
      Some(socket) if ours(socket) => match socket {
         Socket::Fluxer { rests, .. } => rests.take(),
         _ => None,
      },
      _ => None,
   };
   let Some(frames) = frames else {
      return;
   };
   if !bridge::invoke(&open.encode()) {
      sockets().get_or_insert_default().remove(&id);
      tell(id, "close", Some(RESUME));
      return;
   }
   let send = |method, args: &[(Field, Value)], body| {
      if let Err(err) = host::send(method, args, body) {
         log::warn!("gateway: after the rest: {err}");
      }
   };
   if !sockets().as_ref().and_then(|sockets| sockets.get(&id)).is_some_and(ours) {
      // Phoenix left just now, before the host knew the socket.
      send(Method::WebSocketClose, &[(Field::Id, Value::I32(id)), (Field::Code, Value::I32(RESUME))], Vec::new());
      return;
   }
   for frame in frames {
      send(Method::WebSocketSendText, &[(Field::Id, Value::I32(id))], frame);
   }
}

/// Makes `open` a plain, uncompressed connection to `gateway`, whose payloads
/// can be read and fixed. Phoenix reads those the same way.
fn point_at(open: &mut HostCall, gateway: &str) -> bool {
   let query = host::field(&open.args, Field::Url)
      .and_then(Value::as_str)
      .and_then(|url| url.split_once('?'))
      .map_or("", |(_, query)| query)
      .split('&')
      .filter(|param| !param.starts_with("compress="))
      .collect::<Vec<_>>()
      .join("&");
   connect_to(open, &format!("{}/?{query}", gateway.trim_end_matches('/')))
}

/// Makes `open` a connection to `to`, from no page of Discord's.
pub fn connect_to(open: &mut HostCall, to: &str) -> bool {
   let Some(host) = host::table() else {
      return false;
   };
   let (Some(url_key), Some((module, method))) =
      (host.key(Field::Url), host.call(Method::WebSocketOpen))
   else {
      return false;
   };
   let Value::Obj(fields) = &mut open.args else {
      return false;
   };
   let origin = host.key(Field::Origin);
   fields.retain(|(key, _)| Some(*key) != origin);
   for (key, value) in fields.iter_mut() {
      if *key == url_key
         && let Value::Str(url) = value
      {
         to.clone_into(url);
      }
   }
   open.module = module;
   open.method = method;
   true
}

/// A payload for a Spacebar server, with the real token back in it.
fn outgoing(call: &mut HostCall, fixes: &Fixes) -> Action {
   let bare = servers::undisguised_payload(&call.body);
   let body = bare.as_deref().unwrap_or(&call.body);
   match sanitise::sanitise(body, fixes.takes, fixes.tweaks).or(bare) {
      Some(body) => {
         call.body = body;
         Action::Replace(call.encode())
      },
      None => Action::Pass,
   }
}

/// Gives Phoenix a socket event of its own.
pub fn tell(id: i32, event: &str, code: Option<i32>) {
   deliver(socket_event(id, event, code, &[]));
}

/// Gives Phoenix a message on socket `id`.
pub fn tell_text(id: i32, text: &[u8]) {
   deliver(socket_event(id, "text", None, text));
}

fn deliver(frame: Option<Vec<u8>>) {
   let Some(frame) = frame else {
      log::warn!("gateway: this build names no socket events");
      return;
   };
   bridge::dispatch_deferred(frame);
}

fn socket_event(id: i32, event: &str, code: Option<i32>, body: &[u8]) -> Option<Vec<u8>> {
   let host = host::table()?;
   let mut args = vec![
      (host.key(Field::Id)?, Value::I32(id)),
      (host.key(Field::Event)?, Value::Str(event.to_owned())),
   ];
   if let Some(code) = code {
      args.push((host.key(Field::Code)?, Value::I32(code)));
   }
   Some(encode_host_event(host.event(Event::Ws)?, &Value::Obj(args), body))
}

/// Takes the open Phoenix already had out of a dispatch, and fixes what
/// Spacebar servers and Fluxer send.
pub fn filter(bytes: &[u8]) -> Action {
   if sockets().as_ref().is_none_or(HashMap::is_empty) && voice::idle() {
      return Action::Pass;
   }
   let Some(ws) = host::table().and_then(|host| host.event(Event::Ws)) else {
      return Action::Pass;
   };
   let Ok(items) = decode_dispatch(bytes) else {
      return Action::Pass;
   };
   let count = items.len();
   let edits = items
      .into_iter()
      .filter_map(|item| {
         let DispatchEvent::Host { event, args, body } = item.event else {
            return None;
         };
         if event != ws {
            return None;
         }
         let id = host::field(&args, Field::Id).and_then(Value::as_i32)?;
         let kind = host::field(&args, Field::Event).and_then(Value::as_str)?;
         let edit = received(id, kind, &args, body)?;
         let with_body = |new: Vec<u8>| {
            let head = item.offset + item.len - body.len();
            let mut frame = bytes[item.offset..head].to_vec();
            frame.extend_from_slice(&new);
            frame
         };
         Some((item.offset, match edit {
            Edit::Take => Vec::new(),
            Edit::Frame(frame) => vec![frame],
            Edit::Body(new) => vec![with_body(new)],
            Edit::Bodies(all) => all.into_iter().map(with_body).collect(),
            Edit::Close(first, code) => {
               let mut frames: Vec<_> = first.iter().filter_map(|text| socket_event(id, "text", None, text)).collect();
               frames.extend(socket_event(id, "close", Some(code), &[]));
               frames
            },
         }))
      })
      .collect::<Vec<_>>();
   if edits.is_empty() {
      return Action::Pass;
   }
   if edits.len() == count && edits.iter().all(|(_, new)| new.is_empty()) {
      return Action::Drop;
   }
   if edits.iter().any(|(_, new)| new.len() > 1) {
      return Action::Replace(spread(bytes, edits));
   }
   let edits: Vec<_> = edits.into_iter().map(|(offset, new)| (offset, new.into_iter().next())).collect();
   Action::Replace(edit_frames(bytes, &edits))
}

/// `bytes` with the frame at each offset replaced by any number of others,
/// which keep its place among the rest.
fn spread(bytes: &[u8], mut edits: Vec<(usize, Vec<Vec<u8>>)>) -> Vec<u8> {
   let mut frames = Vec::new();
   for item in decode_dispatch(bytes).unwrap_or_default() {
      if let Some((_, new)) = edits.iter_mut().find(|(offset, _)| *offset == item.offset) {
         frames.append(new);
      } else {
         frames.push(bytes[item.offset..item.offset + item.len].to_vec());
      }
   }
   encode_batch(&frames)
}

enum Edit {
   Take,
   Frame(Vec<u8>),
   Body(Vec<u8>),
   Bodies(Vec<Vec<u8>>),
   /// These messages, then a close with this code.
   Close(Vec<Vec<u8>>, i32),
}

/// Takes an event of a Fluxer account's socket. `opened` is whether
/// Phoenix took it as open before.
fn fluxer_said(line: &Line, opened: bool, kind: &str, args: &Value, body: &[u8]) -> Option<Edit> {
   match kind {
      "open" if !opened => Some(Edit::Take),
      "text" => {
         let frames = line.link.down(body);
         Some(if frames.is_empty() { Edit::Take } else { Edit::Bodies(frames) })
      },
      "close" => {
         let code = host::field(args, Field::Code).and_then(Value::as_i32);
         let reason = host::field(args, Field::Reason).and_then(Value::as_str).unwrap_or_default();
         log::info!("gateway: Fluxer ended the connection ({code:?})");
         let code = code.and_then(|code| u16::try_from(code).ok()).unwrap_or(1006);
         let closed = line.link.closed_over(code, reason);
         if let Some(wait) = closed.wait {
            fluxer::rest_for(line.user, wait);
         }
         Some(Edit::Close(closed.first, i32::from(closed.code)))
      },
      _ => None,
   }
}

fn received(id: i32, kind: &str, args: &Value, body: &[u8]) -> Option<Edit> {
   if voice::holds(id) {
      voice::received(id, kind, body);
      return Some(Edit::Take);
   }
   let mut held = sockets();
   let sockets = held.as_mut()?;
   let (opened, signed_in, fixes) = match sockets.get_mut(&id)? {
      Socket::Connected { opened, signed_in, fixes } => (opened, signed_in, fixes),
      // The host knows nothing of a held one, so this is about an older one.
      Socket::Held { .. } | Socket::Fluxer { rests: Some(_), .. } => return Some(Edit::Take),
      Socket::Fluxer { opened, line, .. } => {
         let (line, before) = (line.clone(), *opened);
         *opened = *opened || kind == "open";
         if matches!(kind, "close" | "error") {
            sockets.remove(&id);
         }
         drop(held);
         return fluxer_said(&line, before, kind, args, body);
      },
      Socket::Closing => {
         if matches!(kind, "close" | "error") {
            sockets.remove(&id);
         }
         return Some(Edit::Take);
      },
   };
   let fixes = fixes.clone();
   match kind {
      "open" if !*opened => {
         *opened = true;
         Some(Edit::Take)
      },
      "text" => {
         *signed_in = *signed_in || sanitise::is_ready(body);
         drop(held);
         let fixes = fixes?;
         let down = fixes.session.down(body);
         for frame in &down.then {
            tell_text(id, frame);
         }
         voice::note_server(body);
         #[cfg(target_os = "android")]
         crate::notify::heard(id, body);
         down.frame.or_else(|| sanitise::dispatch(body, fixes.tweaks)).map(Edit::Body)
      },
      "close" | "error" => {
         let signed_in = *signed_in;
         sockets.remove(&id);
         drop(held);
         #[cfg(target_os = "android")]
         crate::notify::left(id);
         fixes?;
         let code = host::field(args, Field::Code).and_then(Value::as_i32);
         log::info!("gateway: server ended the connection ({kind} {code:?})");
         let reason = host::field(args, Field::Reason).and_then(Value::as_str).unwrap_or_default();
         if !signed_in && code.is_some_and(|code| sanitise::refuses_token(code, reason.as_bytes())) {
            log::warn!("gateway: the server no longer takes this login");
            return socket_event(id, "close", Some(UNKNOWN_ACCOUNT), &[]).map(Edit::Frame);
         }
         // Any other code makes Phoenix drop the session.
         if kind == "error" || code.is_some_and(|code| (4000..5000).contains(&code)) {
            return None;
         }
         socket_event(id, "close", Some(RESUME), &[]).map(Edit::Frame)
      },
      _ => None,
   }
}

fn host_of(url: &str) -> &str {
   let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
   rest.split(['/', '?']).next().unwrap_or(rest)
}
