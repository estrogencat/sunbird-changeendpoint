//! Each account's pings in the account switcher, for
//! `phoenix.ui.showAccountPings`.
//!
//! Every list of accounts formats an account's `#discriminator` with one
//! helper, and its calls are pointed at a detour that adds the account's
//! mention count after it. The counts come from each account's own store, read
//! through the account records the app keeps in a global and added up by what
//! the app badge counts with.

use std::{
   ffi::c_void,
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicBool,
         AtomicUsize,
         Ordering,
      },
   },
   time::{
      Duration,
      Instant,
      SystemTime,
   },
};

use phoenix_hook::{
   image::Image,
   x86::{
      self,
      Abi,
   },
};
use phoenix_sigs::{
   locate::accounts::{
      ACCOUNT_KEY,
      AccountPings,
      RECORD_CLIENT,
      record_index,
      RECORD_USER,
   },
};

use crate::gpui;

/// `fn(out: &mut Option<String>, account: &Account, hide: bool) -> out`.
type TagFn = unsafe extern "C" fn(*mut [usize; 3], *const u8, u8) -> *mut [usize; 3];
type ReadFn = unsafe extern "C" fn(*mut Guard, *const u8, usize) -> *mut Guard;
type ReleaseFn = unsafe extern "C" fn(*mut Guard);
/// `u32 fn(&Store, now)`, with the time in unix milliseconds.
type MentionsFn = unsafe extern "C" fn(*const u8, u64) -> u32;
type GlobalFn = unsafe extern "C" fn(*const c_void) -> *const u8;

/// Room for the store guard, which is four words.
type Guard = [usize; 8];

/// More accounts than this means the records moved.
const MOST_ACCOUNTS: usize = 64;
/// Longer discriminators than this mean the account moved.
const MOST_DISCRIM: usize = 64;
/// Counts are read again once they are this old.
const FRESH: Duration = Duration::from_secs(1);
/// The guard's store pointer leads it by this much.
const STORE_HEADER: usize = 0x10;
/// Sane strong counts of the client and store `Arc`s stay below this.
const MOST_REFS: usize = 1 << 24;

static FOUND: OnceLock<AccountPings> = OnceLock::new();
static TAG: OnceLock<TagFn> = OnceLock::new();
static HOLDERS: Mutex<usize> = Mutex::new(0);
static SHOWN: AtomicBool = AtomicBool::new(false);
/// The `&mut App` the last workspace drew with.
static APP: AtomicUsize = AtomicUsize::new(0);
static COUNTS: Mutex<Option<(Instant, Vec<Counted>)>> = Mutex::new(None);

#[derive(Clone, Copy)]
struct Counted {
   user:     u64,
   index:    u64,
   mentions: u32,
}

/// Points the discriminator helper's calls at [`tag_detour`] from
/// [`crate::prepare`], before Discord's threads run.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = match crate::located::ACCOUNT_PINGS.get(ix) {
      Ok(found) => found,
      Err(err) => {
         log::warn!("account pings: {err}, the switcher stays as it is");
         return;
      },
   };
   let mut hooked = 0;
   for &(site, inline) in &found.sites {
      let island = inline_arg(Abi::of(image), u32::from(inline));
      // SAFETY: runs before Discord's threads; the island only sets the fourth
      // argument register, which the three-argument helper doesn't read.
      match unsafe { image.hook_call(site, &island, tag_detour as *const () as usize) } {
         Ok(target) if target == found.tag => {
            // SAFETY: `target` is the helper itself, with `TagFn`'s arguments.
            let _ = TAG.set(unsafe { std::mem::transmute::<usize, TagFn>(target) });
            hooked += 1;
         },
         Ok(target) => log::warn!("account pings: the call at {site:#x} went to {target:#x}"),
         Err(err) => log::warn!("account pings: hooking {site:#x} failed: {err}"),
      }
   }
   if hooked > 0 {
      log::info!("account pings: hooked {hooked} account lists");
      let _ = FOUND.set(found);
   }
}

/// `mov` of `value` into the fourth argument register.
fn inline_arg(abi: Abi, value: u32) -> Vec<u8> {
   let mut code = match abi {
      Abi::Win64 => vec![0x41, 0xB9],
      Abi::SysV => vec![0xB9],
   };
   code.extend(value.to_le_bytes());
   code
}

pub fn ready() -> bool {
   FOUND.get().is_some() && TAG.get().is_some()
}

/// Shows the pings until the matching `show(false)`. False when this build's
/// switcher was not found.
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

/// Notes the app a workspace draws with, from `Workspace::render_overlays`.
///
/// # Safety
///
/// `cx` is null or a live `Context`, which opens with `&mut App`.
pub unsafe fn note_app(cx: *const c_void) {
   if !ready() || cx.is_null() {
      return;
   }
   // SAFETY: forwarded from the caller.
   let app = unsafe { cx.cast::<usize>().read_unaligned() };
   APP.store(app, Ordering::Release);
}

unsafe extern "C" fn tag_detour(
   out: *mut [usize; 3],
   account: *const u8,
   hide: u8,
   inline: usize,
) -> *mut [usize; 3] {
   let Some(&tag) = TAG.get() else {
      return out;
   };
   if SHOWN.load(Ordering::Acquire) && hide == 0 && !out.is_null() && !account.is_null() {
      // SAFETY: `account` is the row's account the helper was handed.
      let text = std::panic::catch_unwind(|| unsafe { text(account, inline != 0) });
      if let Ok(Some(text)) = text
         && let Some(ptr) = gpui::host_alloc(text.len().max(1), 1)
      {
         // SAFETY: `ptr` holds `text.len()` bytes from Discord's allocator,
         // which frees the `String` written to `out` as it frees its own.
         unsafe {
            ptr.copy_from_nonoverlapping(text.as_ptr(), text.len());
            out.write([text.len(), ptr.addr(), text.len()]);
         }
         return out;
      }
   }
   // SAFETY: forwards the helper's own arguments.
   unsafe { tag(out, account, hide) }
}

/// The row's tag with the account's pings after it, or nothing when it has
/// none.
///
/// # Safety
///
/// `account` is a live switcher account.
unsafe fn text(account: *const u8, inline: bool) -> Option<String> {
   let found = FOUND.get()?;
   // SAFETY: forwarded from the caller, read at the decoded offsets.
   let key = unsafe { read::<u64>(account.add(ACCOUNT_KEY)) };
   let mentions = counts()
      .into_iter()
      .find(|counted| counted.index == key || counted.user == key)?
      .mentions;
   if mentions == 0 {
      return None;
   }
   let pings = if mentions == 1 {
      "1 ping".to_owned()
   } else {
      format!("{mentions} pings")
   };
   // SAFETY: as above.
   let discrim = unsafe { discrim(account.add(found.discrim)) };
   Some(match (discrim, inline) {
      (Some(discrim), _) => format!("#{discrim} · {pings}"),
      (None, true) => format!(" · {pings}"),
      (None, false) => pings,
   })
}

/// The discriminator the helper would show, which it leaves out when it is
/// `"0"`.
///
/// # Safety
///
/// `at` is a live `Option<String>`.
unsafe fn discrim(at: *const u8) -> Option<String> {
   // SAFETY: forwarded from the caller.
   let (cap, ptr, len) = unsafe {
      (
         read::<usize>(at),
         read::<usize>(at.add(8)),
         read::<usize>(at.add(16)),
      )
   };
   if cap == usize::MAX || len == 0 || len > MOST_DISCRIM {
      return None;
   }
   let text = String::from_utf8(x86::read_memory(ptr, len)?).ok()?;
   (text != "0").then_some(text)
}

/// Every signed-in account's mentions, read at most once a [`FRESH`].
fn counts() -> Vec<Counted> {
   let mut cache = COUNTS.lock().unwrap_or_else(PoisonError::into_inner);
   if let Some((at, counts)) = cache.as_ref()
      && at.elapsed() < FRESH
   {
      return counts.clone();
   }
   let counts = read_counts().unwrap_or_default();
   *cache = Some((Instant::now(), counts.clone()));
   counts
}

fn read_counts() -> Option<Vec<Counted>> {
   let found = FOUND.get()?;
   let app = APP.load(Ordering::Acquire);
   if app == 0 {
      return None;
   }
   // SAFETY: the global lookup, `Option<&Global> fn(&App)`, with the app the
   // workspace last drew with.
   let global = unsafe {
      std::mem::transmute::<usize, GlobalFn>(found.global)(std::ptr::with_exposed_provenance(app))
   };
   if global.is_null() {
      return None;
   }
   // SAFETY: the global's `Vec` of records at the decoded offset.
   let (records, len) = unsafe {
      (
         read::<*const u8>(global.add(found.records + 8)),
         read::<usize>(global.add(found.records + 16)),
      )
   };
   if !aligned(records) || len > MOST_ACCOUNTS {
      return None;
   }
   Some(
      (0..len)
         .filter_map(|record| {
            // SAFETY: each record of the `Vec`, its client checked first.
            unsafe { count(found, records.add(record * found.record_size)) }
         })
         .collect(),
   )
}

/// One account's mentions, read through its record's client.
///
/// # Safety
///
/// `record` is a live account record.
unsafe fn count(found: &AccountPings, record: *const u8) -> Option<Counted> {
   // SAFETY: forwarded from the caller, read at the decoded offsets.
   let (user, index, client) = unsafe {
      (
         read::<u64>(record.add(RECORD_USER)),
         read::<u64>(record.add(record_index(found.record_size))),
         record.add(RECORD_CLIENT),
      )
   };
   // SAFETY: the client pointer the record holds.
   let arc = unsafe { read::<usize>(client) };
   let store = live_arc(arc)
      .then(|| word(arc + found.store_field))
      .flatten()?;
   if !live_arc(store) {
      return None;
   }
   let now = SystemTime::now()
      .duration_since(SystemTime::UNIX_EPOCH)
      .ok()
      .and_then(|now| u64::try_from(now.as_millis()).ok())?;
   let mut guard: Guard = [0; 8];
   // SAFETY: `read_store`, `release` and `mentions` have the ABIs decoded
   // from their other callers, which hand them a pointer to a client like the
   // record's and the store behind the guard.
   let mentions = unsafe {
      std::mem::transmute::<usize, ReadFn>(found.read_store)(&raw mut guard, client, found.location);
      let mentions = (guard[0] != 0).then(|| {
         std::mem::transmute::<usize, MentionsFn>(found.mentions)(
            std::ptr::with_exposed_provenance(guard[0] + STORE_HEADER),
            now,
         )
      });
      std::mem::transmute::<usize, ReleaseFn>(found.release)(&raw mut guard);
      mentions
   }?;
   Some(Counted {
      user,
      index,
      mentions,
   })
}

/// Whether `arc` points at a readable `Arc` with a sane strong count.
fn live_arc(arc: usize) -> bool {
   arc != 0 && arc.is_multiple_of(8) && word(arc).is_some_and(|strong| (1..MOST_REFS).contains(&strong))
}

fn word(at: usize) -> Option<usize> {
   let bytes = x86::read_memory(at, 8)?;
   Some(usize::from_le_bytes(bytes.try_into().ok()?))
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
