//! The server list's state for each of Discord's windows.
//!
//! Discord can show several accounts side by side, each in a window with a
//! list of its own. The modules that draw around the list keep the state of
//! one, so it is swapped for a window's own before that one draws or is
//! clicked. All of it happens on the UI thread.
//!
//! An account open in one window is left out of the others' lists, as opening
//! it there too leaves one of them empty, until its window is closed.

use std::{
   ffi::c_void,
   sync::{
      Mutex,
      MutexGuard,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
   time::Duration,
};

use crate::{
   account_dms,
   account_servers,
   folder_toggle,
   rail_anchor,
   redraw::{
      self,
      EntityId,
   },
   server_list,
   unread_pills,
};

/// Windows remembered past this many are the ones used longest ago.
const MOST: usize = 16;
/// How often closed windows are looked for while there are several.
const LOOK: Duration = Duration::from_secs(1);

/// What one window's list has of each module.
#[derive(Default)]
struct View {
   servers: account_servers::View,
   dms:     account_dms::View,
   pills:   unread_pills::View,
   anchor:  rail_anchor::View,
   list:    server_list::View,
   folders: folder_toggle::View,
}

impl View {
   fn swap(&mut self) {
      account_servers::swap(&mut self.servers);
      account_dms::swap(&mut self.dms);
      unread_pills::swap(&mut self.pills);
      rail_anchor::swap(&mut self.anchor);
      server_list::swap(&mut self.list);
      folder_toggle::swap(&mut self.folders);
   }
}

struct Views {
   /// The window whose state the modules hold, 0 before any.
   current: usize,
   /// The others', by window, the one used last at the end.
   others:  Vec<(usize, View)>,
   /// Each window's main view, which goes when it is closed.
   roots:   Vec<(usize, EntityId)>,
}

static VIEWS: Mutex<Views> = Mutex::new(Views {
   current: 0,
   others:  Vec::new(),
   roots:   Vec::new(),
});
/// Whether a thread looks for closed windows.
static LOOKING: AtomicBool = AtomicBool::new(false);

fn views() -> MutexGuard<'static, Views> {
   VIEWS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Has the modules hold the state of `window`'s list.
pub fn enter(window: *const c_void) {
   let window = window.addr();
   let mut views = views();
   if window == 0 || views.current == window {
      return;
   }
   let last = std::mem::replace(&mut views.current, window);
   if last == 0 {
      return;
   }
   let at = views.others.iter().position(|&(held, _)| held == window);
   let mut view = at.map_or_else(View::default, |at| views.others.remove(at).1);
   view.swap();
   if views.others.len() == MOST {
      views.others.remove(0);
   }
   views.others.push((last, view));
   drop(views);
   look();
}

/// Notes the main view of `window`.
///
/// # Safety
///
/// `cx` is null or the live context of that view's render: the app, then the
/// entity's id.
pub unsafe fn drawn(window: *const c_void, cx: *const c_void) {
   if window.is_null() || cx.is_null() {
      return;
   }
   // SAFETY: as the caller promises.
   let root = unsafe { cx.cast::<EntityId>().byte_add(size_of::<usize>()).read_unaligned() };
   let mut views = views();
   if let Some(held) = views.roots.iter_mut().find(|(held, _)| *held == window.addr()) {
      held.1 = root;
   } else {
      views.roots.push((window.addr(), root));
   }
}

/// The accounts whose lists the other windows show.
pub fn elsewhere() -> Vec<u64> {
   let views = views();
   views.others.iter().map(|(_, view)| view.servers.account()).filter(|&user| user != 0).collect()
}

/// Looks for closed windows until only one is left.
fn look() {
   if LOOKING.swap(true, Ordering::AcqRel) {
      return;
   }
   let spawned = std::thread::Builder::new().name("sunbird-windows".to_owned()).spawn(|| {
      while !views().others.is_empty() {
         std::thread::sleep(LOOK);
         redraw::with_app(Box::new(forget_closed));
      }
      LOOKING.store(false, Ordering::Release);
   });
   if let Err(err) = spawned {
      log::warn!("server list: {err}, closed windows keep their accounts");
   }
}

/// Forgets the windows whose main view is gone.
fn forget_closed(app: *mut c_void) {
   let mut views = views();
   // SAFETY: the live App of an update on the UI thread.
   let closed: Vec<usize> = views
      .roots
      .extract_if(.., |(_, root)| !unsafe { redraw::is_entity_live(app, root) })
      .map(|(window, _)| window)
      .collect();
   if closed.is_empty() {
      return;
   }
   views.others.retain(|(window, _)| !closed.contains(window));
   drop(views);
   log::info!("server list: closed windows: {}", closed.len());
   server_list::invalidate();
}

/// The window the modules hold the state of, 0 before any.
pub fn current() -> usize {
   views().current
}
