//! Channels' own pictures in the channel list, in place of Discord's icon for
//! their kind.
//!
//! The picture is an `Img` of ours in the first `Div` inside the channel's
//! row, so GPUI loads it, plays it and redraws the row for it as for its own.
//! It takes no room and does not show where it is: its call of `paint_image`
//! is kept back, then made over the first icon painted in the row, and that
//! icon is painted clear. Without such a call, while a picture loads or when
//! it can't, Discord's icon stays.
//!
//! An older row has its channel in its ID. One of the mana list has only a
//! number there, so the function building it says which channel comes next.

use std::{
   cell::{
      Cell,
      RefCell,
   },
   sync::{
      OnceLock,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
};

use phoenix_hook::{
   Observed,
   image::Image,
   x86::{
      Regs,
      observe,
   },
};
use phoenix_sigs::locate::paint::Picture;

use super::{
   Call,
   FOUND,
   insert::{
      self,
      Among,
      Filler,
      Following,
      Insert,
      Laid,
   },
   lens::{
      Taken,
      again,
   },
   paint::{
      IMAGE,
      SVG,
   },
   path::Stack,
};
use crate::gpui;

pub const FILLER: Filler = Filler { wanted, fill };

/// What the IDs of an older row and the parts of it start with, each beside
/// the channel.
const OLD_ROW: &[u8] = b"ch-";
/// The ID of our picture.
const ID: &str = "sunbird-channel-picture";
/// The picture's side as it is laid out, of which only the shape is used.
const SIDE: f32 = 20.0;

struct Located {
   picture: Picture,
   /// The argument of `paint_svg` with the bounds of the icon.
   bounds:  usize,
}

static LOCATED: OnceLock<Located> = OnceLock::new();
static ROW_HOOK: OnceLock<Observed> = OnceLock::new();
/// Whether a channel may have a picture in this run.
static EXPECTED: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
struct Rows {
   /// The channels of the mana list's rows.
   order:  Following,
   /// The channel whose row is being laid out, with its picture in.
   filled: Option<u64>,
}

/// The call that paints a channel's picture, until its icon's place is known.
struct Held {
   channel: u64,
   taken:   Taken,
}

thread_local! {
   static ROWS: RefCell<Rows> = RefCell::default();
   static HELD: Cell<Option<Held>> = const { Cell::new(None) };
   /// The channel and the place its picture was painted at last, where the
   /// rest of the icon stays clear.
   static COVERED: Cell<Option<(u64, [f32; 4])>> = const { Cell::new(None) };
}

/// Finds what the pictures take, from [`crate::prepare`] after the elements.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = crate::located::PICTURE.get(ix).and_then(|picture| {
      if FOUND.get().is_none() {
         return Err("Discord's elements were not found".to_owned());
      }
      Ok(Located {
         picture,
         bounds: crate::located::SVG_BOUNDS.get(ix)?,
      })
   });
   match found {
      Ok(found) => {
         let _ = LOCATED.set(found);
      },
      Err(err) => {
         log::warn!("channel icons: {err}, Discord's stay");
         return;
      },
   }
   let hooked = crate::located::CHANNEL_ROW_MODEL.get(ix).and_then(|row| {
      // SAFETY: the locator found the function's start, whose call the
      // observer leaves as it is.
      unsafe { observe(image, row.build, row_built, row.channel) }.map_err(|err| err.to_string())
   });
   match hooked {
      Ok(hook) => {
         log::info!("channel icons: hooked @ {:#x}", hook.addr());
         let _ = ROW_HOOK.set(hook);
      },
      Err(err) => log::warn!("channel icons: {err}, most rows keep Discord's"),
   }
   // On Linux a hook that goes in while Discord starts its threads can end it:
   // sunhook stops them with a signal that can outlast its handler.
   let routes = crate::servers::routes();
   let on_spacebar = |key: &str| {
      routes.server(key).is_some_and(|server| server.kind == crate::servers::Kind::Spacebar)
   };
   if routes.linked().iter().any(|(_, key)| on_spacebar(key)) {
      EXPECTED.store(true, Ordering::Release);
      super::sync(None);
   }
}

/// A row of the mana list is being built from the description in the first
/// argument, which has its channel at `at`.
extern "C" fn row_built(at: usize, regs: &Regs) {
   if !insert::active() {
      return;
   }
   let Ok(row) = usize::try_from(regs.args()[0]) else {
      return;
   };
   // SAFETY: the function reads this field itself before anything else.
   let channel = unsafe {
      std::ptr::with_exposed_provenance::<u8>(row)
         .add(at)
         .cast::<u64>()
         .read_unaligned()
   };
   let _ = ROWS.try_with(|rows| rows.try_borrow_mut().map(|mut rows| rows.order.built(channel)));
}

/// Whether the pictures' hooks are wanted, and then for the rest of the run,
/// as [`install`] would rather have them.
pub fn wanted() -> bool {
   if !EXPECTED.load(Ordering::Acquire) && crate::channel_icons::any() {
      EXPECTED.store(true, Ordering::Release);
   }
   LOCATED.get().is_some() && EXPECTED.load(Ordering::Acquire)
}

/// Where the ID of the channel row the stack is in lies on it, and the row's
/// channel, if that has a picture.
fn row(stack: Stack<'_>, order: &Following) -> Option<(usize, u64)> {
   (0..stack.len()).find_map(|index| {
      let number = stack.number(index)?;
      let old = stack.name(index).is_some_and(|name| name.starts_with(OLD_ROW));
      let channel = if old { number } else { order.get(number)? };
      crate::channel_icons::has(channel).then_some((index, channel))
   })
}

/// Our picture for the first `Div` inside a row.
fn fill(laid: &Laid<'_>) -> Option<Insert> {
   let channel = ROWS
      .try_with(|rows| {
         let mut rows = rows.try_borrow_mut().ok()?;
         let closest = laid.closest()?;
         rows.order.laid(laid.stack.number(closest));
         // The mana list keeps what is in a row in a view of its own, which
         // a picture has to be in to redraw.
         let inside = row(laid.stack, &rows.order)
            .filter(|&(at, _)| at != closest)
            .map(|(_, channel)| channel);
         let new = inside != std::mem::replace(&mut rows.filled, inside);
         inside.filter(|_| new)
      })
      .ok()
      .flatten()?;
   let _ = COVERED.try_with(|covered| covered.set(covered.get().filter(|&(of, _)| of != channel)));
   let found = FOUND.get()?;
   let element = gpui::image_named(
      &crate::channel_icons::url(channel)?,
      gpui::gpui_px(SIDE),
      gpui::intern_str(ID),
      found.layout.element_id,
      found.layout.names[0],
   )?;
   Some(Insert {
      element,
      among: Among::First,
      floating: true,
   })
}

/// Keeps the call that paints one of our pictures, and makes it over the first
/// icon painted in its row after it.
///
/// # Safety
/// `call` is Discord's, of the paint function `kind`, whose hook is in.
pub(super) unsafe fn paint(kind: usize, call: &mut Call) {
   if !insert::active() {
      return;
   }
   match kind {
      // SAFETY: forwarded from the caller.
      IMAGE => unsafe { hold(call) },
      // SAFETY: as above.
      SVG => unsafe { cover(call) },
      _ => {},
   }
}

fn row_of(stack: Stack<'_>) -> Option<u64> {
   ROWS
      .try_with(|rows| row(stack, &rows.try_borrow().ok()?.order))
      .ok()
      .flatten()
      .map(|(_, channel)| channel)
}

/// # Safety
/// `call` is Discord's, of `paint_image`.
unsafe fn hold(call: &mut Call) {
   static NOWHERE: [f32; 4] = [0.0; 4];
   let (Some(found), Some(located)) = (FOUND.get(), LOCATED.get()) else {
      return;
   };
   // SAFETY: the window being painted.
   let Some(stack) = (unsafe { found.stack(call.x[0]) }) else {
      return;
   };
   let own = stack.len().checked_sub(1).and_then(|last| stack.name(last));
   if own != Some(ID.as_bytes()) {
      return;
   }
   let picture = &located.picture;
   if let Some(channel) = row_of(stack) {
      // SAFETY: Discord's own call of `paint_image`.
      let taken = unsafe { Taken::new(call, picture) };
      let before = HELD.try_with(|held| held.replace(Some(Held { channel, taken })));
      if let Ok(Some(before)) = before {
         // SAFETY: the window being painted.
         unsafe { again(&before.taken, NOWHERE, NOWHERE, picture, found.paints.subject[IMAGE], call.x[0]) };
      }
   }
   for index in picture.bounds {
      call.x[index] = (&raw const NOWHERE).expose_provenance();
   }
}

/// # Safety
/// `call` is Discord's, of `paint_svg`.
unsafe fn cover(call: &mut Call) {
   static CLEAR: [f32; 4] = [0.0; 4];
   let (Some(found), Some(located)) = (FOUND.get(), LOCATED.get()) else {
      return;
   };
   // SAFETY: the window being painted.
   let Some(channel) = (unsafe { found.stack(call.x[0]) }).and_then(row_of) else {
      return;
   };
   // SAFETY: the locator checked that this argument is read as `Bounds`.
   let icon = unsafe { (call.x[located.bounds] as *const [f32; 4]).read_unaligned() };
   let held = HELD.try_with(|held| {
      let mut now = held.take();
      let ours = now.take_if(|held| held.channel == channel);
      held.set(now);
      ours
   });
   if let Ok(Some(held)) = held {
      let (corners, window) = (found.paints.subject[IMAGE], call.x[0]);
      let place = fitted(held.taken.all, icon);
      // SAFETY: the window being painted.
      unsafe { again(&held.taken, place, [0.0; 4], &located.picture, corners, window) };
      let _ = COVERED.try_with(|covered| covered.set(Some((channel, icon))));
   }
   let covered = COVERED.try_with(Cell::get).ok().flatten();
   if covered.is_some_and(|(of, place)| of == channel && within(icon, place)) {
      call.x[found.paints.subject[SVG]] = (&raw const CLEAR).expose_provenance();
   }
}

/// The largest place for a picture of `picture`'s shape in the middle of
/// `icon`.
fn fitted([.., wide, tall]: [f32; 4], [left, top, width, height]: [f32; 4]) -> [f32; 4] {
   if !(wide > 0.0 && tall > 0.0) {
      return [left, top, width, height];
   }
   let scale = (width / wide).min(height / tall);
   let (wide, tall) = (wide * scale, tall * scale);
   [left + (width - wide) / 2.0, top + (height - tall) / 2.0, wide, tall]
}

/// Whether `part` lies in `whole`, give or take a pixel.
fn within(part: [f32; 4], whole: [f32; 4]) -> bool {
   (0..2).all(|side| {
      part[side] >= whole[side] - 1.0
         && part[side] + part[side + 2] <= whole[side] + whole[side + 2] + 1.0
   })
}

#[cfg(test)]
mod tests {
   use serde_json::json;

   use super::*;
   use crate::elements::path::tests::{
      numbered,
      stack,
   };

   #[test]
   fn a_picture_keeps_its_shape_in_the_middle_of_the_icon() {
      let icon = [88.0, 100.0, 20.0, 20.0];
      assert_eq!(fitted([0.0, 0.0, 20.0, 20.0], icon), icon);
      assert_eq!(fitted([5.0, 5.0, 20.0, 10.0], icon), [88.0, 105.0, 20.0, 10.0]);
      assert_eq!(fitted([0.0, 0.0, 5.0, 10.0], icon), [93.0, 100.0, 10.0, 20.0]);
      assert_eq!(fitted([0.0; 4], icon), icon);
   }

   #[test]
   fn only_what_lies_on_the_icon_goes_with_it() {
      let icon = [88.0, 100.0, 20.0, 20.0];
      assert!(within(icon, icon) && within([98.0, 110.0, 10.0, 10.0], icon));
      assert!(!within([318.0, 102.0, 16.0, 16.0], icon));
   }

   #[test]
   fn a_row_is_told_by_its_channel_or_by_what_was_built() {
      const WITH: u64 = 1_585_636_563_327_385_604;
      const HASH: u64 = 0x6D99_FC25_E9CA_F981;
      crate::channel_icons::note(&json!({ "id": WITH.to_string(), "icon": "ab12" }));
      let mut order = Following::default();
      let list = || stack(&[Some("channels"), None]);
      let old = [list(), numbered("ch-li", WITH), numbered("ch-icon", WITH)].concat();
      assert_eq!(row(Stack::new(&old), &order), Some((2, WITH)));
      let other = [list(), numbered("chat-rows", WITH)].concat();
      assert_eq!(row(Stack::new(&other), &order), None, "the chat has the channel too");
      let without = [list(), numbered("ch-li", WITH + 1)].concat();
      assert_eq!(row(Stack::new(&without), &order), None);
      let mana = [list(), numbered("el", HASH), numbered("el", HASH + 1)].concat();
      assert_eq!(row(Stack::new(&mana), &order), None);
      order.built(WITH);
      order.laid(Some(HASH));
      assert_eq!(row(Stack::new(&mana), &order), Some((2, WITH)));
   }
}
