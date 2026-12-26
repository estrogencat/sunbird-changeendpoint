use std::{
   collections::HashMap,
   ffi::c_void,
   sync::{Mutex, OnceLock, PoisonError},
};

use phoenix_hook::{image::Image, x86};
use phoenix_sigs::locate::{
   accounts::RECORD_CLIENT,
   sunbird,
};

use crate::{
   clients,
   servers,
};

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

/// User IDs and whose servers they are on, learned this session.
static KNOWN: Mutex<Option<HashMap<u64, servers::Identity>>> = Mutex::new(None);
/// The user last switched to, while its identity is not known yet.
static UNNAMED: Mutex<Option<u64>> = Mutex::new(None);

pub fn install(image: &Image<'static>) {
   let func = match crate::located::get("sunbird::account_switch", || sunbird::account_switch(image)) {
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

/// The user the record's client is signed in as. The record's own user ID is
/// optional and left unset for some accounts.
fn account_user(account: *const u8) -> Option<u64> {
   let client = x86::read_memory(account as usize + RECORD_CLIENT, 8)?;
   let client = usize::from_le_bytes(client.try_into().ok()?);
   let files = phoenix_runtime::state()?.files_dir();
   phoenix_runtime::store::caches(&files)
      .ok()?
      .iter()
      .filter_map(|cache| cache.parent()?.file_name()?.to_str()?.parse().ok())
      .find(|&user| clients::signed_in_as(client, user))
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
   crate::account_servers::switched(user);
   if let Some(user) = user {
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
