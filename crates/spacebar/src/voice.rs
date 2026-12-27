//! Voice on Spacebar servers.
//!
//! Phoenix only speaks Discord's voice protocol
//! (plain UDP with its own encryption) and Spacebar voice servers only take
//! WebRTC, so the platform sends Phoenix's voice connection through here: this
//! side talks WebRTC to the server and Discord's protocol to Phoenix. The
//! platform holds the two websockets ([`Sockets`]), and Phoenix's media comes
//! over the loopback.

mod feedback;
pub mod livekit;
mod phoenix;

use std::{
   collections::{HashMap, HashSet},
   io,
   net::{SocketAddr, ToSocketAddrs, UdpSocket},
   sync::{
      Arc,
      atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering},
      mpsc::{self, Receiver, RecvTimeoutError, Sender},
   },
   thread,
   time::{Duration, Instant},
};

use aes_gcm::aead::{OsRng, rand_core::RngCore};
use serde_json::{Value, json};
use str0m::{
   Candidate, Event, IceConnectionState, Input, Output, Rtc,
   bwe::{Bitrate, BweKind},
   change::{SdpAnswer, SdpPendingOffer},
   media::{Direction, KeyframeRequestKind, MediaKind, Mid, Pt},
   net::{Protocol, Receive},
   rtp::{RtpPacket, RtpWrite, SeqNo, Ssrc, StreamTx},
};

use phoenix::{MODE, Opened, PHOENIX_OPUS, Phoenix, Taken};

const OPUS: u8 = 111;
/// What the voice server asks browsers for, so viewers can decode it.
const H264_PROFILE: u32 = 0x42_e0_1f;
const PHOENIX_HEARTBEAT_MS: u64 = 13_750;
const KEYFRAME_GAP: Duration = Duration::from_millis(300);
/// Some voice servers ask for a keyframe only once per viewer and never
/// resend lost packets, and a screen share sends none on its own.
const KEYFRAME_REFRESH: Duration = Duration::from_secs(3);
/// An ack slower than this means a stuck connection, not a ping to show.
const MAX_RTT_MS: u64 = 10_000;
/// Browsers keep sending Opus frames this small while silent (DTX), and
/// Phoenix shows anyone it gets audio from as speaking.
const SILENCE_LEN: usize = 3;
/// How long the server gets to expect our video before it comes.
const VIDEO_LEAD: Duration = Duration::from_millis(300);
const STATS_EVERY: Duration = Duration::from_secs(2);
/// How long the server gets to report on our video.
const REPORT_WAIT: Duration = Duration::from_secs(5);
/// Below this much loss there is room for more.
const NOTABLE_LOSS: f32 = 0.02;
/// Above this much there is too little.
const HIGH_LOSS: f32 = 0.1;
/// The room for video on the way to the server until it is measured.
const FIRST_ROOM: Bitrate = Bitrate::kbps(2500);
/// The least room to go by. A phone's Wi-Fi hiccups look like a full link, and
/// the estimate then falls below what is being sent, which a camera that just
/// came on can't climb back from.
const LEAST_ROOM: Bitrate = FIRST_ROOM;
/// The least on a link that keeps losing what we send.
const LEAST_LOSSY_ROOM: Bitrate = Bitrate::kbps(400);
/// How many checks in a row both of the server's reports have to say so. Each
/// claims loss on its own at times when everything arrived.
const LOSSY_CHECKS: u8 = 3;
/// Phoenix sends no video past this.
const MOST_ROOM: Bitrate = Bitrate::mbps(10);
const READ_TIMEOUT: Duration = Duration::from_millis(500);
const IDLE: Duration = Duration::from_secs(1);
/// How many packets late video may come when it had to be sent again. A stream
/// sends hundreds in one round trip.
const MOST_LATE: usize = 2048;
/// How long our video can be sent again.
const RESEND_FOR: Duration = Duration::from_secs(3);
/// The part of our video that may be sent again. Without the missing packets a
/// server holds up everything after them, so this only stops a flood.
const MOST_RESENT: f32 = 0.5;
/// Space for packets that come at once, as Phoenix gives its own sockets. The
/// usual on Windows only holds about 50.
const SOCKET_SPACE: usize = 1 << 20;
/// Whether Phoenix hears what goes wrong on the way to the server, for its debug
/// panel. Phones have none, and it wasn't tried there.
const HAS_PANEL: bool = cfg!(not(any(target_os = "android", target_os = "ios")));
/// Speakers are learned from their packets, so a flood can't grow this
/// without end.
const MAX_SPEAKERS: usize = 256;

/// The websockets of one voice connection.
pub trait Sockets: Send + Sync {
   fn to_phoenix(&self, text: Vec<u8>);
   fn close_phoenix(&self, code: u16, reason: &str);
   fn to_server(&self, text: Vec<u8>);
   fn close_server(&self);
}

/// The host, and port unless it's the usual one, of a voice `endpoint` or URL.
#[must_use]
pub fn host_of(endpoint: &str) -> Option<&str> {
   let host = endpoint
      .strip_prefix("wss://")
      .or_else(|| endpoint.strip_prefix("ws://"))
      .unwrap_or(endpoint);
   let host = host.split(['/', '?']).next().unwrap_or(host);
   let host = host.strip_suffix(":443").unwrap_or(host);
   valid_host(host).then_some(host)
}

fn valid_host(host: &str) -> bool {
   !host.is_empty()
      && host
         .bytes()
         .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b':'))
}

enum Work {
   Phoenix(Vec<u8>, SocketAddr),
   Server(Vec<u8>, SocketAddr, SocketAddr),
   Select(Value),
   Answer(Value),
   Video(Value),
   Remote(Value),
   Left(Value),
   Announce(Duration),
   Stop,
}

struct Shared {
   sockets: Box<dyn Sockets>,
   seq: AtomicU64,
   our_ssrc: AtomicU32,
   phoenix_port: AtomicU16,
   /// Round trip to the voice server, from its heartbeat acks.
   server_rtt_ms: AtomicU64,
   closed: AtomicBool,
   work: Sender<Work>,
}

impl Shared {
   fn to_phoenix(&self, op: u64, d: &Value) {
      let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
      let frame = json!({ "op": op, "d": d, "seq": seq });
      self.sockets.to_phoenix(frame.to_string().into_bytes());
   }

   fn to_server(&self, op: u64, d: &Value) {
      let frame = json!({ "op": op, "d": d });
      self.sockets.to_server(frame.to_string().into_bytes());
   }

   fn close(&self, code: u16, reason: &str) {
      if self.closed.swap(true, Ordering::AcqRel) {
         return;
      }
      log::info!("voice: session closed: {reason}");
      let _ = self.work.send(Work::Stop);
      self.sockets.close_server();
      self.sockets.close_phoenix(code, reason);
   }
}

#[derive(serde::Deserialize)]
struct Frame {
   op: u64,
   #[serde(default)]
   d: Value,
}

/// One voice connection, fed what each side sends.
#[derive(Clone)]
pub struct Call {
   shared:    Arc<Shared>,
   /// Counts the server's hellos, so only the latest one's beat runs.
   heartbeat: Arc<AtomicU64>,
}

impl Call {
   /// Starts the connection to the server at `host`, whose websocket is open,
   /// and greets Phoenix.
   pub fn start(host: &str, sockets: Box<dyn Sockets>) -> io::Result<Self> {
      let phoenix_udp = Phoenix::socket()?;
      let (work, inbox) = mpsc::channel();
      let shared = Arc::new(Shared {
         sockets,
         seq: AtomicU64::new(0),
         our_ssrc: AtomicU32::new(0),
         phoenix_port: AtomicU16::new(phoenix_udp.local_addr()?.port()),
         server_rtt_ms: AtomicU64::new(0),
         closed: AtomicBool::new(false),
         work,
      });
      spawn("sunbird-voice-udp", {
         let shared = shared.clone();
         let socket = phoenix_udp.try_clone()?;
         move || read_udp(&socket, &shared.closed, |packet, from| shared.work.send(Work::Phoenix(packet, from)).is_ok())
      })?;
      spawn("sunbird-voice-media", {
         let shared = shared.clone();
         let host = host.to_owned();
         move || Media::new(shared, phoenix_udp, host).run(&inbox)
      })?;
      shared.to_phoenix(8, &json!({ "heartbeat_interval": PHOENIX_HEARTBEAT_MS }));
      Ok(Self {
         shared,
         heartbeat: Arc::new(AtomicU64::new(0)),
      })
   }

   #[must_use]
   pub fn ended(&self) -> bool {
      self.shared.closed.load(Ordering::Acquire)
   }

   pub fn phoenix_sent(&self, text: &[u8]) {
      from_phoenix(&self.shared, text);
   }

   pub fn server_sent(&self, text: &[u8]) {
      from_server(&self.shared, &self.heartbeat, text);
   }

   /// Phoenix closed its side, so the server's goes too.
   pub fn phoenix_left(&self, reason: &str) {
      self.shared.close(1000, reason);
   }

   /// The server closed its side. Phoenix connects again after this code.
   pub fn server_left(&self, reason: &str) {
      self.shared.close(4015, reason);
   }

   /// Ends the media when both websockets are already on their way out.
   pub fn stop(&self) {
      if !self.shared.closed.swap(true, Ordering::AcqRel) {
         let _ = self.shared.work.send(Work::Stop);
      }
   }
}

/// Servers on a local network have no certificate for their address, so
/// those are reached without TLS.
#[must_use]
pub fn voice_url(host: &str) -> String {
   let ip = host
      .parse::<SocketAddr>()
      .map(|addr| addr.ip())
      .or_else(|_| host.parse::<std::net::IpAddr>());
   let local = ip.is_ok_and(|ip| match ip {
      std::net::IpAddr::V4(ip) => ip.is_private() || ip.is_loopback() || ip.is_link_local(),
      std::net::IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local(),
   });
   let scheme = if local { "ws" } else { "wss" };
   format!("{scheme}://{host}/?v=9")
}

/// Sets our video stream up for Phoenix's packets.
fn ready_for_video(stream: &mut StreamTx) {
   stream.set_rtx_cache(MOST_LATE, RESEND_FOR, Some(MOST_RESENT));
   // Phoenix spreads its packets out already. Doing it again holds them up for
   // as long as 2 seconds whenever the way seems slower than they come.
   stream.set_unpaced(true);
}

/// Gives a socket more space, as far as the system allows.
fn widen(socket: &UdpSocket) {
   let socket = socket2::SockRef::from(socket);
   let _ = socket.set_recv_buffer_size(SOCKET_SPACE);
   let _ = socket.set_send_buffer_size(SOCKET_SPACE);
}

fn spawn(name: &str, run: impl FnOnce() + Send + 'static) -> io::Result<()> {
   thread::Builder::new().name(name.to_owned()).spawn(run).map(drop)
}

/// Hands on what comes to `socket`, until `take` has enough or `closed`.
fn read_udp(socket: &UdpSocket, closed: &AtomicBool, take: impl Fn(Vec<u8>, SocketAddr) -> bool) {
   let mut buf = vec![0; 2048];
   while !closed.load(Ordering::Acquire) {
      match socket.recv_from(&mut buf) {
         Ok((len, from)) => {
            if !take(buf[..len].to_vec(), from) {
               return;
            }
         },
         Err(err)
            if matches!(
               err.kind(),
               io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted
            ) => {},
         Err(err) if err.kind() == io::ErrorKind::ConnectionReset => {},
         Err(err) => {
            log::warn!("voice: udp: {err}");
            return;
         },
      }
   }
}

fn from_phoenix(shared: &Shared, bytes: &[u8]) {
   let Ok(frame) = serde_json::from_slice::<Frame>(bytes) else {
      return;
   };
   let mut d = frame.d;
   match frame.op {
      3 => {
         let t = d.get("t").cloned().unwrap_or(d);
         let ack = json!({ "op": 6, "d": { "t": t } });
         shared.sockets.to_phoenix(ack.to_string().into_bytes());
      },
      7 => shared.close(4006, "resume unsupported"),
      0 => {
         if let Some(object) = d.as_object_mut() {
            object.insert("max_dave_protocol_version".to_owned(), json!(0));
            if let Some(Value::Array(streams)) = object.get_mut("streams") {
               for stream in streams.iter_mut().filter_map(Value::as_object_mut) {
                  stream.remove("active");
               }
            }
         }
         shared.to_server(0, &d);
      },
      1 => {
         let _ = shared.work.send(Work::Select(d));
      },
      12 => {
         let _ = shared.work.send(Work::Video(d));
      },
      5 => {
         let ours = shared.our_ssrc.load(Ordering::Relaxed);
         if ours != 0
            && let Some(object) = d.as_object_mut()
         {
            object.insert("ssrc".to_owned(), json!(ours));
         }
         shared.to_server(5, &d);
      },
      16 | 21 | 23 => {},
      op => shared.to_server(op, &d),
   }
}

fn from_server(shared: &Arc<Shared>, heartbeat: &Arc<AtomicU64>, text: &[u8]) {
   let Ok(frame) = serde_json::from_slice::<Frame>(text) else {
      return;
   };
   match frame.op {
      8 => {
         let interval = frame
            .d
            .get("heartbeat_interval")
            .and_then(Value::as_u64)
            .unwrap_or(30_000)
            .max(1000);
         let generation = heartbeat.fetch_add(1, Ordering::AcqRel) + 1;
         let shared = shared.clone();
         let heartbeat = heartbeat.clone();
         let _ = spawn("sunbird-voice-beat", move || {
            beat(&shared, &heartbeat, generation, Duration::from_millis(interval));
         });
      },
      2 => {
         let ready = json!({
            "ssrc": frame.d.get("ssrc").cloned().unwrap_or_else(|| json!(0)),
            "ip": "127.0.0.1",
            "port": shared.phoenix_port.load(Ordering::Relaxed),
            "modes": [MODE],
            "experiments": [],
            "streams": frame.d.get("streams").cloned().unwrap_or(json!([])),
         });
         shared.to_phoenix(2, &ready);
      },
      4 => {
         let _ = shared.work.send(Work::Answer(frame.d));
      },
      6 => {
         if let Some(sent) = frame.d.as_u64() {
            let rtt = now_ms().saturating_sub(sent);
            if rtt < MAX_RTT_MS {
               shared.server_rtt_ms.store(rtt, Ordering::Relaxed);
            }
         }
      },
      12 => {
         let _ = shared.work.send(Work::Remote(frame.d));
      },
      13 => {
         let _ = shared.work.send(Work::Left(frame.d));
      },
      11 => {
         for delay in [500, 2000] {
            let _ = shared.work.send(Work::Announce(Duration::from_millis(delay)));
         }
         shared.to_phoenix(11, &frame.d);
      },
      op => shared.to_phoenix(op, &frame.d),
   }
}

/// The first beat waits an interval too: Spacebar closes with 4003 on anything
/// but an identify until its identify finishes, which on a rejoin outlasts the
/// hello.
fn beat(shared: &Shared, generation: &AtomicU64, mine: u64, interval: Duration) {
   let step = Duration::from_millis(250);
   loop {
      let mut waited = Duration::ZERO;
      while waited < interval {
         thread::sleep(step);
         waited += step;
         if shared.closed.load(Ordering::Acquire) || generation.load(Ordering::Acquire) != mine {
            return;
         }
      }
      shared.to_server(3, &json!(now_ms()));
   }
}

fn now_ms() -> u64 {
   let now = std::time::SystemTime::now()
      .duration_since(std::time::UNIX_EPOCH)
      .map_or(0, |since| since.as_millis());
   u64::try_from(now).unwrap_or(0)
}

/// Phoenix's H264 payload types, used on both sides so video needs no
/// rewriting.
#[derive(Clone, Copy)]
struct VideoCodec {
   pt: u8,
   rtx: Option<u8>,
}

impl VideoCodec {
   fn from_codecs(codecs: Option<&Value>) -> Option<Self> {
      let codec = codecs?.as_array()?.iter().find(|codec| {
         codec
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|name| name.eq_ignore_ascii_case("H264"))
      })?;
      let pt = |name: &str| {
         codec
            .get(name)
            .and_then(Value::as_u64)
            .and_then(|pt| u8::try_from(pt).ok())
            .filter(|pt| (96..128).contains(pt) && ![OPUS, PHOENIX_OPUS].contains(pt))
      };
      let main = pt("payload_type")?;
      Some(Self {
         pt: main,
         rtx: pt("rtx_payload_type").filter(|&rtx| rtx != main),
      })
   }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum VideoState {
   Never,
   On,
   /// Was on before, so turning it on again needs a fresh SSRC.
   Off,
}

/// The room for our media on the way to the server.
#[derive(Clone, Copy)]
enum Room {
   Unknown,
   /// Measured from the server's reports.
   Reported(Bitrate),
   /// Found by the loss alone, from a server that never reports.
   ByLoss(Bitrate),
}

impl Room {
   fn kbps(self) -> u64 {
      match self {
         Self::Unknown => 0,
         Self::Reported(room) | Self::ByLoss(room) => room.as_u64() / 1000,
      }
   }
}

struct Webrtc {
   rtc: Rtc,
   socket: UdpSocket,
   mid: Mid,
   video: Option<(Mid, VideoCodec)>,
   pending: Option<SdpPendingOffer>,
   offer: String,
   connected: bool,
   /// Whether viewers stay on the SSRC they first got.
   keeps_tracks: bool,
}

/// Someone else in the call.
struct Person {
   audio: u32,
   /// Earlier connections of theirs the server hasn't noticed are gone.
   stale: u32,
}

/// The server's packet that is being taken in.
#[derive(Clone, Copy, Default)]
struct AtHand {
   /// Whether it was sent again.
   resent:  bool,
   /// Whether something came out of it.
   arrived: bool,
}

struct Media {
   shared: Arc<Shared>,
   phoenix: Phoenix,
   host: String,
   webrtc: Option<Webrtc>,
   ready: bool,
   out_seq: u64,
   video_seq: u64,
   sent: u64,
   published: bool,
   speakers: HashSet<u32>,
   /// The highest sequence number from each of them.
   newest: HashMap<u32, u16>,
   /// The next sequence number for packets that each video had sent again.
   resends: HashMap<u32, u16>,
   at_hand: AtHand,
   people: HashMap<String, Person>,
   /// Streams named before the call connected. Phoenix ignores those, and the
   /// server names each only once.
   early: Vec<Value>,
   /// Phoenix's last video state, with its own SSRCs.
   outgoing: Option<Value>,
   phoenix_video: u32,
   our_video: (u32, u32),
   video: VideoState,
   /// Whether a packet of Phoenix's video came since it turned on. Pion holds
   /// up the whole server for 5 seconds per viewer when it hears of video that
   /// never comes, so it only hears once there is some.
   video_flows: bool,
   /// When the server was told about it.
   video_told: Option<Instant>,
   room: Room,
   /// The part of what we sent that the transport-wide reports say never
   /// arrived.
   missing: Option<f32>,
   /// Checks in a row that both reports called lossy.
   lossy: u8,
   /// The last room logged, in kbps.
   room_noted: u64,
   last_keyframe: Option<Instant>,
   announce_at: Vec<Instant>,
   next_timeout: Option<Instant>,
}

impl Media {
   fn new(shared: Arc<Shared>, phoenix_udp: UdpSocket, host: String) -> Self {
      let mut phoenix = Phoenix::new(phoenix_udp);
      phoenix.feedback.set_room(Some(FIRST_ROOM.as_u64()));
      Self {
         shared,
         phoenix,
         host,
         webrtc: None,
         ready: false,
         out_seq: 0,
         video_seq: 0,
         sent: 0,
         published: false,
         speakers: HashSet::new(),
         newest: HashMap::new(),
         resends: HashMap::new(),
         at_hand: AtHand::default(),
         people: HashMap::new(),
         early: Vec::new(),
         outgoing: None,
         phoenix_video: 0,
         our_video: (0, 0),
         video: VideoState::Never,
         video_flows: false,
         video_told: None,
         room: Room::Unknown,
         missing: None,
         lossy: 0,
         room_noted: 0,
         last_keyframe: None,
         announce_at: Vec::new(),
         next_timeout: None,
      }
   }

   fn run(mut self, inbox: &Receiver<Work>) {
      loop {
         let now = Instant::now();
         let deadline = self
            .announce_at
            .iter()
            .copied()
            .chain(self.next_timeout)
            .chain(self.refresh_due())
            .chain(self.phoenix.due())
            .min()
            .unwrap_or(now + IDLE);
         let wait = deadline.saturating_duration_since(now);
         match inbox.recv_timeout(wait) {
            Ok(Work::Stop) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(Work::Phoenix(packet, from)) => self.phoenix_packet(&packet, from),
            Ok(Work::Server(packet, source, destination)) => self.server_packet(&packet, source, destination),
            Ok(Work::Video(d)) => self.outgoing_video(d),
            Ok(Work::Remote(d)) => self.stream_named(d),
            Ok(Work::Left(d)) => self.left(&d),
            Ok(Work::Select(select)) => {
               if let Err(err) = self.start(&select) {
                  log::warn!("voice: could not start WebRTC: {err}");
                  self.shared.close(4000, "voice setup failed");
               }
            },
            Ok(Work::Answer(d)) => {
               if let Err(err) = self.answer(&d) {
                  log::warn!("voice: the server's answer didn't apply: {err}");
                  self.shared.close(4000, "voice setup failed");
               }
            },
            Ok(Work::Announce(delay)) => self.announce_at.push(Instant::now() + delay),
            Err(RecvTimeoutError::Timeout) => {},
         }
         let now = Instant::now();
         if self.refresh_due().is_some_and(|at| at <= now) {
            self.ask_phoenix_for_keyframe();
         }
         self.phoenix.tick(now, self.shared.our_ssrc.load(Ordering::Relaxed), self.phoenix_video);
         if self.next_timeout.is_some_and(|at| at <= now) {
            self.next_timeout = None;
            self.mutate(|rtc| rtc.handle_input(Input::Timeout(now)).map_err(|err| err.to_string()));
         }
         let due = self.announce_at.iter().filter(|&&at| at <= now).count();
         self.announce_at.retain(|&at| at > now);
         for _ in 0..due {
            self.announce();
         }
      }
   }

   /// Applies one change to the WebRTC side and sends what it produces.
   fn mutate(&mut self, change: impl FnOnce(&mut Rtc) -> Result<(), String>) {
      let Some(webrtc) = self.webrtc.as_mut() else {
         return;
      };
      if let Err(err) = change(&mut webrtc.rtc) {
         log::warn!("voice: {err}");
      }
      self.drain();
   }

   fn drain(&mut self) {
      let mut packets = Vec::new();
      let mut connected = false;
      let mut keyframe = false;
      let mut failed = None;
      let mut room = None;
      let mut lost = None;
      let mut missing = None;
      let mut audio_lost = None;
      {
         let Some(webrtc) = self.webrtc.as_mut() else {
            return;
         };
         let video_mid = webrtc.video.map(|(mid, _)| mid);
         let audio_mid = webrtc.mid;
         loop {
            match webrtc.rtc.poll_output() {
               Ok(Output::Timeout(at)) => {
                  self.next_timeout = Some(at);
                  break;
               },
               Ok(Output::Transmit(transmit)) => {
                  let _ = webrtc.socket.send_to(&transmit.contents, transmit.destination);
               },
               Ok(Output::Event(Event::RtpPacket(packet))) => packets.push(packet),
               Ok(Output::Event(Event::Connected)) => connected = true,
               Ok(Output::Event(Event::KeyframeRequest(request))) => {
                  keyframe |= Some(request.mid) == video_mid;
               },
               Ok(Output::Event(Event::MediaEgressStats(stats))) if Some(stats.mid) == video_mid => {
                  lost = Some(stats.loss);
               },
               Ok(Output::Event(Event::MediaEgressStats(stats))) if stats.mid == audio_mid => {
                  audio_lost = stats.loss;
               },
               Ok(Output::Event(Event::PeerStats(stats))) => missing = stats.egress_loss_fraction,
               Ok(Output::Event(Event::EgressBitrateEstimate(BweKind::Twcc { estimate, .. }))) => {
                  room = Some(estimate);
               },
               Ok(Output::Event(Event::IceConnectionStateChange(IceConnectionState::Disconnected))) => {
                  failed = Some("the voice connection dropped");
               },
               Ok(Output::Event(Event::Closed)) => failed = Some("the voice server hung up"),
               Ok(Output::Event(_)) => {},
               Err(err) => {
                  log::warn!("voice: WebRTC: {err}");
                  failed = Some("WebRTC failed");
                  break;
               },
            }
         }
         if connected && !webrtc.connected {
            webrtc.connected = true;
         } else {
            connected = false;
         }
      }
      for packet in packets {
         self.at_hand.arrived = true;
         self.play(&packet);
      }
      if missing.is_some() {
         self.missing = missing;
      }
      self.tell_losses(audio_lost, lost.flatten());
      match (self.room, room) {
         // the estimate it starts with says nothing.
         (Room::Unknown, Some(FIRST_ROOM)) => {},
         (Room::Unknown | Room::Reported(_), Some(estimate)) => {
            let room = room_reported(estimate, self.lossy >= LOSSY_CHECKS);
            self.set_room(Room::Reported(room), room);
         },
         _ => {},
      }
      if let Some(lost) = lost {
         self.check_room(lost.unwrap_or(0.0));
      }
      if keyframe {
         self.ask_phoenix_for_keyframe();
      }
      if connected {
         log::info!("voice: connected to {}", self.host);
         for d in std::mem::take(&mut self.early) {
            self.remote_video(&d);
         }
         let now = Instant::now();
         for delay in [1500, 4000, 9000] {
            self.announce_at.push(now + Duration::from_millis(delay));
         }
      }
      if let Some(reason) = failed {
         self.shared.close(4000, reason);
      }
   }

   /// Hands the server's reports about our media on to Phoenix. They claim loss
   /// at times when everything arrived, so the lower of the two counts.
   fn tell_losses(&mut self, audio: Option<f32>, video: Option<f32>) {
      if !HAS_PANEL {
         return;
      }
      let mut lost = Vec::new();
      for (ssrc, part) in [(self.phoenix.audio, audio), (self.phoenix_video, video)] {
         if let Some(part) = part.filter(|_| ssrc != 0) {
            lost.push((ssrc, self.missing.map_or(part, |missing| part.min(missing))));
         }
      }
      if !lost.is_empty() {
         self.phoenix.report(self.shared.our_ssrc.load(Ordering::Relaxed), &lost);
      }
   }

   fn set_room(&mut self, room: Room, bitrate: Bitrate) {
      self.room = room;
      let (now, noted) = (bitrate.as_u64() / 1000, self.room_noted);
      if now * 2 <= noted || now >= noted * 2 {
         self.room_noted = now;
         log::info!("voice: room for {now} kbps");
      }
      self.phoenix.feedback.set_room(Some(bitrate.as_u64()));
   }

   /// Without reports from the server, looks for its room by the loss.
   fn check_room(&mut self, lost: f32) {
      self.lossy = if lost.min(self.missing.unwrap_or(0.0)) >= HIGH_LOSS {
         self.lossy.saturating_add(1)
      } else {
         0
      };
      let told = self.video_told.filter(|_| self.video == VideoState::On);
      let late = told.is_some_and(|at| at.elapsed() >= REPORT_WAIT);
      if matches!(self.room, Room::Unknown) && late {
         log::info!("voice: the server doesn't say how our video arrives");
         self.set_room(Room::ByLoss(FIRST_ROOM), FIRST_ROOM);
         self.mutate(|rtc| {
            rtc.bwe().reset(MOST_ROOM);
            Ok(())
         });
      }
      if let (Room::ByLoss(room), Some(_)) = (self.room, told) {
         let room = room_after(room, lost);
         self.set_room(Room::ByLoss(room), room);
      }
      if lost >= NOTABLE_LOSS {
         log::info!(
            "voice: {:.0}% of our video got lost on the way, with room for {} kbps",
            lost * 100.0,
            self.room.kbps()
         );
      }
   }

   fn start(&mut self, select: &Value) -> Result<(), String> {
      if self.webrtc.is_some() {
         return Ok(());
      }
      let rtc_connection_id = select.get("rtc_connection_id").and_then(Value::as_str);
      let codec = VideoCodec::from_codecs(select.get("codecs"));
      let local_ip = local_ip(&self.host).map_err(|err| format!("no route to {}: {err}", self.host))?;
      let socket = UdpSocket::bind((local_ip, 0)).map_err(|err| err.to_string())?;
      socket.set_read_timeout(Some(READ_TIMEOUT)).map_err(|err| err.to_string())?;
      widen(&socket);
      let local = socket.local_addr().map_err(|err| err.to_string())?;
      let now = Instant::now();
      let mut config = Rtc::builder()
         .set_rtp_mode(true)
         .set_stats_interval(Some(STATS_EVERY))
         .enable_bwe(Some(FIRST_ROOM))
         .set_bwe_smoothing(false)
         .clear_codecs()
         .enable_opus(true, false)
         .set_crypto_provider(Arc::new(str0m_rust_crypto::default_provider()));
      if let Some(codec) = codec {
         config
            .codec_config()
            .add_h264(Pt::from(codec.pt), codec.rtx.map(Pt::from), true, H264_PROFILE);
      }
      let mut rtc = config.build(now);
      let candidate = Candidate::host(local, "udp").map_err(|err| err.to_string())?;
      rtc.add_local_candidate(candidate);
      let mut change = rtc.sdp_api();
      let mid = change.add_media(MediaKind::Audio, Direction::SendRecv, None, None, None);
      let video = codec.map(|codec| {
         let mid = change.add_media(MediaKind::Video, Direction::SendRecv, None, None, None);
         (mid, codec)
      });
      let (offer, pending) = change.apply().ok_or("nothing to offer")?;
      let sdp = offer.to_sdp_string();
      let ours = offered_ssrc(&sdp).unwrap_or(0);
      self.shared.our_ssrc.store(ours, Ordering::Relaxed);
      spawn("sunbird-voice-rtc", {
         let shared = self.shared.clone();
         let socket = socket.try_clone().map_err(|err| err.to_string())?;
         move || read_udp(&socket, &shared.closed, |packet, from| shared.work.send(Work::Server(packet, from, local)).is_ok())
      })
      .map_err(|err| err.to_string())?;
      let mut codecs = vec![json!({ "name": "opus", "type": "audio", "priority": 1000, "payload_type": OPUS })];
      if let Some(codec) = codec {
         codecs.push(json!({
            "name": "H264",
            "type": "video",
            "priority": 1000,
            "payload_type": codec.pt,
            "rtx_payload_type": codec.rtx,
         }));
      }
      self.webrtc = Some(Webrtc {
         rtc,
         socket,
         mid,
         video,
         pending: Some(pending),
         offer: sdp.clone(),
         connected: false,
         keeps_tracks: false,
      });
      self.drain();
      let offer = short_offer(&sdp);
      let id = rtc_connection_id.map_or_else(|| format!("{:032x}", OsRng.next_u64()), str::to_owned);
      self.shared.to_server(
         1,
         &json!({
            "protocol": "webrtc",
            "data": offer,
            "sdp": offer,
            "codecs": codecs,
            "rtc_connection_id": id,
         }),
      );
      Ok(())
   }

   fn answer(&mut self, d: &Value) -> Result<(), String> {
      let webrtc = self.webrtc.as_mut().ok_or("no offer was made")?;
      let pending = webrtc.pending.take().ok_or("already answered")?;
      let compact = d.get("sdp").and_then(Value::as_str).unwrap_or_default();
      webrtc.keeps_tracks = keeps_tracks(compact);
      let sdp = answer_sdp(compact, &webrtc.offer, webrtc.mid, webrtc.video);
      let answer = SdpAnswer::from_sdp_string(&sdp).map_err(|err| err.to_string())?;
      webrtc.rtc.sdp_api().accept_answer(pending, answer).map_err(|err| err.to_string())?;
      if let Some((mid, _)) = webrtc.video
         && let Some(stream) = webrtc.rtc.direct_api().stream_tx_by_mid(mid, None)
      {
         ready_for_video(stream);
         self.our_video = (*stream.ssrc(), stream.rtx().map_or(0, |rtx| *rtx));
      }
      self.drain();
      self.ready = true;
      let text = |name: &str, fallback: &str| {
         d.get(name).and_then(Value::as_str).unwrap_or(fallback).to_owned()
      };
      self.shared.to_phoenix(
         4,
         &json!({
            "mode": MODE,
            "secret_key": self.phoenix.key().to_vec(),
            "audio_codec": text("audio_codec", "opus"),
            "video_codec": text("video_codec", "H264"),
            "media_session_id": text("media_session_id", "sunbird"),
            "dave_protocol_version": 0,
         }),
      );
      Ok(())
   }

   fn server_packet(&mut self, packet: &[u8], source: SocketAddr, destination: SocketAddr) {
      let ssrc = rtp_ssrc(packet);
      if let Some(ssrc) = ssrc.filter(|_| packet[1] & 0x7F == OPUS) {
         self.learn_speaker(ssrc);
      }
      let rtx = self.webrtc.as_ref().and_then(|webrtc| webrtc.video).and_then(|(_, codec)| codec.rtx);
      self.at_hand = AtHand {
         resent:  ssrc.is_some() && rtx == Some(packet[1] & 0x7F),
         arrived: false,
      };
      let now = Instant::now();
      self.mutate(|rtc| {
         let contents = str0m::net::DatagramRecv::try_from(packet).map_err(|err| err.to_string())?;
         rtc.handle_input(Input::Receive(
            now,
            Receive {
               proto: Protocol::Udp,
               source,
               destination,
               contents,
            },
         ))
         .map_err(|err| err.to_string())
      });
      let connected = self.webrtc.as_ref().is_some_and(|webrtc| webrtc.connected);
      if let Some(ssrc) = ssrc.filter(|_| connected && HAS_PANEL) {
         self.count_failure(ssrc, packet);
      }
   }

   /// Has Phoenix count a packet that nothing came out of.
   fn count_failure(&mut self, ssrc: u32, packet: &[u8]) {
      if self.at_hand.resent {
         return;
      }
      if !self.speakers.contains(&ssrc) {
         self.phoenix.count_stray(ssrc);
         return;
      }
      let seq = u16::from_be_bytes([packet[2], packet[3]]);
      let newest = self.newest.entry(ssrc).or_insert_with(|| seq.wrapping_sub(1));
      if seq.wrapping_sub(*newest).cast_signed() <= 0 {
         return;
      }
      *newest = seq;
      let only_padding = packet[0] & 0x20 != 0;
      if !self.at_hand.arrived && !only_padding {
         self.phoenix.count_broken(ssrc);
      }
   }

   /// The server forwards other speakers without announcing their streams,
   /// and str0m drops packets from streams it doesn't expect.
   fn learn_speaker(&mut self, ssrc: u32) {
      if ssrc == self.shared.our_ssrc.load(Ordering::Relaxed)
         || self.speakers.contains(&ssrc)
         || self.speakers.len() >= MAX_SPEAKERS
      {
         return;
      }
      let Some(mid) = self.webrtc.as_ref().map(|webrtc| webrtc.mid) else {
         return;
      };
      self.speakers.insert(ssrc);
      self.mutate(|rtc| {
         rtc.direct_api().expect_stream_rx(Ssrc::from(ssrc), None, mid, None);
         Ok(())
      });
   }

   fn phoenix_packet(&mut self, packet: &[u8], from: SocketAddr) {
      let rtt = Duration::from_millis(self.shared.server_rtt_ms.load(Ordering::Relaxed));
      let (kind, opened) = match self.phoenix.take(packet, from, rtt) {
         Taken::Media(kind, opened) => (kind, opened),
         Taken::Keyframes(wanted) => return self.want_keyframes(&wanted),
         Taken::Nothing => return,
      };
      let Opened {
         payload,
         timestamp,
         marker,
         ..
      } = opened;
      let Some(webrtc) = self.webrtc.as_ref().filter(|_| self.ready) else {
         return;
      };
      let mid = webrtc.mid;
      if kind != PHOENIX_OPUS {
         if let Some((mid, codec)) = webrtc.video.filter(|(_, codec)| codec.pt == kind) {
            self.send_video(mid, codec, payload, timestamp, marker);
         }
         return;
      }
      self.sent += 1;
      let seq = SeqNo::from(self.out_seq);
      self.out_seq += 1;
      let now = Instant::now();
      let shared = self.shared.clone();
      self.mutate(|rtc| {
         let mut direct = rtc.direct_api();
         let stream = direct.stream_tx_by_mid(mid, None).ok_or("no stream to send on")?;
         shared.our_ssrc.store(*stream.ssrc(), Ordering::Relaxed);
         stream.write_rtp(RtpWrite::new(Pt::from(OPUS), seq, timestamp, now, payload).marker(marker));
         Ok(())
      });
   }

   fn send_video(&mut self, mid: Mid, codec: VideoCodec, payload: Vec<u8>, timestamp: u32, marker: bool) {
      if !self.video_expected() {
         return;
      }
      let seq = SeqNo::from(self.video_seq);
      self.video_seq += 1;
      let now = Instant::now();
      self.mutate(|rtc| {
         let mut direct = rtc.direct_api();
         let stream = direct.stream_tx_by_mid(mid, None).ok_or("no video stream to send on")?;
         stream.write_rtp(
            RtpWrite::new(Pt::from(codec.pt), seq, timestamp, now, payload)
               .marker(marker)
               .nackable(true),
         );
         Ok(())
      });
   }

   /// Whether the server expects our video by now. The first packet has it told.
   fn video_expected(&mut self) -> bool {
      let now = Instant::now();
      if !self.video_flows {
         self.video_flows = true;
         self.announce_at.push(now);
      }
      self.video_told.is_some_and(|at| now - at >= VIDEO_LEAD)
   }

   /// Passes Phoenix's keyframe requests for other people's video on to the
   /// server.
   fn want_keyframes(&mut self, wanted: &[u32]) {
      for &ssrc in wanted {
         self.mutate(|rtc| {
            if let Some(stream) = rtc.direct_api().stream_rx(&Ssrc::from(ssrc)) {
               stream.request_keyframe(KeyframeRequestKind::Pli);
            }
            Ok(())
         });
      }
   }

   /// Viewers on the server need a keyframe before they can show our video.
   fn refresh_due(&self) -> Option<Instant> {
      let connected = self.webrtc.as_ref().is_some_and(|webrtc| webrtc.connected);
      (connected && self.phoenix_video != 0)
         .then(|| self.last_keyframe.map_or_else(Instant::now, |at| at + KEYFRAME_REFRESH))
   }

   fn ask_phoenix_for_keyframe(&mut self) {
      let now = Instant::now();
      if self.phoenix_video == 0 || self.last_keyframe.is_some_and(|at| now - at < KEYFRAME_GAP) {
         return;
      }
      self.last_keyframe = Some(now);
      self.phoenix.ask_for_keyframe(self.shared.our_ssrc.load(Ordering::Relaxed), self.phoenix_video);
   }

   fn outgoing_video(&mut self, d: Value) {
      let before = self.video;
      self.phoenix_video = ssrc_field(&d, "video_ssrc").unwrap_or(0);
      let on = self.phoenix_video != 0 && streams_active(&d);
      self.outgoing = Some(d);
      let turning_on = on && before != VideoState::On;
      let keeps_tracks = self.webrtc.as_ref().is_some_and(|webrtc| webrtc.keeps_tracks);
      if turning_on && before == VideoState::Off && !keeps_tracks {
         self.fresh_video_ssrc();
      }
      if turning_on {
         self.video_flows = false;
         self.video_told = None;
      }
      if on != (before == VideoState::On) {
         let wanted = if on { MOST_ROOM } else { Bitrate::ZERO };
         self.mutate(|rtc| {
            rtc.bwe().set_bitrate(Bitrate::ZERO, wanted);
            Ok(())
         });
      }
      if on {
         self.video = VideoState::On;
      } else if before == VideoState::On {
         self.video = VideoState::Off;
      }
      if !self.published || !self.webrtc.as_ref().is_some_and(|webrtc| webrtc.connected) {
         return;
      }
      let audio = if self.silent() { 0 } else { self.shared.our_ssrc.load(Ordering::Relaxed) };
      self.tell_media_state(audio, !turning_on);
   }

   /// Whether nothing of ours has come from Phoenix yet.
   const fn silent(&self) -> bool {
      self.sent == 0 && !self.video_flows
   }

   /// Medooze rebuilds each viewer's copy of a republished track with the same
   /// SSRC and restarted sequence numbers, which SRTP then drops as replays
   /// until everyone rejoins, so every restart of our video gets a new SSRC
   /// there.
   fn fresh_video_ssrc(&mut self) {
      let Some(mid) = self.webrtc.as_ref().and_then(|webrtc| webrtc.video).map(|(mid, _)| mid) else {
         return;
      };
      let (old, old_rtx) = self.our_video;
      let pick = |taken: &[u32]| loop {
         let ssrc = OsRng.next_u32();
         if ssrc != 0 && !taken.contains(&ssrc) {
            break ssrc;
         }
      };
      let audio = self.shared.our_ssrc.load(Ordering::Relaxed);
      let ssrc = pick(&[old, old_rtx, audio]);
      let rtx = if old_rtx == 0 { 0 } else { pick(&[old, old_rtx, audio, ssrc]) };
      let mut changed = false;
      self.mutate(|rtc| {
         let mut direct = rtc.direct_api();
         if direct.stream_tx_by_mid(mid, None).is_none() {
            return Ok(());
         }
         direct.remove_stream_tx(Ssrc::from(old));
         let rtx = (rtx != 0).then(|| Ssrc::from(rtx));
         ready_for_video(direct.declare_stream_tx(Ssrc::from(ssrc), rtx, mid, None));
         changed = true;
         Ok(())
      });
      if changed {
         self.our_video = (ssrc, rtx);
      }
   }

   fn tell_media_state(&mut self, audio: u32, video_on: bool) {
      let state = self.media_state(audio, video_on);
      if self.video_told.is_none() && ssrc_field(&state, "video_ssrc").is_some() {
         let now = Instant::now();
         self.video_told = Some(now);
         // Nothing leaves before the lead is over, so the next keyframe is due
         // right then.
         self.last_keyframe = now.checked_sub(KEYFRAME_REFRESH.saturating_sub(VIDEO_LEAD));
      }
      self.shared.to_server(12, &state);
   }

   /// What we send as op 12: Phoenix's video state with our SSRCs in place
   /// of its own. Spacebar only publishes video that was off in the update
   /// before, and a Go Live connection starts out with it on, so turning video
   /// on sends it off first.
   fn media_state(&self, audio: u32, video_on: bool) -> Value {
      let (video, rtx) = if !video_on || !self.video_flows || self.video != VideoState::On {
         (0, 0)
      } else {
         self.our_video
      };
      let streams: Vec<Value> = self
         .outgoing
         .as_ref()
         .and_then(|d| d.get("streams"))
         .and_then(Value::as_array)
         .map_or_else(Vec::new, |streams| {
            streams
               .iter()
               .map(|stream| {
                  let mut stream = stream.clone();
                  if let Some(object) = stream.as_object_mut() {
                     object.insert("ssrc".to_owned(), json!(video));
                     object.insert("rtx_ssrc".to_owned(), json!(rtx));
                  }
                  stream
               })
               .collect()
         });
      json!({ "audio_ssrc": audio, "video_ssrc": video, "rtx_ssrc": rtx, "streams": streams })
   }

   fn stream_named(&mut self, d: Value) {
      if self.webrtc.as_ref().is_some_and(|webrtc| webrtc.connected) {
         self.remote_video(&d);
      } else if self.early.len() < MAX_SPEAKERS {
         self.early.push(d);
      }
   }

   /// Someone else's streams, which str0m has to expect before it lets their
   /// packets through.
   fn remote_video(&mut self, d: &Value) {
      if let Some(audio) = ssrc_field(d, "audio_ssrc") {
         self.learn_speaker(audio);
         self.note_person(d, audio);
      }
      let mid = self.webrtc.as_ref().and_then(|webrtc| webrtc.video).map(|(mid, _)| mid);
      if let (Some(mid), Some(video)) = (mid, ssrc_field(d, "video_ssrc"))
         && (self.speakers.contains(&video) || self.speakers.len() < MAX_SPEAKERS)
      {
         self.speakers.insert(video);
         let rtx = ssrc_field(d, "rtx_ssrc").map(Ssrc::from);
         self.mutate(|rtc| {
            rtc.direct_api().expect_stream_rx(Ssrc::from(video), rtx, mid, None).set_nack_window(MOST_LATE);
            Ok(())
         });
      }
      self.shared.to_phoenix(12, d);
   }

   /// Someone with new audio who never left came back before the server
   /// noticed their old connection was gone.
   fn note_person(&mut self, d: &Value, audio: u32) {
      let Some(id) = d.get("user_id").and_then(Value::as_str) else {
         return;
      };
      if let Some(person) = self.people.get_mut(id) {
         if person.audio != audio {
            person.audio = audio;
            person.stale += 1;
         }
      } else if self.people.len() < MAX_SPEAKERS {
         self.people.insert(id.to_owned(), Person { audio, stale: 0 });
      }
   }

   /// The server announces the end of an old connection as if the person left,
   /// and Phoenix would stop playing the new one.
   fn left(&mut self, d: &Value) {
      if let Some(id) = d.get("user_id").and_then(Value::as_str) {
         if let Some(person) = self.people.get_mut(id).filter(|person| person.stale > 0) {
            person.stale -= 1;
            return;
         }
         self.people.remove(id);
      }
      self.shared.to_phoenix(13, d);
   }

   fn play(&mut self, packet: &RtpPacket) {
      if !self.ready {
         return;
      }
      let pt = *packet.header.payload_type;
      let video = self.webrtc.as_ref().and_then(|webrtc| webrtc.video).map(|(_, codec)| codec.pt);
      let pt = if pt == OPUS {
         if packet.payload.len() <= SILENCE_LEN {
            return;
         }
         PHOENIX_OPUS
      } else if Some(pt) == video {
         pt
      } else {
         return;
      };
      let mut header = [0u8; 12];
      header[0] = 0x80;
      header[1] = pt | if packet.header.marker { 0x80 } else { 0 };
      header[2..4].copy_from_slice(&packet.header.sequence_number.to_be_bytes());
      header[4..8].copy_from_slice(&packet.header.timestamp.to_be_bytes());
      header[8..12].copy_from_slice(&(*packet.header.ssrc).to_be_bytes());
      let rtx = self.webrtc.as_ref().and_then(|webrtc| webrtc.video).and_then(|(_, codec)| codec.rtx);
      if let Some(rtx) = rtx.filter(|_| self.at_hand.resent && HAS_PANEL) {
         // Discord's servers send a packet again on the SSRC after the video's,
         // and Phoenix takes no other
         let ssrc = (*packet.header.ssrc).wrapping_add(1);
         let seq = self.resends.entry(*packet.header.ssrc).or_default();
         let payload = [&packet.header.sequence_number.to_be_bytes(), &*packet.payload].concat();
         header[1] = rtx | header[1] & 0x80;
         header[2..4].copy_from_slice(&seq.to_be_bytes());
         header[8..12].copy_from_slice(&ssrc.to_be_bytes());
         *seq = seq.wrapping_add(1);
         self.phoenix.play(&header, &payload);
         return;
      }
      self.phoenix.play(&header, &packet.payload);
   }

   /// Tells the server that we send nothing, which it otherwise waits for, and
   /// then about our audio and video once Phoenix sends some.
   fn announce(&mut self) {
      if self.shared.closed.load(Ordering::Acquire)
         || !self.webrtc.as_ref().is_some_and(|webrtc| webrtc.connected)
      {
         return;
      }
      let ours = self.shared.our_ssrc.load(Ordering::Relaxed);
      if ours == 0 {
         return;
      }
      if !self.published {
         self.published = true;
         self.announce_at.push(Instant::now() + Duration::from_millis(400));
         self.tell_media_state(0, false);
      } else if self.silent() {
         self.announce_at.push(Instant::now() + Duration::from_millis(500));
      } else {
         self.tell_media_state(ours, true);
      }
   }
}

/// Phoenix on Linux turns its camera off by marking the stream inactive and
/// keeps the SSRC, which Spacebar also treats as off.
fn streams_active(d: &Value) -> bool {
   match d.get("streams").and_then(Value::as_array) {
      Some(streams) if !streams.is_empty() => streams
         .iter()
         .any(|stream| stream.get("active").and_then(Value::as_bool).unwrap_or(true)),
      _ => true,
   }
}

fn ssrc_field(d: &Value, name: &str) -> Option<u32> {
   d.get(name)
      .and_then(Value::as_u64)
      .and_then(|ssrc| u32::try_from(ssrc).ok())
      .filter(|&ssrc| ssrc != 0)
}

/// Whether the voice server behind this answer is pion, which keeps forwarding
/// a track that stopped and started again but never tells viewers about a new
/// SSRC. Only pion numbers its candidates, the others always say 1.
fn keeps_tracks(answer: &str) -> bool {
   answer
      .lines()
      .find_map(|line| line.trim().strip_prefix("a=candidate:"))
      .and_then(|candidate| candidate.split(' ').next())
      .is_some_and(|foundation| foundation != "1")
}

/// The SSRC our offer announces, which str0m only sets up a stream for once
/// the answer is in.
fn offered_ssrc(sdp: &str) -> Option<u32> {
   sdp.lines()
      .find_map(|line| line.strip_prefix("a=ssrc:"))
      .and_then(|rest| rest.split(' ').next())
      .and_then(|ssrc| ssrc.trim().parse().ok())
}

/// The room to go by when the server's reports come to `estimate`.
fn room_reported(estimate: Bitrate, lossy: bool) -> Bitrate {
   estimate.max(if lossy { LEAST_LOSSY_ROOM } else { LEAST_ROOM })
}

/// The room a link seems to have after losing this much of our video.
fn room_after(room: Bitrate, lost: f32) -> Bitrate {
   if lost > HIGH_LOSS {
      (room * f64::from(1.0 - lost / 2.0)).max(FIRST_ROOM * 0.2)
   } else if lost < NOTABLE_LOSS {
      (room * 1.08).min(MOST_ROOM)
   } else {
      room
   }
}

/// The offer the way Discord's web client writes it. Medooze reads the header
/// extensions of a whole one as none, and then never reports arrivals.
fn short_offer(sdp: &str) -> String {
   let kept = ["ice-ufrag:", "ice-pwd:", "ice-options:", "fingerprint:", "setup:", "extmap:", "rtpmap:"];
   let mut lines: Vec<&str> = Vec::new();
   for line in sdp.lines().map(str::trim) {
      let wanted = line.strip_prefix("a=").is_some_and(|line| kept.iter().any(|name| line.starts_with(name)));
      if wanted && !lines.contains(&line) {
         lines.push(line);
      }
   }
   lines.join("\n")
}

/// The address this machine reaches `host` from.
fn local_ip(host: &str) -> io::Result<std::net::IpAddr> {
   let target = if host.contains(':') {
      host.to_owned()
   } else {
      format!("{host}:443")
   };
   let remote = target
      .to_socket_addrs()?
      .find(SocketAddr::is_ipv4)
      .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no IPv4 address"))?;
   let probe = UdpSocket::bind(("0.0.0.0", 0))?;
   probe.connect(remote)?;
   Ok(probe.local_addr()?.ip())
}

/// The SSRC of a plain RTP packet (not RTCP, STUN or DTLS).
fn rtp_ssrc(packet: &[u8]) -> Option<u32> {
   let first = *packet.first()?;
   let pt = packet.get(1)? & 0x7F;
   if !(128..192).contains(&first) || (64..96).contains(&pt) {
      return None;
   }
   Some(u32::from_be_bytes(*packet.get(8..12)?.first_chunk::<4>()?))
}

/// A full answer from the compact one Spacebar sends: its address, ICE
/// credentials, fingerprint and candidates, around the media we offered.
fn answer_sdp(compact: &str, offer: &str, audio: Mid, video: Option<(Mid, VideoCodec)>) -> String {
   let lines: Vec<&str> = compact.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
   let find = |prefix: &str| lines.iter().copied().find(|line| line.starts_with(prefix));
   let port = find("m=audio ")
      .and_then(|line| line.split(' ').nth(1))
      .unwrap_or("9");
   let ip = find("c=")
      .and_then(|line| line.split_once("IN IP4 "))
      .map_or("0.0.0.0", |(_, ip)| ip.trim());
   let bundle = video.map_or_else(|| audio.to_string(), |(video, _)| format!("{audio} {video}"));
   let mut out = vec![
      "v=0".to_owned(),
      "o=- 0 0 IN IP4 127.0.0.1".to_owned(),
      "s=-".to_owned(),
      "t=0 0".to_owned(),
      format!("a=group:BUNDLE {bundle}"),
      "a=msid-semantic: WMS".to_owned(),
   ];
   let section = |out: &mut Vec<String>, kind: &str, formats: &str, mid: Mid| {
      out.push(format!("m={kind} {port} UDP/TLS/RTP/SAVPF {formats}"));
      out.push(format!("c=IN IP4 {ip}"));
      out.push(format!("a=rtcp:{port} IN IP4 {ip}"));
      for prefix in ["a=ice-ufrag:", "a=ice-pwd:", "a=fingerprint:"] {
         if let Some(line) = find(prefix) {
            out.push(line.to_owned());
         }
      }
      out.extend([
         "a=setup:passive".to_owned(),
         format!("a=mid:{mid}"),
         "a=sendrecv".to_owned(),
         "a=rtcp-mux".to_owned(),
      ]);
      out.extend(offered_extmaps(offer, kind));
   };
   section(&mut out, "audio", &OPUS.to_string(), audio);
   out.push(format!("a=rtpmap:{OPUS} opus/48000/2"));
   out.push(format!("a=fmtp:{OPUS} minptime=10;useinbandfec=1"));
   out.extend(lines.iter().filter(|line| line.starts_with("a=candidate:")).map(|line| (*line).to_owned()));
   out.push("a=end-of-candidates".to_owned());
   if let Some((mid, VideoCodec { pt, rtx })) = video {
      let formats = rtx.map_or_else(|| pt.to_string(), |rtx| format!("{pt} {rtx}"));
      section(&mut out, "video", &formats, mid);
      out.extend([
         format!("a=rtpmap:{pt} H264/90000"),
         format!("a=rtcp-fb:{pt} transport-cc"),
         format!("a=rtcp-fb:{pt} nack"),
         format!("a=rtcp-fb:{pt} nack pli"),
         format!("a=rtcp-fb:{pt} ccm fir"),
         format!("a=fmtp:{pt} level-asymmetry-allowed=1;packetization-mode=1;profile-level-id={H264_PROFILE:06x}"),
      ]);
      if let Some(rtx) = rtx {
         out.push(format!("a=rtpmap:{rtx} rtx/90000"));
         out.push(format!("a=fmtp:{rtx} apt={pt}"));
      }
   }
   out.push(String::new());
   out.join("\r\n")
}

/// The header extensions the voice server keeps from our offer of `kind`.
fn offered_extmaps(offer: &str, kind: &str) -> Vec<String> {
   let wanted: &[&str] = if kind == "audio" {
      &["ssrc-audio-level", "transport-wide-cc"]
   } else {
      &["abs-send-time", "toffset", "playout-delay", "transport-wide-cc"]
   };
   let mut inside = false;
   offer
      .lines()
      .filter(|line| {
         if let Some(media) = line.strip_prefix("m=") {
            inside = media.starts_with(kind);
            return false;
         }
         inside && line.starts_with("a=extmap:") && wanted.iter().any(|uri| line.contains(uri))
      })
      .map(str::to_owned)
      .collect()
}

#[cfg(test)]
mod tests {
   use super::*;

   /// Keeps what Phoenix is sent.
   #[derive(Clone, Default)]
   struct Nowhere(Arc<std::sync::Mutex<Vec<Frame>>>);

   impl Sockets for Nowhere {
      fn to_phoenix(&self, text: Vec<u8>) {
         self.0.lock().expect("frames").push(serde_json::from_slice(&text).expect("frame"));
      }
      fn close_phoenix(&self, _: u16, _: &str) {}
      fn to_server(&self, _: Vec<u8>) {}
      fn close_server(&self) {}
   }

   fn media(sockets: Nowhere) -> Media {
      let (work, _) = mpsc::channel();
      let shared = Arc::new(Shared {
         sockets: Box::new(sockets),
         seq: AtomicU64::new(0),
         our_ssrc: AtomicU32::new(1),
         phoenix_port: AtomicU16::new(0),
         server_rtt_ms: AtomicU64::new(0),
         closed: AtomicBool::new(false),
         work,
      });
      let udp = UdpSocket::bind(("127.0.0.1", 0)).expect("socket");
      Media::new(shared, udp, "voice.example.org".to_owned())
   }

   #[test]
   fn phoenix_counts_what_it_never_got() {
      let mut media = media(Nowhere::default());
      let phoenix = UdpSocket::bind(("127.0.0.1", 0)).expect("socket");
      phoenix.set_read_timeout(Some(Duration::from_millis(50))).expect("timeout");
      let here = phoenix.local_addr().expect("address");
      media.phoenix.take(&[0; 4], here, Duration::ZERO);
      media.speakers.insert(5);
      let mut counted = |ssrc: u8, seq: u8, arrived: bool| {
         media.at_hand.arrived = arrived;
         media.count_failure(ssrc.into(), &[0x80, 101, 0, seq, 0, 0, 0, 0, 0, 0, 0, ssrc]);
         let mut packet = [0; 64];
         phoenix.recv(&mut packet).is_ok().then_some(packet[11])
      };
      assert_eq!(counted(5, 1, true), None);
      assert_eq!(counted(5, 2, false), Some(5));
      // came twice
      assert_eq!(counted(5, 2, false), None);
      assert_eq!(counted(6, 1, false), Some(6));
   }

   #[test]
   fn a_late_leave_keeps_someone_who_came_back() {
      let sockets = Nowhere::default();
      let mut media = media(sockets.clone());
      let state = |ssrc: u32| json!({ "user_id": "7", "audio_ssrc": ssrc });
      let leave = json!({ "user_id": "7" });
      media.remote_video(&state(1));
      media.remote_video(&state(1));
      media.remote_video(&state(2));
      media.left(&leave);
      let leaves = || sockets.0.lock().expect("frames").iter().filter(|frame| frame.op == 13).count();
      assert_eq!(leaves(), 0);
      media.left(&leave);
      assert_eq!(leaves(), 1);
      media.remote_video(&state(3));
      media.left(&leave);
      assert_eq!(leaves(), 2);
   }

   #[test]
   fn streams_named_early_wait_for_the_call() {
      let sockets = Nowhere::default();
      let mut media = media(sockets.clone());
      media.stream_named(json!({ "user_id": "7", "audio_ssrc": 1 }));
      assert_eq!(media.early.len(), 1);
      assert!(sockets.0.lock().expect("frames").is_empty());
   }

   #[test]
   fn knows_which_server_keeps_tracks() {
      assert!(keeps_tracks("c=IN IP4 1.2.3.4\na=candidate:3988109820 1 udp 2130706431 1.2.3.4 3005 typ host\n"));
      assert!(!keeps_tracks("a=candidate:1 1 udp 33554431 1.2.3.4 3005 typ host\n"));
      assert!(!keeps_tracks(""));
   }

   #[test]
   fn video_is_told_once_it_comes() {
      let mut media = media(Nowhere::default());
      media.our_video = (5, 6);
      let on = json!({ "video_ssrc": 9, "streams": [{ "active": true }] });
      media.outgoing_video(on.clone());
      assert_eq!(media.media_state(1, true)["video_ssrc"], 0);
      assert!(!media.video_expected());
      assert_eq!(media.media_state(1, true)["video_ssrc"], 5);
      media.tell_media_state(1, true);
      assert!(!media.video_expected());
      media.video_told = Instant::now().checked_sub(VIDEO_LEAD);
      assert!(media.video_expected());
      media.outgoing_video(json!({ "video_ssrc": 0 }));
      media.outgoing_video(on);
      assert_eq!(media.media_state(1, true)["video_ssrc"], 0);
      assert!(!media.video_expected());
   }

   #[test]
   fn reads_the_offered_ssrc() {
      let sdp = "m=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=ssrc:2591998996 cname:abc\r\n";
      assert_eq!(offered_ssrc(sdp), Some(2_591_998_996));
      assert_eq!(offered_ssrc("m=audio 9\r\n"), None);
   }

   #[test]
   fn picks_phoenix_h264() {
      let codecs = json!([
         { "name": "opus", "payload_type": 120 },
         { "name": "H264", "payload_type": 101, "rtx_payload_type": 102 },
      ]);
      let codec = VideoCodec::from_codecs(Some(&codecs)).expect("h264");
      assert_eq!((codec.pt, codec.rtx), (101, Some(102)));
      assert!(VideoCodec::from_codecs(Some(&json!([{ "name": "H264", "payload_type": 111 }]))).is_none());
   }

   #[test]
   fn negotiates_video() {
      let codec = VideoCodec { pt: 101, rtx: Some(102) };
      let mut config = Rtc::builder()
         .set_rtp_mode(true)
         .clear_codecs()
         .enable_opus(true, false)
         .set_crypto_provider(Arc::new(str0m_rust_crypto::default_provider()));
      config.codec_config().add_h264(Pt::from(101), Some(Pt::from(102)), true, H264_PROFILE);
      let mut rtc = config.build(Instant::now());
      let mut change = rtc.sdp_api();
      let audio = change.add_media(MediaKind::Audio, Direction::SendRecv, None, None, None);
      let video = change.add_media(MediaKind::Video, Direction::SendRecv, None, None, None);
      let (offer, pending) = change.apply().expect("offer");
      let compact = "m=audio 3984 ICE/SDP\na=fingerprint:sha-256 \
         AA:AA:AA:AA:AA:AA:AA:AA:AA:AA:AA:AA:AA:AA:AA:AA:AA:AA:AA:AA:AA:AA:AA:AA:AA:AA:AA:AA:AA:AA:AA:AA\n\
         c=IN IP4 192.0.2.1\na=ice-ufrag:abcd\na=ice-pwd:abcdefghijklmnopqrstuv\n\
         a=candidate:1 1 udp 2130706431 192.0.2.1 3984 typ host\n";
      let sdp = answer_sdp(compact, &offer.to_sdp_string(), audio, Some((video, codec)));
      let answer = SdpAnswer::from_sdp_string(&sdp).expect("answer parses");
      rtc.sdp_api().accept_answer(pending, answer).expect("answer applies");
      let mut direct = rtc.direct_api();
      let stream = direct.stream_tx_by_mid(video, None).expect("video stream");
      assert!(stream.rtx().is_some());
   }

   #[test]
   fn shortens_the_offer() {
      let sdp = "v=0\r\nm=audio 9 X 111\r\na=ice-ufrag:a\r\na=mid:0\r\na=extmap:3 twcc\r\n\
         m=video 9 X 101\r\na=ice-ufrag:a\r\na=extmap:3 twcc\r\na=rtpmap:101 H264/90000\r\na=ssrc:1 cname:x\r\n";
      assert_eq!(short_offer(sdp), "a=ice-ufrag:a\na=extmap:3 twcc\na=rtpmap:101 H264/90000");
   }

   #[test]
   fn a_low_estimate_only_counts_with_loss() {
      assert_eq!(room_reported(Bitrate::kbps(47), false), LEAST_ROOM);
      assert_eq!(room_reported(Bitrate::kbps(47), true), LEAST_LOSSY_ROOM);
      assert_eq!(room_reported(Bitrate::kbps(900), true), Bitrate::kbps(900));
      assert_eq!(room_reported(MOST_ROOM, false), MOST_ROOM);
   }

   #[test]
   fn only_both_reports_together_mean_loss() {
      let mut media = media(Nowhere(Arc::default()));
      for (lost, missing, lossy) in [(0.4, 0.0, 0), (0.0, 0.3, 0), (0.4, 0.3, 1), (0.4, 0.3, 2), (0.0, 0.3, 0)] {
         media.missing = Some(missing);
         media.check_room(lost);
         assert_eq!(media.lossy, lossy);
      }
   }

   #[test]
   fn loss_narrows_the_room() {
      let room = Bitrate::mbps(4);
      assert_eq!(room_after(room, 0.5), Bitrate::mbps(3));
      assert_eq!(room_after(room, 0.05), room);
      assert!(room_after(room, 0.0) > room);
      assert_eq!(room_after(MOST_ROOM, 0.0), MOST_ROOM);
   }

   #[test]
   fn tells_rtp_from_rtcp() {
      let mut rtp = [0u8; 12];
      rtp[0] = 0x80;
      rtp[1] = 111;
      rtp[8..12].copy_from_slice(&42u32.to_be_bytes());
      assert_eq!(rtp_ssrc(&rtp), Some(42));
      rtp[1] = 0xC8;
      assert_eq!(rtp_ssrc(&rtp), None);
      assert_eq!(rtp_ssrc(&[0, 1, 0, 0]), None);
   }
}

