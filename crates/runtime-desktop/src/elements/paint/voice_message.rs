//! The voice message that plays, drawn as it sounds: each of its bars as tall
//! as its pitch is loud, the wave as a line over them, or both.
//!
//! Discord's decoder hands on a block every 20 ms, a third of a second before
//! it is heard, and every second one has the player drawn again. The player's
//! bars are its only narrow quads and come one after another. While one plays,
//! they are held back until the next wider quad, when all of them are known.

use std::{
   cell::{
      Cell,
      RefCell,
   },
   f32::consts::TAU,
   ffi::c_void,
   slice,
   sync::{
      Mutex,
      MutexGuard,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
   time::{
      Duration,
      Instant,
   },
};

use phoenix_hook::image::Image;

use super::{
   HOOKS,
   QUAD,
   Quad,
};
use crate::{
   elements::{
      Call,
      FOUND,
      supported,
   },
   mana_theme::request_apply,
   redraw::{
      self,
      Target,
   },
};

/// What `sigs` finds, which also tells what `out` holds.
type ReadFn = unsafe extern "C" fn(*mut u8, *mut c_void, *mut f32, usize) -> usize;

const OK: u8 = 0xFF;
const FRAMES: usize = 8;
/// The samples kept of a second, one of every two frames of 48 kHz stereo.
const RATE: f32 = 24_000.0;
/// How many Discord has decoded ahead of what is heard, and how many are drawn.
const QUEUED: usize = 8192;
const SPAN: usize = 2048;
/// The first burst can be followed by the whole queue's playback time.
const STARTUP: Duration = Duration::from_millis(400);
const PAUSE: Duration = Duration::from_millis(150);

/// Wider than a bar and narrower than any other quad of the player.
const NARROW: f32 = 8.0;
/// The first bar is more opaque than this only in the message that plays.
const PLAYS: f32 = 0.5;
/// The opacity the bars keep under the line.
const UNDER: f32 = 0.5;
/// How many times as tall as wide a full bar is, and how much of that it falls
/// at most from one drawing to the next.
const FULL: f32 = 14.0;
const FALL: f32 = 0.1;

/// The pitches of the first and the last bar in hertz, and how many periods of
/// its pitch each listens to at once.
const LOWEST: f32 = 80.0;
const HIGHEST: f32 = 8000.0;
const PERIODS: f32 = 6.0;
/// How far below a full-scale tone an empty and a full bar are, in decibels.
const QUIET: f32 = -54.0;
const LOUD: f32 = -12.0;

static READ: OnceLock<ReadFn> = OnceLock::new();
/// What plugins want drawn.
static SPECTRUM: AtomicBool = AtomicBool::new(false);
static WAVE: AtomicBool = AtomicBool::new(false);
static DECODED: Mutex<Decoded> = Mutex::new(Decoded::new());

thread_local! {
   // The first bar identifies the whole run, before theme rules change its opacity.
   static PLAYING: Cell<Option<bool>> = const { Cell::new(None) };
   static BARS: RefCell<Vec<Quad>> = const { RefCell::new(Vec::new()) };
   /// How loud each bar was drawn last.
   static LEVELS: RefCell<Vec<f32>> = const { RefCell::new(Vec::new()) };
}

/// Hooks the decoder from [`crate::prepare`], before Discord's threads run.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let located = || phoenix_sigs::locate::sounds::voice_read(ix);
   match crate::located::get("sounds::voice_read", located) {
      Ok(target) => {
         let detour = read as *const () as usize;
         // SAFETY: runs before Discord's threads, and `sigs` found the
         // function, whose signature `ReadFn` spells.
         if let Some(original) =
            unsafe { crate::hook::<ReadFn>(image, target, detour, "voice messages") }
         {
            let _ = READ.set(original);
         }
      },
      Err(err) => log::warn!("voice messages: {err}"),
   }
}

pub fn ready() -> bool {
   READ.get().is_some() && redraw::available() && supported()
}

pub fn wanted() -> bool {
   SPECTRUM.load(Ordering::Relaxed) || WAVE.load(Ordering::Relaxed)
}

pub fn show(spectrum: bool, wave: bool) {
   let before = (
      SPECTRUM.swap(spectrum, Ordering::Relaxed),
      WAVE.swap(wave, Ordering::Relaxed),
   );
   if before != (spectrum, wave) {
      if !spectrum && !wave {
         *decoded() = Decoded::new();
      }
      request_apply();
   }
}

/// Reads the next block of a voice message, and keeps a copy to draw.
unsafe extern "C" fn read(
   out: *mut u8,
   source: *mut c_void,
   samples: *mut f32,
   len: usize,
) -> usize {
   // SAFETY: Discord's own arguments.
   let result = unsafe { READ.wait()(out, source, samples, len) };
   // SAFETY: `out` was just written.
   if wanted() && unsafe { *out } == OK {
      // SAFETY: `out` is `Ok` with the frames now in `samples`, two channels
      // each, which has room for `len`.
      let block = unsafe {
         let frames = out.add(FRAMES).cast::<usize>().read_unaligned();
         if frames == 0 || frames > len / 2 {
            return result;
         }
         slice::from_raw_parts(samples, 2 * frames)
      };
      if decoded().keep(block) && redraw::has_target(Target::VoiceMessage) {
         redraw::invalidate_or_fallback(&[Target::VoiceMessage]);
      }
   }
   result
}

fn decoded() -> MutexGuard<'static, Decoded> {
   DECODED.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The samples decoded last, those heard now first, when the last came, and
/// whether that was drawn.
struct Decoded {
   samples: Vec<f32>,
   last:    Option<Instant>,
   drawn:   bool,
}

impl Decoded {
   const fn new() -> Self {
      Self {
         samples: Vec::new(),
         last:    None,
         drawn:   false,
      }
   }

   /// Whether to draw it: every second block is enough, and a redraw costs far
   /// more than all of this.
   fn keep(&mut self, block: &[f32]) -> bool {
      // After a pause, what was queued is decoded again.
      if !self.recent() {
         self.samples.clear();
      }
      let mono = block.as_chunks::<4>().0.iter();
      let mono = mono.map(|four| four.iter().sum::<f32>() / 4.0);
      self.samples.extend(mono);
      // Discord's queue is full while it plays, so what is before it was heard.
      let heard = self.samples.len().saturating_sub(QUEUED + SPAN / 2);
      self.samples.drain(..heard);
      self.last = Some(Instant::now());
      self.drawn = !self.drawn;
      self.drawn
   }

   /// Whether blocks still come.
   fn recent(&self) -> bool {
      let gap = if self.samples.len() <= QUEUED {
         STARTUP
      } else {
         PAUSE
      };
      self.last.is_some_and(|last| last.elapsed() < gap)
   }

   /// The samples around the one heard now. `None` while nothing plays, and
   /// until a full queue was kept: the first blocks come at once, a quarter of
   /// a second before the sound.
   fn heard(&self) -> Option<[f32; SPAN]> {
      if !self.recent() || self.samples.len() < QUEUED {
         return None;
      }
      self.samples.first_chunk().copied()
   }
}

/// Holds back `call`'s quad if it is a bar of a voice message, and otherwise
/// paints the bars held back before it. Whether it held it back.
///
/// # Safety
/// `call` is Discord's, of `paint_quad`.
pub(super) unsafe fn hold(mut call: Call) -> bool {
   if !wanted() && PLAYING.get().is_none() {
      return false;
   }
   let Some(found) = FOUND.get() else {
      return false;
   };
   let subject = found.paints.subject[QUAD];
   // SAFETY: `paint_quad`'s `&PaintQuad`, of the shape `paints` read.
   let quad = unsafe { Quad::read(call.x[subject] as *const u8, &found.paints.shape) };
   let width = quad.get(quad.shape.bounds)[2];
   if width > 0.0 && width < NARROW
      && (PLAYING.get().is_some() || decoded().recent())
      // SAFETY: the window being painted.
      && let Some(stack) = unsafe { found.stack(call.x[0]) }
      && stack.names(0).any(|name| name == b"voice-message-cover")
   {
      let playing = PLAYING
         .get()
         .unwrap_or_else(|| quad.get(quad.shape.solid())[3] > PLAYS);
      PLAYING.set(Some(playing));
      if playing {
         BARS.with_borrow_mut(|bars| bars.push(quad));
      }
      return playing;
   }
   if PLAYING.take() != Some(true) {
      return false;
   }
   let mut bars = BARS.take();
   // SAFETY: the window being painted, on its thread.
   unsafe { redraw::capture(Target::VoiceMessage, call.x[0] as *mut c_void) };
   let heard = decoded().heard();
   if let Some(heard) = heard {
      draw(
         &mut bars,
         &heard,
         SPECTRUM.load(Ordering::Relaxed),
         WAVE.load(Ordering::Relaxed),
      );
   }
   for bar in &bars {
      call.x[subject] = bar.bytes.as_ptr() as usize;
      // SAFETY: Discord's call, but for a whole quad of ours.
      unsafe { HOOKS[QUAD].pass(&call) };
   }
   bars.clear();
   BARS.set(bars);
   false
}

/// Turns the `bars` of a message, one at least, into what is `heard`.
#[expect(
   clippy::cast_possible_truncation,
   clippy::cast_precision_loss,
   clippy::cast_sign_loss,
   reason = "a number of bars or columns"
)]
fn draw(bars: &mut Vec<Quad>, heard: &[f32; SPAN], spectrum: bool, wave: bool) {
   let bounds = bars[0].shape.bounds;
   // Discord paints up to two at each place, of which the upper shows.
   bars.sort_by(|a, b| a.get(bounds)[0].total_cmp(&b.get(bounds)[0]));
   bars.dedup_by(|upper, lower| {
      let covers = upper.get(bounds)[0] <= lower.get(bounds)[0];
      if covers {
         *lower = *upper;
      }
      covers
   });
   let first = bars[0];
   let count = bars.len();

   if spectrum {
      let mut levels = LEVELS.take();
      levels.resize(count, 0.0);
      for (index, (bar, level)) in bars.iter_mut().zip(&mut levels).enumerate() {
         *level = loudness(heard, index as f32 / count as f32).max(*level - FALL);
         let [left, top, wide, tall] = bar.get(bounds);
         let grown = wide * (FULL - 1.0).mul_add(*level, 1.0);
         bar.set(bounds, [left, top + (tall - grown) / 2.0, wide, grown]);
      }
      LEVELS.set(levels);
   }

   if wave {
      let solid = first.shape.solid();
      for bar in &mut *bars {
         let [hue, saturation, lightness, alpha] = bar.get(solid);
         bar.set(solid, [hue, saturation, lightness, alpha * UNDER]);
      }
      // The line is made of dots as wide as a bar, one at every half of that.
      let mut dot = first;
      dot.set(solid, [0.0, 0.0, 1.0, 1.0]);
      let [left, top, wide, tall] = first.get(bounds);
      let (middle, step) = (top + tall / 2.0, wide / 2.0);
      let reach = (FULL - 1.0) * step;
      let columns = (bars[count - 1].get(bounds)[0] - left) / step + 1.0;
      for (column, [low, high]) in trace(heard, (columns as usize).clamp(1, SPAN / 2)).enumerate() {
         let left = (column as f32).mul_add(step, left);
         let top = high.mul_add(-reach, middle) - step;
         dot.set(bounds, [left, top, wide, (high - low).mul_add(reach, wide)]);
         bars.push(dot);
      }
   }
}

/// How loud the pitch at `place`, from 0 to 1, is where it is loudest in
/// `heard`, also from 0 to 1. This is Goertzel's algorithm.
#[expect(
   clippy::cast_possible_truncation,
   clippy::cast_precision_loss,
   clippy::cast_sign_loss,
   clippy::suboptimal_flops,
   reason = "a few thousand samples, and mul_add is a call into libm on x86-64"
)]
fn loudness(heard: &[f32], place: f32) -> f32 {
   let turn = TAU * LOWEST * (HIGHEST / LOWEST).powf(place) / RATE;
   let (twice, span) = (2.0 * turn.cos(), PERIODS * TAU / turn);
   let power = |part: &[f32]| {
      let (mut last, mut before) = (0.0, 0.0);
      for (index, sample) in part.iter().enumerate() {
         // Fades in and out, or a tone would leak into every bar.
         let at = index as f32 / span;
         (last, before) = (sample * at * (1.0 - at) + twice * last - before, last);
      }
      last * last + before * before - twice * last * before
   };
   let loudest = heard
      .chunks_exact(span as usize)
      .map(power)
      .fold(0.0, f32::max);
   // The fade leaves a twelfth of the span of a full-scale tone.
   let decibels = 20.0 * (loudest.sqrt() * 12.0 / span).log10();
   ((decibels - QUIET) / (LOUD - QUIET)).clamp(0.0, 1.0)
}

/// The lowest and the highest point of the wave in each of `count` columns,
/// from -1 to 1. It starts where the wave rises through zero, so that a steady
/// tone stands still.
fn trace(heard: &[f32; SPAN], count: usize) -> impl Iterator<Item = [f32; 2]> {
   let step = (SPAN / 4 / count).max(1);
   let spare = &heard[..SPAN - count * step];
   let start = spare
      .windows(2)
      .position(|two| two[0] < 0.0 && two[1] >= 0.0)
      .unwrap_or(0);
   // A quiet wave is not blown up to the full height.
   let loudest = heard
      .iter()
      .fold(0.25, |loudest: f32, sample| loudest.max(sample.abs()));
   (0..count).map(move |column| {
      // One sample more than its own, so that it meets the next.
      let part = heard[start + column * step..].iter().take(step + 1);
      let part = part.map(|sample| sample / loudest);
      part.fold([1.0_f32, -1.0], |[low, high], sample| {
         [low.min(sample), high.max(sample)]
      })
   })
}

#[cfg(test)]
mod tests {
   use std::array;

   use phoenix_sigs::locate::paint::QuadShape;

   use super::*;

   #[test]
   fn a_tone_lifts_its_own_bar() {
      const BARS: u16 = 29;
      let place = |bar| f32::from(bar) / f32::from(BARS);
      for bar in 0..BARS {
         let turn = TAU * LOWEST * (HIGHEST / LOWEST).powf(place(bar)) / RATE;
         let mut phase = 0.0_f32;
         let tone = array::from_fn::<_, SPAN, _>(|_| {
            phase += turn;
            phase.sin() * 0.1
         });
         let level = |bar| loudness(&tone, place(bar));
         let tallest = (0..BARS).max_by(|&a, &b| level(a).total_cmp(&level(b)));
         assert!(tallest.unwrap().abs_diff(bar) <= 1, "{bar}: {tallest:?}");
      }
   }

   /// Up to 2.0.101652 Discord paints one layer of bars after the other, later
   /// both of a bar before the next.
   #[test]
   fn both_orders_of_bars_are_drawn_alike() {
      const SHAPE: QuadShape = QuadShape {
         background:    0x4,
         bounds:        0x4C,
         corner_radii:  0x5C,
         border_widths: 0x6C,
         border_color:  0x7C,
         bytes:         0x8C,
      };
      let quad = |bar: u8, tall: f32| {
         let mut quad = Quad::empty(&SHAPE);
         let left = 6.0 * f32::from(bar);
         quad.set(SHAPE.bounds, [left, 20.0 - tall / 2.0, 2.0, tall]);
         quad
      };
      let layers = [15.0, 12.0].map(|tall| (0..9).map(|bar| quad(bar, tall)).collect::<Vec<_>>());
      let pairs = (0..9).flat_map(|bar| [quad(bar, 15.0), quad(bar, 12.0)]);
      let [layers, pairs] = [layers.concat(), pairs.collect()].map(|mut bars| {
         draw(&mut bars, &[0.5; SPAN], true, true);
         let bounds = bars.iter().map(|bar| bar.get(SHAPE.bounds));
         bounds.collect::<Vec<_>>()
      });
      assert_eq!(layers.len(), 9 + 49, "a bar at each place, and the line");
      assert_eq!(layers, pairs);
   }

   #[test]
   fn draws_what_is_heard_and_nothing_in_a_pause() {
      let mut decoded = Decoded::new();
      assert!(decoded.heard().is_none());
      decoded.keep(&vec![0.5; 4 * SPAN]);
      assert!(decoded.heard().is_none(), "the sound is not out yet");
      // A pause during startup must discard even a partially filled queue.
      decoded.last = Instant::now().checked_sub(STARTUP);
      decoded.keep(&vec![0.5; 4 * (QUEUED - SPAN)]);
      assert!(decoded.heard().is_none());
      // A normal startup gap must keep that first burst.
      decoded.last = Instant::now().checked_sub(PAUSE);
      decoded.keep(&vec![0.0; 4 * QUEUED]);
      let edge = [[0.5; SPAN / 2], [0.0; SPAN / 2]].concat();
      assert_eq!(decoded.heard().unwrap().to_vec(), edge);
      decoded.last = Instant::now().checked_sub(PAUSE);
      assert!(decoded.heard().is_none());

      decoded.keep(&vec![0.25; 4 * SPAN]);
      assert!(decoded.heard().is_none(), "the queue fills again");
      decoded.keep(&vec![0.25; 4 * QUEUED]);
      assert_eq!(decoded.heard(), Some([0.25; SPAN]));
   }
}
