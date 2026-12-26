//! Expand wrapped drafts below plugin buttons. Two absolute children measure
//! the field and the right edge of its row without replacing either background.

use std::{
   cell::{
      Cell,
      RefCell,
   },
   collections::VecDeque,
   ptr,
   sync::atomic::{
      AtomicBool,
      AtomicU32,
      Ordering,
   },
};

use crate::gpui::{
   self,
   RawDiv,
   W_FULL,
   gpui_px,
   gpui_rems,
   push_div,
   raw_div,
   style_div,
};

static ACTIVE: AtomicBool = AtomicBool::new(false);
static ROW: AtomicU32 = AtomicU32::new(0);

pub fn supported() -> bool {
   super::input::located() && crate::elements::supported() && crate::mana_theme::is_supported()
}

pub fn active() -> bool {
   ACTIVE.load(Ordering::Acquire)
}

/// Button registration can run off the UI thread. Only the theme flush can
/// install or remove the quad hook.
pub fn refresh() {
   ROW.fetch_add(1, Ordering::Relaxed);
   let on = crate::config::load().wide_composer && super::buttons::any() && supported();
   if ACTIVE.swap(on, Ordering::AcqRel) != on {
      crate::mana_theme::request_apply();
   }
}

type Bounds = [f32; 4];

/// Rounding can move an edge a pixel. A button moves it much further.
const EDGE: f32 = 1.5;
const MAX_REFITS: u8 = 4;
const PANES: usize = 8;

#[derive(Default)]
struct Room {
   pane:   usize,
   hue:    Option<f32>,
   field:  Option<Bounds>,
   area:   Option<Bounds>,
   chars:  usize,
   breaks: bool,
   under:  Option<Under>,
}

struct Under {
   wider:  f32,
   /// Verified width beside the buttons and one-line height at that zoom.
   beside: f32,
   line:   f32,
   chars:  usize,
   row:    u32,
   span:   f32,
   refits: u8,
   from:   f32,
}

impl Room {
   fn start(&mut self, hue: f32, text: &str) {
      self.hue = Some(hue);
      self.field = None;
      self.area = None;
      self.chars = text.chars().count();
      self.breaks = text.contains('\n');
      if let Some(under) = &self.under {
         // Widen only on a measured wrap. Return after a deletion with room
         // to spare, so widening itself never sends the field back.
         #[expect(clippy::cast_precision_loss, reason = "approximate width of a draft")]
         let estimate = self.chars as f32 * under.line * 0.115;
         if text.is_empty()
            || (!self.breaks && self.chars < under.chars && estimate < under.beside * 0.75)
         {
            self.under = None;
         }
      }
   }

   fn painted(&mut self, field: bool, bounds: Bounds, row: u32) -> bool {
      if field {
         self.field = Some(bounds);
      } else {
         self.area = Some(bounds);
      }
      let (Some([left, _, width, height]), Some([right, _, line, _])) = (self.field, self.area)
      else {
         return false;
      };
      // The row marker ends at the inner right edge and is as wide as a
      // single line is tall. Consume this pair only once.
      self.hue = None;
      let span = right + line - left;
      let short = span - width;
      let Some(under) = &mut self.under else {
         if self.chars == 0 || (!self.breaks && height <= line * 1.2) || short <= EDGE {
            return false;
         }
         self.under = Some(Under {
            wider: short,
            beside: width,
            line,
            chars: self.chars,
            row,
            span,
            refits: 0,
            from: width,
         });
         return true;
      };
      if (under.line - line).abs() > 1.0 {
         // Remeasure the field beside the buttons at the new zoom.
         self.under = None;
         return true;
      }
      // A window drag changes the available width without changing buttons.
      if under.row != row || (under.span - span).abs() > EDGE {
         under.span = span;
         under.row = row;
         under.refits = 0;
      }
      if under.wider == 0.0 {
         // With no negative margin this is the native width, even if the
         // field overshoots the end marker.
         under.beside = width;
      }
      if short.abs() <= EDGE {
         if (width - under.from).abs() > EDGE {
            under.beside = width - under.wider;
         }
         under.refits = 0;
         return false;
      }
      // A host that ignores a margin must not trigger unlimited redraws or
      // let repeated corrections consume the entire row.
      let wider = (under.wider + short).clamp(0.0, span.max(0.0));
      if under.refits == MAX_REFITS || (wider - under.wider).abs() <= EDGE {
         return false;
      }
      under.from = width;
      under.wider = wider;
      under.refits += 1;
      true
   }
}

#[derive(Clone, Copy)]
pub(super) struct Drawing {
   hue:   f32,
   wider: Option<f32>,
}

#[derive(Default)]
struct Rooms {
   recent: VecDeque<Room>,
   next:   u16,
}

impl Rooms {
   fn start(&mut self, pane: usize, text: &str) -> Drawing {
      let mut room = self
         .recent
         .iter()
         .position(|room| room.pane == pane)
         .and_then(|i| self.recent.remove(i))
         .unwrap_or_default();
      room.pane = pane;
      // A fresh hue per render keeps late paints from matching a reused pane.
      self.next = self.next.wrapping_add(1);
      let hue = f32::from(self.next) / 65_536.0;
      room.start(hue, text);
      let wider = room.under.as_ref().map(|under| under.wider);
      self.recent.push_front(room);
      self.recent.truncate(PANES);
      Drawing { hue, wider }
   }
}

thread_local! {
   static ROOMS: RefCell<Rooms> = RefCell::default();
   pub(super) static DRAWING: Cell<Option<Drawing>> = const { Cell::new(None) };
}

pub(super) fn begin(pane: usize, text: &str) -> Drawing {
   ROOMS.with_borrow_mut(|rooms| rooms.start(pane, text))
}

// Distinct from header icon markers. Zero alpha would skip the paint.
const MARK: f32 = 0.314_159_2;
const FIELD: f32 = 0.718_281_8;
const AREA: f32 = 0.618_034;
const ALPHA: f32 = 1.0 / 2048.0;

/// # Safety
/// `out` is the live, uniquely held native Div just named by Discord.
pub(super) unsafe fn named(field: bool, out: *mut RawDiv) {
   let Some(drawing) = DRAWING.get() else { return };
   let (Some(layout), Some(mut marker)) = (gpui::layout(), raw_div()) else {
      return;
   };
   style_div(&mut marker, |s| {
      s.set(s.at.position, 1u8); // Absolute
      s.length(s.at.inset[0], gpui_px(0.0));
      if field {
         s.length(s.at.inset[3], gpui_px(0.0));
         s.lengths(&s.at.size, W_FULL);
      } else {
         // Leave Discord's 16px end padding. A single line with its padding
         // measures 3.5rem, including when the first draft already wraps.
         s.length(s.at.inset[1], gpui_px(16.0));
         s.length(s.at.size[0], gpui_rems(3.5));
         s.length(s.at.size[1], gpui_px(1.0));
      }
      s.solid_background([drawing.hue, MARK, if field { FIELD } else { AREA }, ALPHA]);
   });
   let mut div = RawDiv::zeroed();
   // SAFETY: the decoded native size fits the scratch buffer, but Discord's
   // return slot may be smaller than RawDiv. Move only the live bytes.
   unsafe { ptr::copy_nonoverlapping(out.cast(), div.as_mut_ptr(), layout.div.size) };
   if field && let Some(wider) = drawing.wider {
      style_div(&mut div, |s| {
         s.length(s.at.margin[0], gpui_rems(2.25));
         s.length(s.at.margin[1], gpui_px(-wider));
      });
   }
   let div = push_div(div, marker);
   // SAFETY: move the resulting div back into its original return slot.
   unsafe { ptr::copy_nonoverlapping(div.as_ptr(), out.cast(), layout.div.size) };
}

pub fn quad_painted([hue, mark, part, _]: [f32; 4], bounds: Bounds) {
   if !matches!((mark, part), (MARK, FIELD | AREA)) {
      return;
   }
   let moves = ROOMS.with_borrow_mut(|rooms| {
      rooms
         .recent
         .iter_mut()
         .find(|room| room.hue == Some(hue))
         .is_some_and(|room| {
            room.painted(matches!(part, FIELD), bounds, ROW.load(Ordering::Relaxed))
         })
   });
   if moves {
      super::buttons::invalidate_composers();
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   // One 56px line beside plugin buttons, a wrapped field, and the expanded
   // field ending 16px before the row's right edge.
   const ONE: Bounds = [447.0, 735.0, 500.0, 56.0];
   const TWO: Bounds = [447.0, 716.0, 500.0, 75.0];
   const WIDE: Bounds = [447.0, 752.0, 817.0, 56.0];
   const END: Bounds = [1208.0, 734.0, 56.0, 1.0];

   fn draw(room: &mut Room, text: &str, field: Bounds, row: u32) -> bool {
      room.start(0.5, text);
      assert!(!room.painted(false, END, row));
      room.painted(true, field, row)
   }

   #[test]
   fn a_wrap_moves_once_until_the_draft_clears_or_shortens() {
      let mut room = Room::default();
      let draft = "W".repeat(40);
      assert!(draw(&mut room, &draft, TWO, 0), "already wrapped on open");
      assert_eq!(room.under.as_ref().unwrap().wider, 317.0);
      assert!(!draw(&mut room, &draft, WIDE, 0));
      assert!(
         room.under.is_some(),
         "fitting after expansion cannot move it back"
      );
      room.start(0.5, &"W".repeat(39));
      assert!(room.under.is_none());
      assert!(draw(&mut room, "a\nb", ONE, 0));
      room.start(0.5, "a\n");
      assert!(room.under.is_some());
      assert!(!draw(&mut room, "", TWO, 0));
      assert!(room.under.is_none());
      assert!(
         !draw(&mut room, &"é".repeat(60), ONE, 0),
         "one line regardless of bytes"
      );
   }

   #[test]
   fn the_current_zoom_sets_the_one_line_height_in_either_paint_order() {
      let mut room = Room::default();
      let end = [1180.0, 734.0, 84.0, 1.0];
      room.start(0.5, "hi");
      assert!(!room.painted(true, [447.0, 735.0, 500.0, 84.0], 0));
      assert!(!room.painted(false, end, 0));
      assert!(draw(&mut room, "wide", TWO, 0));
      room.start(0.5, "wide");
      assert!(!room.painted(true, WIDE, 0));
      assert!(room.painted(false, end, 0));
      assert!(
         room.under.is_none(),
         "remeasure beside the buttons at the new zoom"
      );
   }

   #[test]
   fn a_button_added_or_removed_requires_one_correction() {
      let mut room = Room::default();
      let draft = "W".repeat(40);
      assert!(draw(&mut room, &draft, TWO, 0));
      for (row, beside) in [(1, 460.0), (2, 580.0)] {
         let width = beside + room.under.as_ref().unwrap().wider;
         assert!(draw(&mut room, &draft, [447.0, 752.0, width, 56.0], row));
         assert!(!draw(&mut room, &draft, WIDE, row));
         let under = room.under.as_ref().unwrap();
         assert_eq!(under.beside, beside);
         assert_eq!(under.wider, 817.0 - beside);
      }
      assert!(!draw(&mut room, &draft, [447.0, 752.0, 816.0, 56.0], 2));
   }

   #[test]
   fn a_continuous_resize_does_not_exhaust_refits() {
      let mut room = Room::default();
      let draft = "W".repeat(40);
      assert!(draw(&mut room, &draft, TWO, 0));
      let mut end = END;
      let mut field = WIDE;
      for _ in 0..=MAX_REFITS {
         end[0] += 8.0;
         room.start(0.5, &draft);
         assert!(!room.painted(false, end, 0));
         assert!(room.painted(true, field, 0));
         field[2] += 8.0;
      }
      room.start(0.5, &draft);
      assert!(!room.painted(false, end, 0));
      assert!(!room.painted(true, field, 0));
   }

   #[test]
   fn failed_refits_stop_keep_the_verified_width_and_recover_on_a_new_row() {
      let draft = "W".repeat(40);
      for width in [700.0, 900.0] {
         let mut room = Room::default();
         assert!(draw(&mut room, &draft, TWO, 0));
         let stuck = [447.0, 752.0, width, 56.0];
         for _ in 0..MAX_REFITS {
            draw(&mut room, &draft, stuck, 0);
         }
         assert!(!draw(&mut room, &draft, stuck, 0));
         let under = room.under.as_ref().unwrap();
         assert_eq!(under.beside, if width > WIDE[2] { width } else { 500.0 });
         let changed = [447.0, 752.0, 460.0 + under.wider, 56.0];
         assert!(draw(&mut room, &draft, changed, 1));
         assert_eq!(room.under.as_ref().unwrap().wider, 357.0);
         room.start(0.5, "hello");
         assert!(room.under.is_none());
      }
   }

   #[test]
   fn late_paints_cannot_move_another_pane_or_a_new_draft() {
      let first = begin(1, "a\nb");
      let second = begin(2, "abc");
      let current = begin(1, "a\nb");
      let paint = |drawing: Drawing, part, bounds| {
         quad_painted([drawing.hue, MARK, part, ALPHA], bounds);
      };
      paint(first, AREA, END);
      paint(second, AREA, END);
      paint(current, FIELD, TWO);
      ROOMS.with_borrow(|rooms| {
         assert!(rooms.recent.iter().all(|room| room.under.is_none()));
      });
      let mut rooms = Rooms::default();
      for pane in 1..=PANES {
         rooms.start(pane, "");
      }
      rooms.start(1, "still visible");
      rooms.start(PANES + 1, "");
      assert_eq!(rooms.recent.len(), PANES);
      assert!(rooms.recent.iter().any(|room| room.pane == 1));
      assert!(!rooms.recent.iter().any(|room| room.pane == 2));
   }
}
