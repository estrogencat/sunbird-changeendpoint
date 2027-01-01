//! Holds the account on screen to its own server's limits, for the size of
//! a file and the length of a message. Phoenix picks both by Nitro tier, and
//! caps the files of one message at 500 MiB together.

use std::{
   collections::HashMap,
   ffi::c_void,
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering},
   },
};

use phoenix_hook::image::Image;
use phoenix_runtime::fetch::Request;
use phoenix_sigs::locate::sunbird;
use phoenix_spacebar::{fluxer, theme_perk};

use crate::{
   located::{self, LazyIndex},
   servers::{self, Identity},
};

type PerksFn = unsafe extern "C" fn(out: *mut u8, state: *mut c_void) -> *mut u8;
#[cfg(windows)]
type TotalFn = unsafe extern "C" fn(client: *mut c_void) -> u64;

static ORIGINAL: OnceLock<PerksFn> = OnceLock::new();
#[cfg(windows)]
static TOTAL: OnceLock<TotalFn> = OnceLock::new();
#[cfg(all(x86_desktop, target_os = "linux"))]
static TOTALS: OnceLock<&[AtomicU64; 2]> = OnceLock::new();
/// How many files Phoenix takes for one message. A server only says how large
/// one can be, so all of them may be that large.
const FILES: u64 = 10;
static FUNC: AtomicUsize = AtomicUsize::new(0);
static FIELD: AtomicUsize = AtomicUsize::new(0);
/// The limit for the account on screen in bytes, 0 for Phoenix's own.
static LIMIT: AtomicU64 = AtomicU64::new(0);
/// The same for the length of a message in characters.
static LENGTH: AtomicU32 = AtomicU32::new(0);
/// Where the perks hold that, once it was seen there, or [`UNSEEN`].
static LENGTH_FIELD: AtomicUsize = AtomicUsize::new(UNSEEN);
const UNSEEN: usize = usize::MAX;
/// The lengths Phoenix picks, without and with Nitro.
const LENGTHS: [u32; 2] = [2000, 4000];
/// How far into the perks those can be.
const PERKS: usize = 0x50;
static STARTED: AtomicBool = AtomicBool::new(false);
/// Each server's limit by API, for Fluxer also by who pays, `None` while it is
/// being asked.
static LIMITS: Mutex<Option<HashMap<String, Option<Limits>>>> = Mutex::new(None);

#[derive(Clone, Copy)]
struct Limits {
   file:   u64,
   length: u32,
}

pub fn install(image: &Image<'static>, ix: &LazyIndex<'_>) {
   let found = located::get("sunbird::upload_limit", || sunbird::upload_limit(image, ix));
   let found = match found {
      Ok(found) => found,
      Err(err) => {
         log::warn!("upload limit: {err}, keeping Phoenix's");
         return;
      },
   };
   // SAFETY: runs from `prepare` before Discord's threads, and `detour` takes
   // the perks function's two arguments and returns what it returns.
   let trampoline = match unsafe {
      image.hook_entry(
         found.func,
         detour as *const () as usize,
      )
   } {
      Ok(trampoline) => trampoline,
      Err(err) => {
         log::warn!("upload limit: hook failed: {err}");
         return;
      },
   };
   FIELD.store(found.field, Ordering::Release);
   // SAFETY: the trampoline replays the prologue and jumps back into the
   // function.
   let _ = ORIGINAL.set(unsafe { std::mem::transmute::<usize, PerksFn>(trampoline) });
   FUNC.store(found.func, Ordering::Release);
   log::info!("upload limit: hooked @ {:#x}", found.func);
   if let Err(err) = install_total(image, ix) {
      log::warn!("upload limit: {err}, keeping Phoenix's for all files of a message");
   }
}

#[cfg(windows)]
fn install_total(image: &Image<'static>, ix: &LazyIndex<'_>) -> Result<(), String> {
   for func in located::get("sunbird::upload_totals", || sunbird::upload_total(ix))? {
      // SAFETY: runs from `prepare` before Discord's threads, and `total` takes
      // the function's one argument and returns a `u64` like it.
      let trampoline = unsafe { image.hook_entry(func, total as *const () as usize) }
         .map_err(|err| format!("hook failed: {err}"))?;
      // All of them are the same code, so the first one's answer is every one's.
      // SAFETY: the trampoline replays the prologue and jumps back into the
      // function.
      let _ = TOTAL.set(unsafe { std::mem::transmute::<usize, TotalFn>(trampoline) });
      log::info!("upload limit: hooked the total @ {func:#x}");
   }
   Ok(())
}

#[cfg(windows)]
unsafe extern "C" fn total(client: *mut c_void) -> u64 {
   match LIMIT.load(Ordering::Acquire) {
      // SAFETY: forwards the argument to the original.
      0 => unsafe { TOTAL.wait()(client) },
      limit => limit.saturating_mul(FILES),
   }
}

/// Lets every place that picks the total read it from [`TOTALS`] instead.
#[cfg(all(x86_desktop, target_os = "linux"))]
fn install_total(image: &Image<'static>, _: &LazyIndex<'_>) -> Result<(), String> {
   let places = located::get("sunbird::upload_totals", || sunbird::upload_totals(image))?;
   // SAFETY: a new page, in the low 2 GiB so that a 32-bit address reaches it.
   let page = unsafe {
      libc::mmap(
         std::ptr::null_mut(),
         size_of::<[AtomicU64; 2]>(),
         libc::PROT_READ | libc::PROT_WRITE,
         libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_32BIT,
         -1,
         0,
      )
   };
   let address = u32::try_from(page as usize).map_err(|_| "no memory in reach")?;
   // SAFETY: the page is zeroed, large enough and never unmapped.
   TOTALS.get_or_init(|| unsafe { &*page.cast() });
   share_total(0);
   for place in &places {
      // movzx eax, al; mov <reg>, [rax * 8 + address]; nop..
      let mut code = [0x90; 17];
      code[..3].copy_from_slice(&[0x0F, 0xB6, 0xC0]);
      code[3..7].copy_from_slice(&[0x48 | place.reg >> 3 << 2, 0x8B, 0x04 | (place.reg & 7) << 3, 0xC5]);
      code[7..11].copy_from_slice(&address.to_le_bytes());
      // SAFETY: runs from `prepare` before Discord's threads, and the new code
      // leaves the same register set as the one it replaces.
      unsafe { image.write_code(place.at, &code[..place.len]) }.map_err(|err| err.to_string())?;
   }
   log::info!("upload limit: {} places read the total from {address:#x}", places.len());
   Ok(())
}

/// Phoenix's own total without and with its experiment, or the server's.
#[cfg(all(x86_desktop, target_os = "linux"))]
fn share_total(limit: u64) {
   if let Some(totals) = TOTALS.get() {
      for (total, own) in totals.iter().zip([500 << 20, 1 << 30]) {
         total.store(if limit == 0 { own } else { limit.saturating_mul(FILES) }, Ordering::Release);
      }
   }
}

#[cfg(not(any(windows, all(x86_desktop, target_os = "linux"))))]
fn install_total(_: &Image<'static>, _: &LazyIndex<'_>) -> Result<(), String> {
   Err("no total known for this platform".to_owned())
}

/// Unlocks color themes on Fluxer in the perks that this or [`crate::stream`]
/// sees built.
pub fn themes(ix: &LazyIndex<'_>) {
   match located::THEME_PERK.get(ix) {
      Ok(found) => theme_perk::start(found.field.into(), found.user),
      Err(err) => log::warn!("color themes: {err}, they need Nitro on Fluxer too"),
   }
}

/// The perks function this hooked, which [`crate::stream`] then shares.
pub fn hooked() -> Option<usize> {
   Some(FUNC.load(Ordering::Acquire)).filter(|&func| func != 0)
}

unsafe extern "C" fn detour(out: *mut u8, state: *mut c_void) -> *mut u8 {
   let original = ORIGINAL.wait();
   // SAFETY: forwards both arguments to the original.
   let out = unsafe { original(out, state) };
   // SAFETY: `out` is what the original just returned.
   unsafe { crate::stream::mark(out) };
   // SAFETY: `state` is what it was built from.
   unsafe { theme_perk::mark(out, state.cast()) };
   if !STARTED.swap(true, Ordering::AcqRel) {
      let _ = std::thread::Builder::new()
         .name("sunbird-upload-limit".to_owned())
         .spawn(refresh);
   }
   let limit = LIMIT.load(Ordering::Acquire);
   if limit != 0 && !out.is_null() {
      // SAFETY: `out` is the perks the original just wrote, which hold the
      // limit as a `u64` at `FIELD`.
      unsafe {
         out
            .add(FIELD.load(Ordering::Acquire))
            .cast::<u64>()
            .write_unaligned(limit);
      }
   }
   let length = LENGTH.load(Ordering::Acquire);
   if length != 0 && !out.is_null() {
      // SAFETY: `out` is the perks the original just wrote.
      unsafe { lengthen(out, length) };
   }
   out
}

/// Puts `length` in place of the one Phoenix picked. Which field that is shows
/// from its value, as no other perk has it.
///
/// # Safety
///
/// `perks` holds at least [`PERKS`] bytes.
unsafe fn lengthen(perks: *mut u8, length: u32) {
   // SAFETY: forwarded from the caller, and `at` stays inside.
   let read = |at: usize| unsafe { perks.add(at).cast::<u32>().read_unaligned() };
   let known = LENGTH_FIELD.load(Ordering::Acquire);
   let field = if known == UNSEEN {
      let mut found = (0..PERKS).step_by(4).filter(|&at| LENGTHS.contains(&read(at)));
      let (Some(field), None) = (found.next(), found.next()) else {
         return;
      };
      LENGTH_FIELD.store(field, Ordering::Release);
      log::info!("upload limit: messages have their length at {field:#x}");
      field
   } else {
      known
   };
   if LENGTHS.contains(&read(field)) {
      // SAFETY: as above.
      unsafe { perks.add(field).cast::<u32>().write_unaligned(length) };
   }
}

pub fn refresh() {
   if ORIGINAL.get().is_none() {
      return;
   }
   let routes = servers::routes();
   let limits = match servers::viewing().filter(|_| routes.tweaks().upload_limit) {
      Some(Identity::Jwt(id)) => routes.home(id).cloned().and_then(|server| known(&server.api.clone(), move || ask(&server.api))),
      Some(Identity::Fluxer(id)) => routes.fluxer_home(id).cloned().and_then(|server| {
         let paid = fluxer::paid(id);
         let who = if paid { "#paid" } else { "" };
         known(&format!("{}{who}", server.api), move || {
            fluxer::limits(&server, paid).map(|(file, length)| Limits { file, length })
         })
      }),
      _ => None,
   };
   LIMIT.store(limits.map_or(0, |limits| limits.file), Ordering::Release);
   #[cfg(all(x86_desktop, target_os = "linux"))]
   share_total(LIMIT.load(Ordering::Acquire));
   LENGTH.store(limits.map_or(0, |limits| limits.length), Ordering::Release);
}

/// The server's limits, or `None` while `ask` finds them in the background,
/// which refreshes once it has.
fn known(api: &str, ask: impl FnOnce() -> Option<Limits> + Send + 'static) -> Option<Limits> {
   let mut guard = LIMITS.lock().unwrap_or_else(PoisonError::into_inner);
   let limits = guard.get_or_insert_default();
   if let Some(limit) = limits.get(api) {
      return *limit;
   }
   limits.insert(api.to_owned(), None);
   drop(guard);
   let api = api.to_owned();
   let asked = std::thread::Builder::new()
      .name("sunbird-upload-limit".to_owned())
      .spawn(move || {
         let limits = ask();
         let host = crate::discover::host_of(&api).to_owned();
         let mut guard = LIMITS.lock().unwrap_or_else(PoisonError::into_inner);
         let known = guard.get_or_insert_default();
         if let Some(limits) = limits {
            known.insert(api, Some(limits));
            drop(guard);
            log::info!("upload limit: {} bytes and {} characters on {host}", limits.file, limits.length);
            refresh();
         } else {
            known.remove(&api);
            drop(guard);
            log::info!("upload limit: {host} didn't say");
         }
      });
   if let Err(err) = asked {
      log::warn!("upload limit: {err}");
   }
   None
}

/// The largest attachment and longest message Spacebar's limits allow.
fn ask(api: &str) -> Option<Limits> {
   #[derive(serde::Deserialize)]
   #[serde(rename_all = "camelCase")]
   struct Message {
      max_attachment_size: u64,
      #[serde(default)]
      max_characters:      u32,
   }
   #[derive(serde::Deserialize)]
   struct Policy {
      message: Message,
   }
   let response = crate::fetch::send(&Request {
      url: format!("{}/policies/instance/limits", api.trim_end_matches('/')),
      method: "GET".to_owned(),
      headers: vec![("Accept".to_owned(), "application/json".to_owned())],
      body: None,
      follow_redirects: true,
   })
   .ok()?;
   if !(200..300).contains(&response.status) {
      return None;
   }
   let Policy { message } = serde_json::from_slice(&response.body).ok()?;
   (message.max_attachment_size > 0).then_some(Limits {
      file:   message.max_attachment_size,
      length: message.max_characters,
   })
}
