//! A "Read All" button at the top of the server rail, for
//! `phoenix.ui.addReadAllButton`.
//!
//! The rail's render is hooked to put the button above the rail it returns and
//! to note every server on the rail. A press hands the lone servers, then each
//! folder's, to Phoenix's own folder "Mark As Read". That closure runs
//! with the window's `Context<Workspace>`, so each window's workspace is noted
//! while its overlays draw.

use std::{
   ffi::c_void,
   ptr,
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::{
   index::Index,
   locate::server_rail::{
      self,
      Rail,
   },
};

use crate::gpui::{
   self,
   RcFnVtbl,
};

/// `render(out: &mut Div, rail: &mut Rail, window, cx) -> out`.
type RenderFn = unsafe extern "C" fn(*mut u8, *mut u8, *mut c_void, *mut c_void) -> *mut u8;
/// The folder "Mark As Read" closure's `Fn::call`, `fn(&Vec<u64>, event, window, cx)`.
type MarkFn =
   unsafe extern "C" fn(*const [usize; 3], *const c_void, *const c_void, *const [usize; 6]);

const LABEL: &str = "Read All";
const ENTRY_SIZE: usize = 16;
const SERVER_ENTRY: u32 = 9;
/// A lone server's item opens with this instead of a folder id.
const LONE_SERVER: u64 = u64::MAX;
/// More rail entries or folder servers than this means the layout moved.
const MOST_ENTRIES: usize = 1 << 16;
const MOST_IN_FOLDER: usize = 1 << 12;
const JUSTIFY_CENTER: u8 = 4;
const CURSOR_POINTING_HAND: u8 = 5;

static RENDER: OnceLock<RenderFn> = OnceLock::new();
static FOUND: OnceLock<Rail> = OnceLock::new();
/// Plugins showing the button.
static HOLDERS: Mutex<usize> = Mutex::new(0);
static SHOWN: AtomicBool = AtomicBool::new(false);
/// The servers on each window's rail the last time it drew, by `&Window`.
static SERVERS: Mutex<Vec<(usize, OnRail)>> = Mutex::new(Vec::new());

#[derive(Clone, Default)]
struct OnRail {
   /// The lone servers, then each folder's, marked one group at a time like
   /// the folders' own Mark As Read.
   groups:  Vec<Vec<u64>>,
   lone:    usize,
   folders: usize,
}
/// Each window's workspace entity id, by `&Window`.
static WORKSPACES: Mutex<Vec<(usize, u64)>> = Mutex::new(Vec::new());
/// More windows than this are forgotten oldest first.
const MOST_WINDOWS: usize = 16;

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

/// Hooks the rail's render from [`crate::prepare`], before Discord's threads
/// run.
pub fn install(image: &Image<'static>, ix: &Index<'_>) {
   let found = match server_rail::rail(ix) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("read all: {err}, the button stays off");
         return;
      },
   };
   // SAFETY: runs before Discord's threads, and the detour has the render's ABI
   // with its return slot first.
   let Some(original) = (unsafe {
      crate::hook_sret::<RenderFn>(image, found.render, render_detour as *const () as usize, "read all")
   }) else {
      return;
   };
   let _ = FOUND.set(found);
   let _ = RENDER.set(original);
   log::info!("read all: hooked the server rail @ {:#x}", found.render);
}

pub fn ready() -> bool {
   RENDER.get().is_some()
}

/// Shows the button until the matching `show(false)`. False when this build's
/// rail was not found.
pub fn show(hold: bool) -> bool {
   if !ready() {
      return false;
   }
   let mut holders = HOLDERS.lock().unwrap_or_else(PoisonError::into_inner);
   *holders = if hold {
      *holders + 1
   } else {
      holders.saturating_sub(1)
   };
   let shown = *holders > 0;
   drop(holders);
   if SHOWN.swap(shown, Ordering::AcqRel) != shown {
      crate::accessories::invalidate_discord_windows();
   }
   true
}

/// Notes the workspace drawing in `window`, from `Workspace::render_overlays`.
///
/// # Safety
///
/// `cx` is null or the live `Context<Workspace>` drawing `window`.
pub unsafe fn note_workspace(window: *const c_void, cx: *const c_void) {
   if !ready() || window.is_null() || cx.is_null() {
      return;
   }
   // SAFETY: a `Context` is `(&mut App, WeakEntity)`, whose entity id leads.
   let id = unsafe { read::<u64>(cx.cast::<u8>().add(8)) };
   let mut workspaces = WORKSPACES.lock().unwrap_or_else(PoisonError::into_inner);
   if let Some(noted) = workspaces.iter_mut().find(|(at, _)| *at == window.addr()) {
      noted.1 = id;
      return;
   }
   if workspaces.len() >= MOST_WINDOWS {
      workspaces.remove(0);
   }
   workspaces.push((window.addr(), id));
   log::info!("read all: noted a window's workspace");
}

unsafe extern "C" fn render_detour(
   out: *mut u8,
   rail: *mut u8,
   window: *mut c_void,
   cx: *mut c_void,
) -> *mut u8 {
   let render = *RENDER.wait();
   // SAFETY: forwards the render's own arguments.
   let div = unsafe { render(out, rail, window, cx) };
   if !SHOWN.load(Ordering::Acquire) || div.is_null() || rail.is_null() {
      return div;
   }
   let _ = std::panic::catch_unwind(|| {
      if let Some(found) = FOUND.get() {
         // SAFETY: `rail` is the live `&mut Rail` the render just drew.
         let on_rail = unsafe { servers(rail, found) };
         let mut seen = SERVERS.lock().unwrap_or_else(PoisonError::into_inner);
         if let Some(noted) = seen.iter_mut().find(|(at, _)| *at == window.addr()) {
            noted.1 = on_rail;
         } else {
            if seen.len() >= MOST_WINDOWS {
               seen.remove(0);
            }
            seen.push((window.addr(), on_rail));
         }
      }
      if let Some(button) = button() {
         // SAFETY: `div` is the whole `Div` the render returned, still ours.
         unsafe { gpui::put_above(div, button) };
      }
   });
   div
}

/// The button: its label centered across the rail.
fn button() -> Option<gpui::RawDiv> {
   let pal = crate::mana_theme::sunbird_palette();
   let color = crate::mana_theme::color_to_hsla(pal.text_muted, None);
   let mut row = gpui::h_row(0.0, false)?;
   gpui::style_div(&mut row, |s| {
      s.set(s.at.justify_content, JUSTIFY_CENTER);
      s.set(s.at.mouse_cursor, CURSOR_POINTING_HAND);
      s.length(s.at.size[0], gpui::W_FULL);
      s.lengths(&[s.at.padding[0], s.at.padding[2]], gpui::gpui_px(6.0));
   });
   let mut row = gpui::push_div(row, gpui::text_div(LABEL, color, 13.0)?);
   crate::modal::listen_mouse_down(&mut row, ptr::dangling_mut::<u8>(), &PRESS_VTBL).then_some(row)
}

/// Every server on the rail, lone or in a folder, in rail order.
///
/// # Safety
///
/// `rail` is a live `Rail` laid out as `at` describes.
unsafe fn servers(rail: *const u8, at: &Rail) -> OnRail {
   // SAFETY: the caller's `rail`, read at the decoded offsets, and items only
   // through pointers and counts that pass the checks.
   unsafe {
      let entries = read::<*const u8>(rail.add(at.entries));
      let entry_count = read::<usize>(rail.add(at.entries + 8));
      let items = read::<*const u8>(rail.add(at.items));
      let item_count = read::<usize>(rail.add(at.items + 8));
      let mut on_rail = OnRail::default();
      if !aligned(entries) || !aligned(items) {
         return on_rail;
      }
      if entry_count > MOST_ENTRIES || item_count > MOST_ENTRIES {
         return on_rail;
      }
      let mut lone = Vec::new();
      let mut folders = Vec::new();
      for entry in 0..entry_count {
         let entry = entries.add(entry * ENTRY_SIZE);
         if read::<u32>(entry) != SERVER_ENTRY {
            continue;
         }
         let index = read::<usize>(entry.add(8));
         if index >= item_count {
            continue;
         }
         let item = items.add(index * at.item_size);
         let inner = read::<*const u8>(item.add(8));
         if !aligned(inner) {
            continue;
         }
         if read::<u64>(item) == LONE_SERVER {
            lone.push(read::<u64>(inner.add(at.server_id)));
            on_rail.lone += 1;
            continue;
         }
         let count = read::<usize>(item.add(16));
         if count <= MOST_IN_FOLDER {
            let servers = (0..count).map(|server| read::<*const u8>(inner.add(server * 8)));
            folders.push(
               servers
                  .filter(|&server| aligned(server))
                  .map(|server| read::<u64>(server.add(at.server_id)))
                  .collect(),
            );
            on_rail.folders += 1;
         }
      }
      let mut seen = std::collections::HashSet::new();
      on_rail.groups = std::iter::once(lone)
         .chain(folders)
         .map(|mut group: Vec<u64>| {
            group.retain(|&id| id != 0 && seen.insert(id));
            group
         })
         .filter(|group| !group.is_empty())
         .collect();
      on_rail
   }
}

fn aligned<T>(ptr: *const T) -> bool {
   !ptr.is_null() && ptr.addr().is_multiple_of(8)
}

/// # Safety
///
/// `at` is readable for a `T`.
const unsafe fn read<T: Copy>(at: *const u8) -> T {
   // SAFETY: forwarded from the caller.
   unsafe { at.cast::<T>().read_unaligned() }
}

/// Rust ABI like the `Fn::call` slot it fills, see `modal::scrim_press`.
unsafe fn press(
   _data: *const u8,
   _event: *const c_void,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| {
      if phase != crate::modal::PHASE_BUBBLE
         || app.is_null()
         || !crate::modal::hovered(hitbox, window)
      {
         return;
      }
      let Some(found) = FOUND.get() else {
         return;
      };
      let workspace = WORKSPACES
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .iter()
         .find(|(at, _)| *at == window.addr())
         .map(|&(_, id)| id);
      let Some(workspace) = workspace.and_then(|id| usize::try_from(id).ok()) else {
         log::warn!("read all: this window's workspace isn't known yet");
         return;
      };
      let on_rail = SERVERS
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .iter()
         .find(|(at, _)| *at == window.addr())
         .map(|(_, on_rail)| on_rail.clone())
         .unwrap_or_default();
      if on_rail.groups.is_empty() {
         log::warn!("read all: this window's server list hasn't drawn yet");
         return;
      }
      // A `Context<Workspace>` borrowing the window's workspace: the app, then
      // a `WeakEntity` (id, dangling `Weak`, `TypeId`) that is only read.
      let cx = [app.addr(), workspace, usize::MAX, 0, 0, 0];
      // SAFETY: `mark_folder` is the folder closure's `Fn::call`, decoded with
      // `MarkFn`'s arguments.
      let mark = unsafe { std::mem::transmute::<usize, MarkFn>(found.mark_folder) };
      for group in &on_rail.groups {
         let ids = [group.capacity(), group.as_ptr().addr(), group.len()];
         // SAFETY: the closure only clones the `Vec<u64>` it is given, so ours
         // stays ours, and looks the workspace up by the id in `cx`.
         unsafe { mark(&raw const ids, ptr::null(), window, &raw const cx) };
      }
      log::info!(
         "read all: marked {} servers read ({} on their own, {} folders)",
         on_rail.groups.iter().map(Vec::len).sum::<usize>(),
         on_rail.lone,
         on_rail.folders
      );
   });
}
