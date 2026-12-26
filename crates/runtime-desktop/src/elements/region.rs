//! `app-region`: a container that moves Discord's window when pressed, and one
//! inside it that keeps its presses. Each gets a mouse-down listener as it is
//! laid out. GPUI hands a press to the innermost container first, so the first
//! of them under the pointer decides.

use std::{
   cell::Cell,
   ffi::c_void,
};

use phoenix_themes::elements::props::Region;

use crate::{
   double_click::{
      BUTTON,
      LEFT,
      click_count,
   },
   gpui::RcFnVtbl,
   modal::{
      PHASE_BUBBLE,
      PHASE_CAPTURE,
      hovered,
      listen_mouse_down_at,
   },
   os::{
      DesktopOs,
      Os,
   },
};

static DRAG: RcFnVtbl = RcFnVtbl::zst(press_drag as *const c_void);
static NO_DRAG: RcFnVtbl = RcFnVtbl::zst(press_no_drag as *const c_void);

thread_local! {
   /// Whether a region already took the press being dispatched.
   static TAKEN: Cell<bool> = const { Cell::new(false) };
}

/// Makes a container `region`. It is built again each frame, so the listener
/// is added once per build of it.
///
/// # Safety
/// `interactivity` is the live `Interactivity` of a `Div` being laid out.
pub unsafe fn listen(interactivity: *mut u8, region: Region) {
   let vtbl = match region {
      Region::Drag => &DRAG,
      Region::NoDrag => &NO_DRAG,
   };
   // SAFETY: the caller's, with a zero-sized listener.
   unsafe { listen_mouse_down_at(interactivity, std::ptr::dangling_mut(), vtbl) };
}

/// `(self, &MouseDownEvent, phase, &Hitbox, &mut Window, &mut App)`.
unsafe fn press_drag(
   _data: *const u8,
   event: *const c_void,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   _app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| {
      if takes(phase, hitbox, window)
         && !event.is_null()
         // SAFETY: GPUI passes the live `MouseDownEvent`.
         && unsafe { event.cast::<u8>().add(BUTTON).read() } == LEFT
      {
         Os::move_window(click_count(event) == 2);
      }
   });
}

/// As [`press_drag`], for a container that keeps the press.
unsafe fn press_no_drag(
   _data: *const u8,
   _event: *const c_void,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   _app: *mut u8,
) {
   let _ = std::panic::catch_unwind(|| takes(phase, hitbox, window));
}

/// Whether the region with `hitbox` is the innermost one under the press. The
/// capture phase reaches every region before the first of them can take it.
fn takes(phase: u8, hitbox: *const c_void, window: *const c_void) -> bool {
   if phase == PHASE_CAPTURE {
      TAKEN.set(false);
   }
   phase == PHASE_BUBBLE && hovered(hitbox, window) && !TAKEN.replace(true)
}
