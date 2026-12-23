//! The right-click menu of the other accounts' servers and folders, and the
//! rows about accounts in the one of Discord's own servers.
//!
//! It is Discord's server menu, opened the way a right click on one of its
//! own servers opens it. Another account's server gets an id no server has,
//! so the menu's builder, which would act as the account on screen, never
//! runs for it, and only the rows made here are drawn.

use std::{
   ffi::c_void,
   panic,
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
   },
};

use crate::{
   account_servers::{
      self,
      Action,
      Target,
   },
   gpui::{
      self,
      RcFnVtbl,
   },
   modal,
   read_state,
};

/// `fn(&WeakEntity<Workspace>, window, app, &mut Opened)`, Rust ABI.
type OpenFn = unsafe extern "C" fn(*const c_void, *const c_void, *mut c_void, *mut Opened);

/// What the opener takes: the menu's id as a `String`, a word it never
/// reads, where in the window to open, and an `Rc` of the server's id.
#[repr(C)]
struct Opened {
   id:     [u64; 3],
   unread: *const u64,
   at:     *const [f32; 2],
   guild:  *mut c_void,
}

/// The id another account's server is opened with. Discord's are never this
/// small.
const OURS: u64 = 1;
/// The id prefix of the rows made here, short enough to stay inline.
const ROW_ID: &str = "sa-";

static OPEN: OnceLock<OpenFn> = OnceLock::new();
/// What the last menu opened from here is on.
static TARGET: Mutex<Option<Target>> = Mutex::new(None);
/// What each row of the open menu does, by its place among ours.
static ACTIONS: Mutex<Vec<Action>> = Mutex::new(Vec::new());

/// A press on one of our rows, which carries its place.
pub static PRESS_VTBL: RcFnVtbl = RcFnVtbl::for_u64(press as *const c_void);

pub fn install(ix: &crate::located::LazyIndex<'_>) {
   match crate::located::SERVER_MENU_OPENER.get(ix) {
      // SAFETY: the located opener, whose four pointer arguments `OpenFn`
      // spells.
      Ok(open) => drop(OPEN.set(unsafe { std::mem::transmute::<usize, OpenFn>(open) })),
      Err(err) => log::warn!("server menu: {err}, no menu on other accounts' servers"),
   }
}

/// Opens the menu of `target` at `at`.
///
/// # Safety
///
/// `window` and `app` are the live ones of the mouse event being handled.
pub unsafe fn open(target: Target, at: (f32, f32), window: *const c_void, app: *mut c_void) {
   let Some(open) = OPEN.get() else {
      return;
   };
   // SAFETY: the caller's live App, on the UI thread.
   let Some(context) = (unsafe { read_state::workspace(app) }) else {
      return;
   };
   let Some(id) = crate::context_menu::discord_text("sunbird-server-menu") else {
      return;
   };
   let Some(guild) = gpui::alloc_rc_u64(OURS) else {
      return;
   };
   *TARGET.lock().unwrap_or_else(PoisonError::into_inner) = Some(target);
   let at: [f32; 2] = at.into();
   let nothing = 0;
   let mut opened = std::mem::ManuallyDrop::new(Opened {
      id,
      unread: &raw const nothing,
      at: &raw const at,
      guild: guild.cast(),
   });
   // SAFETY: the context's weak workspace follows its App pointer, `window`
   // and `app` are the caller's, and the opener takes `opened`'s string and
   // `Rc`, both on Discord's heap.
   unsafe {
      modal::stop_propagation(app.cast());
      open((&raw const context[1]).cast(), window, app, &raw mut *opened);
   }
}

pub const fn is_ours(guild: u64) -> bool {
   guild == OURS
}

/// The rows of the menu open on `guild`, in groups, by label.
pub fn rows(guild: u64) -> Vec<Vec<String>> {
   let groups = if is_ours(guild) {
      let target = *TARGET.lock().unwrap_or_else(PoisonError::into_inner);
      target.map(account_servers::menu_of).unwrap_or_default()
   } else {
      account_servers::menu_beside(guild)
   };
   let (labels, actions): (Vec<_>, Vec<_>) = groups
      .into_iter()
      .filter(|group| !group.is_empty())
      .map(|group| group.into_iter().unzip::<_, _, Vec<_>, Vec<_>>())
      .unzip();
   *ACTIONS.lock().unwrap_or_else(PoisonError::into_inner) = actions.concat();
   labels
}

/// The id of the row at `at` among ours.
pub fn row_id(at: usize) -> String {
   format!("{ROW_ID}{at}")
}

/// Which of our rows `id` is.
pub fn row_at(id: &str) -> Option<u64> {
   id.strip_prefix(ROW_ID)?.parse().ok()
}

unsafe extern "C" fn press(
   data: *const u64,
   _event: *const c_void,
   window: *mut c_void,
   _app: *mut c_void,
) {
   if data.is_null() {
      return;
   }
   crate::rail_views::enter(window);
   // SAFETY: `data` is the row's place in its `Rc`.
   let at = unsafe { data.read_unaligned() };
   let _ = panic::catch_unwind(|| {
      let action = usize::try_from(at).ok().and_then(|at| {
         ACTIONS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(at)
            .copied()
      });
      if let Some(action) = action {
         account_servers::act(action);
      }
   });
}

#[cfg(test)]
mod tests {
   use super::{
      row_at,
      row_id,
   };

   #[test]
   fn knows_its_own_rows() {
      assert_eq!(row_at(&row_id(12)), Some(12));
      assert_eq!(row_at("sb-12"), None);
      assert_eq!(row_at("mark-guild-read"), None);
   }
}
