//! Select the foreground Client's live taskbar badge. Let Phoenix collect
//! every account first: that lookup also maintains its badge subscriptions.

use std::{
   ffi::c_void,
   mem::MaybeUninit,
   sync::{
      OnceLock,
      atomic::{
         AtomicBool,
         AtomicUsize,
         Ordering,
      },
   },
};

use phoenix_hook::image::Image;

// Only the Client field of the borrowed account is read. The locator checks
// its offset, the iterator stride and the corresponding eight-byte results.
#[repr(C)]
struct Account {
   before: [MaybeUninit<u8>; 32],
   client: usize,
   after:  [MaybeUninit<u8>; 16],
}

#[repr(C)]
struct Accounts {
   first: *const Account,
   end:   *const Account,
   app:   *mut c_void,
}

// No count is needed in None or Dot. Copy the native pair without
// interpreting the payload or rebuilding the unread state.
type Badge = MaybeUninit<[u32; 2]>;

#[repr(C)]
struct Badges {
   capacity: usize,
   entries:  *mut Badge,
   len:      usize,
}

type Collect = unsafe extern "C" fn(*mut Badges, *const Accounts) -> *mut Badges;
type Apply = unsafe extern "C" fn(*mut c_void);
static ORIGINAL: OnceLock<Collect> = OnceLock::new();
static APPLY: OnceLock<Apply> = OnceLock::new();
static STARTING: AtomicBool = AtomicBool::new(false);
static ENABLED: AtomicBool = AtomicBool::new(false);
/// For equality only. The client registry keeps these allocations alive.
static FRONT: AtomicUsize = AtomicUsize::new(0);

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let site = crate::located::get("badge::native_accounts", || {
      let apply = crate::located::UNREAD_BADGE.get(ix)?;
      phoenix_sigs::locate::badge::collect_accounts(ix, apply.site)
   });
   let (site, apply) = match site {
      Ok(site) => site,
      Err(error) => {
         log::warn!("taskbar badge: {error}");
         return;
      },
   };
   // SAFETY: the locator verifies the Win64 output slot and slice iterator
   // at this call and the account and badge strides inside the collector.
   if let Some(original) = unsafe {
      crate::hook_call::<Collect>(image, site, collect as *const () as usize, "taskbar badge")
   } {
      let _ = ORIGINAL.set(original);
      // SAFETY: the checked caller passes just the live GPUI App in RCX.
      let _ = APPLY.set(unsafe { std::mem::transmute::<usize, Apply>(apply) });
   }
}

pub fn ready() -> bool {
   APPLY.get().is_some() && crate::clients::kept()
}

// Discord can draw its first badge before the Wasm host starts. Only
// suppress that draw for an installed plugin the user explicitly enabled.
pub fn prepare(home: &std::path::Path) {
   if ready()
      && home.join("plugins/active-account-badge.wasm").is_file()
      && phoenix_runtime::wasm::choices(&home.join("plugins.json"), "active-account-badge")
         .is_ok_and(|choice| choice.enabled == Some(true))
   {
      STARTING.store(true, Ordering::Release);
   }
}

pub fn started() {
   // A disabled or failed plugin must leave the native badge alone.
   if STARTING.swap(false, Ordering::AcqRel) && !ENABLED.load(Ordering::Acquire) {
      redraw();
   }
}

pub fn enable(on: bool) {
   if ENABLED.swap(on, Ordering::AcqRel) == on {
      return;
   }
   if on {
      sync_front();
   } else {
      FRONT.store(0, Ordering::Release);
      redraw();
   }
}

/// Login can finish after the first window render. Retry only while no
/// account is known, on the switcher's existing account notifications.
pub fn front_ready(user: u64) {
   if ENABLED.load(Ordering::Acquire)
      && FRONT.load(Ordering::Acquire) == 0
      && let Some(client) = crate::clients::account_client(user)
      && FRONT
         .compare_exchange(0, client, Ordering::AcqRel, Ordering::Acquire)
         .is_ok()
   {
      redraw();
   }
}

/// Also covers switching accounts without opening a channel.
pub fn sync_front() {
   if ENABLED.load(Ordering::Acquire) {
      FRONT.store(
         crate::clients::for_front().unwrap_or_default(),
         Ordering::Release,
      );
      redraw();
   }
}

/// The active pane knows its Client even before the switcher settles.
pub fn pane_drawn(pane: usize) {
   if ENABLED.load(Ordering::Acquire)
      && let Some(client) = crate::clients::pane_client(pane)
      && FRONT.swap(client, Ordering::AcqRel) != client
   {
      redraw();
   }
}

fn redraw() {
   if let Some(&apply) = APPLY.get() {
      crate::redraw::with_app(Box::new(move |app| {
         // SAFETY: the callback owns the live GPUI App inside an update.
         unsafe { apply(app) };
      }));
   }
}

// The native sum of an empty vector is no overlay. Never show the
// combined count while login or an account switch is still settling.
fn select<T: Copy>(accounts: &[Account], badges: &mut [T], client: usize) -> usize {
   if accounts.len() < 2 {
      return badges.len();
   }
   if client == 0 || accounts.len() != badges.len() {
      return 0;
   }
   let mut matches = accounts
      .iter()
      .zip(badges.iter())
      .filter(|(a, _)| a.client == client);
   let (Some((_, &badge)), None) = (matches.next(), matches.next()) else {
      return 0;
   };
   badges[0] = badge;
   1
}

unsafe extern "C" fn collect(out: *mut Badges, iter: *const Accounts) -> *mut Badges {
   // Read the bounds before the original consumes its iterator. The caller
   // owns the backing account vector until after the sum.
   // SAFETY: the located call constructs a slice iterator over live accounts.
   let (first, end) = unsafe { ((*iter).first, (*iter).end) };
   // SAFETY: forward the original call, including the output slot.
   let result = unsafe { ORIGINAL.wait()(out, iter) };
   // SAFETY: the collector initialized this vector for the following sum.
   let badges = unsafe { &mut *out };
   if !ENABLED.load(Ordering::Acquire) {
      if STARTING.load(Ordering::Acquire) {
         badges.len = 0;
      }
      return result;
   }
   if badges.len > 1
      && badges.len <= badges.capacity
      && !badges.entries.is_null()
      && !first.is_null()
      && let Some(span) = badges.len.checked_mul(size_of::<Account>())
      && end.addr().checked_sub(first.addr()) == Some(span)
   {
      // SAFETY: the checked iterator spans one account per result, and
      // Discord holds its input and output in separate allocations.
      let (accounts, entries) = unsafe {
         (
            std::slice::from_raw_parts(first, badges.len),
            std::slice::from_raw_parts_mut(badges.entries, badges.len),
         )
      };
      // The pairs need no drop. Keep the original capacity for deallocation.
      badges.len = select(accounts, entries, FRONT.load(Ordering::Acquire));
   }
   result
}

#[cfg(test)]
mod tests {
   use super::*;

   fn account(client: usize) -> Account {
      Account {
         before: [MaybeUninit::uninit(); 32],
         client,
         after: [MaybeUninit::uninit(); 16],
      }
   }

   #[test]
   fn reads_and_switches_follow_the_client_even_when_counts_match() {
      let accounts = [account(10), account(20)];
      for state in [[1, 0], [2, 7], [2, 1], [1, 0], [0, 0]] {
         let mut badges = [[2, 7], state];
         assert_eq!(select(&accounts, &mut badges, 20), 1);
         assert_eq!(badges[0], state);
      }
      let mut badges = [[1, 0], [2, 7]];
      assert_eq!(select(&[account(20), account(10)], &mut badges, 10), 1);
      assert_eq!(badges[0], [2, 7]);
   }

   #[test]
   fn boot_never_shows_the_total_before_the_client_is_known() {
      let mut badges = [[2, 7], [1, 0]];
      let accounts = [account(10), account(20)];
      assert_eq!(select(&accounts, &mut badges, 0), 0);
      assert_eq!(select(&accounts, &mut badges, 99), 0);
      assert_eq!(select(&accounts, &mut badges[..1], 10), 0);
      assert_eq!(select(&[account(10), account(10)], &mut badges, 10), 0);
      assert_eq!(select(&accounts, &mut badges, 20), 1);
      assert_eq!(badges[0], [1, 0]);
      assert_eq!(select(&accounts[..1], &mut badges[..1], 0), 1);
   }
}
