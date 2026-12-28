//! Role colors for names outside messages. Only the UI-specific adapters touch
//! native views. Cache queries run on one worker, never in a paint callback.

use std::{
   collections::HashMap,
   path::{
      Path,
      PathBuf,
   },
   sync::{
      LazyLock,
      Mutex,
      PoisonError,
      atomic::{
         AtomicU8,
         Ordering,
      },
      mpsc::{
         self,
         RecvTimeoutError,
         SyncSender,
      },
   },
   time::{
      Duration,
      Instant,
   },
};

use phoenix_hook::image::Image;
use phoenix_runtime::{
   RoleColorPlace,
   markup::Server,
   store::{
      self,
      RoleColor,
   },
};

#[cfg(windows)]
mod composer;
mod dialogs;
mod member_list;
#[cfg(target_arch = "aarch64")]
mod mention_runs;
#[cfg(x86_desktop)]
mod mentions;
mod voice;

#[cfg(x86_desktop)] pub use voice::ready as voice_ready;

#[cfg(target_arch = "aarch64")]
use mention_runs as mentions;

static SHOWN: AtomicU8 = AtomicU8::new(0);

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   mentions::install(image, ix);
   // Linux builds the pill inline without the separate Windows tooltip.
   #[cfg(windows)]
   composer::install(image, ix);
   member_list::install(image, ix);
   voice::install(image, ix);
   dialogs::install(image, ix);
}

pub fn installed(place: RoleColorPlace) -> bool {
   match place {
      RoleColorPlace::Mentions => mentions::ready(),
      RoleColorPlace::MemberList => member_list::ready(),
      RoleColorPlace::VoiceUsers => voice::installed(),
      RoleColorPlace::Reactors => dialogs::REACTORS.ready(),
      RoleColorPlace::PollVoters => dialogs::VOTERS.ready(),
   }
}

pub fn show(places: impl Iterator<Item = RoleColorPlace>) {
   let shown = places.fold(0, |shown, place| shown | bit(place));
   let changed = SHOWN.swap(shown, Ordering::AcqRel) ^ shown;
   if changed & bit(RoleColorPlace::MemberList) != 0 {
      crate::mana_theme::repaint();
   }
   if shown == 0 && changed != 0 {
      COLORS.lock().unwrap_or_else(PoisonError::into_inner).clear();
   }
   if changed != 0 {
      crate::mana_theme::request_apply();
      crate::accessories::invalidate_discord_windows();
   }
}

pub fn active() -> bool {
   SHOWN.load(Ordering::Acquire) != 0
}

const fn bit(place: RoleColorPlace) -> u8 {
   1 << place as u8
}

fn shows(place: RoleColorPlace) -> bool {
   SHOWN.load(Ordering::Acquire) & bit(place) != 0
}

pub fn reads_rows() -> bool {
   shows(RoleColorPlace::Mentions)
}

/// [`crate::hook_call`], which arm64 does at the entry of what `site` calls.
///
/// # Safety
///
/// As for [`crate::hook_call`].
unsafe fn hook_call<F: Copy>(
   image: &Image<'static>,
   site: usize,
   detour: usize,
   what: &str,
) -> Option<F> {
   // SAFETY: forwarded from the caller.
   #[cfg(x86_desktop)]
   let hooked = unsafe { image.hook_call(site, &[], detour) };
   // SAFETY: forwarded from the caller.
   #[cfg(target_arch = "aarch64")]
   let hooked = unsafe { image.hook_calls(&[(site, detour)]) };
   // SAFETY: the original has the target's ABI, which is `F`'s.
   unsafe { crate::typed(hooked, what) }
}

/// [`hook_call`] for a target returning through a slot, which `detour` and the
/// returned original both take first.
///
/// # Safety
///
/// As for [`crate::hook_call`].
unsafe fn hook_sret_call<F: Copy>(
   image: &Image<'static>,
   site: usize,
   detour: usize,
   what: &str,
) -> Option<F> {
   // SAFETY: x86-64 passes the slot first already.
   #[cfg(x86_desktop)]
   let hooked = unsafe { image.hook_call(site, &[], detour) };
   // SAFETY: forwarded from the caller.
   #[cfg(target_arch = "aarch64")]
   let hooked = unsafe { image.hook_sret_call(site, detour) };
   // SAFETY: the original has the target's ABI, which is `F`'s.
   unsafe { crate::typed(hooked, what) }
}

/// Node text takes RGBA, but mention pills take a role RGB.
fn text(color: RoleColor, message: Option<u64>) -> u32 {
   let opaque = |rgb: u32| phoenix_themes::Color::from_rgba_u32(rgb << 8 | 0xFF);
   let stops = color.stops.map(|stop| stop.map(opaque));
   crate::elements::gradient::text(opaque(color.primary), stops, message)
}

fn mention(color: RoleColor, message: u64) -> u32 {
   text(color, Some(message)) >> 8
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Label {
   Role(u64, u64),
   Member(u64, u64),
   /// The guild of a mention comes from its enclosing message.
   Mention(u64, u64),
}

fn member_color(guild: u64, user: u64) -> Option<u32> {
   Label::Member(guild, user).color().map(|color| text(color, None))
}

/// How long after a label was last drawn its color is looked up once more. The
/// client draws a role or member that changed about two seconds before it saves
/// the change, and may not draw the name again.
const SAVED: Duration = Duration::from_secs(5);

const LIMIT: usize = 2048;

struct Entry {
   rgb:     Option<RoleColor>,
   checked: bool,
   drawn:   Instant,
   /// One deadline per label, removed with the entry on clear or eviction.
   due:     Option<Instant>,
}

impl Entry {
   const fn schedule(&mut self, now: Instant) -> bool {
      self.drawn = now;
      if self.due.is_some() {
         return false;
      }
      self.due = Some(now);
      true
   }

   fn finish(&mut self, started: Instant, success: bool) {
      self.checked = true;
      let saved = self.drawn + SAVED;
      self.due = if saved > started {
         Some(saved)
      } else if !success && self.due.is_some_and(|at| at <= saved) {
         // Only a retry has a deadline past the last draw's save window.
         // Retry once, then keep the cached color until the next draw.
         Some(started + SAVED)
      } else {
         None
      };
   }
}

#[derive(Default)]
struct Colors {
   entries:  HashMap<Label, Entry>,
   database: Option<PathBuf>,
   epoch:    u64,
}

impl Colors {
   fn clear(&mut self) {
      self.entries.clear();
      self.database = None;
      self.epoch = self.epoch.wrapping_add(1);
   }

   fn admit(&mut self, label: Label, now: Instant) -> Option<&mut Entry> {
      if self.entries.len() >= LIMIT && !self.entries.contains_key(&label) {
         // Keep accepted first reads, including those the worker is running.
         let (&oldest, _) = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.checked)
            .min_by_key(|(_, entry)| entry.drawn)?;
         self.entries.remove(&oldest);
      }
      Some(self.entries.entry(label).or_insert(Entry {
         rgb:     None,
         checked: false,
         drawn:   now,
         due:     None,
      }))
   }

   // The front database can change before the switch notification settles.
   // Drop old deadlines instead of looking them up in the new store.
   fn select(&mut self, database: &Path) -> bool {
      if self.database.as_deref().is_some_and(|old| old != database) {
         self.clear();
         return false;
      }
      self.database.get_or_insert_with(|| database.to_owned());
      true
   }
}

static COLORS: LazyLock<Mutex<Colors>> = LazyLock::new(Mutex::default);

fn account_cache(files: &Path, user: u64) -> PathBuf {
   files.join("store").join(user.to_string()).join("cache.sqlite")
}

fn database() -> Option<PathBuf> {
   let files = phoenix_runtime::state()?.files_dir();
   // A known account with a missing cache must never fall back to the
   // most recently written cache of another signed-in account.
   match store::front_account(&files) {
      Some(user) => Some(account_cache(&files, user.parse().ok()?)),
      None => store::database(&files).ok(),
   }
}

// The settled switch notification can arrive a second after the switcher
// first observes a new account. Invalidate before the next label draws.
pub fn front_observed(files: &Path, user: u64) {
   if active() {
      let db = account_cache(files, user);
      COLORS.lock().unwrap_or_else(PoisonError::into_inner).select(&db);
   }
}

pub fn account_switched() {
   COLORS.lock().unwrap_or_else(PoisonError::into_inner).clear();
   if active() {
      repaint_labels();
   }
}

fn repaint_labels() {
   crate::mana_theme::repaint();
   crate::accessories::invalidate_discord_windows();
}

static WORK: LazyLock<SyncSender<()>> = LazyLock::new(|| {
   // The cache holds the work. Only one wakeup needs to be pending.
   let (tx, rx) = mpsc::sync_channel(1);
   std::thread::spawn(move || {
      let mut labels = Vec::with_capacity(64);
      loop {
         labels.clear();
         let started = Instant::now();
         let mut next = None;
         let epoch = {
            let colors = COLORS.lock().unwrap_or_else(PoisonError::into_inner);
            for (&label, entry) in &colors.entries {
               let Some(at) = entry.due else { continue };
               if at <= started {
                  labels.push((label, at, Err(())));
                  if labels.len() == 64 {
                     break;
                  }
               } else if next.is_none_or(|soonest| at < soonest) {
                  next = Some(at);
               }
            }
            colors.epoch
         };
         if labels.is_empty() {
            let wake = next.map_or_else(
               || rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
               |at| rx.recv_timeout(at.saturating_duration_since(Instant::now())),
            );
            if matches!(wake, Err(RecvTimeoutError::Disconnected)) {
               return;
            }
            continue;
         }
         let mut redraw = false;
         let mut headers = false;
         let db = database();
         if let Some(db) = &db {
            let mut colors = COLORS.lock().unwrap_or_else(PoisonError::into_inner);
            if colors.epoch != epoch {
               continue;
            }
            if !colors.select(db) {
               drop(colors);
               repaint_labels();
               continue;
            }
            drop(colors);
            for (label, _, result) in &mut labels {
               *result = label.lookup(db);
            }
         }
         // Reads may block past a switch. Recheck once per batch outside the
         // cache lock, then publish only while the original epoch still owns it.
         let current = database();
         let mut colors = COLORS.lock().unwrap_or_else(PoisonError::into_inner);
         if colors.epoch != epoch {
            continue;
         }
         if current.as_deref().is_some_and(|db| !colors.select(db)) {
            drop(colors);
            repaint_labels();
            continue;
         }
         for &(label, at, result) in &labels {
            let Some(entry) = colors.entries.get_mut(&label).filter(|entry| entry.due == Some(at))
            else {
               continue;
            };
            let result = if current.is_some() { result } else { Err(()) };
            entry.finish(started, result.is_ok());
            // A failed read should not erase a color that was already shown.
            if let Ok(rgb) = result
               && entry.rgb != rgb
            {
               entry.rgb = rgb;
               headers |= matches!(label, Label::Role(..));
               redraw = true;
            }
         }
         drop(colors);
         if headers {
            crate::mana_theme::repaint();
         }
         if redraw {
            crate::accessories::invalidate_discord_windows();
         }
      }
   });
   tx
});

impl Label {
   fn color(self) -> Option<RoleColor> {
      let mut cache = COLORS.lock().unwrap_or_else(PoisonError::into_inner);
      let now = Instant::now();
      let entry = cache.admit(self, now)?;
      let wake = entry.schedule(now);
      let rgb = entry.rgb;
      drop(cache);
      if wake {
         let _ = WORK.try_send(());
      }
      rgb
   }

   fn lookup(self, db: &Path) -> Result<Option<RoleColor>, ()> {
      let (guild, id, role) = match self {
         Self::Role(guild, role) => (guild, role, true),
         Self::Member(guild, user) => (guild, user, false),
         Self::Mention(message, user) => {
            let server = crate::markup::live_server(message, |channel| {
               Some(match store::channel_holder_in(db, channel)? {
                  store::ChannelHolder::Guild(guild) => Server::In(guild),
                  store::ChannelHolder::Dm => Server::Direct,
               })
            });
            match server {
               Some(Server::In(guild)) => (guild, user, false),
               Some(Server::Direct) => return Ok(None),
               _ => return Err(()),
            }
         },
      };
      store::role_color(db, guild, id, role).map_err(|_| ())
   }
}

#[cfg(test)]
mod tests {
   use super::{
      Colors,
      Duration,
      Entry,
      Instant,
      LIMIT,
      Label,
      Path,
      SAVED,
   };

   #[test]
   fn capacity_preserves_accepted_first_reads() {
      let mut colors = Colors::default();
      let now = Instant::now();
      for user in 0..LIMIT as u64 {
         assert!(colors.admit(Label::Member(1, user), now).unwrap().schedule(now));
      }
      let next = Label::Member(2, 1);
      assert!(colors.admit(next, now).is_none());
      let done = Label::Member(1, 1);
      colors.admit(done, now).unwrap().finish(now, true);
      assert!(colors.admit(next, now).is_some());
      assert_eq!(colors.entries.len(), LIMIT);
      assert!(!colors.entries.contains_key(&done));
      assert!(colors.entries.contains_key(&Label::Member(1, 0)));
   }

   #[test]
   fn an_in_flight_read_cannot_publish_after_switching_away_and_back() {
      let mut colors = Colors::default();
      let a = super::account_cache(Path::new("profile"), 1);
      let b = super::account_cache(Path::new("profile"), 2);
      let label = Label::Mention(3, 4);
      let now = Instant::now();
      assert!(colors.select(&a));
      let epoch = colors.epoch;
      assert!(colors.admit(label, now).unwrap().schedule(now));
      assert!(!colors.select(&b));
      assert!(colors.select(&a));
      assert!(colors.admit(label, now).unwrap().schedule(now));
      assert_ne!(colors.epoch, epoch);
   }

   #[test]
   fn switching_stores_discards_cached_colors_and_delayed_work() {
      let mut colors = Colors::default();
      let a = Path::new("a/cache.sqlite");
      let b = Path::new("b/cache.sqlite");
      assert!(colors.select(a));
      let epoch = colors.epoch;
      let drawn = Instant::now();
      colors.entries.insert(Label::Member(1, 2), Entry {
         rgb: Some(super::RoleColor { primary: 123, stops: [None, None] }),
         checked: true,
         drawn,
         due: Some(drawn + SAVED),
      });
      assert!(colors.select(a));
      assert_eq!(colors.entries.len(), 1);
      assert!(!colors.select(b));
      assert!(colors.entries.is_empty());
      assert_ne!(colors.epoch, epoch);
      assert!(colors.select(b));
      colors.clear();
      assert!(colors.select(a));
      assert!(colors.entries.is_empty());
   }

   #[test]
   fn a_failed_final_read_retries_only_once_without_another_draw() {
      let drawn = Instant::now();
      let saved = drawn + SAVED;
      let mut entry = Entry { rgb: None, checked: false, drawn, due: Some(drawn) };
      entry.finish(drawn, false);
      assert_eq!(entry.due, Some(saved));
      let late = saved + Duration::from_millis(100);
      entry.finish(late, false);
      assert_eq!(entry.due, Some(late + SAVED));
      entry.finish(late + SAVED, false);
      assert_eq!(entry.due, None);
   }

   #[test]
   fn redraws_share_one_deadline_and_stop_after_the_final_check() {
      let start = Instant::now();
      let mut entry = Entry { rgb: None, checked: false, drawn: start, due: None };
      assert!(entry.schedule(start));
      entry.finish(start, true);
      assert_eq!(entry.due, Some(start + SAVED));

      let last = start + Duration::from_secs(2);
      assert!(!entry.schedule(last));
      assert_eq!(entry.due, Some(start + SAVED));
      entry.finish(start + SAVED, true);
      assert_eq!(entry.due, Some(last + SAVED));
      entry.finish(last + SAVED, true);
      assert_eq!(entry.due, None);
      assert!(entry.schedule(last + SAVED + Duration::from_secs(1)));
   }
}
