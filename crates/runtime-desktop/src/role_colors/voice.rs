//! People in voice, under their channel in the channel list.

use std::{
   ffi::c_void,
   sync::OnceLock,
};

use phoenix_hook::image::Image;
#[cfg(x86_desktop)] use phoenix_hook::image::PageProtection;
use phoenix_runtime::RoleColorPlace;
#[cfg(x86_desktop)]
use phoenix_sigs::locate::{
   Frame,
   role_colors::VoiceView,
};
use phoenix_sigs::locate::role_colors::{
   self,
   VoiceName,
};

/// What the row picks the color of a name's box by, as far as it is read.
#[repr(C)]
struct State {
   colored: *const bool,
   color:   *const u32,
}

type PickColor = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut State) -> *mut c_void;

static HOOK: OnceLock<(VoiceName, PickColor)> = OnceLock::new();

#[cfg(x86_desktop)]
type MakeView =
   unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut u8, *mut u8) -> *mut c_void;

#[cfg(x86_desktop)]
static VIEW: OnceLock<(VoiceView, MakeView)> = OnceLock::new();

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   // The view locator rules out the original row by its call target.
   // Resolve both before installing either hook changes those calls.
   let row = crate::located::get("role_colors::voice_name", || role_colors::voice_name(ix));
   #[cfg(x86_desktop)]
   install_view(image, ix);
   match row {
      Ok(found) => install_pick(image, found),
      Err(err) => log::warn!("role colors: {err}, voice row unavailable"),
   }
   #[cfg(x86_desktop)]
   retry_permissions();
}

/// The locator gives the row's slots from its state, so the state stands in
/// for the frame.
#[cfg(target_arch = "aarch64")]
fn install_pick(image: &Image<'static>, found: VoiceName) {
   unsafe extern "C" fn pick(
      out: *mut c_void,
      node: *mut c_void,
      state: *mut State,
   ) -> *mut c_void {
      // SAFETY: the call's own arguments.
      unsafe { pick_detour(out, node, state, state.cast()) }
   }

   // SAFETY: runs before Discord's threads; the detour has the call's ABI,
   // whose arguments the locator checked.
   let orig = unsafe {
      super::hook_sret_call::<PickColor>(
         image,
         found.site,
         pick as *const () as usize,
         "role colors: voice users",
      )
   };
   if let Some(orig) = orig {
      let _ = HOOK.set((found, orig));
      log::info!("role colors: hooked voice users @ {:#x}", found.site);
   }
}

#[cfg(x86_desktop)]
fn install_pick(image: &Image<'static>, found: VoiceName) {
   let abi = phoenix_hook::x86::Abi::of(image);
   let island = Frame::of(abi).island(abi.arg(3));
   // SAFETY: runs before Discord's threads; the island only sets the fourth
   // argument register, which the three-argument call does not read.
   match unsafe {
      image.hook_call_tracked(
         found.site,
         &island,
         pick_detour as *const () as usize,
         &mut pending_pages(),
      )
   } {
      Ok(orig) => {
         // SAFETY: the call's own target, whose arguments the locator checked.
         let orig = unsafe { std::mem::transmute::<usize, PickColor>(orig) };
         let _ = HOOK.set((found, orig));
         log::info!("role colors: hooked voice users @ {:#x}", found.site);
      },
      Err(err) => log::warn!("role colors: voice user hook failed: {err}"),
   }
}

/// Newer builds draw the name in a view of its own, and older ones in the row
/// [`install_pick`] hooks. The view is drawn again only when the color it picks
/// changes, so its colors change before it is made.
#[cfg(x86_desktop)]
fn install_view(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::get("role_colors::voice_view", || role_colors::voice_view(ix))
   {
      Ok(Some(found)) => found,
      Ok(None) => return,
      Err(err) => {
         log::warn!("role colors: {err}, voice view unavailable");
         return;
      },
   };
   // SAFETY: runs before Discord's threads; the detour has the call's ABI,
   // whose arguments the locator checked.
   match unsafe {
      image.hook_call_tracked(
         found.site,
         &[],
         view_detour as *const () as usize,
         &mut pending_pages(),
      )
   } {
      Ok(orig) => {
         // SAFETY: the call's own target, whose arguments the locator checked.
         let orig = unsafe { std::mem::transmute::<usize, MakeView>(orig) };
         let _ = VIEW.set((found, orig));
         log::info!("role colors: hooked voice user view @ {:#x}", found.site);
      },
      Err(err) => log::warn!("role colors: voice user view hook failed: {err}"),
   }
}

// Calls stay installed for the life of the main image. Keep every failed
// restore, even when a call straddles two pages. Never repeat the write.
#[cfg(x86_desktop)]
fn pending_pages() -> std::sync::MutexGuard<'static, Vec<PageProtection>> {
   static PENDING: std::sync::Mutex<Vec<PageProtection>> = std::sync::Mutex::new(Vec::new());
   PENDING.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(x86_desktop)]
fn retry_pages<T>(pages: &mut Vec<T>, mut restore: impl FnMut(&T) -> bool) -> bool {
   pages.retain(|page| !restore(page));
   pages.is_empty()
}

#[cfg(x86_desktop)]
fn restored() -> bool {
   // SAFETY: both call sites belong to the process-lifetime main executable.
   retry_pages(&mut pending_pages(), |page| unsafe { page.retry() }.is_ok())
}

#[cfg(x86_desktop)]
fn retry_permissions() {
   use std::sync::atomic::{AtomicBool, Ordering};
   static RUNNING: AtomicBool = AtomicBool::new(false);

   if pending_pages().is_empty() || RUNNING.swap(true, Ordering::AcqRel) {
      return;
   }
   if restored() {
      RUNNING.store(false, Ordering::Release);
      return;
   }
   log::warn!("role colors: voice hook page permissions pending");
   if let Err(err) = std::thread::Builder::new().spawn(|| {
      // Keep trying at a low rate even when no plugin requests coloring.
      for delay in [10, 50, 250, 1000].into_iter().chain(std::iter::repeat(5000)) {
         std::thread::sleep(std::time::Duration::from_millis(delay));
         if restored() {
            RUNNING.store(false, Ordering::Release);
            crate::holds::refresh_role_colors();
            return;
         }
      }
   }) {
      RUNNING.store(false, Ordering::Release);
      log::error!("role colors: could not start permission retries: {err}");
   }
}

#[cfg(all(test, x86_desktop))]
#[test]
fn voice_waits_for_every_page_and_only_retries_failures() {
   let mut pages = vec![1, 2];
   assert!(!retry_pages(&mut pages, |&page| page == 1));
   assert_eq!(pages, [2]);
   assert!(!retry_pages(&mut pages, |_| false));
   assert_eq!(pages, [2]);
   assert!(retry_pages(&mut pages, |_| true));
   assert!(retry_pages(&mut pages, |_| panic!("already restored")));
}

pub fn installed() -> bool {
   #[cfg(x86_desktop)]
   {
      retry_permissions();
      VIEW.get().is_some() || HOOK.get().is_some()
   }
   #[cfg(not(x86_desktop))]
   HOOK.get().is_some()
}

#[cfg(x86_desktop)]
pub fn ready() -> bool {
   pending_pages().is_empty() && (VIEW.get().is_some() || HOOK.get().is_some())
}

#[cfg(x86_desktop)]
unsafe extern "C" fn view_detour(
   out: *mut c_void,
   id: *mut c_void,
   style: *mut c_void,
   look: *mut u8,
   person: *mut u8,
) -> *mut c_void {
   let (found, orig) = VIEW.wait();
   // SAFETY: forward the original arguments unchanged when disabled.
   if !super::shows(RoleColorPlace::VoiceUsers) {
      return unsafe { orig(out, id, style, look, person) };
   }
   // SAFETY: the locator decoded both structs from the row's own stores into
   // its frame, where they stay the row's until the call copies them.
   unsafe {
      let color = person.offset(found.color);
      let user = color.sub(16).cast::<u64>().read_unaligned();
      let guild = color.sub(8).cast::<u64>().read_unaligned();
      if let Some(rgba) = super::member_color(guild, user) {
         color.cast::<u32>().write_unaligned(rgba);
         look
            .offset(found.colors)
            .cast::<[u32; 3]>()
            .write_unaligned([rgba; 3]);
      }
      orig(out, id, style, look, person)
   }
}

unsafe extern "C" fn pick_detour(
   out: *mut c_void,
   node: *mut c_void,
   state: *mut State,
   frame: *mut u8,
) -> *mut c_void {
   static COLORED: bool = true;
   let (found, orig) = HOOK.wait();
   // SAFETY: the locator decoded the slots from the row's own reads of them.
   // The row makes the state for this one call, and reads the color's slot
   // once more, for the name in the box.
   unsafe {
      let slot = |at: isize| frame.offset(at).cast::<u64>().read_unaligned();
      if super::shows(RoleColorPlace::VoiceUsers)
         && slot(found.server) == 1
         && let Some(color) = super::member_color(slot(found.guild), slot(found.user))
      {
         frame
            .offset(found.color)
            .cast::<u32>()
            .write_unaligned(color);
         (*state).colored = &raw const COLORED;
      }
      orig(out, node, state)
   }
}
