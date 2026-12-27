//! Voice on Fluxer servers, which runs on `LiveKit`.
//!
//! Phoenix's voice websocket ends here, as `LiveKit` has nothing like Discord's
//! voice server: this side makes up what that one would say. The platform
//! holds the websocket to `LiveKit` too, and hands both to a [`Leg`].
//!
//! Phoenix opens a connection of its own for every screen share, while
//! `LiveKit` has them in the call. So a call here ([`Room`]) has one of
//! Phoenix's connections for itself, and more for the screens.

mod peer;
mod signal;

use std::{
   collections::{BTreeSet, HashMap},
   io,
   net::{SocketAddr, UdpSocket},
   sync::{
      Arc, Mutex, MutexGuard, PoisonError,
      atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
      mpsc::{self, Receiver, RecvTimeoutError, Sender},
   },
   time::{Duration, Instant},
};

use aes_gcm::aead::{OsRng, rand_core::RngCore};
use phoenix_fluxer::voice::{self, Grant, Pass};
use serde_json::{Value, json};
use str0m::{
   Event, Rtc,
   bwe::{Bitrate, BweKind},
   change::SdpPendingOffer,
   channel::ChannelId,
   media::{Direction, KeyframeRequestKind, MediaKind, Mid, Pt},
   rtp::{ExtensionValues, RtpPacket, RtpWrite, SeqNo, Ssrc},
};

use self::{
   peer::{Peer, Turn},
   signal::{Person, Said, Side, Source},
};
use super::{
   FIRST_ROOM, Frame, H264_PROFILE, IDLE, LEAST_ROOM, MOST_LATE, MOST_ROOM, OPUS, PHOENIX_HEARTBEAT_MS, SILENCE_LEN, Sockets,
   now_ms,
   phoenix::{MODE, Opened, PHOENIX_OPUS, Phoenix, Taken},
   read_udp, spawn, ssrc_field, streams_active,
};

/// How long Phoenix takes to listen after it got its key. It ignores whoever
/// is named before.
const SETTLE: Duration = Duration::from_millis(300);
/// How long the way to `LiveKit` may take.
const PATIENCE: Duration = Duration::from_secs(20);
/// How loud others see us while we speak, as Phoenix never says.
const LOUDNESS: i8 = -30;
const QUIET: i8 = -127;
/// Phoenix ends each time it speaks with some of these.
const SILENCE: [u8; 3] = [0xF8, 0xFF, 0xFE];
/// How many of them it needs to show that someone stopped. Fluxer's clients
/// send on all the time, and Phoenix shows whoever it gets sound from as
/// speaking.
const LAST_ONES: u8 = 5;
/// How long the end of a word may be too quiet to count as a voice.
const TAIL: Duration = Duration::from_millis(300);
/// The size of a video whose real one Phoenix doesn't say.
const USUAL_SIZE: (u32, u32) = (1280, 720);
/// The data channel that Fluxer's clients agree on codecs over.
const RELIABLE: &str = "_reliable";
const CODECS_TOPIC: &str = "fluxer.rtc.codec-negotiation.v1";

/// Phoenix connects again after this.
const AGAIN: u16 = 4015;
/// It doesn't after this.
const OVER: u16 = 4014;
/// It asks its gateway for a new way in after this.
const ANEW: u16 = 4006;

enum Work {
   /// Another of Phoenix's connections, for a screen.
   Joins(Box<Line>),
   Phoenix(u32, Vec<u8>, SocketAddr),
   Asked(u32, Frame),
   Server(Side, Vec<u8>, SocketAddr),
   Said(Vec<u8>),
   Left(u32),
}

/// Phoenix's websocket, and for a call the one to `LiveKit`.
struct End {
   number:  u32,
   /// Whether it is the call's, and not a screen's.
   call:    bool,
   sockets: Box<dyn Sockets>,
   seq:     AtomicU64,
   closed:  Arc<AtomicBool>,
   /// Whether Phoenix comes back after it closed.
   returns: AtomicBool,
   work:    Sender<Work>,
}

impl End {
   fn new(call: bool, sockets: Box<dyn Sockets>, work: Sender<Work>) -> Arc<Self> {
      static LAST: AtomicU32 = AtomicU32::new(0);
      Arc::new(Self {
         number: LAST.fetch_add(1, Ordering::Relaxed),
         call,
         sockets,
         seq: AtomicU64::new(0),
         closed: Arc::default(),
         returns: AtomicBool::new(false),
         work,
      })
   }

   fn say(&self, op: u64, d: &Value) {
      let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
      self.sockets.to_phoenix(json!({ "op": op, "d": d, "seq": seq }).to_string().into_bytes());
   }

   /// Whether it was still open.
   fn over(&self) -> bool {
      if self.closed.swap(true, Ordering::AcqRel) {
         return false;
      }
      if self.call {
         self.sockets.to_server(signal::leave());
      }
      let _ = self.work.send(Work::Left(self.number));
      true
   }

   fn close(&self, code: u16, reason: &str) {
      self.returns.store(code == AGAIN, Ordering::Release);
      if self.over() {
         log::info!("voice: {} closed: {reason}", if self.call { "call" } else { "screen" });
         self.sockets.close_server();
         self.sockets.close_phoenix(code, reason);
      }
   }
}

/// One voice connection of Phoenix's to a Fluxer server.
#[derive(Clone)]
pub struct Leg {
   end: Arc<End>,
}

/// What a connection of Phoenix's needs.
pub enum Way {
   /// A websocket to this address.
   Call(String),
   /// Nothing, as the call it belongs to is open.
   Screen,
}

/// The way in that the gateway gave Phoenix as `key`.
#[must_use]
pub fn way(key: &str) -> Option<Way> {
   Some(match voice::pass(key)? {
      Pass::Call(grant) => Way::Call(signal::address(&grant.endpoint, &grant.token)),
      Pass::Screen { .. } => Way::Screen,
   })
}

/// The open calls, by the number of our voice connection.
static ROOMS: Mutex<Vec<(String, Sender<Work>)>> = Mutex::new(Vec::new());

fn rooms() -> MutexGuard<'static, Vec<(String, Sender<Work>)>> {
   ROOMS.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Leg {
   /// Joins with `key`, whose websocket is open if it needs one, and greets
   /// Phoenix.
   pub fn start(key: &str, sockets: Box<dyn Sockets>) -> io::Result<Self> {
      let gone = || io::Error::new(io::ErrorKind::NotFound, "no such call");
      let udp = Phoenix::socket()?;
      let end = match voice::pass(key).ok_or_else(gone)? {
         Pass::Call(grant) => {
            let (work, inbox) = mpsc::channel();
            let end = End::new(true, sockets, work.clone());
            let name = grant.line.clone();
            let line = Line::new(end.clone(), Role::Call, udp.try_clone()?)?;
            let room = Room::new(key.to_owned(), grant, line)?;
            listen("sunbird-voice-up", &end, room.up.socket()?, |packet, from| Work::Server(Side::Up, packet, from))?;
            listen("sunbird-voice-down", &end, room.down.socket()?, |packet, from| Work::Server(Side::Down, packet, from))?;
            spawn("sunbird-voice-media", move || room.run(&inbox))?;
            let mut rooms = rooms();
            rooms.retain(|(held, _)| *held != name);
            rooms.push((name, work));
            end
         },
         Pass::Screen { line, of } => {
            let work = rooms().iter().find(|(held, _)| *held == line).map(|(_, work)| work.clone()).ok_or_else(gone)?;
            let end = End::new(false, sockets, work.clone());
            let role = of.map_or(Role::Share, Role::Watch);
            let line = Line::new(end.clone(), role, udp.try_clone()?)?;
            work.send(Work::Joins(Box::new(line))).map_err(|_| gone())?;
            end
         },
      };
      let number = end.number;
      listen("sunbird-voice-udp", &end, udp, move |packet, from| Work::Phoenix(number, packet, from))?;
      end.say(8, &json!({ "v": 9, "heartbeat_interval": PHOENIX_HEARTBEAT_MS }));
      Ok(Self { end })
   }

   #[must_use]
   pub fn ended(&self) -> bool {
      self.end.closed.load(Ordering::Acquire)
   }

   pub fn phoenix_sent(&self, text: &[u8]) {
      let Ok(frame) = serde_json::from_slice::<Frame>(text) else {
         return;
      };
      if frame.op == 3 {
         let t = frame.d.get("t").cloned().unwrap_or(frame.d);
         self.end.sockets.to_phoenix(json!({ "op": 6, "d": { "t": t } }).to_string().into_bytes());
      } else {
         let _ = self.end.work.send(Work::Asked(self.end.number, frame));
      }
   }

   pub fn server_sent(&self, frame: &[u8]) {
      let _ = self.end.work.send(Work::Said(frame.to_vec()));
   }

   /// Phoenix closed its side.
   pub fn phoenix_left(&self, reason: &str) {
      self.end.close(1000, reason);
   }

   /// `LiveKit` closed its side.
   pub fn server_left(&self, reason: &str) {
      self.end.close(AGAIN, reason);
   }

   /// Ends it when both websockets are already on their way out.
   pub fn stop(&self) {
      self.end.over();
   }
}

fn listen(
   name: &str,
   end: &Arc<End>,
   socket: UdpSocket,
   wrap: impl Fn(Vec<u8>, SocketAddr) -> Work + Send + 'static,
) -> io::Result<()> {
   let (closed, work) = (end.closed.clone(), end.work.clone());
   spawn(name, move || read_udp(&socket, &closed, |packet, from| work.send(wrap(packet, from)).is_ok()))
}

/// What one of Phoenix's connections is for.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Role {
   Call,
   /// Our own screen.
   Share,
   /// The screen of whoever has this voice connection.
   Watch(String),
}

impl Role {
   /// What we send over it.
   const fn sources(&self) -> Option<(Source, Source)> {
      match self {
         Self::Call => Some((Source::Microphone, Source::Camera)),
         Self::Share => Some((Source::ScreenAudio, Source::Screen)),
         Self::Watch(_) => None,
      }
   }

   /// Whether `source` of the person with the connection `line` comes over it.
   fn takes(&self, source: Source, line: &str) -> bool {
      match self {
         Self::Call => matches!(source, Source::Microphone | Source::Camera),
         Self::Share => false,
         Self::Watch(of) => of == line && matches!(source, Source::Screen | Source::ScreenAudio),
      }
   }
}

/// What Phoenix knows of someone, 0 for what they don't send.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Told {
   audio: u32,
   video: u32,
   size:  (u64, u64),
}

/// One of Phoenix's connections.
struct Line {
   end:     Arc<End>,
   role:    Role,
   port:    u16,
   phoenix: Phoenix,
   /// The SSRC Phoenix has for its own audio.
   ssrc:    u32,
   /// The one of its own video, 0 while that is off.
   video:   u32,
   /// When Phoenix can hear of others, once it has its key.
   settled: Option<Instant>,
   open:    bool,
   /// The payload type Phoenix has for each codec.
   codecs:  HashMap<String, u8>,
   told:    HashMap<u64, Told>,
}

impl Line {
   fn new(end: Arc<End>, role: Role, udp: UdpSocket) -> io::Result<Self> {
      let port = udp.local_addr()?.port();
      let mut phoenix = Phoenix::new(udp);
      phoenix.feedback.set_room(Some(FIRST_ROOM.as_u64()));
      Ok(Self {
         end,
         role,
         port,
         phoenix,
         ssrc: fresh(),
         video: 0,
         settled: None,
         open: false,
         codecs: HashMap::new(),
         told: HashMap::new(),
      })
   }

   /// Names someone to Phoenix, or what is new about them.
   fn tell(&self, user: u64, now: Told) {
      let id = user.to_string();
      if !self.told.contains_key(&user) {
         self.end.say(11, &json!({ "user_ids": [id] }));
      }
      let streams = if now.video == 0 {
         json!([])
      } else {
         json!([{
            "type": "video",
            "rid": "100",
            "ssrc": now.video,
            "rtx_ssrc": 0,
            "active": true,
            "quality": 100,
            "max_bitrate": MOST_ROOM.as_u64(),
            "max_framerate": 60,
            "max_resolution": { "type": "fixed", "width": now.size.0, "height": now.size.1 },
         }])
      };
      self.end.say(12, &json!({
         "user_id": id,
         "audio_ssrc": now.audio,
         "video_ssrc": now.video,
         "rtx_ssrc": 0,
         "streams": streams,
      }));
      if now.audio != 0 && self.told.get(&user).is_none_or(|before| before.audio != now.audio) {
         let kind = if self.role == Role::Call { 1 } else { 2 };
         self.end.say(5, &json!({ "user_id": id, "ssrc": now.audio, "speaking": kind, "delay": 0 }));
      }
   }
}

/// Something we send.
struct Ours {
   cid:    String,
   source: Source,
   /// `LiveKit`'s name for it, once it agreed.
   sid:    Option<String>,
   mid:    Option<Mid>,
   seq:    u64,
   /// Whether it is off for now.
   off:    bool,
   /// Whether it is over for good.
   ending: bool,
}

/// Where the packets of one SSRC go.
struct Route {
   number: u32,
   /// The SSRC Phoenix knows it by.
   ssrc:   u32,
   ear:    Ear,
}

/// Tells voices from silence.
#[derive(Clone, Debug, Default)]
struct Ear {
   /// Since when nobody speaks.
   quiet: Option<Instant>,
   /// How many packets came since that was certain.
   ended: u8,
}

/// What Phoenix gets for a packet of someone's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Heard {
   AsIs,
   Silence,
   Nothing,
}

impl Ear {
   fn hears(&mut self, payload: &[u8], now: Instant) -> Heard {
      if voiced(payload) {
         *self = Self::default();
         return Heard::AsIs;
      }
      if now.duration_since(*self.quiet.get_or_insert(now)) < TAIL {
         return Heard::AsIs;
      }
      if self.ended < LAST_ONES {
         self.ended += 1;
         return Heard::Silence;
      }
      Heard::Nothing
   }
}

/// Whether the encoder heard a voice in this Opus packet. Only its modes for
/// speech say so, the others are tiny when there is nothing.
fn voiced(payload: &[u8]) -> bool {
   const FIRST_OTHER: u8 = 16;
   let (Some(head), true) = (payload.first(), payload.len() > SILENCE_LEN) else {
      return false;
   };
   let mode = head >> 3;
   if mode >= FIRST_OTHER || head & 3 != 0 {
      return true;
   }
   // one bit for each 20 ms comes first
   let marks = match mode {
      2 | 6 | 10 => 0xC0,
      3 | 7 | 11 => 0xE0,
      _ => 0x80,
   };
   payload[1] & marks != 0
}

struct Room {
   key:       String,
   grant:     Grant,
   /// The server's name for us.
   me:        String,
   end:       Arc<End>,
   lines:     Vec<Line>,
   up:        Peer,
   down:      Peer,
   pending:   Option<SdpPendingOffer>,
   /// Something changed while an offer was on its way.
   again:     bool,
   /// Where Fluxer's clients hear from us.
   channel:   Option<ChannelId>,
   ours:      Vec<Ours>,
   people:    HashMap<String, Person>,
   /// The tracks asked for.
   wanted:    BTreeSet<String>,
   /// Which track each SSRC brings.
   arriving:  HashMap<u32, String>,
   /// What each of the server's payload types stands for.
   names:     HashMap<u8, String>,
   /// The SSRC that a track has on one of Phoenix's connections.
   heard:     HashMap<(u32, String), u32>,
   routes:    HashMap<u32, Route>,
   /// How well each video is wanted, and whether at all.
   quality:   HashMap<String, Option<u64>>,
   since:     Instant,
   ping:      Duration,
   next_ping: Option<Instant>,
   rtt:       Duration,
   counts:    (u64, u64),
}

impl Room {
   fn new(key: String, grant: Grant, line: Line) -> io::Result<Self> {
      let sends = Rtc::builder().clear_codecs().enable_opus(true, false).enable_bwe(Some(FIRST_ROOM));
      let mut sends = sends.set_bwe_smoothing(false);
      sends.codec_config().add_h264(Pt::from(H264), Some(Pt::from(H264_RTX)), true, H264_PROFILE);
      let gets = Rtc::builder()
         .clear_codecs()
         .enable_opus(true, false)
         .enable_h264(true)
         .enable_h265(true)
         .enable_vp8(true)
         .enable_av1(true);
      Ok(Self {
         key,
         grant,
         me: String::new(),
         end: line.end.clone(),
         lines: vec![line],
         up: Peer::new(sends)?,
         down: Peer::new(gets)?,
         pending: None,
         again: false,
         channel: None,
         ours: Vec::new(),
         people: HashMap::new(),
         wanted: BTreeSet::new(),
         arriving: HashMap::new(),
         names: HashMap::new(),
         heard: HashMap::new(),
         routes: HashMap::new(),
         quality: HashMap::new(),
         since: Instant::now(),
         ping: Duration::from_secs(5),
         next_ping: None,
         rtt: Duration::ZERO,
         counts: (0, 0),
      })
   }

   fn run(mut self, inbox: &Receiver<Work>) {
      loop {
         let now = Instant::now();
         let due = self
            .lines
            .iter()
            .flat_map(|line| [line.phoenix.due(), line.settled])
            .chain([self.up.due, self.down.due, self.next_ping])
            .flatten()
            .min()
            .map_or(now + IDLE, |due| due.min(now + IDLE));
         match inbox.recv_timeout(due.saturating_duration_since(now)) {
            Err(RecvTimeoutError::Disconnected) => break,
            Ok(Work::Left(number)) => {
               if number == self.end.number {
                  break;
               }
               self.screen_left(number);
            },
            Ok(Work::Joins(line)) => {
               self.lines.push(*line);
               self.choose();
            },
            Ok(Work::Phoenix(number, packet, from)) => self.phoenix_packet(number, &packet, from),
            Ok(Work::Asked(number, frame)) => self.asked(number, &frame),
            Ok(Work::Server(side, packet, from)) => {
               self.peer(side).receive(&packet, from);
               self.drain(side);
            },
            Ok(Work::Said(frame)) => self.said(signal::read(&frame)),
            Err(RecvTimeoutError::Timeout) => {},
         }
         self.tick(Instant::now());
      }
      voice::note_joined(&self.key, false);
      // the screens in it come back with it
      let code = if self.end.returns.load(Ordering::Acquire) { AGAIN } else { OVER };
      for line in &self.lines {
         line.end.close(code, "the call ended");
      }
      rooms().retain(|(line, _)| *line != self.grant.line);
      log::info!("voice: {} packets out and {} in", self.counts.0, self.counts.1);
   }

   const fn peer(&mut self, side: Side) -> &mut Peer {
      match side {
         Side::Up => &mut self.up,
         Side::Down => &mut self.down,
      }
   }

   fn line(&mut self, number: u32) -> Option<&mut Line> {
      self.lines.iter_mut().find(|line| line.end.number == number)
   }

   fn tick(&mut self, now: Instant) {
      for side in [Side::Up, Side::Down] {
         if self.peer(side).due.is_some_and(|due| due <= now) {
            self.peer(side).tick(now);
            self.drain(side);
         }
      }
      if self.next_ping.is_some_and(|due| due <= now) {
         self.next_ping = Some(now + self.ping);
         self.request(signal::ping(now_ms(), u64::try_from(self.rtt.as_millis()).unwrap_or(0)));
      }
      let mut settled = false;
      for line in &mut self.lines {
         line.phoenix.tick(now, line.ssrc, line.video);
         if line.settled.is_some_and(|due| due <= now) {
            line.settled = None;
            line.open = true;
            settled = true;
         }
      }
      if settled {
         self.route();
      }
      if !self.down.connected && now.duration_since(self.since) > PATIENCE {
         self.end.close(AGAIN, "no way to the voice server");
      }
   }

   fn request(&self, request: Vec<u8>) {
      self.end.sockets.to_server(request);
   }

   fn drain(&mut self, side: Side) {
      let mut events = Vec::new();
      let turn = self.peer(side).drain(|event| events.push(event));
      for event in events {
         match event {
            Event::RtpPacket(packet) => self.play(&packet),
            Event::KeyframeRequest(asked) if side == Side::Up => self.keyframe_wanted(asked.mid),
            Event::EgressBitrateEstimate(BweKind::Twcc { estimate, .. }) => self.share_room(estimate),
            Event::ChannelOpen(id, name) if side == Side::Up && name == RELIABLE => {
               self.channel = Some(id);
               self.say_codecs();
            },
            _ => {},
         }
      }
      match turn {
         Some(Turn::Connected) => log::info!("voice: {side:?} connected"),
         Some(Turn::Lost) => self.end.close(AGAIN, "the voice connection dropped"),
         None => {},
      }
   }

   /// What Phoenix says over one of its websockets.
   fn asked(&mut self, number: u32, frame: &Frame) {
      let key = self.key.clone();
      let Some(line) = self.line(number) else {
         return;
      };
      match frame.op {
         0 => {
            let ready = json!({
               "ssrc": line.ssrc,
               "ip": "127.0.0.1",
               "port": line.port,
               "modes": [MODE],
               "experiments": [],
               "streams": frame.d.get("streams").cloned().unwrap_or_else(|| json!([])),
            });
            line.end.say(2, &ready);
         },
         1 => {
            line.codecs = payload_types(&frame.d);
            line.end.say(4, &json!({
               "mode": MODE,
               "secret_key": line.phoenix.key().to_vec(),
               "audio_codec": "opus",
               "video_codec": "H264",
               "media_session_id": format!("{key}-{number}"),
               "dave_protocol_version": 0,
            }));
            line.settled = Some(Instant::now() + SETTLE);
         },
         7 => line.end.close(ANEW, "resume unsupported"),
         12 => self.video_changed(number, &frame.d),
         15 => self.video_wanted(number, &frame.d),
         _ => {},
      }
   }

   fn said(&mut self, said: Said) {
      match said {
         Said::Joined { me, others, ping } => {
            log::info!("voice: joined a call with {} others", others.len());
            voice::note_joined(&self.key, true);
            self.ping = Duration::from_secs(ping);
            self.next_ping = Some(Instant::now());
            self.me.clone_from(&me.sid);
            self.people_changed(others.into_iter().chain([me]).collect());
         },
         Said::Offer(sdp) => match self.down.answer(&sdp) {
            Ok((answer, ways)) => {
               self.request(signal::answer(&answer));
               self.trickle(Side::Down, ways);
               (self.arriving, self.names) = arriving(&sdp);
               self.route();
               self.drain(Side::Down);
            },
            Err(err) => {
               log::warn!("voice: the server's offer didn't apply: {err}");
               self.end.close(AGAIN, "voice setup failed");
            },
         },
         Said::Answer(sdp) => {
            let Some(pending) = self.pending.take() else {
               return;
            };
            match self.up.accept(pending, &sdp) {
               Ok(ways) => self.trickle(Side::Up, ways),
               Err(err) => log::warn!("voice: the server's answer didn't apply: {err}"),
            }
            self.drain(Side::Up);
            if std::mem::take(&mut self.again) {
               self.negotiate();
            }
         },
         Said::Candidate(side, line) => {
            let way = self.peer(side).candidate(&line);
            self.trickle(side, way);
            self.drain(side);
         },
         Said::People(people) => self.people_changed(people),
         Said::Published { cid, sid } => {
            if let Some(ours) = self.ours.iter_mut().find(|ours| ours.cid == cid) {
               let off = ours.off.then(|| signal::mute(&sid, true));
               ours.sid = Some(sid);
               if let Some(off) = off {
                  self.request(off);
               }
               self.negotiate();
            }
         },
         Said::Leave { again, reason } => {
            self.end.close(if again { AGAIN } else { OVER }, &format!("the server ended the call ({reason})"));
         },
         // what a moderator does to us only counts once we did it too
         Said::Muted { sid, muted } => self.request(signal::mute(&sid, muted)),
         Said::Token(token) => voice::renew(&self.key, token),
         Said::Pong(sent) => self.rtt = Duration::from_millis(now_ms().saturating_sub(sent)),
         Said::Refused(why) => log::warn!("voice: the server refused: {why}"),
         Said::Nothing => {},
      }
   }

   fn trickle(&self, side: Side, ways: impl IntoIterator<Item = String>) {
      for way in ways {
         self.request(signal::trickle(side, &way));
      }
   }

   fn publish(&mut self, source: Source, size: Option<(u32, u32)>) {
      let cid = format!("{:016x}", OsRng.next_u64());
      self.request(signal::add_track(&cid, source, size));
      self.ours.push(Ours {
         cid,
         source,
         sid: None,
         mid: None,
         seq: 0,
         off: false,
         ending: false,
      });
   }

   /// Offers what we send, with what is new.
   fn negotiate(&mut self) {
      if self.pending.is_some() {
         self.again = true;
         return;
      }
      let first = !self.up.described();
      let mut change = self.up.rtc.sdp_api();
      if first {
         change.add_channel(RELIABLE.to_owned());
      }
      for ours in &mut self.ours {
         match ours.mid {
            None if ours.sid.is_some() => {
               let kind = if ours.source.is_video() { MediaKind::Video } else { MediaKind::Audio };
               ours.mid = Some(change.add_media(kind, Direction::SendOnly, None, Some(ours.cid.clone()), None));
            },
            Some(mid) if ours.ending => change.set_direction(mid, Direction::Inactive),
            _ => {},
         }
      }
      self.ours.retain(|ours| !ours.ending);
      let Some((offer, pending)) = change.apply() else {
         return;
      };
      self.pending = Some(pending);
      self.request(signal::offer(&offer.to_sdp_string()));
      self.drain(Side::Up);
   }

   fn people_changed(&mut self, people: Vec<Person>) {
      let mut new = false;
      for person in people {
         if person.user == self.grant.user {
            let speaks = person.sid == self.me && person.sends.contains(&Source::Microphone);
            if speaks && !self.ours.iter().any(|ours| ours.source == Source::Microphone) {
               self.publish(Source::Microphone, None);
            }
            continue;
         }
         if person.gone {
            self.people.remove(&person.sid);
         } else {
            new |= self.people.insert(person.sid.clone(), person).is_none();
         }
      }
      if new {
         self.say_codecs();
      }
      self.choose();
   }

   /// Asks for what Phoenix plays, and no longer for what it doesn't.
   fn choose(&mut self) {
      let wanted: BTreeSet<String> = self
         .people
         .values()
         .flat_map(|person| person.tracks.iter().map(|track| (track, person.line.as_str())))
         .filter(|(track, line)| {
            !(track.muted && track.source.is_video())
               && self.lines.iter().any(|to| to.role.takes(track.source, line))
         })
         .map(|(track, _)| track.sid.clone())
         .collect();
      for (tracks, on) in [(wanted.difference(&self.wanted), true), (self.wanted.difference(&wanted), false)] {
         let tracks: Vec<&str> = tracks.map(String::as_str).collect();
         if !tracks.is_empty() {
            self.request(signal::subscribe(tracks, on));
         }
      }
      self.heard.retain(|(_, sid), _| wanted.contains(sid));
      self.quality.retain(|sid, _| wanted.contains(sid));
      self.wanted = wanted;
      self.route();
   }

   /// Works out where each track goes, and tells Phoenix what is new.
   fn route(&mut self) {
      let mut before = std::mem::take(&mut self.routes);
      // always in the same order, for someone who is here twice
      let mut arriving: Vec<_> = self.arriving.iter().collect();
      arriving.sort_unstable_by_key(|(_, sid)| *sid);
      for line in &mut self.lines {
         if !line.open {
            continue;
         }
         let number = line.end.number;
         let mut now: HashMap<u64, Told> = HashMap::new();
         if line.role == Role::Call {
            now.extend(self.people.values().map(|person| (person.user, Told::default())));
         }
         for &(theirs, sid) in &arriving {
            let found = self.people.values().find_map(|person| {
               let track = person.tracks.iter().find(|track| track.sid == *sid)?;
               line.role.takes(track.source, &person.line).then_some((person.user, track))
            });
            let Some((user, track)) = found.filter(|_| self.wanted.contains(sid)) else {
               continue;
            };
            let ssrc = *self.heard.entry((number, sid.clone())).or_insert_with(fresh);
            let ear = before.remove(theirs).filter(|before| before.ssrc == ssrc).map_or_default(|before| before.ear);
            self.routes.insert(*theirs, Route { number, ssrc, ear });
            let told = now.entry(user).or_default();
            if track.source.is_video() {
               (told.video, told.size) = (ssrc, track.size);
               if let Some(stream) = self.down.rtc.direct_api().stream_rx(&Ssrc::from(*theirs)) {
                  stream.set_nack_window(MOST_LATE);
               }
            } else {
               told.audio = ssrc;
            }
         }
         for (user, told) in &now {
            if line.told.get(user) != Some(told) {
               line.tell(*user, *told);
            }
         }
         for user in line.told.keys().filter(|user| !now.contains_key(user)) {
            line.end.say(13, &json!({ "user_id": user.to_string() }));
         }
         line.told = now;
      }
   }

   /// Someone's media for Phoenix.
   fn play(&mut self, packet: &RtpPacket) {
      let Some(route) = self.routes.get_mut(&*packet.header.ssrc) else {
         return;
      };
      let mut payload: &[u8] = &packet.payload;
      let pt = *packet.header.payload_type;
      let Some(line) = self.lines.iter_mut().find(|line| line.end.number == route.number) else {
         return;
      };
      let pt = if pt == OPUS {
         match route.ear.hears(&packet.payload, Instant::now()) {
            Heard::AsIs => {},
            Heard::Silence => payload = &SILENCE,
            Heard::Nothing => return,
         }
         PHOENIX_OPUS
      } else if let Some(pt) = self.names.get(&pt).and_then(|name| line.codecs.get(name)) {
         *pt
      } else {
         return;
      };
      self.counts.1 += 1;
      let mut header = [0u8; 12];
      header[0] = 0x80;
      header[1] = pt | if packet.header.marker { 0x80 } else { 0 };
      header[2..4].copy_from_slice(&packet.header.sequence_number.to_be_bytes());
      header[4..8].copy_from_slice(&packet.header.timestamp.to_be_bytes());
      header[8..12].copy_from_slice(&route.ssrc.to_be_bytes());
      line.phoenix.play(&header, payload);
   }

   fn phoenix_packet(&mut self, number: u32, packet: &[u8], from: SocketAddr) {
      let rtt = self.rtt;
      let Some(line) = self.line(number) else {
         return;
      };
      match line.phoenix.take(packet, from, rtt) {
         Taken::Media(kind, opened) => {
            let Some((audio, video)) = line.role.sources() else {
               return;
            };
            if kind == PHOENIX_OPUS {
               self.send(audio, OPUS, opened);
            } else if line.codecs.get("H264") == Some(&kind) {
               self.send(video, H264, opened);
            }
         },
         Taken::Keyframes(wanted) => {
            for ssrc in wanted {
               let theirs = self.routes.iter().find(|(_, route)| route.ssrc == ssrc).map(|(theirs, _)| *theirs);
               if let Some(theirs) = theirs
                  && let Some(stream) = self.down.rtc.direct_api().stream_rx(&Ssrc::from(theirs))
               {
                  stream.request_keyframe(KeyframeRequestKind::Pli);
               }
            }
            self.drain(Side::Down);
         },
         Taken::Nothing => {},
      }
   }

   /// Sends a packet of what we are the `source` of.
   fn send(&mut self, source: Source, pt: u8, opened: Opened) {
      let Some(ours) = self.ours.iter_mut().find(|ours| ours.source == source) else {
         // a screen may have sound or not
         if source == Source::ScreenAudio {
            self.publish(source, None);
         }
         return;
      };
      let Some(mid) = ours.mid.filter(|_| self.up.connected) else {
         return;
      };
      let seq = SeqNo::from(ours.seq);
      ours.seq += 1;
      self.counts.0 += 1;
      let speaks = opened.payload != SILENCE;
      let mut write = RtpWrite::new(Pt::from(pt), seq, opened.timestamp, Instant::now(), opened.payload)
         .marker(opened.marker)
         .nackable(source.is_video());
      if source == Source::Microphone {
         write = write.ext_vals(ExtensionValues {
            audio_level: Some(if speaks { LOUDNESS } else { QUIET }),
            voice_activity: Some(speaks),
            ..ExtensionValues::default()
         });
      }
      if let Some(stream) = self.up.rtc.direct_api().stream_tx_by_mid(mid, None) {
         stream.write_rtp(write);
      }
      self.drain(Side::Up);
   }

   /// Phoenix's camera or its screen went on or off.
   fn video_changed(&mut self, number: u32, d: &Value) {
      let Some(line) = self.line(number) else {
         return;
      };
      let Some((_, source)) = line.role.sources() else {
         return;
      };
      let ssrc = ssrc_field(d, "video_ssrc").filter(|_| streams_active(d));
      line.video = ssrc.unwrap_or(0);
      let on = ssrc.is_some();
      match self.ours.iter_mut().find(|ours| ours.source == source) {
         Some(ours) if ours.off == on => {
            ours.off = !on;
            let request = ours.sid.as_ref().map(|sid| signal::mute(sid, !on));
            if let Some(request) = request {
               self.request(request);
            }
         },
         None if on => self.publish(source, Some(size_of(d))),
         _ => return,
      }
      let sending = self.lines.iter().any(|line| line.video != 0);
      self.up.rtc.bwe().set_bitrate(Bitrate::ZERO, if sending { MOST_ROOM } else { Bitrate::ZERO });
      self.drain(Side::Up);
      if on {
         self.ask_for_keyframe(number);
      }
   }

   /// Phoenix says how well it wants each video, from 0 to 100.
   fn video_wanted(&mut self, number: u32, d: &Value) {
      let wishes = d.as_object().into_iter().flatten().filter_map(|(ssrc, wish)| Some((ssrc.parse::<u32>().ok()?, wish.as_u64()?)));
      for (ssrc, wish) in wishes {
         let Some((_, sid)) = self.heard.iter().find(|((line, _), held)| *line == number && **held == ssrc).map(|(key, _)| key) else {
            continue;
         };
         let quality = match wish {
            0 => None,
            1..40 => Some(signal::LOW),
            40..80 => Some(signal::MEDIUM),
            _ => Some(signal::HIGH),
         };
         if self.quality.get(sid) != Some(&quality) {
            let sid = sid.clone();
            self.request(signal::track_quality(&sid, quality));
            self.quality.insert(sid, quality);
         }
      }
   }

   fn ask_for_keyframe(&mut self, number: u32) {
      if let Some(line) = self.line(number).filter(|line| line.video != 0) {
         let (sender, media) = (line.ssrc, line.video);
         line.phoenix.ask_for_keyframe(sender, media);
      }
   }

   /// Someone can't show our video without one.
   fn keyframe_wanted(&mut self, mid: Mid) {
      let source = self.ours.iter().find(|ours| ours.mid == Some(mid)).map(|ours| ours.source);
      let number = self
         .lines
         .iter()
         .find(|line| line.role.sources().is_some_and(|(_, video)| Some(video) == source))
         .map(|line| line.end.number);
      if let Some(number) = number {
         self.ask_for_keyframe(number);
      }
   }

   /// Shares the room on the way to the server among what we send.
   fn share_room(&mut self, estimate: Bitrate) {
      let sending = self.lines.iter().filter(|line| line.video != 0).count().max(1);
      let each = estimate.max(LEAST_ROOM).as_u64() / u64::try_from(sending).unwrap_or(1);
      for line in &mut self.lines {
         line.phoenix.feedback.set_room(Some(each));
      }
   }

   fn screen_left(&mut self, number: u32) {
      let shared = self.line(number).is_some_and(|line| line.role == Role::Share);
      self.lines.retain(|line| line.end.number != number);
      if shared {
         for ours in &mut self.ours {
            ours.ending |= matches!(ours.source, Source::Screen | Source::ScreenAudio);
         }
         self.negotiate();
      }
      self.choose();
   }

   /// Tells Fluxer's clients what Phoenix can show, so that they share their
   /// screens in something it knows.
   fn say_codecs(&mut self) {
      let Some(channel) = self.channel else {
         return;
      };
      let codec = |name: &str, pt: u8, priority: u32, encode: bool, decode: bool| {
         json!({
            "name": name,
            "type": "video",
            "payload_type": pt,
            "rtx_payload_type": pt + 1,
            "priority": priority,
            "encode": encode,
            "decode": decode,
         })
      };
      let message = json!({ "op": 1, "d": {
         "protocol": "livekit",
         "data": { "mode": "livekit-sfu" },
         "codecs": [
            { "name": "opus", "type": "audio", "payload_type": 120, "priority": 1000, "encode": true, "decode": true },
            codec("AV1", 101, 5000, false, true),
            codec("H265", 105, 4000, false, true),
            codec("H264", 103, 3000, true, true),
            codec("VP9", 109, 2000, false, false),
            codec("VP8", 107, 1000, false, true),
         ],
         "rtc_connection_id": self.key,
         "experiments": [],
      } });
      let packet = signal::data(CODECS_TOPIC, message.to_string().as_bytes());
      if let Some(mut channel) = self.up.rtc.channel(channel)
         && let Err(err) = channel.write(true, &packet)
      {
         log::debug!("voice: {err}");
      }
      self.drain(Side::Up);
   }
}

/// What our own video goes to the server as.
const H264: u8 = 102;
const H264_RTX: u8 = 103;

fn fresh() -> u32 {
   OsRng.next_u32().max(1)
}

/// The payload types in Phoenix's op 1, by the name of the codec.
fn payload_types(select: &Value) -> HashMap<String, u8> {
   let codecs = select.get("codecs").and_then(Value::as_array).into_iter().flatten();
   codecs
      .filter_map(|codec| {
         let pt = codec.get("payload_type").and_then(Value::as_u64).and_then(|pt| u8::try_from(pt).ok())?;
         Some((codec.get("name")?.as_str()?.to_ascii_uppercase(), pt))
      })
      .collect()
}

/// How large the video in Phoenix's op 12 is at most.
fn size_of(d: &Value) -> (u32, u32) {
   let side = |name: &str| {
      let side = d.pointer(&format!("/streams/0/max_resolution/{name}"))?.as_u64()?;
      u32::try_from(side).ok().filter(|&side| side > 0)
   };
   side("width").zip(side("height")).unwrap_or(USUAL_SIZE)
}

/// The tracks that an offer of the server's brings, by their SSRC, and the
/// codec behind each payload type.
fn arriving(sdp: &str) -> (HashMap<u32, String>, HashMap<u8, String>) {
   let (mut tracks, mut names) = (HashMap::new(), HashMap::new());
   for section in sdp.split("\nm=").skip(1) {
      let lines = || section.lines().filter_map(|line| line.trim().strip_prefix("a="));
      let track = lines().find_map(|line| line.strip_prefix("msid:")?.split(' ').nth(1));
      let ssrc = lines().find_map(|line| line.strip_prefix("ssrc:")?.split(' ').next()?.parse().ok());
      if let (Some(track), Some(ssrc)) = (track, ssrc) {
         tracks.insert(ssrc, track.to_owned());
      }
      names.extend(lines().filter_map(|line| {
         let (pt, codec) = line.strip_prefix("rtpmap:")?.split_once(' ')?;
         Some((pt.parse::<u8>().ok()?, codec.split('/').next()?.to_ascii_uppercase()))
      }));
   }
   (tracks, names)
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn tells_voices_from_silence() {
      // 10 ms packets of Fluxer's app: someone speaking, and nobody
      let (voice, nobody) = ([0x70, 0x9C, 0xDC, 0x64], [0x70, 0x07, 0xC9, 0x48]);
      assert!(voiced(&voice) && !voiced(&nobody));
      assert!(!voiced(&SILENCE) && !voiced(&[]));
      // music mode never says
      assert!(voiced(&[0xF8, 0x00, 0x00, 0x00]));
      // 40 ms hold two marks
      assert!(voiced(&[0x10, 0x40, 0x00, 0x00]) && !voiced(&[0x10, 0x20, 0x00, 0x00]));

      let mut ear = Ear::default();
      let start = Instant::now();
      let mut hears = |payload: &[u8], ms: u64| ear.hears(payload, start + Duration::from_millis(ms));
      assert_eq!(hears(&voice, 0), Heard::AsIs);
      assert_eq!(hears(&nobody, 10), Heard::AsIs);
      assert_eq!(hears(&nobody, 300), Heard::AsIs);
      let after: Vec<_> = (1..=7).map(|packet| hears(&nobody, 310 + packet * 10)).collect();
      assert_eq!(after, [&[Heard::Silence; 5][..], &[Heard::Nothing; 2]].concat());
      assert_eq!(hears(&voice, 400), Heard::AsIs);
      assert_eq!(hears(&nobody, 410), Heard::AsIs);
   }

   #[test]
   fn reads_what_an_offer_brings() {
      let sdp = "v=0\r\nm=application 9 X\r\na=mid:0\r\n\
         m=audio 9 X 111\r\na=rtpmap:111 opus/48000/2\r\na=msid:PA_a TR_a\r\na=ssrc:7 cname:x\r\na=ssrc:7 msid:PA_a TR_a\r\n\
         m=video 9 X 108 109\r\na=rtpmap:108 H264/90000\r\na=rtpmap:109 rtx/90000\r\na=msid:PA_a TR_b\r\n\
         a=ssrc-group:FID 8 9\r\na=ssrc:8 cname:x\r\na=ssrc:9 cname:x\r\n\
         m=audio 9 X 111\r\na=inactive\r\n";
      let (tracks, names) = arriving(sdp);
      assert_eq!(tracks, HashMap::from([(7, "TR_a".to_owned()), (8, "TR_b".to_owned())]));
      assert_eq!((names[&111].as_str(), names[&108].as_str()), ("OPUS", "H264"));
   }

   #[test]
   fn screens_only_come_to_who_watches() {
      let watch = Role::Watch("line-b".to_owned());
      assert!(watch.takes(Source::Screen, "line-b") && watch.takes(Source::ScreenAudio, "line-b"));
      assert!(!watch.takes(Source::Screen, "line-c") && !watch.takes(Source::Camera, "line-b"));
      assert!(Role::Call.takes(Source::Camera, "line-b") && !Role::Call.takes(Source::Screen, "line-b"));
      assert!(!Role::Share.takes(Source::Screen, "line-b"));
   }

   #[test]
   fn reads_phoenix() {
      let select = json!({ "codecs": [
         { "name": "opus", "payload_type": 120 }, { "name": "H264", "payload_type": 103, "rtx_payload_type": 104 },
      ] });
      assert_eq!(payload_types(&select), HashMap::from([("OPUS".to_owned(), 120), ("H264".to_owned(), 103)]));
      let video = |width: u32| json!({ "streams": [{ "max_resolution": { "width": width, "height": 1080 } }] });
      assert_eq!((size_of(&video(1920)), size_of(&video(0)), size_of(&json!({}))), ((1920, 1080), USUAL_SIZE, USUAL_SIZE));
   }
}
