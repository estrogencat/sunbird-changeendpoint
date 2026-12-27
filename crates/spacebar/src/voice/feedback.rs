//! Transport-wide feedback (RTPFB 15) for Phoenix's video. Phoenix only raises
//! its bitrate when told how its packets arrived, and the voice server's
//! feedback ends at the bridge, so the bridge reports arrivals itself. The way
//! to the bridge never fills up, so the arrivals are those of a link with as
//! much room as the way from there to the server.

use std::{
   collections::BTreeMap,
   time::{Duration, Instant},
};

const INTERVAL: Duration = Duration::from_millis(50);
/// Arrivals waiting for a report, capped so a flood can't grow them without
/// end.
const MAX_PENDING: usize = 4096;
const MAX_STATUS: u64 = 1024;
/// How far behind the link may fall before it loses packets.
const MAX_QUEUE: Duration = Duration::from_millis(300);
const RTPFB: u8 = 205;
const TRANSPORT_FEEDBACK: u8 = 15;
const TICK_US: i64 = 250;
const REFERENCE_US: i64 = 64_000;

pub struct Feedback {
   epoch: Instant,
   arrivals: BTreeMap<u64, Instant>,
   /// The link's room in bits a second, once known.
   room: Option<u64>,
   /// When the link is done with what it has.
   busy_until: Option<Instant>,
   next: Option<u64>,
   max: Option<u64>,
   count: u8,
   last_sent: Option<Instant>,
}

impl Feedback {
   pub const fn new(epoch: Instant) -> Self {
      Self {
         epoch,
         arrivals: BTreeMap::new(),
         room: None,
         busy_until: None,
         next: None,
         max: None,
         count: 0,
         last_sent: None,
      }
   }

   pub const fn set_room(&mut self, room: Option<u64>) {
      self.room = room;
   }

   /// Notes a packet of `len` bytes.
   pub fn record(&mut self, seq: u16, len: usize, at: Instant) {
      let seq = extend(self.max, seq);
      if self.next.is_some_and(|next| seq < next) || self.arrivals.len() >= MAX_PENDING {
         return;
      }
      self.next.get_or_insert(seq);
      self.max = Some(self.max.map_or(seq, |max| max.max(seq)));
      if let Some(arrival) = self.through_link(len, at) {
         self.arrivals.insert(seq, arrival);
      }
   }

   /// When the link is done with a packet that reaches it `at`, or `None` when
   /// it has no space for it.
   fn through_link(&mut self, len: usize, at: Instant) -> Option<Instant> {
      let start = self.busy_until.map_or(at, |busy| busy.max(at));
      if start - at > MAX_QUEUE {
         return None;
      }
      let took = self.room.map_or(Duration::ZERO, |room| {
         Duration::from_micros(len as u64 * 8_000_000 / room.max(1))
      });
      self.busy_until = Some(start + took);
      self.busy_until
   }

   pub fn due(&self) -> Option<Instant> {
      let first = *self.arrivals.values().next()?;
      Some(self.last_sent.map_or(first, |at| first.max(at + INTERVAL)))
   }

   /// The next report from `sender` about `media`, covering every arrival
   /// since the last one.
   pub fn build(&mut self, sender: u32, media: u32, now: Instant) -> Option<Vec<u8>> {
      let (&first, &first_at) = self.arrivals.iter().next()?;
      let next = self.next.unwrap_or(first);
      let base = if first - next >= MAX_STATUS { first } else { next };
      let arrived = self.arrivals.iter().rev().find(|(_, at)| **at <= now).map(|(&seq, _)| seq)?;
      let end = arrived.min(base + MAX_STATUS - 1);
      let micros = |at: Instant| {
         i64::try_from(at.saturating_duration_since(self.epoch).as_micros()).unwrap_or(i64::MAX)
      };
      let reference = micros(first_at) / REFERENCE_US;
      let mut previous = reference * REFERENCE_US;
      let mut symbols = Vec::new();
      let mut deltas = Vec::new();
      for seq in base..=end {
         let Some(&at) = self.arrivals.get(&seq) else {
            symbols.push(0u16);
            continue;
         };
         let ticks = (micros(at) - previous) / TICK_US;
         if let Ok(small) = u8::try_from(ticks) {
            symbols.push(1);
            deltas.push(small);
            previous += i64::from(small) * TICK_US;
         } else {
            let large = i16::try_from(ticks).unwrap_or(if ticks < 0 { i16::MIN } else { i16::MAX });
            symbols.push(2);
            deltas.extend(large.to_be_bytes());
            previous += i64::from(large) * TICK_US;
         }
      }
      let mut packet = vec![0x80 | TRANSPORT_FEEDBACK, RTPFB, 0, 0];
      packet.extend(sender.to_be_bytes());
      packet.extend(media.to_be_bytes());
      packet.extend(&base.to_be_bytes()[6..]);
      packet.extend(u16::try_from(symbols.len()).ok()?.to_be_bytes());
      packet.extend(&reference.to_be_bytes()[5..]);
      packet.push(self.count);
      for chunk in symbols.chunks(7) {
         let bits = chunk.iter().enumerate().fold(0xC000u16, |bits, (i, &symbol)| bits | symbol << (12 - 2 * i));
         packet.extend(bits.to_be_bytes());
      }
      packet.extend(deltas);
      let padding: u8 = [0, 3, 2, 1][packet.len() % 4];
      if padding > 0 {
         packet[0] |= 0x20;
         packet.extend(std::iter::repeat_n(0, usize::from(padding) - 1));
         packet.push(padding);
      }
      let words = u16::try_from(packet.len() / 4 - 1).ok()?;
      packet[2..4].copy_from_slice(&words.to_be_bytes());
      self.arrivals = self.arrivals.split_off(&(end + 1));
      self.next = Some(end + 1);
      self.count = self.count.wrapping_add(1);
      self.last_sent = Some(now);
      Some(packet)
   }
}

/// `seq` widened past 16 bits, next to the highest one seen.
pub fn extend(max: Option<u64>, seq: u16) -> u64 {
   let Some(max) = max else {
      return u64::from(seq) + (1 << 16);
   };
   let [.., high, low] = max.to_be_bytes();
   let step = i64::from(seq.wrapping_sub(u16::from_be_bytes([high, low])).cast_signed());
   max.saturating_add_signed(step)
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn reports_arrivals_and_losses() {
      let epoch = Instant::now();
      let mut feedback = Feedback::new(epoch);
      assert!(feedback.due().is_none());
      feedback.record(65534, 1000, epoch + Duration::from_millis(100));
      feedback.record(1, 1000, epoch + Duration::from_millis(101));
      assert_eq!(feedback.due(), Some(epoch + Duration::from_millis(100)));
      assert!(feedback.build(7, 9, epoch).is_none());
      let packet = feedback.build(7, 9, epoch + Duration::from_millis(101)).expect("report");
      assert_eq!(packet.len() % 4, 0);
      assert_eq!(usize::from(u16::from_be_bytes([packet[2], packet[3]])), packet.len() / 4 - 1);
      assert_eq!(packet[1], RTPFB);
      assert_eq!(&packet[12..16], &[0xFF, 0xFE, 0, 4]);
      assert_eq!(&packet[16..19], &[0, 0, 1]);
      assert_eq!(&packet[20..22], &[0xD0, 0x40]);
      assert_eq!(&packet[22..24], &[144, 4]);
      assert!(feedback.due().is_none());
      feedback.record(65535, 1000, epoch);
      assert!(feedback.due().is_none());
   }

   #[test]
   fn a_full_link_delays_and_then_loses() {
      let epoch = Instant::now();
      let mut feedback = Feedback::new(epoch);
      feedback.set_room(Some(800_000));
      for seq in 0..100 {
         feedback.record(seq, 1000, epoch);
      }
      let arrivals: Vec<Duration> = feedback.arrivals.values().map(|&at| at - epoch).collect();
      assert_eq!(arrivals[..2], [Duration::from_millis(10), Duration::from_millis(20)]);
      assert_eq!(arrivals.len(), 31);
      assert_eq!(feedback.due(), Some(epoch + Duration::from_millis(10)));
      feedback.set_room(None);
      feedback.record(100, 1000, epoch + Duration::from_secs(1));
      assert_eq!(feedback.arrivals.values().next_back(), Some(&(epoch + Duration::from_secs(1))));
   }
}
