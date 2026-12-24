//! Lets Fluxer accounts pick Discord's color themes, which only show here.
//! Phoenix keeps them for Nitro. The other Nitro perks stay with what the
//! account has at Fluxer.

use std::sync::{
   OnceLock,
   PoisonError,
   RwLock,
   atomic::{AtomicUsize, Ordering},
};

use crate::servers;

struct Perk {
   field: usize,
   user:  (usize, usize),
}

static PERK: OnceLock<Perk> = OnceLock::new();
/// The accounts on Fluxer servers.
static ACCOUNTS: RwLock<Vec<u64>> = RwLock::new(Vec::new());
/// Where a store has its user's id, or [`UNSEEN`] until one of
/// [`ACCOUNTS`] was seen there.
static ID: AtomicUsize = AtomicUsize::new(UNSEEN);
const UNSEEN: usize = usize::MAX;

/// Sets where the perks have the one for color themes, and between which bytes
/// the store they are built from has its user's id.
pub fn start(field: usize, user: (usize, usize)) {
   let _ = PERK.set(Perk { field, user });
   refresh();
}

/// Reads the accounts again.
pub(crate) fn refresh() {
   if PERK.get().is_some() {
      let accounts = servers::routes().on_fluxer();
      *ACCOUNTS.write().unwrap_or_else(PoisonError::into_inner) = accounts;
   }
}

/// Unlocks color themes in perks that Phoenix just built, when `store` is a
/// Fluxer account's.
///
/// # Safety
///
/// `built` is null or the perks that [`start`] was told of, built from the live
/// `store`.
pub unsafe fn mark(built: *mut u8, store: *const u8) {
   let Some(perk) = PERK.get() else {
      return;
   };
   if built.is_null() || store.is_null() {
      return;
   }
   let accounts = ACCOUNTS.read().unwrap_or_else(PoisonError::into_inner);
   if accounts.is_empty() {
      return;
   }
   // SAFETY: the builder reads fields of `store` on both sides of the range
   // `at` is from, so it is inside.
   let whose = |at: usize| unsafe { store.add(at).cast::<u64>().read_unaligned() };
   let mut known = ID.load(Ordering::Acquire);
   if known == UNSEEN {
      let (from, to) = perk.user;
      let Some(at) = (from..to).step_by(8).find(|&at| accounts.contains(&whose(at))) else {
         return;
      };
      ID.store(at, Ordering::Release);
      log::info!("color themes: unlocked on Fluxer, accounts have their id at {at:#x}");
      known = at;
   }
   if accounts.contains(&whose(known)) {
      // SAFETY: `field` is a boolean of the filled perks.
      unsafe { built.add(perk.field).write(1) };
   }
}
