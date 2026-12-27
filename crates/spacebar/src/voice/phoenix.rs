//! Phoenix's end of a voice connection: its media over the loopback, in
//! Discord's encryption.

use std::{
   io,
   net::{SocketAddr, UdpSocket},
   time::{Duration, Instant},
};

use aes_gcm::{
   Aes256Gcm, Key, KeyInit, Nonce, Tag,
   aead::{AeadInPlace, OsRng, rand_core::RngCore},
};

use super::feedback::{Feedback, extend};

pub const MODE: &str = "aead_aes256_gcm_rtpsize";
/// The payload type Phoenix plays Opus from.
pub const PHOENIX_OPUS: u8 = 120;
const RTCP_HEADER: usize = 8;
const PSFB: u8 = 206;
const PLI: u8 = 1;
const FIR: u8 = 4;
const ONE_BYTE_EXTENSIONS: [u8; 2] = [0xBE, 0xDE];
/// Where Phoenix puts its transport-wide sequence number on video packets
/// (seen on build 356207, it never says so in signalling).
const TRANSPORT_SEQ_EXTENSION: u8 = 5;
const DISCOVERY_LEN: usize = 74;
/// Phoenix measures its ping by sending this with a counter every 5 seconds
/// and timing the echo, which waits out the server's round trip since the
/// bridge itself is next door.
const KEEPALIVE: [u8; 4] = [0x13, 0x37, 0xCA, 0xFE];
const KEEPALIVE_LEN: usize = 8;
const MAX_ECHOES: usize = 8;
/// How many of Phoenix's streams are kept count of.
const MAX_SENT: usize = 16;
const TAG_LEN: usize = 16;
const NONCE_TAIL: usize = 4;
const READ_TIMEOUT: Duration = Duration::from_millis(500);

/// What a packet from Phoenix holds.
#[derive(Debug, PartialEq, Eq)]
pub enum Taken {
   /// It was only for this end.
   Nothing,
   /// Media of this payload type.
   Media(u8, Opened),
   /// The SSRCs Phoenix wants keyframes of.
   Keyframes(Vec<u32>),
}

/// How much Phoenix sent on one SSRC.
struct Sent {
   ssrc:    u32,
   highest: u64,
   /// The highest one at the last report.
   told:    u64,
   lost:    f64,
}

pub struct Phoenix {
   udp:          UdpSocket,
   addr:         Option<SocketAddr>,
   key:          [u8; 32],
   cipher:       Aes256Gcm,
   counter:      u32,
   fir_seq:      u8,
   pub feedback: Feedback,
   echoes:       Vec<(Instant, Vec<u8>, SocketAddr)>,
   sent:         Vec<Sent>,
   /// The SSRC of Phoenix's audio, once it sent some.
   pub audio:    u32,
}

impl Phoenix {
   pub fn new(udp: UdpSocket) -> Self {
      let mut key = [0u8; 32];
      OsRng.fill_bytes(&mut key);
      Self {
         udp,
         addr: None,
         cipher: Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key)),
         key,
         counter: OsRng.next_u32() >> 1,
         fir_seq: 0,
         feedback: Feedback::new(Instant::now()),
         echoes: Vec::new(),
         sent: Vec::new(),
         audio: 0,
      }
   }

   /// Where Phoenix sends its media.
   pub fn socket() -> io::Result<UdpSocket> {
      let udp = UdpSocket::bind(("127.0.0.1", 0))?;
      udp.set_read_timeout(Some(READ_TIMEOUT))?;
      super::widen(&udp);
      Ok(udp)
   }

   pub const fn key(&self) -> &[u8; 32] {
      &self.key
   }

   /// Whether Phoenix said where it is.
   pub const fn is_there(&self) -> bool {
      self.addr.is_some()
   }

   /// Takes a packet, which is `rtt` away from the voice server.
   pub fn take(&mut self, packet: &[u8], from: SocketAddr, rtt: Duration) -> Taken {
      self.addr = Some(from);
      if packet.len() == DISCOVERY_LEN && packet.starts_with(&[0, 1]) {
         let mut reply = [0u8; DISCOVERY_LEN];
         reply[..2].copy_from_slice(&2u16.to_be_bytes());
         reply[2..4].copy_from_slice(&70u16.to_be_bytes());
         reply[4..8].copy_from_slice(&packet[4..8]);
         reply[8..17].copy_from_slice(b"127.0.0.1");
         reply[72..].copy_from_slice(&from.port().to_be_bytes());
         let _ = self.udp.send_to(&reply, from);
         return Taken::Nothing;
      }
      if packet.len() == KEEPALIVE_LEN && packet.starts_with(&KEEPALIVE) {
         if self.echoes.len() < MAX_ECHOES {
            self.echoes.push((Instant::now() + rtt, packet.to_vec(), from));
         }
         return Taken::Nothing;
      }
      if packet.len() < 2 {
         return Taken::Nothing;
      }
      let kind = packet[1] & 0x7F;
      if (72..=79).contains(&kind) {
         return open_rtcp(&self.cipher, packet)
            .map_or(Taken::Nothing, |plain| Taken::Keyframes(keyframe_requests(&plain)));
      }
      let Some(opened) = open(&self.cipher, packet) else {
         return Taken::Nothing;
      };
      if let Some(seq) = opened.transport_seq {
         self.feedback.record(seq, packet.len(), Instant::now());
      }
      self.count(packet);
      if opened.payload.is_empty() { Taken::Nothing } else { Taken::Media(kind, opened) }
   }

   /// Sends Phoenix someone's media.
   pub fn play(&mut self, header: &[u8; 12], payload: &[u8]) {
      self.send(header, payload);
   }

   fn send(&mut self, header: &[u8], body: &[u8]) {
      let Some(to) = self.addr else {
         return;
      };
      self.counter = self.counter.wrapping_add(1);
      if let Some(sealed) = seal(&self.cipher, header, body, self.counter) {
         let _ = self.udp.send_to(&sealed, to);
      }
   }

   fn send_rtcp(&mut self, packet: &[u8]) {
      let (header, body) = packet.split_at(RTCP_HEADER);
      self.send(header, body);
   }

   fn count(&mut self, packet: &[u8]) {
      let seq = u16::from_be_bytes([packet[2], packet[3]]);
      let ssrc = u32::from_be_bytes([packet[8], packet[9], packet[10], packet[11]]);
      if packet[1] & 0x7F == PHOENIX_OPUS {
         self.audio = ssrc;
      }
      if let Some(sent) = self.sent.iter_mut().find(|sent| sent.ssrc == ssrc) {
         sent.highest = sent.highest.max(extend(Some(sent.highest), seq));
      } else if self.sent.len() < MAX_SENT {
         let highest = extend(None, seq);
         self.sent.push(Sent {
            ssrc,
            highest,
            told: highest - 1,
            lost: 0.0,
         });
      }
   }

   /// Tells Phoenix which part of what it sent on each SSRC got lost on the
   /// way to the server.
   pub fn report(&mut self, sender: u32, lost: &[(u32, f32)]) {
      let mut blocks = Vec::new();
      for &(ssrc, part) in lost {
         if let Some(sent) = self.sent.iter_mut().find(|sent| sent.ssrc == ssrc && sent.highest > sent.told) {
            blocks.extend(sent.block(part));
         }
      }
      if !blocks.is_empty() && self.is_there() {
         self.send_rtcp(&receiver_report(sender, &blocks));
      }
   }

   /// Has Phoenix count a packet that couldn't be decrypted. It only sees what
   /// gets through to it otherwise.
   pub fn count_broken(&self, ssrc: u32) {
      let mut packet = [0u8; 12 + TAG_LEN + NONCE_TAIL + 4];
      packet[..12].copy_from_slice(&audio_header(ssrc));
      if let Some(to) = self.addr {
         let _ = self.udp.send_to(&packet, to);
      }
   }

   /// Has Phoenix count a packet from an SSRC that nobody announced.
   pub fn count_stray(&mut self, ssrc: u32) {
      self.send(&audio_header(ssrc), &[0xF8, 0xFF, 0xFE]);
   }

   /// Asks Phoenix for a keyframe of its own video.
   pub fn ask_for_keyframe(&mut self, sender: u32, media: u32) {
      if self.is_there() {
         self.fir_seq = self.fir_seq.wrapping_add(1);
         self.send_rtcp(&keyframe_request(sender, media, self.fir_seq));
      }
   }

   /// When [`Self::tick`] is due.
   pub fn due(&self) -> Option<Instant> {
      self.echoes.iter().map(|(at, ..)| *at).chain(self.feedback.due()).min()
   }

   /// Answers its pings and tells it how its video arrives, once due.
   pub fn tick(&mut self, now: Instant, sender: u32, media: u32) {
      if self.feedback.due().is_some_and(|at| at <= now)
         && let Some(packet) = self.feedback.build(sender, media, now)
      {
         self.send_rtcp(&packet);
      }
      for (_, packet, to) in self.echoes.extract_if(.., |(at, ..)| *at <= now) {
         let _ = self.udp.send_to(&packet, to);
      }
   }
}

impl Sent {
   /// A report block saying that this `part` got lost since the last one.
   fn block(&mut self, part: f32) -> [u8; 24] {
      let part = part.clamp(0.0, 1.0);
      let since = u32::try_from(self.highest - self.told).unwrap_or(u32::MAX);
      self.lost = f64::from(since).mul_add(f64::from(part), self.lost);
      self.told = self.highest;
      let mut block = [0u8; 24];
      block[..4].copy_from_slice(&self.ssrc.to_be_bytes());
      // both are far below what their fields hold
      #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "in range")]
      let (part, total) = ((part * 255.0) as u8, self.lost.min(8_388_607.0) as u32);
      block[4..8].copy_from_slice(&total.to_be_bytes());
      block[4] = part;
      // counted from 1 << 16, so that is no cycle yet
      block[8..12].copy_from_slice(&(self.highest - (1 << 16)).to_be_bytes()[4..]);
      block
   }
}

fn receiver_report(sender: u32, blocks: &[u8]) -> Vec<u8> {
   let count = u8::try_from(blocks.len() / 24).unwrap_or(0);
   let mut packet = vec![0x80 | count, 201, 0, 1 + count * 6];
   packet.extend(sender.to_be_bytes());
   packet.extend(blocks);
   packet
}

fn audio_header(ssrc: u32) -> [u8; 12] {
   let mut header = [0u8; 12];
   header[..2].copy_from_slice(&[0x80, PHOENIX_OPUS]);
   header[8..].copy_from_slice(&ssrc.to_be_bytes());
   header
}

fn header_len(packet: &[u8]) -> usize {
   let csrcs = usize::from(packet[0] & 0x0F);
   let extension = if packet[0] & 0x10 == 0 { 0 } else { 4 };
   12 + csrcs * 4 + extension
}

#[derive(Debug, PartialEq, Eq)]
pub struct Opened {
   pub payload: Vec<u8>,
   pub timestamp: u32,
   pub marker: bool,
   pub transport_seq: Option<u16>,
}

/// Phoenix's packet with its header extensions and padding taken off. The
/// payload is empty for bandwidth probes, which carry only padding.
fn open(cipher: &Aes256Gcm, packet: &[u8]) -> Option<Opened> {
   if packet.len() < 12 + TAG_LEN + NONCE_TAIL {
      return None;
   }
   let head = header_len(packet);
   let body_end = packet.len().checked_sub(TAG_LEN + NONCE_TAIL)?;
   if head > body_end {
      return None;
   }
   let mut nonce = [0u8; 12];
   nonce[..NONCE_TAIL].copy_from_slice(&packet[packet.len() - NONCE_TAIL..]);
   let mut plain = packet[head..body_end].to_vec();
   let tag = Tag::from_slice(&packet[body_end..body_end + TAG_LEN]);
   cipher
      .decrypt_in_place_detached(Nonce::from_slice(&nonce), &packet[..head], &mut plain, tag)
      .ok()?;
   let mut transport_seq = None;
   if packet[0] & 0x10 != 0 {
      let words = u16::from_be_bytes([packet[head - 2], packet[head - 1]]);
      let extensions: Vec<u8> = plain.drain(..(usize::from(words) * 4).min(plain.len())).collect();
      if packet[head - 4..head - 2] == ONE_BYTE_EXTENSIONS {
         transport_seq = find_extension(&extensions, TRANSPORT_SEQ_EXTENSION)
            .and_then(|value| value.first_chunk::<2>())
            .map(|value| u16::from_be_bytes(*value));
      }
   }
   if packet[0] & 0x20 != 0 {
      let padding = usize::from(*plain.last()?);
      plain.truncate(plain.len().checked_sub(padding)?);
   }
   let timestamp = u32::from_be_bytes(*packet.get(4..8)?.first_chunk::<4>()?);
   Some(Opened {
      payload: plain,
      timestamp,
      marker: packet[1] & 0x80 != 0,
      transport_seq,
   })
}

/// The value of one-byte header extension `id` (RFC 8285).
fn find_extension(mut extensions: &[u8], id: u8) -> Option<&[u8]> {
   while let [first, rest @ ..] = extensions {
      if *first == 0 {
         extensions = rest;
         continue;
      }
      let (found, len) = (first >> 4, usize::from(first & 0x0F) + 1);
      if found == 15 {
         return None;
      }
      let value = rest.get(..len)?;
      if found == id {
         return Some(value);
      }
      extensions = &rest[len..];
   }
   None
}

/// Phoenix's RTCP packet, decrypted. Only its first 8 bytes travel in the
/// clear.
fn open_rtcp(cipher: &Aes256Gcm, packet: &[u8]) -> Option<Vec<u8>> {
   let body_end = packet.len().checked_sub(TAG_LEN + NONCE_TAIL)?;
   if body_end < RTCP_HEADER {
      return None;
   }
   let mut nonce = [0u8; 12];
   nonce[..NONCE_TAIL].copy_from_slice(&packet[packet.len() - NONCE_TAIL..]);
   let mut plain = packet[RTCP_HEADER..body_end].to_vec();
   let tag = Tag::from_slice(&packet[body_end..body_end + TAG_LEN]);
   cipher
      .decrypt_in_place_detached(Nonce::from_slice(&nonce), &packet[..RTCP_HEADER], &mut plain, tag)
      .ok()?;
   let mut out = packet[..RTCP_HEADER].to_vec();
   out.extend_from_slice(&plain);
   Some(out)
}

/// The SSRCs a compound RTCP packet asks keyframes for (PLI or FIR).
fn keyframe_requests(compound: &[u8]) -> Vec<u32> {
   let mut found = Vec::new();
   let mut rest = compound;
   while let [first, kind, high, low, ..] = *rest {
      let len = (usize::from(u16::from_be_bytes([high, low])) + 1) * 4;
      let Some(packet) = rest.get(..len) else {
         break;
      };
      let at = match first & 0x1F {
         PLI => 8,
         FIR => 12,
         _ => usize::MAX,
      };
      if kind == PSFB
         && let Some(ssrc) = packet.get(at..at.saturating_add(4)).and_then(|bytes| bytes.first_chunk::<4>())
      {
         found.push(u32::from_be_bytes(*ssrc));
      }
      rest = &rest[len..];
   }
   found
}

/// A compound RTCP packet asking `media` for a keyframe: an empty receiver
/// report first, as compound packets must start with one, then a PLI and a
/// FIR.
fn keyframe_request(sender: u32, media: u32, fir_seq: u8) -> Vec<u8> {
   let mut packet = Vec::with_capacity(40);
   packet.extend([0x80, 201, 0, 1]);
   packet.extend(sender.to_be_bytes());
   packet.extend([0x80 | PLI, PSFB, 0, 2]);
   packet.extend(sender.to_be_bytes());
   packet.extend(media.to_be_bytes());
   packet.extend([0x80 | FIR, PSFB, 0, 4]);
   packet.extend(sender.to_be_bytes());
   packet.extend([0; 4]);
   packet.extend(media.to_be_bytes());
   packet.extend([fir_seq, 0, 0, 0]);
   packet
}

fn seal(cipher: &Aes256Gcm, header: &[u8], payload: &[u8], counter: u32) -> Option<Vec<u8>> {
   let mut nonce = [0u8; 12];
   nonce[..4].copy_from_slice(&counter.to_be_bytes());
   let mut body = payload.to_vec();
   let tag = cipher
      .encrypt_in_place_detached(Nonce::from_slice(&nonce), header, &mut body)
      .ok()?;
   let mut out = Vec::with_capacity(header.len() + body.len() + TAG_LEN + NONCE_TAIL);
   out.extend_from_slice(header);
   out.extend_from_slice(&body);
   out.extend_from_slice(&tag);
   out.extend_from_slice(&nonce[..NONCE_TAIL]);
   Some(out)
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn seals_and_opens_phoenix_packets() {
      let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&[7; 32]));
      let mut header = [0u8; 12];
      header[0] = 0x80;
      header[1] = 0x80 | PHOENIX_OPUS;
      header[4..8].copy_from_slice(&1234u32.to_be_bytes());
      let opened = |payload: &[u8], transport_seq| Opened {
         payload: payload.to_vec(),
         timestamp: 1234,
         marker: true,
         transport_seq,
      };
      let sealed = seal(&cipher, &header, b"opus", 9).expect("seal");
      assert_eq!(open(&cipher, &sealed), Some(opened(b"opus", None)));
      header[0] |= 0x20;
      let padded = seal(&cipher, &header, b"opus\0\0\x03", 10).expect("seal");
      assert_eq!(open(&cipher, &padded), Some(opened(b"opus", None)));
      let only_padding = seal(&cipher, &header, b"\0\x02", 11).expect("seal");
      assert_eq!(open(&cipher, &only_padding), Some(opened(b"", None)));
      let mut extended = header.to_vec();
      extended[0] = 0x90;
      extended.extend([0xBE, 0xDE, 0, 1]);
      let sealed = seal(&cipher, &extended, b"\x51\x02\x28\0h264", 12).expect("seal");
      assert_eq!(open(&cipher, &sealed), Some(opened(b"h264", Some(0x0228))));
   }

   #[test]
   fn reports_what_got_lost() {
      let mut phoenix = Phoenix::new(Phoenix::socket().expect("socket"));
      let packet = |seq: u16| {
         let mut packet = audio_header(7);
         packet[2..4].copy_from_slice(&seq.to_be_bytes());
         packet
      };
      phoenix.count(&packet(65_500));
      for seq in 0..99 {
         phoenix.count(&packet(65_501u16.wrapping_add(seq)));
      }
      let block = phoenix.sent[0].block(0.1);
      assert_eq!(block[..8], [0, 0, 0, 7, 25, 0, 0, 10]);
      assert_eq!(block[8..12], [0, 1, 0, 63]);
      phoenix.count(&packet(74));
      assert_eq!(phoenix.sent[0].block(0.0)[4..8], [0, 0, 0, 10]);
      let report = receiver_report(1, &block);
      assert_eq!(report[..8], [0x81, 201, 0, 7, 0, 0, 0, 1]);
      assert_eq!(report.len(), 32);
   }

   #[test]
   fn finds_keyframe_requests() {
      let mut compound = vec![0x81, 201, 0, 1, 0, 0, 0, 1];
      compound.extend([0x81, PSFB, 0, 2, 0, 0, 0, 1, 0, 0, 0, 9]);
      compound.extend([0x84, PSFB, 0, 4, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 7, 1, 0, 0, 0]);
      compound.extend([0x81, PSFB, 0, 9]);
      assert_eq!(keyframe_requests(&compound), vec![9, 7]);
      assert_eq!(keyframe_requests(&keyframe_request(1, 5, 3)), vec![5, 5]);
   }
}
