//! Dispatches Discord's own GPUI unit actions by name, the ones its keymap
//! binds keystrokes to, read off its action registry with their own vtables
//! ([`phoenix_sigs::locate::gpui_action::actions`]).
//!
//! The main window gets each action the way `App::dispatch_action` hands one
//! to the active window, through `Window::dispatch_action`, which runs it on
//! the focused element once the window's update ends. That needs the live
//! `&mut Window`, so a dispatch waits for the main window's next overlay
//! render, which it asks for. Going through the active window instead would
//! miss a window that has no keyboard focus, as on a compositor without a
//! keyboard.

use std::{
   ffi::c_void,
   mem,
   ptr::{
      self,
      NonNull,
   },
   sync::{
      Mutex,
      MutexGuard,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicU64,
         Ordering,
      },
      mpsc,
   },
   time::Duration,
};

use phoenix_runtime::discord::DiscordError;
use phoenix_sigs::locate::gpui_action::Actions;

/// `Window::dispatch_action(&mut Window, Box<dyn Action>, &mut App)`: the
/// Window, the box's data and vtable, then the App, which every desktop ABI
/// passes in the registers Discord's Rust ABI does.
type DispatchFn = unsafe extern "C" fn(
   window: *mut c_void,
   data: *mut c_void,
   vtable: *const c_void,
   app: *mut c_void,
);

static ACTIONS: OnceLock<(Actions, DispatchFn)> = OnceLock::new();

/// An action waiting for the main window's next overlay render.
struct Pending {
   id:     u64,
   vtable: usize,
   done:   mpsc::Sender<()>,
}

static PENDING: Mutex<Vec<Pending>> = Mutex::new(Vec::new());
static NEXT: AtomicU64 = AtomicU64::new(0);

/// How long a dispatch waits for the main window to render.
const WAIT: Duration = Duration::from_secs(5);
/// How long it waits on a targeted redraw before redrawing every window.
const NUDGE: Duration = Duration::from_millis(500);

pub fn install(ix: &crate::located::LazyIndex<'_>) {
   match crate::located::GPUI_ACTIONS.get(ix) {
      Ok(found) => {
         // SAFETY: the located dispatch, whose signature `DispatchFn` spells.
         let dispatch = unsafe { mem::transmute::<usize, DispatchFn>(found.dispatch) };
         log::info!("gpui actions: {found}");
         let _ = ACTIONS.set((found, dispatch));
      },
      Err(err) => log::warn!("gpui actions: {err}"),
   }
}

/// Every unit action Discord registers, by name.
pub fn names() -> Vec<&'static str> {
   ACTIONS.get().map_or_else(Vec::new, |(actions, _)| {
      actions
         .units
         .iter()
         .map(|unit| unit.name.as_str())
         .collect()
   })
}

fn pending() -> MutexGuard<'static, Vec<Pending>> {
   PENDING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Hands the main window the unit action `name` and returns once it has it.
/// Its handlers run when the window's update ends.
pub fn dispatch(name: &str) -> Result<(), DiscordError> {
   let (actions, _) = ACTIONS.get().ok_or(DiscordError::NotInBuild {
      what: "GPUI's action dispatch",
   })?;
   let vtable = actions
      .unit(name)
      .ok_or(DiscordError::NotInBuild {
         what: "a unit action by that name",
      })?
      .vtable;
   let id = NEXT.fetch_add(1, Ordering::Relaxed);
   let (done, taken) = mpsc::channel();
   pending().push(Pending { id, vtable, done });
   // macOS has drawn no overlay after the targeted redraw while the
   // shortcuts dialog was open, so a whole-window redraw follows.
   let asked = crate::redraw::invalidate(&[crate::redraw::Target::Overlays]);
   if asked && taken.recv_timeout(NUDGE).is_ok() {
      return Ok(());
   }
   crate::accessories::invalidate_discord_windows();
   if taken.recv_timeout(WAIT).is_ok() {
      return Ok(());
   }
   pending().retain(|waiting| waiting.id != id);
   Err(DiscordError::NoWindow)
}

/// Hands the main window the actions waiting for it.
///
/// # Safety
///
/// `window` and `app` are the main window's live `&mut Window` and `&mut App`
/// in its overlay render, on GPUI's UI thread.
pub unsafe fn deliver(window: *mut c_void, app: *mut c_void) {
   let Some(&(_, dispatch)) = ACTIONS.get() else {
      return;
   };
   if window.is_null() || app.is_null() {
      return;
   }
   let waiting = mem::take(&mut *pending());
   for Pending { vtable, done, .. } in waiting {
      // SAFETY: the caller's live Window and App. A unit's box is a dangling
      // pointer and its vtable, which reports size 0, so the window owns and
      // later drops a box that holds no allocation.
      unsafe {
         dispatch(
            window,
            NonNull::<u8>::dangling().as_ptr().cast(),
            ptr::with_exposed_provenance(vtable),
            app,
         );
      }
      let _ = done.send(());
   }
}
