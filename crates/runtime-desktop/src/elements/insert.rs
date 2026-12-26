//! Elements of ours put into Discord's own `Div`s as those are laid out, for
//! what Discord builds with its UI framework, which hands out no element to
//! wrap.
//!
//! A [`Filler`] is asked about each `Div` about to lay out its children. It
//! tells the one it means by the IDs in [`Laid`], or with a [`Following`]
//! where those are only numbers, and answers what goes in it. GPUI then lays
//! out, paints, redraws and drops ours along with Discord's.

use std::{
   collections::HashMap,
   sync::{
      Mutex,
      Once,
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

use super::{
   FOUND,
   NO_ID,
   path::Stack,
};
use crate::gpui::{
   self,
   RawAnyElement,
};

/// `Position::Absolute`.
const ABSOLUTE: u8 = 1;

/// Something of ours that goes into `Div`s of Discord's.
pub struct Filler {
   /// Whether it may have something to put in, which takes the layout hook.
   /// [`changed`] has this asked again.
   pub wanted: fn() -> bool,
   /// What goes into the `Div`, if it is the one. Asked on the UI thread for
   /// every `Div`, each time it is laid out, so it says no fast.
   pub fill:   fn(&Laid<'_>) -> Option<Insert>,
}

/// Every filler there is.
const FILLERS: &[Filler] = &[super::channel_pictures::FILLER];

/// Whether the layout hook is in for the fillers.
static ACTIVE: AtomicBool = AtomicBool::new(false);
static CHANGED: AtomicBool = AtomicBool::new(false);

/// What goes into a `Div`.
pub struct Insert {
   pub element:  RawAnyElement,
   pub among:    Among,
   /// Whether it takes no room and lies over Discord's children instead of
   /// pushing them along.
   pub floating: bool,
}

/// Where among a `Div`'s children something goes, which are painted in that
/// order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Among {
   First,
   #[expect(dead_code, reason = "for what goes after Discord's children")]
   Last,
}

/// A `Div` about to lay out its children.
pub struct Laid<'a> {
   /// The IDs from the window's root down to it.
   pub stack: Stack<'a>,
   /// Whether the last of them is its own.
   named:     bool,
}

impl<'a> Laid<'a> {
   /// The name in its own ID.
   #[cfg_attr(not(test), expect(dead_code, reason = "for a Div told by its name"))]
   pub fn name(&self) -> Option<&'a [u8]> {
      self.closest().filter(|_| self.named).and_then(|own| self.stack.name(own))
   }

   /// Where on the stack the ID closest to it is: its own, or without one that
   /// of what it is in.
   pub const fn closest(&self) -> Option<usize> {
      self.stack.len().checked_sub(1)
   }
}

/// Has the layout hook put in or taken out as the fillers now want, and
/// everything drawn again.
pub fn changed() {
   const LOST: Duration = Duration::from_secs(1);
   static ASKED: Mutex<Option<Instant>> = Mutex::new(None);
   let waiting = CHANGED.swap(true, Ordering::AcqRel);
   let mut asked = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
   if waiting && asked.is_some_and(|at| at.elapsed() < LOST) {
      return;
   }
   *asked = Some(Instant::now());
   drop(asked);
   crate::mana_theme::request_apply();
}

/// Whether [`changed`] was called since the last flush.
pub(super) fn take_change() -> bool {
   CHANGED.swap(false, Ordering::AcqRel)
}

pub(super) fn wanted() -> bool {
   FILLERS.iter().any(|filler| (filler.wanted)())
}

pub(super) fn set_active(on: bool) {
   ACTIVE.store(on, Ordering::Release);
}

/// Whether every `Div` laid out now goes past the fillers.
pub fn active() -> bool {
   ACTIVE.load(Ordering::Acquire)
}

/// Puts what the fillers have for `div` into it: whether that is now its first
/// and its last child.
///
/// # Safety
/// `window` is the live window laying out `div`, which is null or live and
/// has not read its children.
pub(super) unsafe fn lay_out(window: usize, div: *mut u8) -> [bool; 2] {
   let mut added = [false; 2];
   let Some(found) = FOUND.get().filter(|_| !div.is_null()) else {
      return added;
   };
   // SAFETY: the caller's window.
   let Some(stack) = (unsafe { found.stack(window) }) else {
      return added;
   };
   // SAFETY: the caller's `Div`, whose `Interactivity` holds its
   // `Option<ElementId>`.
   let named = unsafe {
      crate::views::interactivity(div)
         .is_some_and(|id| *(id as *const u8).add(found.layout.element_id) != NO_ID)
   };
   let laid = Laid { stack, named };
   for filler in FILLERS.iter().filter(|filler| (filler.wanted)()) {
      gpui::with_app(crate::redraw::app(), || {
         let Some(Insert { element, among, floating }) = (filler.fill)(&laid) else {
            return;
         };
         let Some(element) = (if floating { float(element) } else { Some(element) }) else {
            return;
         };
         let (first, last) = match among {
            Among::First => (vec![element], Vec::new()),
            Among::Last => (Vec::new(), vec![element]),
         };
         added[0] |= !first.is_empty();
         added[1] |= !last.is_empty();
         // SAFETY: the caller's `Div`, whose children are not read yet.
         unsafe { crate::views::fill(div, first, last, false) };
      });
   }
   added
}

/// `element` in a box out of the flow, which takes no room.
fn float(mut element: RawAnyElement) -> Option<RawAnyElement> {
   let mut holder = gpui::raw_div()?;
   gpui::style_div(&mut holder, |s| s.set(s.at.position, ABSOLUTE));
   gpui::push_any(&mut holder, &mut element).then_some(())?;
   gpui::div_any(holder)
}

/// Tells what a `Div` is for where the IDs say only a number, by the function
/// of Discord's that built it: the `Div` laid out next is what it built. The
/// number stays the same, so the `Div` is known when it is laid out again
/// without being built.
#[derive(Default)]
pub struct Following {
   built:  Option<u64>,
   known:  HashMap<u64, u64>,
   paired: usize,
   missed: usize,
}

impl Following {
   const MOST: usize = 1 << 14;

   /// Discord builds `what`, whose `Div` it lays out next.
   pub const fn built(&mut self, what: u64) {
      if self.built.replace(what).is_some() {
         self.missed += 1;
      }
   }

   /// A `Div` is laid out, the ID closest to which has `number`, if one.
   pub fn laid(&mut self, number: Option<u64>) {
      let Some(what) = self.built.take() else {
         return;
      };
      // a place in a list says nothing about what is there.
      let Some(number) = number.filter(|&number| number > u64::from(u32::MAX)) else {
         self.missed += 1;
         return self.tell();
      };
      if self.trusted() {
         if self.known.len() >= Self::MOST {
            self.known.clear();
         }
         self.paired += 1;
         self.known.insert(number, what);
      } else {
         self.tell();
      }
   }

   /// Says so once when this build turns out not to work this way.
   fn tell(&self) {
      static TOLD: Once = Once::new();
      if !self.trusted() {
         TOLD.call_once(|| log::warn!("inserts: a Div does not follow what builds it here"));
      }
   }

   pub fn get(&self, number: u64) -> Option<u64> {
      self.known.get(&number).copied().filter(|_| self.trusted())
   }

   /// Whether a `Div` follows what is built. A Discord that builds several
   /// ahead of laying them out leaves most without one.
   const fn trusted(&self) -> bool {
      self.missed <= self.paired
   }
}

#[cfg(test)]
mod tests {
   use super::*;
   use crate::elements::path::tests::stack;

   const ROW: u64 = 0x3719_861B_F421_1E54;

   #[test]
   fn a_div_is_what_was_built_right_before_it() {
      let mut rows = Following::default();
      rows.laid(Some(ROW));
      assert_eq!(rows.get(ROW), None, "nothing was built");
      rows.built(7);
      rows.laid(Some(ROW));
      rows.laid(Some(ROW + 1));
      assert_eq!((rows.get(ROW), rows.get(ROW + 1)), (Some(7), None));
      rows.built(8);
      rows.laid(Some(ROW));
      assert_eq!(rows.get(ROW), Some(8), "built again as something else");
   }

   #[test]
   fn building_ahead_or_ids_that_say_a_place_tell_nothing() {
      let mut ahead = Following::default();
      for what in 1..4 {
         ahead.built(what);
      }
      ahead.laid(Some(ROW));
      assert_eq!(ahead.get(ROW), None);
      let mut placed = Following::default();
      placed.built(1);
      placed.laid(Some(3));
      placed.built(2);
      placed.laid(None);
      assert_eq!(placed.get(3), None);
   }

   #[test]
   fn a_div_without_an_id_does_not_take_a_name() {
      let ids = stack(&[Some("app"), Some("login-form")]);
      let laid = |named| {
         Laid {
            stack: Stack::new(&ids),
            named,
         }
      };
      assert_eq!(laid(true).name(), Some(&b"login-form"[..]));
      assert_eq!((laid(false).name(), laid(false).closest()), (None, Some(1)));
   }
}
