//! One of the two WebRTC connections to a `LiveKit` server.

use std::{
   collections::HashMap,
   io,
   net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
   sync::Arc,
   time::{Duration, Instant},
};

use str0m::{
   Candidate, Event, IceConnectionState, Input, Output, Rtc, RtcConfig,
   change::{SdpAnswer, SdpOffer},
   net::{Protocol, Receive},
};

use crate::voice::widen;

const READ_TIMEOUT: Duration = Duration::from_millis(500);
const MAX_WAYS: usize = 64;

pub struct Peer {
   pub rtc:       Rtc,
   socket:        UdpSocket,
   port:          u16,
   /// Which of our addresses each of the server's is reached from.
   ways:          HashMap<IpAddr, IpAddr>,
   /// What the server named before the first description came.
   early:         Vec<Candidate>,
   /// Whether the server said yet what it is.
   described:     bool,
   pub due:       Option<Instant>,
   pub connected: bool,
}

/// What became of the connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Turn {
   Connected,
   Lost,
}

impl Peer {
   pub fn new(config: RtcConfig) -> io::Result<Self> {
      let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
      socket.set_read_timeout(Some(READ_TIMEOUT))?;
      widen(&socket);
      let rtc = config
         .set_rtp_mode(true)
         .set_crypto_provider(Arc::new(str0m_rust_crypto::default_provider()))
         .build(Instant::now());
      Ok(Self {
         rtc,
         port: socket.local_addr()?.port(),
         socket,
         ways: HashMap::new(),
         early: Vec::new(),
         described: false,
         due: None,
         connected: false,
      })
   }

   pub const fn described(&self) -> bool {
      self.described
   }

   pub fn socket(&self) -> io::Result<UdpSocket> {
      self.socket.try_clone()
   }

   /// Takes one of the server's addresses. Gives ours that reaches it, when it
   /// is a new one to the server.
   pub fn candidate(&mut self, line: &str) -> Option<String> {
      let candidate = Candidate::from_sdp_string(line.trim_start_matches("a=")).ok()?;
      if candidate.proto() != Protocol::Udp || !candidate.addr().is_ipv4() {
         return None;
      }
      if !self.described {
         self.early.push(candidate);
         return None;
      }
      self.reach(candidate)
   }

   fn reach(&mut self, candidate: Candidate) -> Option<String> {
      let remote = candidate.addr();
      let ours = way_to(remote)?;
      let new = !self.ways.values().any(|way| *way == ours);
      self.ways.insert(remote.ip(), ours);
      let mut told = None;
      if new {
         let local = Candidate::host(SocketAddr::new(ours, self.port), "udp").ok()?;
         told = Some(local.to_sdp_string());
         self.rtc.add_local_candidate(local);
      }
      self.rtc.add_remote_candidate(candidate);
      told
   }

   /// After a description of the server's, which `sdp` is. Gives the addresses
   /// of ours that it should hear of.
   fn reach_all(&mut self, sdp: &str) -> Vec<String> {
      self.described = true;
      // it looks for a way by itself only once it knows the time
      self.due = Some(Instant::now());
      let early = std::mem::take(&mut self.early);
      sdp
         .lines()
         .filter_map(|line| line.trim().strip_prefix("a="))
         .filter(|line| line.starts_with("candidate:"))
         .filter_map(|line| Candidate::from_sdp_string(line).ok())
         .filter(|candidate| candidate.proto() == Protocol::Udp && candidate.addr().is_ipv4())
         .chain(early)
         .filter_map(|candidate| self.reach(candidate))
         .collect()
   }

   /// Answers the server's offer.
   pub fn answer(&mut self, sdp: &str) -> Result<(String, Vec<String>), String> {
      let offer = SdpOffer::from_sdp_string(sdp).map_err(|err| err.to_string())?;
      let answer = self.rtc.sdp_api().accept_offer(offer).map_err(|err| err.to_string())?;
      Ok((answer.to_sdp_string(), self.reach_all(sdp)))
   }

   /// Takes the server's answer to `pending`.
   pub fn accept(&mut self, pending: str0m::change::SdpPendingOffer, sdp: &str) -> Result<Vec<String>, String> {
      let answer = SdpAnswer::from_sdp_string(sdp).map_err(|err| err.to_string())?;
      self.rtc.sdp_api().accept_answer(pending, answer).map_err(|err| err.to_string())?;
      Ok(self.reach_all(sdp))
   }

   pub fn receive(&mut self, packet: &[u8], source: SocketAddr) {
      // the server may find a way that it never named
      if !self.ways.contains_key(&source.ip())
         && self.ways.len() < MAX_WAYS
         && let Some(way) = way_to(source)
      {
         self.ways.insert(source.ip(), way);
      }
      let Some(way) = self.ways.get(&source.ip()) else {
         return;
      };
      let destination = SocketAddr::new(*way, self.port);
      let Ok(contents) = str0m::net::DatagramRecv::try_from(packet) else {
         return;
      };
      let input = Input::Receive(Instant::now(), Receive {
         proto: Protocol::Udp,
         source,
         destination,
         contents,
      });
      if let Err(err) = self.rtc.handle_input(input) {
         log::debug!("voice: {err}");
      }
   }

   pub fn tick(&mut self, now: Instant) {
      self.due = None;
      let _ = self.rtc.handle_input(Input::Timeout(now));
   }

   /// Sends what waits and hands on what came.
   pub fn drain(&mut self, mut take: impl FnMut(Event)) -> Option<Turn> {
      let mut turn = None;
      loop {
         match self.rtc.poll_output() {
            Ok(Output::Timeout(at)) => {
               self.due = Some(self.due.map_or(at, |due| due.min(at)));
               break;
            },
            Ok(Output::Transmit(transmit)) => {
               let _ = self.socket.send_to(&transmit.contents, transmit.destination);
            },
            Ok(Output::Event(Event::Connected)) => {
               if !self.connected {
                  self.connected = true;
                  turn = Some(Turn::Connected);
               }
            },
            Ok(Output::Event(
               Event::IceConnectionStateChange(IceConnectionState::Disconnected) | Event::Closed,
            )) => turn = Some(Turn::Lost),
            Ok(Output::Event(event)) => take(event),
            Err(err) => {
               log::warn!("voice: WebRTC: {err}");
               return Some(Turn::Lost);
            },
         }
      }
      turn
   }
}

/// The address this machine reaches `remote` from.
fn way_to(remote: SocketAddr) -> Option<IpAddr> {
   let probe = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
   probe.connect(remote).ok()?;
   Some(probe.local_addr().ok()?.ip()).filter(|ip| !ip.is_unspecified())
}
