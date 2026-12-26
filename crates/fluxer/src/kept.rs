//! What Fluxer has no place for, such as the picked color theme.
//!
//! These are Discord's settings in their base64 form, by account and Discord's
//! number for the kind, and the account's notification flags. They stay on this
//! device.

use std::{
   collections::BTreeMap,
   fs,
   io,
   path::{Path, PathBuf},
   sync::{Mutex, OnceLock, PoisonError},
};

/// The number of the main settings.
pub const MAIN: u64 = 1;
/// Where the notification flags are among the kinds.
const NOTIFICATIONS: &str = "notifications";

type Kept = BTreeMap<String, BTreeMap<String, String>>;

struct File {
   path: PathBuf,
   held: Mutex<Kept>,
}

static FOLDER: OnceLock<fn() -> PathBuf> = OnceLock::new();
static FILE: OnceLock<File> = OnceLock::new();

/// Sets the folder, before anyone signs in. Without one nothing is kept.
pub fn keep_in(folder: fn() -> PathBuf) {
   let _ = FOLDER.set(folder);
}

fn file() -> Option<&'static File> {
   let folder = FOLDER.get()?;
   Some(FILE.get_or_init(|| File::open(folder().join("fluxer-settings.json"))))
}

/// The settings of `kind` that `user` had the last time.
#[must_use]
pub fn read(user: u64, kind: u64) -> Option<String> {
   file()?.read(user, &kind.to_string())
}

/// All but the main settings that `user` had, by their number.
#[must_use]
pub fn others(user: u64) -> BTreeMap<u64, String> {
   file().map_or_else(BTreeMap::new, |file| file.others(user))
}

pub fn write(user: u64, kind: u64, proto: &str) {
   put(user, &kind.to_string(), proto);
}

/// The notification flags that `user` had the last time, 0 without any.
#[must_use]
pub fn notifications(user: u64) -> u64 {
   file().and_then(|file| file.read(user, NOTIFICATIONS)?.parse().ok()).unwrap_or(0)
}

pub fn write_notifications(user: u64, flags: u64) {
   put(user, NOTIFICATIONS, &flags.to_string());
}

fn put(user: u64, kind: &str, value: &str) {
   if let Some(Err(err)) = file().map(|file| file.write(user, kind, value)) {
      log::warn!("fluxer: couldn't keep the settings: {err}");
   }
}

impl File {
   fn open(path: PathBuf) -> Self {
      let held = fs::read(&path).ok().and_then(|bytes| {
         serde_json::from_slice(&bytes)
            .inspect_err(|err| log::warn!("fluxer: couldn't read the kept settings: {err}"))
            .ok()
      });
      Self {
         path,
         held: Mutex::new(held.unwrap_or_default()),
      }
   }

   fn read(&self, user: u64, kind: &str) -> Option<String> {
      let held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
      held.get(&user.to_string())?.get(kind).cloned()
   }

   fn others(&self, user: u64) -> BTreeMap<u64, String> {
      let held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
      held
         .get(&user.to_string())
         .into_iter()
         .flatten()
         .filter_map(|(kind, proto)| Some((kind.parse().ok()?, proto.clone())))
         .filter(|(kind, _)| *kind != MAIN)
         .collect()
   }

   #[expect(clippy::significant_drop_tightening, reason = "one write to the file at a time")]
   fn write(&self, user: u64, kind: &str, proto: &str) -> io::Result<()> {
      let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
      let before = held.entry(user.to_string()).or_default().insert(kind.to_owned(), proto.to_owned());
      if before.as_deref() == Some(proto) {
         return Ok(());
      }
      save(&self.path, &held)
   }
}

fn save(path: &Path, held: &Kept) -> io::Result<()> {
   if let Some(dir) = path.parent() {
      fs::create_dir_all(dir)?;
   }
   let staged = path.with_extension("json.tmp");
   fs::write(&staged, serde_json::to_vec(held).map_err(io::Error::other)?)?;
   fs::rename(&staged, path)
}

#[cfg(test)]
mod tests {
   use std::{env, fs, process};

   use super::{File, NOTIFICATIONS};

   #[test]
   fn is_there_after_a_restart() {
      let dir = env::temp_dir().join(format!("sunbird-kept-{}", process::id()));
      let path = dir.join("sunbird").join("kept.json");
      let file = File::open(path.clone());
      assert_eq!(file.read(1, "1"), None);
      file.write(1, "1", "one").unwrap();
      file.write(1, "2", "two").unwrap();
      file.write(1, NOTIFICATIONS, "16").unwrap();
      file.write(5, "1", "other").unwrap();
      file.write(1, "1", "new").unwrap();
      let again = File::open(path.clone());
      let read = [(1, "1"), (1, "2"), (1, NOTIFICATIONS), (5, "1"), (5, "2")].map(|(user, kind)| again.read(user, kind));
      let read = read.each_ref().map(Option::as_deref);
      assert_eq!(read, [Some("new"), Some("two"), Some("16"), Some("other"), None]);
      assert_eq!(again.others(1).into_iter().collect::<Vec<_>>(), [(2, "two".to_owned())]);
      fs::write(&path, "{ half").unwrap();
      let broken = File::open(path);
      assert_eq!(broken.read(1, "1"), None);
      broken.write(1, "1", "back").unwrap();
      fs::remove_dir_all(dir).unwrap();
   }
}
