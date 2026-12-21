use std::{
   collections::HashMap,
   ffi::c_void,
   sync::{Mutex, OnceLock, PoisonError},
};

use phoenix_hook::{image::Image, x86};
use phoenix_sigs::locate::sunbird;

use crate::servers;

type SwitchFn = unsafe extern "C" fn(
   app: *mut c_void,
   account: *const u8,
   flag: usize,
   a: usize,
   b: usize,
   c: usize,
   d: usize,
) -> usize;

static ORIGINAL: OnceLock<SwitchFn> = OnceLock::new();

const ACCOUNT_SIZE: usize = 48;
const USER_WORD: usize = 3;

/// User IDs and whose servers they are on, learned this session.
static KNOWN: Mutex<Option<HashMap<u64, servers::Identity>>> = Mutex::new(None);
/// The user last switched to, while its identity is not known yet.
static UNNAMED: Mutex<Option<u64>> = Mutex::new(None);

pub fn install(image: &Image<'static>) {
   let func = match sunbird::account_switch(image) {
      Ok(func) => func,
      Err(err) => {
         log::warn!("account switch: {err}, images follow history loads only");
         return;
      },
   };
   // SAFETY: runs from `prepare` before Discord's threads, and `detour` takes
   // the switch's seven arguments and returns what it returns.
   let trampoline = match unsafe {
      image.hook_entry(
         func,
         detour as *const () as usize,
      )
   } {
      Ok(trampoline) => trampoline,
      Err(err) => {
         log::warn!("account switch: hook failed: {err}");
         return;
      },
   };
   // SAFETY: the trampoline replays the prologue and jumps back into `func`.
   let _ = ORIGINAL.set(unsafe { std::mem::transmute::<usize, SwitchFn>(trampoline) });
   log::info!("account switch: hooked @ {func:#x}");
}

fn learn(user: u64, identity: servers::Identity) {
   KNOWN
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .get_or_insert_default()
      .insert(user, identity);
}

/// The account loading history is the one on screen, so it names the account
/// last switched to when that one is not known yet.
pub fn history_loaded(identity: servers::Identity) {
   let unnamed = UNNAMED
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .take();
   if let Some(user) = unnamed {
      log::info!("account switch: user {user} learned from history");
      learn(user, identity);
   }
}

/// The record's fourth word is the account's user ID.
fn account_user(account: *const u8) -> Option<u64> {
   let bytes = x86::read_memory(account as usize, ACCOUNT_SIZE)?;
   let word = bytes.as_chunks::<8>().0.get(USER_WORD)?;
   Some(u64::from_le_bytes(*word)).filter(|&id| id != 0)
}

unsafe extern "C" fn detour(
   app: *mut c_void,
   account: *const u8,
   flag: usize,
   a: usize,
   b: usize,
   c: usize,
   d: usize,
) -> usize {
   // 2498 replaced the record's trailing account number with a pointer, so
   // accounts are told apart by user ID.
   let user = if account.is_null() { None } else { account_user(account) };
   if let Some(user) = user {
      crate::account_servers::switched(user);
      let known = servers::identity_of_user(user).or_else(|| {
         KNOWN
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .and_then(|known| known.get(&user).copied())
      });
      if let Some(identity) = known {
         servers::set_viewer(identity);
      }
      *UNNAMED.lock().unwrap_or_else(PoisonError::into_inner) = known.is_none().then_some(user);
   }
   let original = ORIGINAL.wait();
   // SAFETY: forwards every argument to the original switch.
   unsafe { original(app, account, flag, a, b, c, d) }
}
