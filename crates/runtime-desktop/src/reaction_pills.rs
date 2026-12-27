//! Draws the `message-reactions` decoration inside each reaction pill, after
//! its count ([`phoenix_sigs::locate::reaction_pill`]).
//!
//! The pill's node builder gets the message's id, the pill's props and a struct
//! whose after-count children list is empty, and a component goes in that list
//! that draws the piece a decorator gave the reaction. Which reaction it is
//! comes from the emoji's name: the props, laid out differently by each caller
//! and build, are searched for a string that names one of the message's
//! reactions, and a pill where none or several do draws nothing.

use std::{
   ffi::c_void,
   panic::{
      self,
      AssertUnwindSafe,
   },
   ptr,
   sync::{
      Arc,
      LazyLock,
      Mutex,
      OnceLock,
      PoisonError,
      mpsc,
   },
   thread,
};

use phoenix_hook::image::Image;
use phoenix_runtime::{
   Decoration,
   Piece,
};
use phoenix_sigs::locate::{
   reaction_pill::{
      self,
      ReactionPill,
   },
   user_panel::{
      self,
      AccountActions,
   },
};

use crate::{
   cache::{
      BoundedCache,
      batch,
   },
   gpui::{
      self,
      RawAnyElement,
      RcFnVtbl,
   },
   os::{
      DesktopOs,
      Os,
   },
};

/// `fn(message, props, pill) -> node`, the pill's node builder.
type PillFn = unsafe extern "C" fn(u64, *mut u8, *mut u8) -> *mut c_void;
type NodeNewFn = unsafe extern "C" fn() -> *mut c_void;
type NodeComponentFn = unsafe extern "C" fn(
   *mut u8,
   *const u8,
   usize,
   *mut gpui::RcInner,
   *const RcFnVtbl,
   *mut c_void,
) -> *mut u8;

/// How much of the props is searched for the emoji's name.
const PROPS: usize = 0x200;
/// Room for a component, which is 0x148 or 0x160 bytes on builds so far.
const COMPONENT_CAP: usize = 0x400;
const KEY: &str = "sunbird-message-reactions";
const MAX_NAME: usize = 128;
/// Pictures drawn per pill.
const MOST_ICONS: usize = 8;
const ICON_PX: f32 = 16.0;
const GAP_PX: f32 = 2.0;

static ORIG: OnceLock<PillFn> = OnceLock::new();
static FOUND: OnceLock<ReactionPill> = OnceLock::new();
static NEW: OnceLock<NodeNewFn> = OnceLock::new();
static CTOR: OnceLock<NodeComponentFn> = OnceLock::new();
/// Takes the messages whose decorators are to be asked.
static WORKER: OnceLock<mpsc::Sender<u64>> = OnceLock::new();

/// A message and an index among its reactions, which a component's closure
/// holds.
type Reaction = (u64, usize);

/// The pieces drawn for each message, `None` while the worker asks for them.
static DRAWN: LazyLock<Mutex<BoundedCache<Option<Vec<Piece>>>>> =
   LazyLock::new(|| Mutex::new(BoundedCache::new(MAX_DRAWN)));
const MAX_DRAWN: usize = 2048;

/// A message's JSON and the reaction names in it, in order.
type Names = (Arc<str>, Arc<[String]>);

/// Each message's reaction names, parsed once per JSON the row holds.
static PARSED: LazyLock<Mutex<BoundedCache<Names>>> =
   LazyLock::new(|| Mutex::new(BoundedCache::new(MAX_PARSED)));
const MAX_PARSED: usize = 512;

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::get("reaction_pill::reaction_pill", || {
      reaction_pill::reaction_pill(ix)
   }) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("message reactions: {err}");
         return;
      },
   };
   if !(1..=COMPONENT_CAP).contains(&found.component) {
      log::warn!(
         "message reactions: a component is {:#x} bytes",
         found.component
      );
      return;
   }
   let Ok(AccountActions::Node { component, .. }) =
      crate::located::get("user_panel::account_actions", || {
         user_panel::account_actions(ix)
      })
   else {
      log::warn!("message reactions: no node component builder on this build");
      return;
   };
   let Ok(ctor) = crate::sret_wrap(component.component) else {
      return;
   };
   // SAFETY: the locator checked both functions' signatures against Discord's
   // `row-ring` component builder.
   unsafe {
      let _ = NEW.set(std::mem::transmute::<usize, NodeNewFn>(component.node_new));
      let _ = CTOR.set(std::mem::transmute::<usize, NodeComponentFn>(ctor));
   }
   if let Err(err) = start_worker() {
      log::warn!("message reactions: no worker thread: {err}");
      return;
   }
   let _ = FOUND.set(found);
   // SAFETY: runs before Discord's threads; the detour forwards the builder's
   // three arguments.
   let Some(orig) = (unsafe {
      crate::hook::<PillFn>(
         image,
         found.pill,
         pill_detour as *const () as usize,
         "message reactions pill",
      )
   }) else {
      return;
   };
   let _ = ORIG.set(orig);
   log::info!(
      "message reactions: hooked pill @ {:#x}, after-count list at +{:#x}",
      found.pill,
      found.after_count
   );
}

/// Whether the native pill hook landed.
pub fn supported() -> bool {
   ORIG.get().is_some()
}

/// Forgets what was drawn for `id`, or for every message, after a decorator
/// came, went or asked to redraw.
pub fn redecorate(id: Option<u64>) {
   {
      let mut drawn = DRAWN.lock().unwrap_or_else(PoisonError::into_inner);
      match id {
         Some(id) => drawn.remove(id),
         None => drawn.clear(),
      }
   }
   crate::accessories::invalidate_discord_windows();
}

unsafe extern "C" fn pill_detour(message: u64, props: *mut u8, pill: *mut u8) -> *mut c_void {
   let orig = *ORIG.wait();
   if phoenix_runtime::wasm_decorates(Decoration::MessageReactions)
      && !pill.is_null()
      && gpui::located()
   {
      let _ = panic::catch_unwind(AssertUnwindSafe(|| {
         add_component(message, props as usize, pill);
      }));
   }
   // SAFETY: forwards the builder's own arguments.
   unsafe { orig(message, props, pill) }
}

fn add_component(message: u64, props: usize, pill: *mut u8) {
   let Some(found) = FOUND.get() else {
      return;
   };
   let Some(index) = reaction_index(message, props) else {
      return;
   };
   // SAFETY: `pill + after_count` is the struct's `Vec<Component>` the
   // locator decoded, filled only when it is still empty.
   unsafe {
      push_component(
         pill.add(found.after_count),
         found.component,
         (message, index),
      );
   }
}

/// The index among `message`'s reactions of the one `props` names, which they
/// do several times over.
fn reaction_index(message: u64, props: usize) -> Option<usize> {
   let names = names_of(message)?;
   let bytes = Os::read_memory(props, PROPS)?;
   let mut found = (0..PROPS)
      .step_by(8)
      .filter_map(|at| string_at(&bytes, at))
      .filter(|name| names.contains(name));
   let name = found.next()?;
   if found.any(|other| other != name) {
      return None;
   }
   // Two custom emoji can share a name, and which one this is stays unknown.
   let mut indices = names
      .iter()
      .enumerate()
      .filter(|(_, known)| **known == name)
      .map(|(index, _)| index);
   let index = indices.next()?;
   indices.next().is_none().then_some(index)
}

fn word(bytes: &[u8], at: usize) -> Option<u64> {
   Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

/// The `String { cap, ptr, len }` at `at`, when it holds a short name.
fn string_at(bytes: &[u8], at: usize) -> Option<String> {
   let (cap, ptr, len) = (
      word(bytes, at)?,
      word(bytes, at + 8)?,
      word(bytes, at + 16)?,
   );
   let len = usize::try_from(len)
      .ok()
      .filter(|len| (1..=MAX_NAME).contains(len))?;
   if cap < len as u64 || ptr == 0 {
      return None;
   }
   let name = Os::read_memory(usize::try_from(ptr).ok()?, len)?;
   String::from_utf8(name)
      .ok()
      .filter(|name| name.len() == len)
}

/// The names of `message`'s reactions, in the order Discord draws them.
fn names_of(message: u64) -> Option<Arc<[String]>> {
   let json = crate::rows::json(message)?;
   let mut parsed = PARSED.lock().unwrap_or_else(PoisonError::into_inner);
   if parsed
      .get(message)
      .is_none_or(|(known, _)| !Arc::ptr_eq(known, &json))
   {
      let row: Row = serde_json::from_str(&json).ok()?;
      let names = row
         .reactions
         .into_iter()
         .map(|reaction| reaction.emoji.name.unwrap_or_default())
         .collect();
      parsed.insert(message, (json, names));
   }
   parsed.get(message).map(|(_, names)| Arc::clone(names))
}

#[derive(serde::Deserialize)]
struct Row {
   #[serde(default)]
   reactions: Vec<RowReaction>,
}

#[derive(serde::Deserialize)]
struct RowReaction {
   emoji: RowEmoji,
}

#[derive(serde::Deserialize)]
struct RowEmoji {
   /// Null for a custom emoji that was deleted.
   name: Option<String>,
}

/// What the decorators draw for `message`, or nothing until the worker, asked
/// here, has it and draws the windows again.
fn pieces_for(message: u64) -> Option<Vec<Piece>> {
   let mut drawn = DRAWN.lock().unwrap_or_else(PoisonError::into_inner);
   if let Some(pieces) = drawn.get(message) {
      return pieces.clone();
   }
   let sent = WORKER.get()?.send(message);
   if sent.is_ok() {
      drawn.insert(message, None);
   }
   None
}

/// Starts the thread that asks the decorators.
fn start_worker() -> std::io::Result<()> {
   let (tx, rx) = mpsc::channel::<u64>();
   thread::Builder::new()
      .name("sunbird-reactions".to_owned())
      .spawn(move || {
         while let Ok(first) = rx.recv() {
            for message in batch(first, &rx) {
               draw(message);
            }
            crate::accessories::invalidate_discord_windows();
         }
      })?;
   let _ = WORKER.set(tx);
   Ok(())
}

/// Keeps what the decorators draw for `message`, unless a redraw forgot it
/// meanwhile, when the next draw asks again.
fn draw(message: u64) {
   let revision = {
      let drawn = DRAWN.lock().unwrap_or_else(PoisonError::into_inner);
      match drawn.get(message) {
         Some(None) => drawn.revision(message),
         _ => None,
      }
   };
   let Some(revision) = revision else {
      return;
   };
   let pieces = phoenix_runtime::wasm_decorate(Decoration::MessageReactions, message)
      .into_iter()
      .flat_map(|rendered| rendered.pieces)
      .collect();
   DRAWN
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .replace_at(message, revision, Some(pieces));
}

/// Builds the component into `list`, an empty `Vec<Component>` of
/// `size`-byte components, as its one element.
unsafe fn push_component(list: *mut u8, size: usize, reaction: Reaction) {
   let (Some(new), Some(ctor)) = (NEW.get(), CTOR.get()) else {
      return;
   };
   // SAFETY: `list` is a `Vec { cap, ptr, len }`; only an empty one is filled.
   let (cap, len) = unsafe {
      (
         list.cast::<usize>().read_unaligned(),
         list.add(16).cast::<usize>().read_unaligned(),
      )
   };
   if cap != 0 || len != 0 {
      return;
   }
   let Some(alloc) = gpui::allocator() else {
      return;
   };
   let Some(rc) = gpui::alloc_rc_box(Box::new(reaction)) else {
      return;
   };
   let mut element = gpui::Scratch::<COMPONENT_CAP>::zeroed();
   // SAFETY: Discord's `alloc_or_oom(align, size)` aborts rather than return
   // null. `element` holds the component, `rc` is owned by it and freed by
   // Discord with `VTBL`; the component then moves into `storage` on Discord's
   // heap, which the Vec frees with the pill.
   unsafe {
      let storage = alloc(8, size).cast::<u8>();
      ctor(
         element.as_mut_ptr(),
         KEY.as_ptr(),
         KEY.len(),
         rc,
         &raw const VTBL,
         new(),
      );
      ptr::copy_nonoverlapping(element.as_mut_ptr(), storage, size);
      list.cast::<usize>().write_unaligned(1);
      list.add(8).cast::<*mut u8>().write_unaligned(storage);
      list.add(16).cast::<usize>().write_unaligned(1);
   }
}

static VTBL: RcFnVtbl = RcFnVtbl {
   drop_in_place: drop_reaction as *const c_void,
   ..RcFnVtbl::for_u64(call_component as *const c_void)
};

unsafe extern "C" fn drop_reaction(data: *mut *mut Reaction) {
   // SAFETY: Discord drops the closure once, with the pointer to the box
   // `push_component` gave it.
   drop(unsafe { Box::from_raw(*data) });
}

/// `Fn::call(&self, (&mut Window, &mut App)) -> AnyElement` on x86-64, `data`
/// the closure's box.
unsafe extern "C" fn call_component(
   out: *mut RawAnyElement,
   data: *const *const Reaction,
   _window: usize,
   app: usize,
) -> *mut RawAnyElement {
   // SAFETY: `data` points to the box `push_component` gave the closure, alive
   // for the call.
   let reaction = unsafe { **data };
   let element = panic::catch_unwind(AssertUnwindSafe(|| {
      gpui::with_app(ptr::with_exposed_provenance_mut(app), || {
         gpui::div_any(build_row(reaction)?)
      })
   }))
   .ok()
   .flatten()
   .or_else(|| gpui::div_any(gpui::raw_div()?));
   if let Some(element) = element {
      // SAFETY: `out` is Discord's `AnyElement` return slot.
      unsafe { out.write(element) };
   }
   out
}

fn build_row((message, index): Reaction) -> Option<gpui::RawDiv> {
   const ALIGN_CENTER: u8 = 4;
   let piece = pieces_for(message)?
      .into_iter()
      .find(|piece| piece.index as usize == index)?;
   let icons = piece
      .icons
      .iter()
      .filter_map(|icon| icon.uri.as_deref())
      .take(MOST_ICONS)
      .collect::<Vec<_>>();
   if icons.is_empty() && piece.text.is_empty() {
      return None;
   }
   let mut row = gpui::h_row(GAP_PX, false)?;
   gpui::style_div(&mut row, |s| {
      s.set(s.at.align_items, ALIGN_CENTER);
      s.length(s.at.padding[3], gpui::gpui_px(4.0));
   });
   for uri in icons {
      if let Some(mut image) = gpui::image_any(uri, ICON_PX, ICON_PX, ICON_PX / 2.0) {
         gpui::push_any(&mut row, &mut image);
      }
   }
   if !piece.text.is_empty() {
      let mut text = gpui::raw_div()?;
      let color = piece.color.map_or_else(
         || crate::mana_theme::color_to_hsla(crate::mana_theme::sunbird_palette().icon, None),
         gpui::argb_to_hsla,
      );
      gpui::style_div(&mut text, |s| {
         s.length(s.at.font_size, gpui::gpui_px(11.0));
         s.hsla(s.at.text_color, color);
      });
      let mut run = gpui::str_to_any(&piece.text)?;
      gpui::push_any(&mut text, &mut run);
      row = gpui::push_div(row, text);
   }
   Some(row)
}
