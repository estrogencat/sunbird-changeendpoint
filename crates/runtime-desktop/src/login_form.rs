//! The server picker in Discord's login form, and what goes with it.
//!
//! Up to 2.0.101652 the form is an element of its own, which gets the picker on
//! top. Since 2.0.101989 the login page and the Add Account window are drawn in
//! one piece each, so it goes over the page's top edge or above the window's
//! content. Both kinds are looked for, as some builds have both.

use std::{
   cell::Cell,
   ffi::c_void,
   sync::OnceLock,
};

use phoenix_hook::{
   Observed,
   image::Image,
   x86::{self, Regs, observe},
};
use phoenix_sigs::locate::sunbird;

use crate::{
   bot_login,
   gpui::{self, LoginPlace, LoginServers, RawAnyElement},
   located::{self, LazyIndex},
   servers,
};

type LoginFormFn = unsafe extern "C" fn(
   sret: *mut RawAnyElement,
   this: *mut c_void,
   step: *const u64,
   flags: usize,
   window: *mut c_void,
   cx: *mut c_void,
) -> *mut RawAnyElement;

type QrFn = unsafe extern "C" fn(
   sret: *mut RawAnyElement,
   view: *mut c_void,
   window: *mut c_void,
   cx: *mut c_void,
) -> *mut RawAnyElement;

type PageFn = unsafe extern "C" fn(
   out: *mut RawAnyElement,
   view: *mut c_void,
   window: *mut c_void,
   cx: *mut c_void,
   on: usize,
   off: usize,
) -> *mut RawAnyElement;

static ORIGINAL: OnceLock<LoginFormFn> = OnceLock::new();
static QR: OnceLock<QrFn> = OnceLock::new();
static PAGE: OnceLock<PageFn> = OnceLock::new();
static PARTS: OnceLock<[Observed; 2]> = OnceLock::new();

const CREDENTIALS: u64 = 0;

/// The parts of the login page that tell what it shows.
const EMAIL: usize = 0;
const FORM: usize = 1;

thread_local! {
   /// Which of them the render that runs now has built.
   static BUILT: Cell<[bool; 2]> = const { Cell::new([false; 2]) };
}

pub fn install(image: &Image<'static>, ix: &LazyIndex<'_>) {
   // both are found by the form, whose entry the hook changes
   let page = located::get("sunbird::login_page", || sunbird::login_page(ix));
   let form = located::get("sunbird::login_form", || sunbird::login_form(image));
   if let (Err(page), Err(form)) = (&page, &form) {
      log::warn!("login form: {form}, {page}, no server picker");
      return;
   }
   if let Ok(form) = form {
      install_form(image, ix, form);
   }
   match page.and_then(|page| install_page(image, &page)) {
      Ok(()) => log::info!("login form: server picker is on the new page too"),
      Err(err) => log::warn!("login form: {err}, no server picker on the new page"),
   }
}

fn install_page(image: &Image<'static>, page: &sunbird::LoginPage) -> Result<(), String> {
   let watch = |func: usize, part: usize| {
      // SAFETY: the locator found the function's start, whose call the observer
      // leaves as it is.
      unsafe { observe(image, func, built, part) }.map_err(|err| err.to_string())
   };
   let _ = PARTS.set([watch(page.email, EMAIL)?, watch(page.page, FORM)?]);
   // SAFETY: runs from `prepare` before Discord's threads, and the locator
   // checked the render's six arguments.
   let trampoline = unsafe { image.hook_entry(page.render, page_detour as *const () as usize) }
      .map_err(|err| err.to_string())?;
   // SAFETY: the trampoline replays the prologue and jumps back.
   let _ = PAGE.set(unsafe { std::mem::transmute::<usize, PageFn>(trampoline) });
   Ok(())
}

extern "C" fn built(part: usize, _: &Regs) {
   let _ = BUILT.try_with(|built| {
      let mut now = built.get();
      now[part] = true;
      built.set(now);
   });
}

unsafe extern "C" fn page_detour(
   out: *mut RawAnyElement,
   view: *mut c_void,
   window: *mut c_void,
   cx: *mut c_void,
   on: usize,
   off: usize,
) -> *mut RawAnyElement {
   let _ = BUILT.try_with(Cell::take);
   // SAFETY: forwards every argument to the original.
   let ret = unsafe { PAGE.wait()(out, view, window, cx, on, off) };
   let built = BUILT.try_with(Cell::take).unwrap_or_default();
   if built[EMAIL] && !out.is_null() {
      wrap(out, if built[FORM] { LoginPlace::Page } else { LoginPlace::Window });
   }
   ret
}

/// Puts the picker with the element at `out`.
fn wrap(out: *mut RawAnyElement, place: LoginPlace) {
   let _ = std::panic::catch_unwind(|| {
      let (choices, chosen) = servers::routes().login_choices();
      let servers = LoginServers {
         choices: &choices,
         chosen:  &chosen,
         bot:     bot_login::offered().then(bot_login::on),
      };
      gpui::wrap_with_login_servers(out, &servers, place)
   });
}

fn install_form(image: &Image<'static>, ix: &LazyIndex<'_>, func: usize) {
   let qr = located::get("sunbird::login_qr", || sunbird::login_qr(image, ix));
   // SAFETY: runs from `prepare` before Discord's threads, and `detour` has the
   // form builder's six-argument sret ABI.
   let trampoline = match unsafe {
      image.hook_entry(
         func,
         detour as *const () as usize,
      )
   } {
      Ok(trampoline) => trampoline,
      Err(err) => {
         log::warn!("login form: hook failed: {err}");
         return;
      },
   };
   // SAFETY: the trampoline replays the prologue and jumps back into `func`.
   let _ = ORIGINAL.set(unsafe { std::mem::transmute::<usize, LoginFormFn>(trampoline) });
   log::info!("login form: server picker hooked @ {func:#x}");
   // SAFETY: as above, `qr_detour` has the column's four arguments.
   let hooked = qr.and_then(|func| {
      unsafe { image.hook_entry(func, qr_detour as *const () as usize) }
         .map_err(|err| err.to_string())
   });
   match hooked {
      // SAFETY: the trampoline replays the prologue and jumps back.
      Ok(trampoline) => {
         let _ = QR.set(unsafe { std::mem::transmute::<usize, QrFn>(trampoline) });
      },
      Err(err) => log::warn!("login form: {err}, the QR code stays"),
   }
}

/// Only Discord's own app can scan the code, for Discord accounts.
unsafe extern "C" fn qr_detour(
   sret: *mut RawAnyElement,
   view: *mut c_void,
   window: *mut c_void,
   cx: *mut c_void,
) -> *mut RawAnyElement {
   let elsewhere = std::panic::catch_unwind(|| servers::routes().login_choices().1 != "discord");
   if elsewhere.unwrap_or(false) && gpui::write_nothing(sret) {
      return sret;
   }
   // SAFETY: forwards every argument to the original.
   unsafe { QR.wait()(sret, view, window, cx) }
}

unsafe extern "C" fn detour(
   sret: *mut RawAnyElement,
   this: *mut c_void,
   step: *const u64,
   flags: usize,
   window: *mut c_void,
   cx: *mut c_void,
) -> *mut RawAnyElement {
   let original = ORIGINAL.wait();
   // SAFETY: forwards every argument to the original builder.
   let out = unsafe { original(sret, this, step, flags, window, cx) };
   let asks_credentials = x86::read_memory(step as usize, 8)
      .and_then(|bytes| bytes.try_into().ok())
      .is_some_and(|bytes| u64::from_le_bytes(bytes) == CREDENTIALS);
   if out.is_null() || !asks_credentials {
      return out;
   }
   wrap(out, LoginPlace::Form);
   out
}
