//! Values easing toward a target the way Discord's own server list does, for
//! the parts Sunbird draws in it.

use std::time::{
   Duration,
   Instant,
};

/// A value on its way to `to`, on the ease-out Discord's transitions take.
#[derive(Clone, Copy)]
pub struct Tween {
   from:    f32,
   to:      f32,
   started: Instant,
   lasts:   Duration,
}

impl Tween {
   /// A value resting at `value`.
   pub const fn resting(value: f32, now: Instant) -> Self {
      Self {
         from:    value,
         to:      value,
         started: now,
         lasts:   Duration::ZERO,
      }
   }

   /// Heads for `to` over `lasts` from wherever it is now, unless it already
   /// does.
   #[expect(clippy::float_cmp, reason = "targets are constants handed back as they came")]
   pub fn toward(&mut self, to: f32, lasts: Duration, now: Instant) {
      if self.to != to {
         *self = Self {
            from: self.at(now),
            to,
            started: now,
            lasts,
         };
      }
   }

   pub fn settled(&self, now: Instant) -> bool {
      now.saturating_duration_since(self.started) >= self.lasts
   }

   pub fn at(&self, now: Instant) -> f32 {
      if self.settled(now) {
         return self.to;
      }
      let elapsed = now.saturating_duration_since(self.started).as_secs_f32();
      (self.to - self.from).mul_add(ease_out(elapsed / self.lasts.as_secs_f32()), self.from)
   }
}

/// CSS's `ease-out`, `cubic-bezier(0, 0, 0.58, 1)`.
fn ease_out(time: f32) -> f32 {
   const X2: f32 = 0.58;
   let curve = |s: f32, end: f32| (3.0 * (1.0 - s) * s * s).mul_add(end, s * s * s);
   let time = time.clamp(0.0, 1.0);
   let (mut low, mut high) = (0.0_f32, 1.0_f32);
   for _ in 0..16 {
      let middle = f32::midpoint(low, high);
      if curve(middle, X2) < time {
         low = middle;
      } else {
         high = middle;
      }
   }
   curve(f32::midpoint(low, high), 1.0)
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn eases_out_between_its_ends() {
      assert!(ease_out(0.0) < 0.001);
      assert!(ease_out(1.0) > 0.999);
      // CSS's ease-out is at 0.6846 halfway.
      assert!((ease_out(0.5) - 0.6846).abs() < 0.001);
   }

   #[test]
   fn turns_around_from_where_it_is() {
      let start = Instant::now();
      let lasts = Duration::from_millis(100);
      let mut tween = Tween::resting(0.0, start);
      tween.toward(1.0, lasts, start);
      let middle = start + lasts / 2;
      let there = tween.at(middle);
      tween.toward(0.0, lasts, middle);
      assert!((tween.at(middle) - there).abs() < 0.001);
      assert!(tween.settled(middle + lasts));
      assert!(tween.at(middle + lasts).abs() < 0.001);
   }
}
