//! Switches to another signed-in account from Sunbird, through the switch the
//! account switcher's event reaches, and opens one of its servers or DMs.
//!
//! The switch needs the app's own context, so a request waits for the app's
//! next render and runs there. Each account keeps its own workspace, and right
//! after a switch Discord restores where the new one was, a place and then its
//! channel. Sunbird opens its own place instead, with the workspace's own
//! selects, so the first frame on the account already shows it. An account last
//! on the friends list restores nothing, so there the place opens once its
//! workspace is drawn.

use std::{
   ffi::c_void,
   ptr,
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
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
/// Discord's kind of place for Home, which DMs are in.
const HOME_KIND: u64 = 0;
/// How long a place waits for the account before opening by link.
const FALL_BACK: Duration = Duration::from_millis(500);

static RENDER: OnceLock<RenderFn> = OnceLock::new();
static SWITCH: OnceLock<Switch> = OnceLock::new();
static SELECT_GUILD: OnceLock<SelectFn> = OnceLock::new();
static SELECT_CHANNEL: OnceLock<SelectFn> = OnceLock::new();
static OPEN: OnceLock<OpenFn> = OnceLock::new();
/// The user to switch to at the next render, or 0.
static PENDING: AtomicU64 = AtomicU64::new(0);
/// The window to switch in, or 0 for whichever draws next.
static PENDING_IN: AtomicUsize = AtomicUsize::new(0);
/// What to open once switched.
static WANTED: Mutex<Option<Place>> = Mutex::new(None);
/// The switch whose place has not been settled yet.
static ARRIVING: Mutex<Option<Arriving>> = Mutex::new(None);
/// The workspace a select ran on last and its entity, and whether the drawn
/// one's address was right for it, so it can be told from its first frame.
static SELECTED: Mutex<Option<(usize, usize)>> = Mutex::new(None);
static DRAWN_RIGHT: AtomicBool = AtomicBool::new(false);
/// The workspace whose restored channel is skipped, or 0.
static SKIP_CHANNEL: AtomicUsize = AtomicUsize::new(0);
/// Set while the select runs, so its own opens go through.
static SELECTING: AtomicBool = AtomicBool::new(false);

/// A place on another account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
   Guild(u64),
   Dm(u64),
}

impl Place {
   /// Opens it the slow way, by its link.
   fn follow(self) {
      match self {
         Self::Guild(guild) => crate::open_guild(guild),
         Self::Dm(channel) => crate::open_dm(channel),
      }
   }
}

#[derive(Clone, Copy)]
struct Arriving {
   place:  Place,
   /// The entity of the workspace on screen before the switch.
   from:   usize,
   /// Whether it was opened without waiting for a restore any longer.
   opened: bool,
}

fn arriving() -> std::sync::MutexGuard<'static, Option<Arriving>> {
   ARRIVING.lock().unwrap_or_else(PoisonError::into_inner)
}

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
/// opens `place`.
pub fn request(user: u64, place: Place) -> bool {
   if user == 0 || SWITCH.get().is_none() {
      return false;
   }
   *WANTED.lock().unwrap_or_else(PoisonError::into_inner) = Some(place);
   PENDING_IN.store(crate::rail_views::current(), Ordering::Release);
   PENDING.store(user, Ordering::Release);
   crate::accessories::invalidate_discord_windows();
   true
}

extern "C" fn render(out: *mut u8, app: *mut u8, window: *mut c_void, cx: *mut c_void) -> *mut u8 {
   // SAFETY: the render hands its live context.
   unsafe { crate::rail_views::drawn(window, cx) };
   let here = [0, window.addr()].contains(&PENDING_IN.load(Ordering::Acquire));
   let user = if here { PENDING.swap(0, Ordering::AcqRel) } else { 0 };
   if user != 0
      && let Some(&switch) = SWITCH.get()
   {
      log::info!("app switch: switching to {user}");
      let place = WANTED.lock().unwrap_or_else(PoisonError::into_inner).take();
      if let Some(place) = place {
         *arriving() = Some(Arriving {
            place,
            from: crate::read_state::workspace_entity(),
            opened: false,
         });
         fall_back(place);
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

/// Opens `place` the slow way when nothing did in time, and stops skipping a
/// restored channel that never came.
fn fall_back(place: Place) {
   std::thread::spawn(move || {
      std::thread::sleep(FALL_BACK);
      SKIP_CHANNEL.store(0, Ordering::Release);
      let missed = arriving()
         .take_if(|held| held.place == place)
         .is_some_and(|held| !held.opened);
      if missed {
         log::info!("app switch: the account didn't take its place in time");
         place.follow();
      }
   });
}

/// Opens `place` through the workspace's own selects, and whether they were
/// found.
///
/// # Safety
///
/// `workspace` and `cx` are a live `Workspace` and its context, as a press in
/// it hands them.
unsafe fn go(workspace: *mut u8, place: Place, flag: usize, cx: *mut c_void) -> bool {
   let (Some(&open), Some(&channel), Some(&guild)) =
      (OPEN.get(), SELECT_CHANNEL.get(), SELECT_GUILD.get())
   else {
      return false;
   };
   log::info!("app switch: opening {place:?}");
   SELECTING.store(true, Ordering::Release);
   // SAFETY: as the caller promises. A DM opens the way Discord restores one:
   // Home, which has no id, then its channel.
   unsafe {
      match place {
         Place::Guild(id) => {
            guild(workspace, id, cx);
         },
         Place::Dm(id) => {
            open(workspace, HOME_KIND, 0, flag, cx);
            channel(workspace, id, cx);
         },
      }
   }
   SELECTING.store(false, Ordering::Release);
   true
}

/// The entity `cx`, a workspace's context, is of.
///
/// # Safety
///
/// `cx` is null or a live `Context<Workspace>`: the app, then the entity's id.
const unsafe fn entity_of(cx: *const c_void) -> usize {
   // SAFETY: as the caller promises.
   if cx.is_null() { 0 } else { unsafe { cx.cast::<usize>().add(1).read_unaligned() } }
}

/// Notes a workspace being drawn, and opens the place of a switch to it that
/// restored nothing, once this frame is through.
///
/// # Safety
///
/// `cx` is the live `Context<Workspace>` of the render, and `workspace` what it
/// was given for its workspace, which is only used once a select had the same.
pub unsafe fn drawn(workspace: usize, cx: *const c_void) {
   // SAFETY: as the caller promises.
   let entity = unsafe { entity_of(cx) };
   let selected = *SELECTED.lock().unwrap_or_else(PoisonError::into_inner);
   if let Some((held, address)) = selected
      && held == entity
   {
      let right = address == workspace;
      if DRAWN_RIGHT.swap(right, Ordering::AcqRel) != right {
         log::info!("app switch: a drawn workspace is known by its address: {right}");
      }
   }
   let waits = arriving().is_some_and(|held| !held.opened && held.from != entity);
   if !waits || !DRAWN_RIGHT.load(Ordering::Acquire) {
      return;
   }
   crate::redraw::with_app(Box::new(move |app| {
      // SAFETY: the live App of an update on the UI thread.
      let Some(mut context) = (unsafe { crate::read_state::workspace(app) }) else {
         return;
      };
      if context[1] != entity {
         return;
      }
      let place = arriving().as_mut().filter(|held| !held.opened).map(|held| {
         held.opened = true;
         held.place
      });
      if let Some(place) = place {
         // SAFETY: the workspace lives, as its context was just made for it,
         // at the address its own render had, and nothing else updates it here.
         unsafe {
            go(ptr::with_exposed_provenance_mut(workspace), place, 0, (&raw mut context).cast());
         }
         crate::accessories::invalidate_discord_windows();
      }
   }));
}

/// Notes where the workspace of `cx` is.
///
/// # Safety
///
/// As [`entity_of`].
unsafe fn selected(workspace: *mut u8, cx: *const c_void) -> usize {
   // SAFETY: as the caller promises.
   let entity = unsafe { entity_of(cx) };
   *SELECTED.lock().unwrap_or_else(PoisonError::into_inner) =
      Some((entity, workspace.expose_provenance()));
   entity
}

/// The restore's place: the wanted one opens there instead.
unsafe extern "C" fn open(
   workspace: *mut u8,
   kind: u64,
   id: u64,
   flag: usize,
   cx: *mut c_void,
) -> usize {
   // The jump is written just before `OPEN` is set, all before Discord runs.
   let original = *OPEN.wait();
   // SAFETY: the open hands its live context.
   unsafe { selected(workspace, cx) };
   if !SELECTING.load(Ordering::Acquire) {
      let arrived = arriving().take();
      // SAFETY: the open hands its live workspace and context.
      if let Some(held) = arrived
         && unsafe { go(workspace, held.place, flag, cx) }
      {
         SKIP_CHANNEL.store(workspace.addr(), Ordering::Release);
         return 0;
      }
   }
   // SAFETY: the trampoline runs the original open with its arguments.
   unsafe { original(workspace, kind, id, flag, cx) }
}

/// Skips the restore's channel on the workspace the wanted place opened on, or
/// opens it there when the channel is all there is to restore, as in a DM.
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
   // SAFETY: the select hands its live context.
   let entity = unsafe { selected(workspace, cx) };
   if !SELECTING.load(Ordering::Acquire) {
      let arrived = arriving().take_if(|held| !held.opened && held.from != entity);
      // SAFETY: the select hands its live workspace and context.
      if let Some(held) = arrived
         && unsafe { go(workspace, held.place, 0, cx) }
      {
         return 0;
      }
   }
   // SAFETY: the trampoline runs the original select with its arguments.
   unsafe { original(workspace, channel, cx) }
}
