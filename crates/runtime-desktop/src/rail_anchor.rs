//! Keeps the server list where it was when an account switch gives it a new
//! `Rail`, or when it has to measure its entries again.
//!
//! Every account's servers keep their place in the list, so the list is held
//! by how far down the screen one server or folder was, the one pressed when
//! there is one. A new list has no servers in its first frame and only guesses
//! how tall the entries carrying the other accounts' servers are, so it takes
//! a few frames to get there.

use std::{
   sync::{
      Mutex,
      PoisonError,
   },
   time::{
      Duration,
      Instant,
   },
};

use crate::{
   account_servers::{
      self,
      Part,
      Spot,
   },
   folder_column,
   unread_pills,
};

/// How long the list is put back when what is in it still changes.
const WINDOW: Duration = Duration::from_secs(2);
/// How long Discord may scroll a new list by itself.
const LOADING: Duration = Duration::from_millis(500);
/// Frames in a row the list has to stand still.
const SETTLED: u8 = 3;

/// Where each server and folder was on screen, and how much of the list that
/// shows.
struct Seen {
   starts: Vec<(Spot, f64)>,
   shown:  f64,
   /// Whether the list was at its top, where it stays by itself.
   top:    bool,
}

/// The tile on its way back to `to`.
struct Hold {
   spot:   Spot,
   to:     f64,
   since:  Instant,
   still:  u8,
   last:   f64,
   /// How tall the list was, and where it had to scroll to.
   layout: (f64, f64),
}

/// A window's own place in the list, see [`crate::rail_views`].
pub struct View {
   seen: Seen,
   hold: Option<Hold>,
}

impl Default for View {
   fn default() -> Self {
      Self {
         seen: Seen {
            starts: Vec::new(),
            shown:  0.0,
            top:    true,
         },
         hold: None,
      }
   }
}

/// Trades the place held here for `view`'s.
pub fn swap(view: &mut View) {
   std::mem::swap(&mut *SEEN.lock().unwrap_or_else(PoisonError::into_inner), &mut view.seen);
   std::mem::swap(&mut *HOLD.lock().unwrap_or_else(PoisonError::into_inner), &mut view.hold);
}

static SEEN: Mutex<Seen> = Mutex::new(Seen {
   starts: Vec::new(),
   shown:  0.0,
   top:    true,
});
static HOLD: Mutex<Option<Hold>> = Mutex::new(None);

/// Notes where the servers and folders are on screen, unless the list is
/// still on its way back.
///
/// # Safety
///
/// `rail` is the live `Rail` on the UI thread, its list's state not borrowed.
pub unsafe fn note(rail: *const u8) {
   if HOLD
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()
      .is_some_and(|held| held.still < SETTLED)
   {
      return;
   }
   // SAFETY: as the caller promises.
   let (Some(scrolled), Some(shown)) =
      (unsafe { unread_pills::scrolled(rail) }, unsafe { unread_pills::shown(rail) })
   else {
      return;
   };
   let mut starts = Vec::new();
   for part in Part::BOTH {
      // SAFETY: as above.
      if let Some((start, _)) = unsafe { account_servers::place(rail, part) } {
         starts.extend(
            account_servers::starts(part)
               .into_iter()
               .map(|(spot, at)| (spot, start + at - scrolled)),
         );
      }
   }
   // SAFETY: as above.
   let own = unsafe { own_starts(rail) };
   starts.extend(own.into_iter().map(|(spot, at)| (spot, at - scrolled)));
   if !starts.is_empty() {
      *SEEN.lock().unwrap_or_else(PoisonError::into_inner) = Seen {
         starts,
         shown,
         top: scrolled < 1.0,
      };
   }
}

/// Where the tiles of the account on screen start, once the list measured what
/// is above them.
///
/// # Safety
///
/// As [`note`].
unsafe fn own_starts(rail: *const u8) -> Vec<(Spot, f64)> {
   let user = account_servers::shown_account();
   let gap = f64::from(account_servers::gap() * account_servers::zoom());
   // SAFETY: as the caller promises, with indexes under the entries' count.
   unsafe {
      let (Some((first, _)), Some((after, before, _))) =
         (folder_column::first_tile(rail), folder_column::after_tiles(rail))
      else {
         return Vec::new();
      };
      if account_servers::tall(Part::Above) > 0.0
         && account_servers::place(rail, Part::Above).is_none()
      {
         return Vec::new();
      }
      let end = if before { after } else { after + 1 };
      (first..end)
         .filter_map(|index| {
            let entry = index - first;
            Some((Spot { user, entry }, unread_pills::top_of(rail, index)? + gap))
         })
         .collect()
   }
}

/// The start in `starts` of `spot`, or of the entry nearest to it in the same
/// account.
fn nearest(starts: &[(Spot, f64)], spot: Spot) -> Option<f64> {
   starts
      .iter()
      .filter(|(held, _)| held.user == spot.user)
      .min_by_key(|(held, _)| held.entry.abs_diff(spot.entry))
      .map(|&(_, at)| at)
}

/// The tile in `starts` on screen and nearest to its middle, of `user` alone
/// when there is one.
fn middle(starts: &[(Spot, f64)], shown: f64, user: Option<u64>) -> Option<(Spot, f64)> {
   let from = |at: f64| (at - shown / 2.0).abs();
   starts
      .iter()
      .filter(|&&(spot, at)| {
         (0.0..shown).contains(&at) && user.is_none_or(|user| spot.user == user)
      })
      .min_by(|a, b| from(a.1).total_cmp(&from(b.1)))
      .copied()
}

/// Holds the new list of an account switched to by the tile that was pressed,
/// or by the one in the middle of the screen, of that account if it has any
/// there. A list at its top stays there when nothing was pressed in it.
pub fn hold_switched(pressed: Option<Spot>) {
   let user = account_servers::shown_account();
   let seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
   if seen.top && pressed.is_none() {
      return;
   }
   let picked = pressed
      .and_then(|spot| Some((spot, nearest(&seen.starts, spot)?)))
      .or_else(|| middle(&seen.starts, seen.shown, Some(user)))
      .or_else(|| middle(&seen.starts, seen.shown, None));
   drop(seen);
   if let Some((spot, to)) = picked {
      start(spot, to);
   }
}

/// Holds the list by the tile in the middle of the screen, unless it is held.
pub fn hold() {
   if HOLD.lock().unwrap_or_else(PoisonError::into_inner).is_some() {
      return;
   }
   let seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
   if seen.top {
      return;
   }
   let picked = middle(&seen.starts, seen.shown, None);
   drop(seen);
   if let Some((spot, to)) = picked {
      start(spot, to);
   }
}

/// Holds the list by `user`, whose servers are about to move in it.
pub fn hold_by(user: u64) {
   let seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
   let picked = middle(&seen.starts, seen.shown, Some(user)).or_else(|| {
      let spot = Spot { user, entry: 0 };
      Some((spot, nearest(&seen.starts, spot)?))
   });
   drop(seen);
   if let Some((spot, to)) = picked {
      start(spot, to);
   }
}

fn start(spot: Spot, to: f64) {
   *HOLD.lock().unwrap_or_else(PoisonError::into_inner) = Some(Hold {
      spot,
      to,
      since: Instant::now(),
      still: 0,
      last: f64::NAN,
      layout: (f64::NAN, f64::NAN),
   });
}

/// Scrolls the list to where it is held, and asks for the next frame until it
/// stands still there. It goes back again when what is in the list changes
/// soon after, but not once the user scrolls. `moved` is whether the list was
/// just measured again, which scrolls it too.
///
/// # Safety
///
/// As [`note`].
pub unsafe fn pull(rail: *const u8, moved: bool) {
   let mut current = HOLD.lock().unwrap_or_else(PoisonError::into_inner);
   let Some(held) = current.as_mut() else {
      return;
   };
   let age = held.since.elapsed();
   if age > WINDOW {
      *current = None;
      return;
   }
   // SAFETY: as the caller promises, the count itself being the list's end.
   let (now, end, wanted) = unsafe {
      (
         unread_pills::scrolled(rail),
         unread_pills::top_of(rail, folder_column::entries(rail)),
         aim(rail, held.spot, held.to),
      )
   };
   let (Some(now), Some(end)) = (now, end) else {
      return;
   };
   let Some((wanted, there)) = wanted else {
      // its servers come in a later frame. what is above them is measured
      // until then.
      held.still = 0;
      // SAFETY: as the caller promises.
      unsafe {
         if age > LOADING && folder_column::first_tile(rail).is_some() {
            *current = None;
         } else {
            unread_pills::scroll_to(rail, 0.0);
         }
      }
      return;
   };
   let layout = (end, wanted);
   let same = (layout.0 - held.layout.0).abs() < 1.0 && (layout.1 - held.layout.1).abs() < 1.0;
   let kept = (now - held.last).abs() < 1.0;
   if held.still >= SETTLED {
      if kept && same {
         return;
      }
      if !kept && !moved && age > LOADING {
         *current = None;
         return;
      }
      held.still = 0;
   }
   // the list stops at its ends, so standing still is as good as arriving.
   let still = there && same && ((now - wanted).abs() < 1.0 || kept);
   held.still = if still { held.still + 1 } else { 0 };
   held.last = now;
   held.layout = layout;
   let settled = held.still >= SETTLED;
   drop(current);
   if !settled {
      // SAFETY: as the caller promises.
      unsafe { unread_pills::scroll_to(rail, wanted) };
      crate::server_list::invalidate();
   }
}

/// Scrolls the list to where it is held once its render measured what
/// [`pull`] did not know yet, so not even its first frame shows it elsewhere.
///
/// # Safety
///
/// As [`note`].
pub unsafe fn catch_up(rail: *const u8) {
   let held = HOLD
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()
      .filter(|held| held.still < SETTLED)
      .map(|held| (held.spot, held.to));
   if let Some((spot, to)) = held
      // SAFETY: as the caller promises.
      && let Some((wanted, true)) = unsafe { aim(rail, spot, to) }
   {
      // SAFETY: as above.
      unsafe { unread_pills::scroll_to(rail, wanted) };
      crate::server_list::invalidate();
   }
}

/// How far to scroll for `spot` to be `to` down the screen, and whether that
/// is final: an entry the list has to measure first comes before it. `None`
/// before the list has its servers.
///
/// # Safety
///
/// As [`note`].
unsafe fn aim(rail: *const u8, spot: Spot, to: f64) -> Option<(f64, bool)> {
   // SAFETY: as the caller promises, with indexes under the entries' count.
   unsafe {
      for part in Part::BOTH {
         let starts = account_servers::starts(part);
         if starts.is_empty() {
            continue;
         }
         let own = nearest(&starts, spot);
         let Some((start, _)) = account_servers::place(rail, part) else {
            if own.is_some() || part == Part::Above {
               let carrier = account_servers::carrier(rail, part)?;
               return Some((unread_pills::top_of(rail, carrier)?, false));
            }
            continue;
         };
         if let Some(at) = own {
            return Some(((start + at - to).max(0.0), true));
         }
      }
      Some(((nearest(&own_starts(rail), spot)? - to).max(0.0), true))
   }
}

#[cfg(test)]
mod tests {
   use super::{
      Spot,
      middle,
      nearest,
   };

   const fn spot(user: u64, entry: usize) -> Spot {
      Spot { user, entry }
   }

   #[test]
   fn the_list_is_held_by_a_tile_on_screen() {
      let starts = [
         (spot(1, 0), -400.0),
         (spot(1, 1), 20.0),
         (spot(2, 0), 480.0),
         (spot(2, 1), 900.0),
      ];
      assert_eq!(middle(&starts, 1000.0, None), Some((spot(2, 0), 480.0)));
      assert_eq!(middle(&starts, 1000.0, Some(1)), Some((spot(1, 1), 20.0)));
      assert_eq!(middle(&starts, 1000.0, Some(3)), None);
   }

   #[test]
   fn a_tile_that_is_gone_gives_way_to_the_nearest() {
      let starts = [(spot(1, 0), 1.0), (spot(1, 4), 5.0), (spot(2, 9), 9.0)];
      assert_eq!(nearest(&starts, spot(1, 7)), Some(5.0));
      assert_eq!(nearest(&starts, spot(3, 0)), None);
   }
}
