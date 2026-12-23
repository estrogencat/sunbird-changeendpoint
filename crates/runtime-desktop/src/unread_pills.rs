//! Discord's NEW pills over the server list's ends, also for another
//! account's pinged server out of view.
//!
//! The list's render asks one function which entries the top and bottom pills
//! scroll to. A detour on it points a pill without one, or with an entry
//! farther away, at the entry carrying the other accounts' servers, offset to
//! the pinged server.

use std::{
   ffi::c_void,
   panic::{
      self,
      AssertUnwindSafe,
   },
   ptr,
   sync::{
      OnceLock,
      atomic::{
         AtomicUsize,
         Ordering,
      },
   },
};

use phoenix_hook::{
   image::Image,
   x86,
};
use phoenix_sigs::locate::rail::UnreadPills;

use crate::account_servers::{
   self,
   Part,
};

/// `fn(out: &mut [Option<Pill>; 2], &Rail) -> out`.
type TargetsFn = unsafe extern "C" fn(*mut u8, *mut u8) -> *mut u8;
type BoundsFn = unsafe extern "C" fn(*mut [f32; 8], *const u8) -> *mut c_void;
type ScrollFn = unsafe extern "C" fn(*const u8) -> f64;
type IndexAtFn = unsafe extern "C" fn(*const u8, f64) -> usize;
type ItemTopFn = unsafe extern "C" fn(*const u8, usize) -> f64;
type RebuildFn = unsafe extern "C" fn(*mut u8);

struct Found {
   targets:  TargetsFn,
   bounds:   BoundsFn,
   scroll:   ScrollFn,
   index_at: IndexAtFn,
   item_top: ItemTopFn,
   field:    isize,
   scrolled: isize,
}

/// Where the list's state keeps its entries' heights, all in the box its
/// field points at.
struct HeightTable {
   state:   isize,
   table:   isize,
   borrow:  isize,
   rebuild: RebuildFn,
}

static FOUND: OnceLock<Found> = OnceLock::new();
static HEIGHTS: OnceLock<HeightTable> = OnceLock::new();
/// The entry each part of the other accounts' servers is drawn with, and
/// whether before it, as `index << 1 | before`, or `usize::MAX`.
static SECTION: [AtomicUsize; 3] = [const { AtomicUsize::new(usize::MAX) }; 3];

/// A window's own [`SECTION`], see [`crate::rail_views`].
pub struct View([usize; 3]);

impl Default for View {
   fn default() -> Self {
      Self([usize::MAX; 3])
   }
}

/// Trades the entries held here for `view`'s.
pub fn swap(view: &mut View) {
   for (held, section) in SECTION.iter().zip(&mut view.0) {
      *section = held.swap(*section, Ordering::AcqRel);
   }
}

/// A pill: the entry it scrolls to, how far into it, its height and whether
/// it is shown, which reads 2 for no pill.
const PILL_SIZE: usize = 0x18;
const OFFSET_AT: usize = 0x8;
const HEIGHT_AT: usize = 0xC;
const SHOWN_AT: usize = 0x10;
const NO_PILL: u8 = 2;
const TILE_PX: f64 = 40.0;

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = crate::located::UNREAD_PILLS
      .get(ix)
      .and_then(|pills| Ok((pills, crate::located::RAIL_LIST.get(ix)?.field)));
   let (pills, field): (UnreadPills, isize) = match found {
      Ok(found) => found,
      Err(err) => {
         log::warn!("unread pills: {err}, other accounts' pings get no pill");
         return;
      },
   };
   // SAFETY: runs before Discord's threads, and `targets` has the pill
   // picker's ABI with the return slot first.
   let Some(original) = (unsafe {
      crate::hook_sret::<TargetsFn>(image, pills.targets, targets as *const () as usize, "unread pills")
   }) else {
      return;
   };
   // SAFETY: the locator found the list methods of these signatures, which
   // the picker calls with the list field's slot.
   let _ = FOUND.set(unsafe {
      Found {
         targets: original,
         bounds: std::mem::transmute::<usize, BoundsFn>(pills.bounds),
         scroll: std::mem::transmute::<usize, ScrollFn>(pills.scroll_top),
         index_at: std::mem::transmute::<usize, IndexAtFn>(pills.index_at),
         scrolled: pills.scrolled,
         item_top: std::mem::transmute::<usize, ItemTopFn>(pills.item_top),
         field,
      }
   });
   #[cfg(x86_desktop)]
   find_heights(ix);
}

/// Finds where the list keeps its entries' heights, for [`grow`].
#[cfg(x86_desktop)]
fn find_heights(ix: &crate::located::LazyIndex<'_>) {
   let found = crate::located::RAIL_HEIGHTS
      .get(ix)
      .and_then(|heights| Ok((heights, crate::located::RAIL_LIST.get(ix)?.borrow)));
   match found {
      Ok((heights, borrow)) => {
         let _ = HEIGHTS.set(HeightTable {
            state: heights.state,
            table: heights.table,
            borrow,
            // SAFETY: the locator found what `remeasure` places the entries
            // with, which takes the state alone.
            rebuild: unsafe { std::mem::transmute::<usize, RebuildFn>(heights.rebuild) },
         });
      },
      Err(err) => log::warn!("unread pills: {err}, folders measure the whole list again"),
   }
}

/// The entry at the top of the list and how far into it the list is
/// scrolled, to keep it in place when the list measures its entries again.
///
/// # Safety
///
/// `list` is the live `Rail`'s list field, not borrowed, on the UI thread.
pub unsafe fn anchor(list: *const u8) -> Option<(usize, f64)> {
   let found = FOUND.get()?;
   // SAFETY: as the caller promises.
   unsafe {
      let scrolled = (found.scroll)(list);
      let index = (found.index_at)(list, scrolled);
      Some((index, scrolled - (found.item_top)(list, index)))
   }
}

/// Scrolls the list back to `anchor` from [`anchor`], after it measured its
/// entries again and moved them.
///
/// # Safety
///
/// As [`anchor`], with the list's entries still counting past the index.
pub unsafe fn restore(list: *const u8, (index, offset): (usize, f64)) {
   let Some(found) = FOUND.get() else {
      return;
   };
   // SAFETY: as the caller promises. The field holds the state's `Rc` box,
   // whose scroll offset `scrolled` is the `f64` `scroll_top` reads.
   unsafe {
      let to = ((found.item_top)(list, index) + offset).max(0.0);
      let state = list.cast::<*mut u8>().read_unaligned();
      if !state.is_null() {
         state.offset(found.scrolled).cast::<f64>().write_unaligned(to);
      }
   }
}

/// Has the entry `part` of the other accounts' servers is drawn with stand `by` taller
/// in the list, whose `count` entries keep the heights it measured. False
/// when its height was not found, for the list to measure them all.
///
/// # Safety
///
/// As [`anchor`].
pub unsafe fn grow(list: *const u8, count: usize, part: Part, by: f32) -> bool {
   /// The table's buckets: an entry's key and revision, then its height, going
   /// down from the control bytes.
   const BUCKET: usize = 0x18;
   const HEIGHT_AT: usize = 0x10;
   /// More buckets than any list has entries means the table was not read
   /// right.
   const MOST: usize = 1 << 16;
   const EMPTY: u8 = 0x80;
   if by == 0.0 {
      return true;
   }
   let section = SECTION[part as usize].load(Ordering::Acquire);
   let (Some(found), Some(heights)) = (FOUND.get(), HEIGHTS.get()) else {
      return false;
   };
   let carrier = section >> 1;
   if section == usize::MAX || carrier + 1 >= count {
      return false;
   }
   // SAFETY: as the caller promises, for entries inside the list. The field
   // holds the state's `Rc` box, with the table where the locator read it.
   let (tall, state, control, mask) = unsafe {
      let state = list.cast::<*mut usize>().read_unaligned();
      let table = state.byte_offset(heights.table);
      (
         (found.item_top)(list, carrier + 1) - (found.item_top)(list, carrier),
         state,
         table.read_unaligned(),
         table.add(1).read_unaligned(),
      )
   };
   if mask >= MOST {
      return false;
   }
   let buckets = mask + 1;
   let Some(start) = control.checked_sub(buckets * BUCKET) else {
      return false;
   };
   let (Some(tags), Some(held)) =
      (x86::read_memory(control, buckets), x86::read_memory(start, buckets * BUCKET))
   else {
      return false;
   };
   // the entry stands taller than any other, so its height tells it apart.
   let mut matching = tags
      .iter()
      .enumerate()
      .filter(|&(_, tag)| tag & EMPTY == 0)
      .map(|(bucket, _)| (buckets - 1 - bucket) * BUCKET + HEIGHT_AT)
      .filter(|&at| {
         held
            .get(at..)
            .and_then(|bytes| bytes.first_chunk::<8>())
            .is_some_and(|height| (f64::from_le_bytes(*height) - tall).abs() < 0.01)
      });
   let (Some(at), None) = (matching.next(), matching.next()) else {
      return false;
   };
   // SAFETY: the matching bucket's height, in the table just read. The state
   // is not borrowed, which `rebuild` runs under a borrow of as `remeasure`
   // has it.
   unsafe {
      ptr::with_exposed_provenance_mut::<f64>(start + at).write_unaligned(tall + f64::from(by));
      let borrow = state.byte_offset(heights.borrow);
      borrow.write_unaligned(usize::MAX);
      (heights.rebuild)(state.byte_offset(heights.state).cast());
      borrow.write_unaligned(0);
   }
   true
}

/// Scrolls the list along with what is on screen after [`grow`], when `part`
/// is above it.
///
/// # Safety
///
/// As [`shown`].
pub unsafe fn follow(rail: *const u8, part: Part, by: f32) {
   if by == 0.0 {
      return;
   }
   // SAFETY: as the caller promises, `grow` having checked the entry.
   unsafe {
      let Some((carrier, _)) = carrier(part) else {
         return;
      };
      let (Some(top), Some(now)) = (top_of(rail, carrier), scrolled(rail)) else {
         return;
      };
      if now > top {
         scroll_to(rail, (now + f64::from(by)).max(0.0));
      }
   }
}

/// How far the list is scrolled, read without borrowing its state.
///
/// # Safety
///
/// `rail` is the live `Rail`, on the UI thread.
pub unsafe fn scrolled(rail: *const u8) -> Option<f64> {
   let found = FOUND.get()?;
   // SAFETY: the field holds the state's `Rc` box, whose scroll offset the
   // locator found.
   unsafe {
      let state = rail.offset(found.field).cast::<*const u8>().read_unaligned();
      (!state.is_null()).then(|| state.offset(found.scrolled).cast::<f64>().read_unaligned())
   }
}

/// How much of the list is on screen.
///
/// # Safety
///
/// As [`scrolled`], with the list's state not borrowed.
pub unsafe fn shown(rail: *const u8) -> Option<f64> {
   let found = FOUND.get()?;
   let mut bounds = [0.0; 8];
   // SAFETY: as the caller promises.
   unsafe { (found.bounds)(&raw mut bounds, rail.offset(found.field)) };
   Some(f64::from(bounds[3]))
}

/// Where entry `index` starts in the list.
///
/// # Safety
///
/// As [`shown`], with `index` at most the entries' count.
pub unsafe fn top_of(rail: *const u8, index: usize) -> Option<f64> {
   let found = FOUND.get()?;
   // SAFETY: as the caller promises.
   Some(unsafe { (found.item_top)(rail.offset(found.field), index) })
}

/// Scrolls the list to `to` as it is drawn next.
///
/// # Safety
///
/// As [`shown`].
pub unsafe fn scroll_to(rail: *const u8, to: f64) {
   let Some(found) = FOUND.get() else {
      return;
   };
   // SAFETY: the field holds the state's `Rc` box, whose scroll offset
   // `scrolled` is the `f64` `scroll_top` reads.
   unsafe {
      let state = rail.offset(found.field).cast::<*mut u8>().read_unaligned();
      if !state.is_null() {
         state.offset(found.scrolled).cast::<f64>().write_unaligned(to);
      }
   }
}

/// Where `part` starts in the list, `height` tall in window pixels, once the
/// list measured the entry it is drawn with, and how much of the list is on
/// screen.
///
/// # Safety
///
/// As [`shown`].
pub unsafe fn place(rail: *const u8, part: Part, height: f64) -> Option<(f64, f64)> {
   let found = FOUND.get()?;
   let section = SECTION[part as usize].load(Ordering::Acquire);
   let (carrier, before) = (section >> 1, section & 1 == 1);
   let zoom = f64::from(account_servers::zoom());
   let gap = f64::from(account_servers::gap()) * zoom;
   // SAFETY: as the caller promises, and every index asked for stays under
   // the entries' count.
   unsafe {
      if section == usize::MAX || carrier + 1 >= crate::folder_column::entries(rail) {
         return None;
      }
      let list = rail.offset(found.field);
      let top = (found.item_top)(list, carrier);
      let end = (found.item_top)(list, carrier + 1);
      let (over, under) = shared(part);
      if end - top < (own_height(part) + over + under).mul_add(zoom, height + gap) {
         return None;
      }
      let start = if before { over.mul_add(zoom, top + gap) } else { under.mul_add(-zoom, end - height) };
      Some((start, shown(rail)?))
   }
}

/// How much of the entry `part` is drawn with goes to the other parts drawn
/// with it on the same side, over and under it, and to those on its other side
/// as if they were on the far end.
fn shared(part: Part) -> (f64, f64) {
   // from the top, as `server_list` puts them.
   const ORDER: [Part; 3] = [Part::Dms, Part::Above, Part::Below];
   let place = |part: Part| ORDER.iter().position(|&held| held == part);
   let Some((carrier, before)) = carrier(part) else {
      return (0.0, 0.0);
   };
   let (mut over, mut under) = (0.0, 0.0);
   for other in ORDER {
      let height = f64::from(account_servers::tall(other));
      let Some((at, first)) = self::carrier(other) else {
         continue;
      };
      if other == part || at != carrier || height <= 0.0 {
         continue;
      }
      let room = height + f64::from(account_servers::gap());
      // a part on the entry's other side takes room, but moves nothing here.
      let is_over = if first == before { place(other) < place(part) } else { !before };
      if is_over {
         over += room;
      } else {
         under += room;
      }
   }
   (over, under)
}

/// The least the entry `part` is drawn with takes by itself: Home's divider,
/// or a button.
const fn own_height(part: Part) -> f64 {
   match part {
      Part::Above | Part::Dms => 0.0,
      Part::Below => 30.0,
   }
}

/// Whether the entry `part` is drawn with is on screen but not as tall as the
/// part, `height` window pixels, and what else is in it.
///
/// # Safety
///
/// As [`place`].
pub unsafe fn squeezed(rail: *const u8, part: Part, height: f64) -> bool {
   let zoom = f64::from(account_servers::zoom());
   let Some((carrier, _)) = carrier(part) else {
      return false;
   };
   let (over, under) = shared(part);
   // SAFETY: as the caller promises, with the entry after it inside the list.
   unsafe {
      if carrier + 1 >= crate::folder_column::entries(rail) {
         return false;
      }
      let (Some(top), Some(end), Some(scrolled), Some(shown)) = (
         top_of(rail, carrier),
         top_of(rail, carrier + 1),
         scrolled(rail),
         shown(rail),
      ) else {
         return false;
      };
      top < scrolled + shown
         && end > scrolled
         && end - top < (own_height(part) + over + under - 2.0).mul_add(zoom, height)
   }
}

/// The entry `part` is drawn with, and whether before it.
pub fn carrier(part: Part) -> Option<(usize, bool)> {
   let section = SECTION[part as usize].load(Ordering::Acquire);
   (section != usize::MAX).then_some((section >> 1, section & 1 == 1))
}

/// Notes the entry `part` is drawn with, as `(index, before)`.
pub fn carried(part: Part, by: Option<(usize, bool)>) {
   let section = by.map_or(usize::MAX, |(index, before)| index << 1 | usize::from(before));
   SECTION[part as usize].store(section, Ordering::Release);
}

extern "C" fn targets(out: *mut u8, rail: *mut u8) -> *mut u8 {
   // The jump is written just before `FOUND` is set, all before Discord runs.
   let found = FOUND.wait();
   // SAFETY: the trampoline runs the original with Discord's arguments.
   let returned = unsafe { (found.targets)(out, rail) };
   if !out.is_null() && !rail.is_null() {
      // SAFETY: Discord hands the picker its live `Rail` and the pills' slot,
      // filled now, on the UI thread.
      let _ = panic::catch_unwind(AssertUnwindSafe(|| unsafe { point(out, rail) }));
   }
   returned
}

/// Points the pills at the nearest pinged server of another account out of
/// view, where Discord has none nearer.
unsafe fn point(out: *mut u8, rail: *mut u8) {
   if crate::rail_row::active() {
      return;
   }
   let zoom = f64::from(account_servers::zoom());
   let tile_px = TILE_PX * zoom;
   for part in [Part::Below, Part::Above, Part::Dms] {
      let section = SECTION[part as usize].load(Ordering::Acquire);
      let Some((height, pinged)) = account_servers::pinged(part) else {
         continue;
      };
      let carrier = section >> 1;
      // SAFETY: the rail is live and its list not borrowed by the picker, as
      // it was for Discord's own calls.
      let placed = unsafe {
         place(rail, part, f64::from(height)).and_then(|(start, shown)| {
            Some((top_of(rail, carrier)?, start, scrolled(rail)?, shown))
         })
      };
      let Some((top, start, scroll, shown)) = placed else {
         continue;
      };
      let tops = pinged.iter().map(|&at| start + f64::from(at));
      let over = tops.clone().filter(|&at| at + tile_px <= scroll).reduce(f64::max);
      let under = tops.filter(|&at| at - scroll >= shown).reduce(f64::min);
      for (slot, tile) in [(0, over), (1, under)] {
         let Some(tile) = tile else {
            continue;
         };
         // SAFETY: as above.
         unsafe {
            let pill = out.add(slot * PILL_SIZE);
            // what is below the view is nearest in the part above Discord's
            // own servers, and what is above it in the part below them. the
            // DMs are over them all.
            let farther = (slot == 1) == (part == Part::Below);
            if farther && pill.add(SHOWN_AT).read() != NO_PILL {
               continue;
            }
            pill.cast::<usize>().write_unaligned(carrier);
            pill.add(OFFSET_AT).cast::<f32>().write_unaligned(pixels(tile - top));
            pill.add(HEIGHT_AT).cast::<f32>().write_unaligned(pixels(tile_px));
            pill.add(SHOWN_AT).write(1);
         }
      }
   }
}

#[expect(clippy::cast_possible_truncation, reason = "list offsets fit an f32's pixels")]
const fn pixels(px: f64) -> f32 {
   px.max(0.0) as f32
}
