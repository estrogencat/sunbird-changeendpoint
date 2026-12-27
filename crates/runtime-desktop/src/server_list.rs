//! Plugin buttons under Home in the server list, for
//! `phoenix.ui.addServerListButton`, and the other accounts' servers and
//! unread DMs around its own.
//!
//! A detour on the function that draws the list's entries puts the buttons in
//! a column under Home's, the first entry, and the other accounts' servers in
//! one with the entry before the first server and one with the entry after the
//! last. Their DMs go over the servers, in the first of those. The list keeps the height it measured for each entry, so when the
//! buttons come or go, the list's render first has it measure them all again.

use std::{
   ffi::c_void,
   panic::{
      self,
      AssertUnwindSafe,
   },
   ptr,
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicU8,
         AtomicU32,
         Ordering,
      },
      mpsc,
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::rail;

use crate::{
   account_servers::{
      self,
      Begun,
      Part,
   },
   gpui::{
      self,
      RawAnyElement,
      RawDiv,
      RcFnVtbl,
      gpui_px,
      h_row,
      push_any,
      push_div,
      raw_div,
      str_to_any,
      style_div,
      v_stack,
      write_any,
   },
   js,
   mana_theme::{
      color_to_hsla,
      sunbird_palette,
   },
   modal,
   read_everywhere,
};

/// A plugin's button, as drawn.
pub struct Button {
   pub id:    u64,
   pub label: String,
   pub ghost: bool,
}

/// `fn(out, &Rail, index, u32, bool, window, cx) -> out`, with one more
/// word before the window from build 2383. The small arguments ride in whole
/// registers or stack slots, so all pass through as `usize`, and older builds
/// never read the extra last one.
type ItemFn = unsafe extern "C" fn(
   *mut RawAnyElement,
   *mut u8,
   usize,
   usize,
   usize,
   usize,
   usize,
   usize,
) -> *mut RawAnyElement;

/// `fn(out, &Rail, window, cx) -> out`, the list's render.
type RenderFn = unsafe extern "C" fn(*mut u8, *mut u8, *mut c_void, *mut c_void) -> *mut u8;
/// `ListState::remeasure(&self)`.
type RemeasureFn = unsafe extern "C" fn(*mut u8);

/// The list's render and what it takes to measure the entries again.
struct Heights {
   render:    RenderFn,
   list:      rail::List,
   remeasure: RemeasureFn,
}

/// Home's index among the entries.
const HOME: usize = 0;
/// Space between Home and the buttons, and under the last button.
const GAP_PX: f32 = 8.0;
/// `AlignItems::Center`, and `JustifyContent::Center`.
const ALIGN_CENTER: u8 = 4;
const JUSTIFY_CENTER: u8 = 4;
/// `CursorStyle::PointingHand`.
const CURSOR_POINTING_HAND: u8 = 5;
/// A server's icon is this wide, and so are the buttons.
const BUTTON_PX: f32 = 48.0;
const FONT_PX: f32 = 11.0;
const SEMIBOLD: f32 = 600.0;

static ORIGINAL: OnceLock<ItemFn> = OnceLock::new();
static HEIGHTS: OnceLock<Heights> = OnceLock::new();
/// Counts what every list has to measure its entries again for, as when the
/// buttons came or went, and how far the list held here is with it.
static REMEASURE: AtomicU32 = AtomicU32::new(0);
static MEASURED: AtomicU32 = AtomicU32::new(0);
/// Renders in a row that found an entry without room for what it is drawn
/// with, and how often the list measured again for it.
static SQUEEZED: AtomicU8 = AtomicU8::new(0);
static RETRIED: AtomicU8 = AtomicU8::new(0);
static BUTTONS: Mutex<Vec<Button>> = Mutex::new(Vec::new());

/// A window's own state of the list, see [`crate::rail_views`].
#[derive(Default)]
pub struct View {
   measured: u32,
   squeezed: u8,
   retried:  u8,
}

/// Trades the state held here for `view`'s.
pub fn swap(view: &mut View) {
   view.measured = MEASURED.swap(view.measured, Ordering::AcqRel);
   view.squeezed = SQUEEZED.swap(view.squeezed, Ordering::Relaxed);
   view.retried = RETRIED.swap(view.retried, Ordering::Relaxed);
}

/// Hooks the server list's entries and its render from [`crate::prepare`].
/// Both are found before either is hooked: the entries without the render
/// would leave the buttons over the first server, and the render alone draws
/// nothing.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   if !gpui::supports_push_any() {
      log::warn!("server list: GPUI push primitives unavailable, no plugin buttons");
      return;
   }
   let found = crate::located::RAIL_LIST
      .get(ix)
      .and_then(|list| Ok((list, crate::located::RAIL_ITEM.get(ix)?)));
   let (list, entries) = match found {
      Ok(found) => found,
      Err(err) => {
         log::warn!("server list: {err}, no plugin buttons");
         return;
      },
   };
   // SAFETY: runs before Discord's threads, and `render` has the list
   // render's ABI with the return slot first.
   let Some(original) = (unsafe {
      crate::hook_sret::<RenderFn>(
         image,
         list.render,
         render as *const () as usize,
         "server list render",
      )
   }) else {
      return;
   };
   let _ = HEIGHTS.set(Heights {
      render: original,
      list,
      // SAFETY: the locator found `ListState::remeasure(&self)` there.
      remeasure: unsafe { std::mem::transmute::<usize, RemeasureFn>(list.remeasure) },
   });
   // SAFETY: as above, and `item` has the entry renderer's ABI with the
   // return slot first.
   if let Some(original) = unsafe {
      crate::hook_sret::<ItemFn>(image, entries, item as *const () as usize, "server list")
   } {
      let _ = ORIGINAL.set(original);
      log::info!("server list: hooked the entries @ {entries:#x}");
      crate::folder_column::install(image, ix);
      crate::rail_row::install(image, ix);
      crate::folder_toggle::install(ix);
      crate::server_icon::install(ix);
      crate::unread_pills::install(image, ix);
   }
}

/// Whether buttons can be drawn: both hooks are in.
pub fn ready() -> bool {
   ORIGINAL.get().is_some() && HEIGHTS.get().is_some()
}

/// Adds or replaces the button with `button.id` and redraws.
pub fn set(button: Button) {
   let mut buttons = BUTTONS.lock().unwrap_or_else(PoisonError::into_inner);
   // A new label can wrap to another line, so Home's height changes too.
   if let Some(known) = buttons.iter_mut().find(|known| known.id == button.id) {
      *known = button;
   } else {
      buttons.push(button);
   }
   drop(buttons);
   remeasure();
}

pub fn remove(ids: &[u64]) {
   let mut buttons = BUTTONS.lock().unwrap_or_else(PoisonError::into_inner);
   let before = buttons.len();
   buttons.retain(|button| !ids.contains(&button.id));
   if buttons.len() != before {
      drop(buttons);
      remeasure();
   }
}

/// Has the list measure every entry again at its next render, and redraws.
pub fn remeasure() {
   REMEASURE.fetch_add(1, Ordering::AcqRel);
   invalidate();
}

pub fn invalidate() {
   #[cfg(any(x86_desktop, target_os = "macos"))]
   crate::redraw::invalidate_or_fallback(&[crate::redraw::Target::ServerRail]);
   #[cfg(not(any(x86_desktop, target_os = "macos")))]
   crate::accessories::invalidate_discord_windows();
}

extern "C" fn render(out: *mut u8, rail: *mut u8, window: *mut c_void, cx: *mut c_void) -> *mut u8 {
   #[cfg(any(x86_desktop, target_os = "macos"))]
   // SAFETY: Rail::render receives the live Window on GPUI's UI thread.
   unsafe { crate::redraw::capture(crate::redraw::Target::ServerRail, window) };
   // The jump is written just before `HEIGHTS` is set, all before Discord
   // runs.
   let heights = HEIGHTS.wait();
   crate::rail_views::enter(window);
   let mut placed = [None; 3];
   let mut fresh = false;
   if !rail.is_null() {
      // SAFETY: Discord hands its live `Rail`.
      let begun = unsafe { account_servers::begin(rail) };
      let grown = Part::ALL.map(account_servers::grown);
      let wanted = REMEASURE.load(Ordering::Acquire);
      let mut forget =
         MEASURED.swap(wanted, Ordering::AcqRel) != wanted || begun != Begun::Same;
      fresh = begun == Begun::Fresh;
      // SAFETY: the `Rail` is live. `remeasure` panics on a held borrow, so a
      // borrowed list waits for the next render.
      unsafe {
         let field = rail.offset(heights.list.field);
         if unborrowed(rail, heights.list) {
            let count = crate::folder_column::entries(rail);
            if !forget && grown.iter().all(|&by| by == 0.0) {
               crate::rail_anchor::note(rail);
            }
            forget = forget
               || !Part::ALL.into_iter().zip(grown).all(|(part, by)| {
                  let grew = crate::unread_pills::grow(field, count, part, by);
                  if grew && part == Part::Dms {
                     crate::unread_pills::follow(rail, part, by);
                  }
                  grew
               })
               || cramped(rail);
            if forget {
               if fresh {
                  crate::rail_anchor::hold_switched(account_servers::pressed());
               } else if account_servers::drawn() {
                  crate::rail_anchor::hold();
               }
               let anchor = crate::unread_pills::anchor(field).filter(|&(index, _)| index < count);
               (heights.remeasure)(field);
               if let Some(anchor) = anchor {
                  crate::unread_pills::restore(field, anchor);
               }
            }
            crate::rail_anchor::pull(rail, forget);
            if !forget {
               placed = Part::ALL.map(|part| account_servers::place(rail, part));
            }
         } else if forget || grown.iter().any(|&by| by != 0.0) {
            MEASURED.store(wanted.wrapping_sub(1), Ordering::Release);
         }
      }
   }
   account_servers::placed(placed);
   if !rail.is_null() {
      let _ = panic::catch_unwind(AssertUnwindSafe(|| {
         // SAFETY: the render hands its live `Rail` and `Context<Rail>`.
         unsafe { account_servers::match_folders(rail, cx, fresh) };
      }));
   }
   let _ = panic::catch_unwind(AssertUnwindSafe(|| crate::folder_toggle::apply(rail, cx)));
   // SAFETY: the render hands its live `Context<Rail>` on the UI thread.
   unsafe { crate::server_icon::capture(cx) };
   // SAFETY: the trampoline runs the original with Phoenix's arguments.
   let out = unsafe { (heights.render)(out, rail, window, cx) };
   // SAFETY: the `Rail` is still live, and its list draws after this.
   if !rail.is_null() && unsafe { unborrowed(rail, heights.list) } {
      let _ = panic::catch_unwind(AssertUnwindSafe(|| unsafe {
         crate::rail_anchor::catch_up(rail);
         account_servers::placed(Part::ALL.map(|part| account_servers::place(rail, part)));
      }));
   }
   if crate::folder_column::ready() {
      let _ = panic::catch_unwind(AssertUnwindSafe(|| {
         // The row stands in for the list, so it gets the buttons too.
         let entry = |slot, index, state: crate::rail_row::State| {
            let [count, marked, media] = state.arguments();
            let (window, cx) = (window as usize, cx as usize);
            !item(slot, rail, index, count, marked, media, window, cx).is_null()
         };
         if crate::rail_row::wrap(out, rail, window, entry) {
            crate::folder_column::give_way();
         } else {
            crate::folder_column::wrap(out, rail, window, cx, |slot, index| {
               draw(slot, rail, index, window, cx)
            });
         }
      }));
   }
   out
}

/// Whether the list of `rail` can be read and changed, which its state being
/// borrowed forbids.
///
/// # Safety
///
/// `rail` is the live `Rail`, whose list field points at the box of its
/// `RefCell`d state, an `Rc` allocation and so 8-aligned.
unsafe fn unborrowed(rail: *const u8, list: rail::List) -> bool {
   // SAFETY: as the caller promises.
   unsafe {
      let state = rail.offset(list.field).cast::<*const u8>().read_unaligned();
      !state.is_null()
         && state.addr().is_multiple_of(align_of::<usize>())
         && state.offset(list.borrow).cast::<usize>().read_unaligned() == 0
   }
}

/// Whether the list has to measure again because an entry it measured already
/// has no room for the servers it is drawn with.
///
/// # Safety
///
/// `rail` is the live `Rail`, its list's state not borrowed.
unsafe fn cramped(rail: *const u8) -> bool {
   /// An entry just scrolled to is only measured in that frame.
   const FRAMES: u8 = 3;
   const TRIES: u8 = 3;
   // SAFETY: as the caller promises.
   if !unsafe { account_servers::squeezed(rail) } {
      SQUEEZED.store(0, Ordering::Relaxed);
      RETRIED.store(0, Ordering::Relaxed);
      return false;
   }
   if RETRIED.load(Ordering::Relaxed) >= TRIES {
      return false;
   }
   if SQUEEZED.fetch_add(1, Ordering::Relaxed) + 1 < FRAMES {
      invalidate();
      return false;
   }
   SQUEEZED.store(0, Ordering::Relaxed);
   if RETRIED.fetch_add(1, Ordering::Relaxed) + 1 == TRIES {
      log::warn!("server list: an entry stays too short for the other accounts' servers");
   } else {
      log::info!("server list: measuring again, an entry was too short");
   }
   true
}

/// Draws entry `index` into `slot` as the list does, with the render's own
/// window and `cx`.
fn draw(
   slot: *mut RawAnyElement,
   rail: *mut u8,
   index: usize,
   window: *mut c_void,
   cx: *mut c_void,
) -> bool {
   let Some(original) = ORIGINAL.get() else {
      return false;
   };
   // SAFETY: the list calls the drawer with its `Rail`, the window, `cx` and
   // zero for the three small arguments between, as here inside the list's
   // render.
   let returned = unsafe { original(slot, rail, index, 0, 0, 0, window as usize, cx as usize) };
   !returned.is_null()
}

extern "C" fn item(
   out: *mut RawAnyElement,
   rail: *mut u8,
   index: usize,
   a3: usize,
   a4: usize,
   a5: usize,
   a6: usize,
   a7: usize,
) -> *mut RawAnyElement {
   // The jump is written just before `ORIGINAL` is set, all before Discord
   // runs.
   let original = *ORIGINAL.wait();
   crate::rail_views::enter(ptr::with_exposed_provenance(a6));
   if !crate::rail_row::drawing() {
      let _ = panic::catch_unwind(|| crate::rail_row::saw(index, a3, a4, a5, a6));
   }
   let hidden = panic::catch_unwind(|| crate::folder_column::hide(rail, index))
      .ok()
      .flatten();
   // SAFETY: the trampoline runs the original with Phoenix's arguments.
   let returned = unsafe { original(out, rail, index, a3, a4, a5, a6, a7) };
   drop(hidden);
   if returned.is_null() {
      return returned;
   }
   let _ = panic::catch_unwind(AssertUnwindSafe(|| {
      let home = index == HOME;
      if home && crate::folder_toggle::wants_home() {
         crate::folder_toggle::listen_home(returned);
      }
      // SAFETY: the list hands the drawer its live `Rail`.
      if unsafe { account_servers::follow(rail) } {
         remeasure();
      }
      let sections = Sections {
         above: crate::unread_pills::carrier(Part::Above).is_some_and(|(at, _)| at == index),
         below: crate::unread_pills::carrier(Part::Below)
            .filter(|&(at, _)| at == index)
            .map(|(_, before)| before),
         dms:   crate::unread_pills::carrier(Part::Dms)
            .filter(|&(at, _)| at == index && account_servers::tall(Part::Dms) > 0.0)
            .map(|(_, before)| before),
      };
      if home || sections.any() {
         let app = app_of(a7 as *const usize);
         // SAFETY: the list hands the drawer its live `Rail`.
         account_servers::scrolled(unsafe { crate::unread_pills::scrolled(rail) });
         let window = a6 as *mut c_void;
         gpui::with_app(app, || decorate(returned, home, &sections, window));
         // an animation frame asked for here goes to the list inside the rail,
         // which leaves the tiles as they are.
         if sections.any() && account_servers::moving() {
            invalidate();
         }
      }
   }));
   returned
}

/// The `&mut App` a `Context`, the drawer's last argument, opens with, which
/// pictures need on builds whose `img` takes one.
fn app_of(cx: *const usize) -> *mut c_void {
   if cx.is_null() || !cx.addr().is_multiple_of(align_of::<usize>()) {
      return ptr::null_mut();
   }
   // SAFETY: the list hands the drawer its live `Context` last.
   ptr::with_exposed_provenance_mut(unsafe { cx.read() })
}

/// Which of the other accounts' servers an entry is drawn with: the accounts
/// above the one on screen after it, and those below before or after it, as
/// are the DMs.
struct Sections {
   above: bool,
   below: Option<bool>,
   dms:   Option<bool>,
}

impl Sections {
   const fn any(&self) -> bool {
      self.above || self.below.is_some() || self.dms.is_some()
   }
}

/// Puts the entry `sret` holds in a column above the buttons when it is Home,
/// and with the other accounts' servers it carries.
fn decorate(sret: *mut RawAnyElement, home: bool, sections: &Sections, window: *mut c_void) {
   let buttons = BUTTONS.lock().unwrap_or_else(PoisonError::into_inner);
   let shown: &[Button] = if home { &buttons } else { &[] };
   let row = crate::rail_row::drawing();
   let others = sections.any() && !row;
   if shown.is_empty() && !others {
      return;
   }
   // SAFETY: moves the entry's element out of `sret`, which gets it back or
   // the column holding it.
   let mut entry = unsafe { ptr::read(sret) };
   if !shown.is_empty() {
      let stack = if row { h_row(0.0, false) } else { v_stack(GAP_PX) };
      let Some(mut column) = stack else {
         return;
      };
      style_div(&mut column, |s| {
         s.set(s.at.align_items, ALIGN_CENTER);
         if row {
            crate::rail_row::beside_home(s);
         } else {
            s.length(s.at.padding[2], gpui_px(GAP_PX));
         }
      });
      if !push_any(&mut column, &mut entry) {
         // SAFETY: puts back the element read above, which nothing took.
         unsafe { ptr::write(sret, entry) };
         return;
      }
      let mut first = true;
      for button in shown {
         if let Some(mut pill) = pill(button) {
            if row && first {
               style_div(&mut pill, crate::rail_row::next_to_home);
            }
            first = false;
            column = push_div(column, pill);
         }
      }
      write_any(column, sret);
      crate::health::slot_drawn(phoenix_runtime::MountSlot::ServerList);
      // SAFETY: as above, now the column.
      entry = unsafe { ptr::read(sret) };
   }
   drop(buttons);
   if !others {
      return;
   }
   let Some(mut column) = v_stack(0.0) else {
      return;
   };
   style_div(&mut column, |s| s.set(s.at.align_items, ALIGN_CENTER));
   let part = |column: RawDiv, part: Part| match account_servers::section(part, window) {
      Some(section) => push_div(column, section),
      None => column,
   };
   if sections.dms == Some(true) {
      column = part(column, Part::Dms);
   }
   if sections.below == Some(true) {
      column = part(column, Part::Below);
   }
   if !push_any(&mut column, &mut entry) {
      // SAFETY: puts back the element read above, which nothing took.
      unsafe { ptr::write(sret, entry) };
      return;
   }
   if sections.dms == Some(false) {
      column = part(column, Part::Dms);
   }
   if sections.above {
      column = part(column, Part::Above);
   }
   if sections.below == Some(false) {
      column = part(column, Part::Below);
   }
   write_any(column, sret);
}

/// A button as wide as a server's icon, its label small and centered on the
/// surface the server list's own controls use, or on none for a ghost.
fn pill(button: &Button) -> Option<RawDiv> {
   let palette = sunbird_palette();
   let mut pill = h_row(0.0, false)?;
   style_div(&mut pill, |s| {
      s.length(s.at.size[0], gpui::at_zoom(BUTTON_PX));
      s.lengths(&[s.at.padding[0], s.at.padding[2]], gpui::at_zoom(4.0));
      s.lengths(&s.at.corner_radii, gpui::at_zoom(8.0));
      s.set(s.at.justify_content, JUSTIFY_CENTER);
      s.set(s.at.align_items, ALIGN_CENTER);
      s.set(s.at.mouse_cursor, CURSOR_POINTING_HAND);
      if button.ghost {
         // On the pill, since a color of the label's own would hide the hover's.
         s.hsla(s.at.text_color, color_to_hsla(palette.text_muted, None));
      } else {
         s.solid_background(color_to_hsla(palette.bg_surface, None));
      }
   });
   #[cfg(x86_desktop)]
   if button.ghost {
      gpui::hover_style(&mut pill, &format!("sunbird-server-list-ghost-{}", button.id), |s| {
         s.hsla(s.at.text_color, color_to_hsla(palette.text, None));
      });
   }
   #[cfg(all(windows, x86_desktop))]
   if !button.ghost {
      gpui::hover_background(
         &mut pill,
         &format!("sunbird-server-list-button-{}", button.id),
         color_to_hsla(palette.bg_surface.mix(palette.text, 0.10), None),
      );
   }
   let mut label = raw_div()?;
   style_div(&mut label, |s| {
      s.length(s.at.font_size, gpui::at_zoom(FONT_PX));
      s.length(s.at.line_height, gpui::at_zoom(FONT_PX + 3.0));
      if !button.ghost {
         s.hsla(s.at.text_color, color_to_hsla(palette.text_muted, None));
      }
      if let Some(field) = s.at.font_weight {
         // `Some(FontWeight(weight))`, laid out as `Some(f32)`.
         s.float(field, SEMIBOLD);
      }
   });
   let mut text = str_to_any(&button.label)?;
   if !push_any(&mut label, &mut text) {
      return None;
   }
   pill = push_div(pill, label);
   // The id is never 0, so the data pointer is never null.
   modal::listen_mouse_down(&mut pill, button.id as *mut u8, &PRESS_VTBL);
   Some(pill)
}

/// A press on a button. It is zero-sized, so the button's id rides in its data
/// pointer, which GPUI never reads or frees.
static PRESS_VTBL: RcFnVtbl = RcFnVtbl {
   drop_in_place: noop_drop as *const c_void,
   size:          0,
   align:         1,
   call_once:     press as *const c_void,
   call_mut:      press as *const c_void,
   call:          press as *const c_void,
   extra:         ptr::null(),
};

const unsafe extern "C" fn noop_drop(_data: *mut u8) {}

/// Rust ABI like the `Fn::call` slot it fills, see `modal::scrim_press`.
unsafe fn press(
   data: *const u8,
   event: *mut u8,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   _app: *mut u8,
) {
   let _ = panic::catch_unwind(|| {
      if phase == modal::PHASE_BUBBLE
         && modal::hovered(hitbox, window)
         && let Some(tx) = worker()
      {
         let _ = tx.send((data as u64, crate::double_click::secondary_press(event.cast())));
      }
   });
}

/// The thread that runs presses, by button and whether the right mouse button
/// made them, kept only once it started.
fn worker() -> Option<&'static mpsc::Sender<(u64, bool)>> {
   static WORKER: OnceLock<mpsc::Sender<(u64, bool)>> = OnceLock::new();
   static STARTING: Mutex<()> = Mutex::new(());
   if let Some(tx) = WORKER.get() {
      return Some(tx);
   }
   let _starting = STARTING.lock().unwrap_or_else(PoisonError::into_inner);
   if let Some(tx) = WORKER.get() {
      return Some(tx);
   }
   let (tx, rx) = mpsc::channel::<(u64, bool)>();
   let spawned = std::thread::Builder::new()
      .name("sunbird-server-list".to_owned())
      .spawn(move || {
         while let Ok((id, right)) = rx.recv() {
            if right && phoenix_runtime::wasm_button_owner(id).as_deref() == Some(read_everywhere::PLUGIN) {
               read_everywhere::run();
            } else if id & phoenix_runtime::wasm::OWNED != 0 {
               phoenix_runtime::wasm_button_pressed(id);
            } else if let Some(engine) = phoenix_runtime::engine() {
               js::ui::press_server_list_button(&engine, id);
            }
         }
      });
   match spawned {
      Ok(_) => Some(WORKER.get_or_init(|| tx)),
      Err(err) => {
         log::warn!("server list: no thread for button presses: {err}");
         None
      },
   }
}
