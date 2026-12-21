//! Switches to another signed-in account from Sunbird, through the switch the
//! account switcher's event reaches, and opens one of its servers.
//!
//! The switch needs the app's own context, so a request waits for the app's
//! next render and runs there. Each account keeps its own workspace, and right
//! after a switch Discord restores where the new one was, a place and then its
//! channel. Sunbird opens the server in that restore's place, with the
//! workspace's own select, so the first frame on the account already shows it.

use std::{
   ffi::c_void,
   ptr,
   sync::{
      OnceLock,
      atomic::{
         AtomicBool,
         AtomicU64,
         AtomicUsize,
         Ordering,
      },
   },
   time::Duration,
};

use phoenix_hook::image::Image;

type RenderFn = unsafe extern "C" fn(*mut u8, *mut u8, *mut c_void, *mut c_void) -> *mut u8;
type SwitchFn = unsafe extern "C" fn(*mut u8, *const u64, *mut c_void, *mut c_void);
type ClosureSwitchFn =
   unsafe extern "C" fn(*mut u8, *mut u8, *mut u8, *const u64, *mut c_void, *mut c_void);

/// The switch as the app's own function, or as its listener closure.
#[derive(Clone, Copy)]
enum Switch {
   Plain(SwitchFn),
   Closure(ClosureSwitchFn),
}
type SelectFn = unsafe extern "C" fn(*mut u8, u64, *mut c_void) -> usize;
type OpenFn = unsafe extern "C" fn(*mut u8, u64, u64, usize, *mut c_void) -> usize;

/// The event's tag for switching to a signed-in account.
const SWITCH_TAG: u64 = 1;
/// The source byte the account switcher sends, which only analytics read.
const SOURCE: u64 = 0;
/// How long a server waits for the restore before opening by link.
const FALL_BACK: Duration = Duration::from_millis(500);

static RENDER: OnceLock<RenderFn> = OnceLock::new();
static SWITCH: OnceLock<Switch> = OnceLock::new();
static SELECT_GUILD: OnceLock<SelectFn> = OnceLock::new();
static SELECT_CHANNEL: OnceLock<SelectFn> = OnceLock::new();
static OPEN: OnceLock<OpenFn> = OnceLock::new();
/// The user to switch to at the next render, or 0.
static PENDING: AtomicU64 = AtomicU64::new(0);
/// The server to open once switched, or 0.
static GUILD: AtomicU64 = AtomicU64::new(0);
/// The server to open in the restore's place, or 0.
static RESTORING: AtomicU64 = AtomicU64::new(0);
/// The workspace whose restored channel is skipped, or 0.
static SKIP_CHANNEL: AtomicUsize = AtomicUsize::new(0);
/// Set while the select runs, so its own opens go through.
static SELECTING: AtomicBool = AtomicBool::new(false);

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::APP_SWITCH.get(ix) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("app switch: {err}, other accounts' servers can't be opened");
         return;
      },
   };
   // SAFETY: runs before Discord's threads, and `render` has the app render's
   // ABI with the return slot first.
   let Some(original) = (unsafe {
      crate::hook_sret::<RenderFn>(image, found.render, render as *const () as usize, "app render")
   }) else {
      return;
   };
   let _ = RENDER.set(original);
   // SAFETY: the locator found the switch, which takes the app, its event, the
   // window and the app's context, after the closure and before the emitter
   // in its closure form.
   let switch = unsafe {
      if found.closure {
         Switch::Closure(std::mem::transmute::<usize, ClosureSwitchFn>(found.switch))
      } else {
         Switch::Plain(std::mem::transmute::<usize, SwitchFn>(found.switch))
      }
   };
   let _ = SWITCH.set(switch);
   // SAFETY: as above, and the detours take the open's and the channel
   // select's arguments.
   let hooked = unsafe {
      (
         crate::hook_sret::<OpenFn>(image, found.open, open as *const () as usize, "workspace open"),
         crate::hook_sret::<SelectFn>(
            image,
            found.select_channel,
            select_channel as *const () as usize,
            "channel select",
         ),
      )
   };
   if let (Some(open), Some(channel)) = hooked {
      let _ = OPEN.set(open);
      let _ = SELECT_CHANNEL.set(channel);
      // SAFETY: the locator found the server select, which takes the
      // workspace, the server and the workspace's context.
      let _ = SELECT_GUILD.set(unsafe { std::mem::transmute::<usize, SelectFn>(found.select_guild) });
   }
   log::info!("app switch: hooked the app render @ {:#x}", found.render);
}

/// Switches to `user` at the app's next render, which a redraw brings, then
/// opens `guild` when it isn't 0.
pub fn request(user: u64, guild: u64) -> bool {
   if user == 0 || SWITCH.get().is_none() {
      return false;
   }
   GUILD.store(guild, Ordering::Release);
   PENDING.store(user, Ordering::Release);
   crate::accessories::invalidate_discord_windows();
   true
}

extern "C" fn render(out: *mut u8, app: *mut u8, window: *mut c_void, cx: *mut c_void) -> *mut u8 {
   let user = PENDING.swap(0, Ordering::AcqRel);
   if user != 0
      && let Some(&switch) = SWITCH.get()
   {
      log::info!("app switch: switching to {user}");
      let guild = GUILD.swap(0, Ordering::AcqRel);
      if guild != 0 {
         if SELECT_GUILD.get().is_some() {
            RESTORING.store(guild, Ordering::Release);
         }
         fall_back(guild);
      }
      let event = [SWITCH_TAG | SOURCE << 8, user];
      // SAFETY: the render hands its live app, window and context, which the
      // switch takes as the switcher's event hands them.
      // The closure form reads neither the closure nor the emitter.
      unsafe {
         match switch {
            Switch::Plain(switch) => switch(app, event.as_ptr(), window, cx),
            Switch::Closure(switch) => {
               switch(ptr::null_mut(), app, ptr::null_mut(), event.as_ptr(), window, cx);
            },
         }
      }
   }
   // SAFETY: the trampoline runs the original render with its arguments.
   unsafe { RENDER.wait()(out, app, window, cx) }
}

/// Opens `guild` the slow way when no restore took it in time, and stops
/// skipping a restored channel that never came.
fn fall_back(guild: u64) {
   std::thread::spawn(move || {
      std::thread::sleep(FALL_BACK);
      SKIP_CHANNEL.store(0, Ordering::Release);
      let missed = SELECT_GUILD.get().is_none()
         || RESTORING.compare_exchange(guild, 0, Ordering::AcqRel, Ordering::Acquire).is_ok();
      if missed {
         log::info!("app switch: no restore after the switch");
         crate::open_guild(guild);
      }
   });
}

/// The restore's place: the server opens there instead, through the
/// workspace's own select.
unsafe extern "C" fn open(
   workspace: *mut u8,
   kind: u64,
   id: u64,
   flag: usize,
   cx: *mut c_void,
) -> usize {
   // The jump is written just before `OPEN` is set, all before Discord runs.
   let original = *OPEN.wait();
   if !SELECTING.load(Ordering::Acquire)
      && let Some(select) = SELECT_GUILD.get()
   {
      let guild = RESTORING.swap(0, Ordering::AcqRel);
      if guild != 0 {
         log::info!("app switch: opening {guild}");
         SELECTING.store(true, Ordering::Release);
         // SAFETY: the open hands its live workspace and context, which the
         // select takes as a press on a server hands them.
         let opened = unsafe { select(workspace, guild, cx) };
         SELECTING.store(false, Ordering::Release);
         SKIP_CHANNEL.store(workspace.addr(), Ordering::Release);
         return opened;
      }
   }
   // SAFETY: the trampoline runs the original open with its arguments.
   unsafe { original(workspace, kind, id, flag, cx) }
}

/// Skips the restore's channel on the workspace the server opened on.
unsafe extern "C" fn select_channel(workspace: *mut u8, channel: u64, cx: *mut c_void) -> usize {
   // The jump is written just before `SELECT_CHANNEL` is set, all before
   // Discord runs.
   let original = *SELECT_CHANNEL.wait();
   if SKIP_CHANNEL
      .compare_exchange(workspace.addr(), 0, Ordering::AcqRel, Ordering::Acquire)
      .is_ok()
   {
      return 0;
   }
   // SAFETY: the trampoline runs the original select with its arguments.
   unsafe { original(workspace, channel, cx) }
}
