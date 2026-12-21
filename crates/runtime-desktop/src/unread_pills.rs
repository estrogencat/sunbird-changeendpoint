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
   sync::{
      OnceLock,
      atomic::{
         AtomicUsize,
         Ordering,
      },
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::rail::UnreadPills;

/// `fn(out: &mut [Option<Pill>; 2], &Rail) -> out`.
type TargetsFn = unsafe extern "C" fn(*mut u8, *mut u8) -> *mut u8;
type BoundsFn = unsafe extern "C" fn(*mut [f32; 8], *const u8) -> *mut c_void;
type ScrollFn = unsafe extern "C" fn(*const u8) -> f64;
type IndexAtFn = unsafe extern "C" fn(*const u8, f64) -> usize;
type ItemTopFn = unsafe extern "C" fn(*const u8, usize) -> f64;

struct Found {
   targets:  TargetsFn,
   bounds:   BoundsFn,
   scroll:   ScrollFn,
   index_at: IndexAtFn,
   item_top: ItemTopFn,
   field:    isize,
   scrolled: isize,
}

static FOUND: OnceLock<Found> = OnceLock::new();
/// The entry the other accounts' servers were drawn with, and whether before
/// it, as `index << 1 | before`, or `usize::MAX`.
static SECTION: AtomicUsize = AtomicUsize::new(usize::MAX);

/// A pill: the entry it scrolls to, how far into it, its height and whether
/// it is shown, which reads 2 for no pill.
const PILL_SIZE: usize = 0x18;
const OFFSET_AT: usize = 0x8;
const HEIGHT_AT: usize = 0xC;
const SHOWN_AT: usize = 0x10;
const NO_PILL: u8 = 2;
/// The padding between the entry and the servers with it.
const PADDING_PX: f64 = 8.0;
const TILE_PX: f64 = 48.0;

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

/// Notes the entry the other accounts' servers were just drawn with.
pub fn drawn(index: usize, before: bool) {
   SECTION.store(index << 1 | usize::from(before), Ordering::Release);
}

/// Notes that the other accounts' servers were not drawn.
pub fn hidden() {
   SECTION.store(usize::MAX, Ordering::Release);
}

extern "C" fn targets(out: *mut u8, rail: *mut u8) -> *mut u8 {
   // The jump is written just before `FOUND` is set, all before Discord runs.
   let found = FOUND.wait();
   // SAFETY: the trampoline runs the original with Discord's arguments.
   let returned = unsafe { (found.targets)(out, rail) };
   if !out.is_null() && !rail.is_null() {
      // SAFETY: Discord hands the picker its live `Rail` and the pills' slot,
      // filled now, on the UI thread.
      let _ = panic::catch_unwind(AssertUnwindSafe(|| unsafe { point(found, out, rail) }));
   }
   returned
}

/// Points the pills at the nearest pinged server of another account out of
/// view, where Discord has none nearer.
unsafe fn point(found: &Found, out: *mut u8, rail: *mut u8) {
   let section = SECTION.load(Ordering::Acquire);
   if section == usize::MAX || crate::rail_row::active() {
      return;
   }
   let Some((height, pinged)) = crate::account_servers::pinged() else {
      return;
   };
   let (carrier, before) = (section >> 1, section & 1 == 1);
   // SAFETY: the rail is live, and its entries' vector says how many there
   // are, which every index asked for stays under.
   let count = unsafe { crate::folder_column::entries(rail) };
   if carrier >= count || !before && carrier + 1 >= count {
      return;
   }
   // SAFETY: the list field is the slot the picker hands these methods.
   let (top, start, scroll, shown) = unsafe {
      let list = rail.offset(found.field).cast_const();
      let mut bounds = [0.0; 8];
      (found.bounds)(&raw mut bounds, list);
      let top = (found.item_top)(list, carrier);
      let start = if before {
         top + PADDING_PX
      } else {
         (found.item_top)(list, carrier + 1) - PADDING_PX - f64::from(height)
      };
      (top, start, (found.scroll)(list), f64::from(bounds[3]))
   };
   let tops = pinged.iter().map(|&at| start + f64::from(at));
   let above = tops.clone().filter(|&at| at + TILE_PX <= scroll).reduce(f64::max);
   let below = tops.filter(|&at| at - scroll >= shown).reduce(f64::min);
   for (slot, tile) in [(0, above), (1, below)] {
      let Some(tile) = tile else {
         continue;
      };
      // SAFETY: the slot holds two pills of `PILL_SIZE`.
      unsafe {
         let pill = out.add(slot * PILL_SIZE);
         // Discord's own pinged servers sit before the carrier, so its bottom
         // pill is nearer and its top one farther.
         if slot == 1 && pill.add(SHOWN_AT).read() != NO_PILL {
            continue;
         }
         pill.cast::<usize>().write_unaligned(carrier);
         pill.add(OFFSET_AT).cast::<f32>().write_unaligned(pixels(tile - top));
         pill.add(HEIGHT_AT).cast::<f32>().write_unaligned(pixels(TILE_PX));
         pill.add(SHOWN_AT).write(1);
      }
   }
}

#[expect(clippy::cast_possible_truncation, reason = "list offsets fit an f32's pixels")]
const fn pixels(px: f64) -> f32 {
   px.max(0.0) as f32
}
