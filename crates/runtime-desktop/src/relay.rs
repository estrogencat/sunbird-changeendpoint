//! The gateway relay. Phoenix has one gateway URL for every account, so it
//! points at this local socket, which reads the token from the first
//! identify or resume and connects to that account's server. Frames pass
//! through untouched after that, except for Spacebar servers: identify and
//! presence payloads are trimmed to their schemas, and their gateway is read
//! uncompressed so READY can be fixed up for Phoenix.

pub mod film;
mod media;
mod shrink;
mod still;
#[cfg(target_os = "linux")]
pub use still::draw as draw_still;
#[cfg(windows)]
mod upstream;
#[cfg(target_os = "linux")]
mod upstream_curl;
mod voice;
mod wire;

use std::{
   collections::BTreeMap,
   io::{self, BufRead, BufReader, Write},
   net::{Shutdown, TcpListener, TcpStream},
   sync::{
      Arc, Mutex, OnceLock, PoisonError,
      atomic::{AtomicU64, Ordering},
   },
   thread,
   time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
use upstream_curl as upstream;

use upstream::Socket;
use phoenix_spacebar::{sanitise, session::Session};
use wire::Message;

use crate::servers::{self, Identity};

/// A Spacebar account's connection to Phoenix.
struct Line {
   writer: Writer,
   /// The last dispatch's sequence number, which one of ours repeats.
   seq:    AtomicU64,
}

impl Line {
   /// Keeps the connection of the account behind `token`, if it's Spacebar's.
   fn open(token: &str, writer: &Writer) -> Option<(u64, Arc<Self>)> {
      let Identity::Jwt(user) = servers::identity(token) else {
         return None;
      };
      let line = Arc::new(Self {
         writer: writer.clone(),
         seq:    AtomicU64::new(0),
      });
      LINES
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .insert(user, line.clone());
      Some((user, line))
   }

   /// Forgets the connection, unless the account has a newer one.
   fn close(self: &Arc<Self>, user: u64) {
      let mut lines = LINES.lock().unwrap_or_else(PoisonError::into_inner);
      if lines.get(&user).is_some_and(|latest| Arc::ptr_eq(latest, self)) {
         lines.remove(&user);
      }
   }
}

/// Each Spacebar account's latest connection, by user.
static LINES: Mutex<BTreeMap<u64, Arc<Line>>> = Mutex::new(BTreeMap::new());

/// Tells Phoenix that Spacebar account `user` read `channels`, each up to a
/// message. Spacebar only announces reads made one channel at a time.
pub fn announce_read(user: u64, channels: &[(u64, u64)]) {
   let line = LINES
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .get(&user)
      .cloned();
   let Some(line) = line else {
      return;
   };
   for (channel, message) in channels {
      let event = serde_json::json!({
         "op": 0,
         "t": "MESSAGE_ACK",
         "s": line.seq.load(Ordering::Acquire),
         "d": { "channel_id": channel.to_string(), "message_id": message.to_string(), "version": 3763 },
      });
      if wire::write_message(&line.writer, &Message::Text(event.to_string().into_bytes())).is_err() {
         return;
      }
   }
}

/// The sequence number of a dispatch, which Spacebar writes ahead of its data.
fn sequence(frame: &[u8]) -> Option<u64> {
   let head = &frame[..frame.len().min(96)];
   let head = &head[..head.windows(4).position(|part| part == b"\"d\":").unwrap_or(head.len())];
   let at = head.windows(4).position(|part| part == b"\"s\":")? + 4;
   let digits = head[at..].iter().take_while(|byte| byte.is_ascii_digit()).count();
   std::str::from_utf8(&head[at..at + digits]).ok()?.parse().ok()
}

static GATEWAY: OnceLock<Option<String>> = OnceLock::new();

/// Headers passed on to the server. Origin stays behind: Discord's gateway
/// refuses any.
const FORWARDED: [&str; 2] = ["user-agent", "accept-language"];
const FALLBACK_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) DiscordPhoenix";

/// `url` through the relay when its host refuses Phoenix's referer, sends
/// pictures too large or has none of a video.
pub fn media(url: &str) -> Option<String> {
   still::route(url).or_else(|| media::route(url))
}

/// The video at `url` through the relay, when it is on another server.
pub fn video(url: &str) -> Option<String> {
   film::route(url)
}

/// Where Phoenix puts files that Fluxer wants in parts.
pub fn uploads() -> Option<String> {
   media::uploads()
}

/// The relay's `ws://` URL, started on first use.
pub fn gateway() -> Option<String> {
   GATEWAY
      .get_or_init(|| {
         let listener = TcpListener::bind(("127.0.0.1", 0))
            .map_err(|err| log::error!("relay: cannot listen: {err}"))
            .ok()?;
         let port = listener.local_addr().ok()?.port();
         thread::Builder::new()
            .name("sunbird-relay".to_owned())
            .spawn(move || {
               for stream in listener.incoming().flatten() {
                  let spawned = thread::Builder::new()
                     .name("sunbird-relay-conn".to_owned())
                     .spawn(move || {
                        if let Err(err) = relay(stream) {
                           log::warn!("relay: {err}");
                        }
                     });
                  if let Err(err) = spawned {
                     log::warn!("relay: {err}");
                  }
               }
            })
            .map_err(|err| log::error!("relay: {err}"))
            .ok()?;
         log::info!("relay: gateway relay on 127.0.0.1:{port}");
         Some(format!("ws://127.0.0.1:{port}/g"))
      })
      .clone()
}

struct Upgrade {
   path: String,
   query: String,
   headers: Vec<(String, String)>,
}

/// What Phoenix opened a connection for.
enum Incoming {
   Upgrade(Upgrade),
   /// An image fetched without Phoenix's Discord referer, and what else it
   /// sent along.
   Media(String, Vec<(String, String)>),
   /// The picture of a video.
   Still(String, Vec<(String, String)>),
   /// A video, or a part of it.
   Film {
      target:  String,
      headers: Vec<(String, String)>,
      range:   Option<String>,
      /// Only what comes ahead of it.
      head:    bool,
   },
   /// A file that goes on in parts: its name and length.
   Upload(String, usize),
}

fn handshake(stream: &mut TcpStream, reader: &mut BufReader<TcpStream>) -> io::Result<Incoming> {
   let mut line = String::new();
   reader.read_line(&mut line)?;
   let puts = line.starts_with("PUT ");
   let head = line.starts_with("HEAD ");
   let target = line.split(' ').nth(1).unwrap_or("/").to_owned();
   let query = target.find('?').map_or("", |at| &target[at..]).to_owned();
   let path = target.split('?').next().unwrap_or(&target).to_owned();
   let mut key = None;
   let mut length = None;
   let mut asks = false;
   let mut range = None;
   let mut headers = Vec::new();
   loop {
      line.clear();
      if reader.read_line(&mut line)? == 0 {
         return Err(io::ErrorKind::UnexpectedEof.into());
      }
      let header = line.trim_end();
      if header.is_empty() {
         break;
      }
      let Some((name, value)) = header.split_once(':') else {
         continue;
      };
      let name = name.trim().to_ascii_lowercase();
      let value = value.trim().to_owned();
      if name == "sec-websocket-key" {
         key = Some(value);
      } else if name == "content-length" {
         length = value.parse().ok();
      } else if name == "range" {
         range = Some(value);
      } else if name == "expect" {
         asks = value.eq_ignore_ascii_case("100-continue");
      } else if FORWARDED.contains(&name.as_str()) {
         headers.push((name, value));
      }
   }
   if key.is_none()
      && let Some(url) = target.strip_prefix(media::PREFIX)
   {
      return Ok(Incoming::Media(url.to_owned(), headers));
   }
   if key.is_none()
      && let Some(target) = target.strip_prefix(still::PREFIX)
   {
      return Ok(Incoming::Still(target.to_owned(), headers));
   }
   if key.is_none()
      && let Some(target) = target.strip_prefix(film::PREFIX)
   {
      return Ok(Incoming::Film { target: target.to_owned(), headers, range, head });
   }
   if puts
      && let Some(name) = path.strip_prefix(media::UPLOADS)
      && let Some(length) = length
   {
      if asks {
         stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
      }
      return Ok(Incoming::Upload(name.to_owned(), length));
   }
   let key =
      key.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "not a websocket upgrade"))?;
   if !headers.iter().any(|(name, _)| name == "user-agent") {
      headers.push(("user-agent".to_owned(), FALLBACK_AGENT.to_owned()));
   }
   write!(
      stream,
      "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {}\r\n\r\n",
      wire::accept_key(&key)
   )?;
   Ok(Incoming::Upgrade(Upgrade {
      path,
      query,
      headers,
   }))
}

/// Answers what isn't a gateway connection.
fn transfer(stream: &mut TcpStream, reader: &mut BufReader<TcpStream>, file: Incoming) -> io::Result<()> {
   match file {
      Incoming::Upgrade(_) => Ok(()),
      Incoming::Media(url, headers) => media::serve(stream, &url, headers),
      Incoming::Still(target, headers) => still::serve(stream, &target, headers),
      Incoming::Film { target, headers, range, head } => {
         let sent = film::serve(stream, &target, headers, range.as_deref(), head);
         // Phoenix often has enough before the end
         sent.or_else(|err| match err.kind() {
            io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted => Ok(()),
            _ => Err(err),
         })
      },
      Incoming::Upload(name, length) => media::upload(stream, reader, &name, length),
   }
}

/// The token of an identify (op 2) or resume (op 6). Never logged.
fn session_token(message: &Message) -> Option<String> {
   #[derive(serde::Deserialize)]
   struct Payload {
      op: u8,
      d: Option<Data>,
   }
   #[derive(serde::Deserialize)]
   struct Data {
      token: Option<String>,
   }
   let (Message::Text(bytes) | Message::Binary(bytes)) = message else {
      return None;
   };
   let payload = serde_json::from_slice::<Payload>(bytes).ok()?;
   matches!(payload.op, 2 | 6).then(|| payload.d.and_then(|data| data.token).unwrap_or_default())
}

type Writer = Arc<Mutex<TcpStream>>;

/// Ends both sides once the server no longer takes anything, so that Phoenix
/// connects again.
fn lost(socket: &Socket, writer: &Writer) {
   socket.shutdown(4000, b"");
   wire::close(writer, 4000, b"relay lost the server");
   let _ = writer
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .shutdown(Shutdown::Both);
}

/// Waits before a connection, unless Phoenix leaves meanwhile.
fn waited(stream: &TcpStream, wait: Duration) -> bool {
   let until = Instant::now() + wait;
   loop {
      let left = until.saturating_duration_since(Instant::now());
      if left.is_zero() {
         return true;
      }
      thread::sleep(left.min(Duration::from_millis(250)));
      let mut first = [0u8];
      let _ = stream.set_nonblocking(true);
      let seen = stream.peek(&mut first);
      let _ = stream.set_nonblocking(false);
      match seen {
         // it says nothing before a server's first frame but that it leaves
         Ok(0) => return false,
         Ok(_) if first[0] & 0x0F == 8 => return false,
         Err(err) if err.kind() != io::ErrorKind::WouldBlock => return false,
         _ => {},
      }
   }
}

/// Reads until Phoenix says whose connection this is. Gives the token and all
/// that was read, or `None` when Phoenix left first.
fn signs_in(
   reader: &mut BufReader<TcpStream>,
   writer: &Writer,
) -> io::Result<Option<(String, Vec<Message>)>> {
   let mut pending = Vec::new();
   loop {
      let message = wire::read_message(reader, writer)?;
      if matches!(message, Message::Close(..)) {
         return Ok(None);
      }
      let token = session_token(&message);
      pending.push(message);
      if let Some(token) = token {
         return Ok(Some((token, pending)));
      }
   }
}

fn relay(mut stream: TcpStream) -> io::Result<()> {
   stream.set_nodelay(true)?;
   let mut reader = BufReader::new(stream.try_clone()?);
   let upgrade = match handshake(&mut stream, &mut reader)? {
      Incoming::Upgrade(upgrade) => upgrade,
      file => return transfer(&mut stream, &mut reader, file),
   };
   let writer: Writer = Arc::new(Mutex::new(stream));
   if let Some(host) = upgrade.path.strip_prefix("/r/") {
      return voice::bridge(&mut reader, &writer, host, &upgrade.headers);
   }
   if let Some(key) = upgrade.path.strip_prefix("/l/") {
      return voice::livekit(&mut reader, &writer, key);
   }
   let Some((token, pending)) = signs_in(&mut reader, &writer)? else {
      return Ok(());
   };
   let Some(gateway) = servers::gateway_for(&token) else {
      log::warn!("relay: the token belongs to no known server, refusing");
      wire::close(&writer, 4004, b"unknown account");
      return Ok(());
   };
   if let Some((user, token)) = &gateway.fluxer {
      return fluxer(reader, &writer, &gateway.url, &upgrade.headers, pending, (*user, token));
   }
   let query = if gateway.spacebar {
      uncompressed(&upgrade.query)
   } else {
      upgrade.query.clone()
   };
   let url = format!("{}/{}", gateway.url.trim_end_matches('/'), query);
   log::info!("relay: relaying to {}", host_of(&gateway.url));
   let socket = match Socket::connect(&url, &upgrade.headers) {
      Ok(socket) => Arc::new(socket),
      Err(err) => {
         wire::close(&writer, 4000, b"relay failed");
         return Err(err);
      },
   };
   let tweaks = servers::routes().tweaks();
   let session = gateway.spacebar.then(|| {
      let say = || {
         let socket = socket.clone();
         move |payload| {
            if let Err(err) = socket.send(&Message::Text(payload)) {
               log::warn!("relay: send upstream: {err}");
            }
         }
      };
      Session::new(say(), say())
   });
   let send = |message: Message| {
      let Some(session) = &session else {
         return socket.send(&message);
      };
      match trimmed(message, gateway.takes, tweaks) {
         Message::Text(text) if !session.up(&text, || text.clone()) => Ok(()),
         message => socket.send(&message),
      }
   };
   for message in pending {
      send(message)?;
   }
   let line = Line::open(&token, &writer);
   let down = {
      let socket = socket.clone();
      let writer = writer.clone();
      let spacebar = session
         .clone()
         .zip(line.as_ref().map(|(_, line)| line.clone()))
         .map(|(session, line)| (tweaks, session, line));
      thread::Builder::new()
         .name("sunbird-relay-down".to_owned())
         .spawn(move || pump_down(&socket, &writer, spacebar.as_ref()))?
   };
   loop {
      match wire::read_message(&mut reader, &writer) {
         Ok(Message::Close(code, reason)) => {
            socket.shutdown(code, &reason);
            break;
         },
         Ok(message) => {
            if let Err(err) = send(message) {
               log::warn!("relay: send upstream: {err}");
               lost(&socket, &writer);
               break;
            }
         },
         Err(_) => {
            socket.shutdown(4000, b"");
            break;
         },
      }
   }
   let _ = down.join();
   if let Some((user, line)) = line {
      line.close(user);
   }
   Ok(())
}

/// Carries a Fluxer account's connection, whose every frame is translated.
fn fluxer(
   mut reader: BufReader<TcpStream>,
   writer: &Writer,
   gateway: &str,
   headers: &[(String, String)],
   pending: Vec<Message>,
   (user, token): (u64, &str),
) -> io::Result<()> {
   log::info!("relay: relaying to {} for Fluxer", host_of(gateway));
   let url = format!("{}/{}", gateway.trim_end_matches('/'), phoenix_spacebar::fluxer::QUERY);
   let headers: Vec<_> = headers
      .iter()
      .filter(|(name, _)| name != "user-agent")
      .cloned()
      .chain([("user-agent".to_owned(), phoenix_spacebar::fluxer::agent())])
      .collect();
   let wait = phoenix_spacebar::fluxer::rests(user);
   if !wait.is_zero() {
      log::info!("relay: Fluxer wants {} seconds of peace first", wait.as_secs());
      if !waited(reader.get_ref(), wait) {
         return Ok(());
      }
   }
   let socket = match Socket::connect(&url, &headers) {
      Ok(socket) => Arc::new(socket),
      Err(err) => {
         wire::close(writer, 4000, b"relay failed");
         return Err(err);
      },
   };
   let say = {
      let socket = socket.clone();
      move |frame| {
         if let Err(err) = socket.send(&Message::Text(frame)) {
            log::warn!("relay: send upstream: {err}");
         }
      }
   };
   let link = Arc::new(phoenix_spacebar::fluxer::link(user, &self::gateway().unwrap_or_default(), say));
   let send = |message: Message| -> io::Result<()> {
      let (Message::Text(payload) | Message::Binary(payload)) = message else {
         return socket.send(&message);
      };
      let payload = phoenix_spacebar::fluxer::with_token(&payload, token).unwrap_or(payload);
      link.up(&payload).into_iter().try_for_each(|frame| socket.send(&Message::Text(frame)))?;
      link.answers().into_iter().try_for_each(|frame| wire::write_message(writer, &Message::Text(frame)))
   };
   for message in pending {
      send(message)?;
   }
   let down = {
      let (socket, writer, link) = (socket.clone(), writer.clone(), link.clone());
      thread::Builder::new()
         .name("sunbird-relay-down".to_owned())
         .spawn(move || fluxer_down(&socket, &writer, &link, user))?
   };
   loop {
      match wire::read_message(&mut reader, writer) {
         Ok(Message::Close(code, reason)) => {
            socket.shutdown(phoenix_spacebar::fluxer::Link::left(code), &reason);
            break;
         },
         Ok(message) => {
            if let Err(err) = send(message) {
               log::warn!("relay: send upstream: {err}");
               lost(&socket, writer);
               break;
            }
         },
         Err(_) => {
            socket.shutdown(4000, b"");
            break;
         },
      }
   }
   let _ = down.join();
   Ok(())
}

fn fluxer_down(socket: &Socket, writer: &Writer, link: &phoenix_spacebar::fluxer::Link, user: u64) {
   loop {
      match socket.receive() {
         Ok(Message::Close(code, reason)) => {
            log::info!("relay: Fluxer closed {code}");
            let closed = link.closed_over(code, &String::from_utf8_lossy(&reason));
            if let Some(wait) = closed.wait {
               phoenix_spacebar::fluxer::rest_for(user, wait);
            }
            for frame in closed.first {
               let _ = wire::write_message(writer, &Message::Text(frame));
            }
            wire::close(writer, closed.code, &reason);
            break;
         },
         Ok(Message::Text(frame)) => {
            let sent = link
               .down(&frame)
               .into_iter()
               .try_for_each(|frame| wire::write_message(writer, &Message::Text(frame)));
            if sent.is_err() {
               socket.shutdown(4000, b"");
               break;
            }
         },
         Ok(other) => {
            if wire::write_message(writer, &other).is_err() {
               socket.shutdown(4000, b"");
               break;
            }
         },
         Err(err) => {
            log::info!("relay: Fluxer's connection ended: {err}");
            wire::close(writer, 4000, b"relay lost the server");
            break;
         },
      }
   }
   let _ = writer
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .shutdown(Shutdown::Both);
}

/// Server to Phoenix, until the server closes. A close outside the 4000s
/// becomes 4000 so Phoenix resumes instead of dropping the session. Spacebar
/// servers come with their tweaks, and refusing the token becomes what Discord
/// closes with then, or Phoenix would never stop trying.
fn pump_down(
   socket: &Socket,
   writer: &Writer,
   spacebar: Option<&(servers::Tweaks, Arc<Session>, Arc<Line>)>,
) {
   let mut signed_in = false;
   loop {
      match socket.receive() {
         Ok(Message::Close(code, reason)) => {
            log::info!("relay: server closed {code}");
            let refused =
               spacebar.is_some() && !signed_in && sanitise::refuses_token(code.into(), &reason);
            let code = if refused {
               log::warn!("relay: the server no longer takes this login");
               4004
            } else if (4000..5000).contains(&code) {
               code
            } else {
               4000
            };
            wire::close(writer, code, &reason);
            break;
         },
         Ok(message) => {
            let mut then = Vec::new();
            let message = match message {
               Message::Text(bytes) => {
                  let fixed = spacebar.and_then(|(tweaks, session, line)| {
                     let down = session.down(&bytes);
                     then = down.then;
                     if let Some(seq) = sequence(&bytes) {
                        signed_in = true;
                        line.seq.store(seq, Ordering::Release);
                     }
                     down
                        .frame
                        .or_else(|| voice_server(&bytes))
                        .or_else(|| sanitise::dispatch(&bytes, *tweaks))
                  });
                  Message::Text(fixed.unwrap_or(bytes))
               },
               other => other,
            };
            let sent = std::iter::once(message)
               .chain(then.into_iter().map(Message::Text))
               .try_for_each(|message| wire::write_message(writer, &message));
            if sent.is_err() {
               socket.shutdown(4000, b"");
               break;
            }
         },
         Err(err) => {
            log::info!("relay: server connection ended: {err}");
            wire::close(writer, 4000, b"relay lost the server");
            break;
         },
      }
   }
   let _ = writer
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .shutdown(Shutdown::Both);
}

/// Sends Phoenix's voice and Go Live connections through the relay, which
/// speaks WebRTC to Spacebar's voice server for it.
fn voice_server(frame: &[u8]) -> Option<Vec<u8>> {
   let names: [&[u8]; 2] = [b"\"t\":\"VOICE_SERVER_UPDATE\"", b"\"t\":\"STREAM_SERVER_UPDATE\""];
   if !names.into_iter().any(|name| sanitise::is(frame, name)) {
      return None;
   }
   let relay = gateway()?;
   let mut payload = serde_json::from_slice::<serde_json::Value>(frame).ok()?;
   let endpoint = payload.get_mut("d")?.get_mut("endpoint")?;
   *endpoint = serde_json::Value::String(voice::bridged(&relay, endpoint.as_str()?)?);
   serde_json::to_vec(&payload).ok()
}

/// A Spacebar-safe copy of a text frame from Phoenix.
fn trimmed(message: Message, takes: servers::Takes, tweaks: servers::Tweaks) -> Message {
   match message {
      Message::Text(bytes) => {
         Message::Text(sanitise::sanitise(&bytes, takes, tweaks).unwrap_or(bytes))
      },
      other => other,
   }
}

/// The query without its compression, so the relay can read and fix what
/// Spacebar servers send. Phoenix reads plain text frames either way.
fn uncompressed(query: &str) -> String {
   let Some(params) = query.strip_prefix('?') else {
      return query.to_owned();
   };
   let kept: Vec<&str> = params
      .split('&')
      .filter(|param| !param.starts_with("compress="))
      .collect();
   format!("?{}", kept.join("&"))
}

fn host_of(url: &str) -> &str {
   let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
   rest.split(['/', '?']).next().unwrap_or(rest)
}

#[cfg(test)]
mod tests {
   use super::sequence;

   #[test]
   fn reads_a_dispatchs_sequence() {
      assert_eq!(sequence(br#"{"op":0,"t":"MESSAGE_CREATE","s":42,"d":{"id":"1"}}"#), Some(42));
      assert_eq!(sequence(br#"{"op":0,"d":{"s":7}}"#), None);
      assert_eq!(sequence(br#"{"op":11}"#), None);
      assert_eq!(sequence(br#"{"op":10,"s":null,"d":{}}"#), None);
   }
}
