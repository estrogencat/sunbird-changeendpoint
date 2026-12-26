//! `launcher.conf` in Sunbird's home: `key=value` lines that the launchers
//! read too (`crates/inject`, `scripts/sunbird-{linux,macos}.sh`), so it stays
//! plain enough for `/bin/sh` and needs no parser crate there.

use std::{
   path::PathBuf,
   sync::{
      Mutex,
      PoisonError,
   },
};

use phoenix_runtime::update::Channel;
use phoenix_ui_desktop::Autostart;

/// What shows as the app's icon, `icon=` in the config. The macOS and Linux
/// launchers read it too, to draw the copy of Discord and the menu entries
/// they write.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AppIcon {
   /// What the install shows: Sunbird's mark in the Dock and in Linux menus,
   /// and Discord's own elsewhere.
   #[default]
   Default,
   /// Discord's own, where the default is Sunbird's mark.
   Discord,
   /// The image the user chose, drawn into the home's `icon-<crc>` file.
   Custom,
}

impl AppIcon {
   const fn name(self) -> &'static str {
      match self {
         Self::Default => "default",
         Self::Discord => "discord",
         Self::Custom => "custom",
      }
   }

   fn parse(value: &str) -> Self {
      match value.trim() {
         "discord" => Self::Discord,
         "custom" => Self::Custom,
         _ => Self::Default,
      }
   }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
// The launcher.conf keys are flags by design, apart from the channel and the
// icon; the launchers read them as plain booleans.
#[expect(clippy::struct_excessive_bools, reason = "the config's keys are flags")]
pub struct LauncherConfig {
   /// The first-launch modal was answered or dismissed.
   pub onboarded:          bool,
   /// The OS starts Sunbird's launcher at login.
   pub auto_start:         bool,
   /// Windows opens Discord in the tray at login.
   pub start_minimized:    bool,
   /// The launcher downloads a newer loader before each start.
   pub auto_update:        bool,
   /// Check themes installed from HTTPS links at startup.
   pub update_themes:      bool,
   /// The loader rewrites `build_expiry`'s state so the build never reads
   /// as expired. On by default; an alpha install outlives its build stamp.
   pub patch_build_expiry: bool,
   /// Unlocks unsupported developer tools (like installing any Discord build
   /// from manifests on Windows) and marks `/debug` reports accordingly.
   pub developer_mode:     bool,
   /// Sunbird's tray icon (menu bar icon on macOS) shows.
   pub tray_icon:          bool,
   /// Let long drafts use the space below plugin buttons.
   pub wide_composer:      bool,
   /// Where the launcher fetches the loader from on its next start, which
   /// the runtime's update checks follow from then on.
   pub channel:            Channel,
   pub icon:               AppIcon,
}

impl Default for LauncherConfig {
   fn default() -> Self {
      Self {
         onboarded:          false,
         auto_start:         true,
         start_minimized:    false,
         auto_update:        true,
         update_themes:      false,
         patch_build_expiry: true,
         developer_mode:     false,
         tray_icon:          true,
         wide_composer:      false,
         channel:            Channel::Stable,
         icon:               AppIcon::Default,
      }
   }
}

impl LauncherConfig {
   /// Reads `text`, keeping the default for every key it lacks or can't read.
   #[must_use]
   pub fn parse(text: &str) -> Self {
      let mut config = Self::default();
      for line in text.lines() {
         let Some((key, value)) = line.split_once('=') else {
            continue;
         };
         if key.trim() == "channel" {
            config.channel = Channel::parse(value).unwrap_or_default();
            continue;
         }
         if key.trim() == "icon" {
            config.icon = AppIcon::parse(value);
            continue;
         }
         let value = match value.trim() {
            "true" => true,
            "false" => false,
            _ => continue,
         };
         match key.trim() {
            "onboarded" => config.onboarded = value,
            "auto_start" => config.auto_start = value,
            "start_minimized" => config.start_minimized = value,
            "auto_update" => config.auto_update = value,
            "update_themes" => config.update_themes = value,
            "patch_build_expiry" => config.patch_build_expiry = value,
            "developer_mode" => config.developer_mode = value,
            "tray_icon" => config.tray_icon = value,
            "wide_composer" => config.wide_composer = value,
            _ => {},
         }
      }
      config
   }

   #[must_use]
   pub fn render(self) -> String {
      let mut text = format!(
         "onboarded={}\nauto_start={}\nstart_minimized={}\nauto_update={}\nupdate_themes={}\npatch_build_expiry={}\ndeveloper_mode={}\ntray_icon={}\nwide_composer={}\n",
         self.onboarded,
         self.auto_start,
         self.start_minimized,
         self.auto_update,
         self.update_themes,
         self.patch_build_expiry,
         self.developer_mode,
         self.tray_icon,
         self.wide_composer
      );
      text.push_str("channel=");
      text.push_str(self.channel.name());
      text.push_str("\nicon=");
      text.push_str(self.icon.name());
      text.push('\n');
      text
   }

   const fn autostart(self) -> Autostart {
      match (self.auto_start, self.start_minimized) {
         (false, _) => Autostart::Disabled,
         (true, false) => Autostart::Normal,
         (true, true) => Autostart::Minimized,
      }
   }
}

fn path() -> Option<PathBuf> {
   phoenix_runtime::state().map(|state| state.home.join("launcher.conf"))
}

/// The config in `home`, for the startup paths that run before the runtime's
/// state exists: the defaults when no config exists yet, `None` when one
/// exists but cannot be read.
#[must_use]
pub fn read(home: &std::path::Path) -> Option<LauncherConfig> {
   match std::fs::read_to_string(home.join("launcher.conf")) {
      Ok(text) => Some(LauncherConfig::parse(&text)),
      Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
         Some(LauncherConfig::default())
      },
      Err(_) => None,
   }
}

/// The file as last read or written, since the settings page reads it every
/// frame.
static CURRENT: Mutex<Option<LauncherConfig>> = Mutex::new(None);

/// Keeps config and login entry writes in order across save workers.
static SAVE: Mutex<()> = Mutex::new(());

/// Set when the config file exists but could not be read, so save refuses to
/// overwrite a file whose contents were never seen.
static UNREADABLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// The saved config, or the defaults when there is none yet.
pub fn load() -> LauncherConfig {
   snapshot(&CURRENT)
}

fn snapshot(current: &Mutex<Option<LauncherConfig>>) -> LauncherConfig {
   *current
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .get_or_insert_with(load_from_disk)
}

fn load_from_disk() -> LauncherConfig {
   path().map_or_else(LauncherConfig::default, |path| {
      match std::fs::read_to_string(&path) {
         Ok(text) => LauncherConfig::parse(&text),
         Err(err) if err.kind() == std::io::ErrorKind::NotFound => LauncherConfig::default(),
         Err(err) => {
            log::warn!("launcher.conf could not be read: {err}");
            UNREADABLE.store(true, std::sync::atomic::Ordering::Relaxed);
            LauncherConfig::default()
         },
      }
   })
}

/// Changes the config [`load`] returns from now on, without saving it.
pub fn update(change: impl FnOnce(&mut LauncherConfig)) {
   let mut current = CURRENT.lock().unwrap_or_else(PoisonError::into_inner);
   let config = current.get_or_insert_with(load_from_disk);
   let before = config.auto_update;
   change(config);
   let turned_on = config.auto_update && !before;
   drop(current);
   // an older launcher would bring upstream's Sunbird on the next start, so it
   // is replaced right away
   if turned_on {
      std::thread::spawn(|| {
         phoenix_runtime::update::check_and_notify();
         crate::recovery::refresh_launcher();
      });
   }
}

/// Writes the current config and updates the OS login entry to match it.
fn save() -> Result<(), String> {
   let _writing = SAVE.lock().unwrap_or_else(PoisonError::into_inner);
   let config = load();
   write(config)?;
   phoenix_ui_desktop::set_autostart(config.autostart()).map_err(|err| err.to_string())
}

/// Writes a snapshot. Callers hold [`SAVE`].
fn write(config: LauncherConfig) -> Result<(), String> {
   if UNREADABLE.load(std::sync::atomic::Ordering::Relaxed) {
      return Err("launcher.conf could not be read, leaving it untouched".to_owned());
   }
   let path = path().ok_or("the runtime has not started")?;
   // Written aside and moved, so a crash mid-write never leaves a partial
   // config a next start would read without its keys.
   let tmp = path.with_extension("conf.tmp");
   std::fs::write(&tmp, config.render())
      .and_then(|()| std::fs::rename(&tmp, &path))
      .map_err(|err| format!("{}: {err}", path.display()))
}

/// Saves `icon` as the one the launchers draw from their next start, keeping
/// the old one when it can't be saved. Only the file is written: the login
/// entry has nothing to do with it.
pub fn save_icon(icon: AppIcon) -> Result<(), String> {
   let _writing = SAVE.lock().unwrap_or_else(PoisonError::into_inner);
   let before = load().icon;
   update(|config| config.icon = icon);
   write(load())
      .inspect_err(|_| update(|config| config.icon = before))
}

/// A login entry failure after the file changed would make the updater
/// discard the staged Discord build even though its channel was saved.
pub fn save_channel(channel: Channel) -> Result<(), String> {
   let _writing = SAVE.lock().unwrap_or_else(PoisonError::into_inner);
   persist_channel(&CURRENT, channel, write)?;
   log::info!("update channel: {} from the next start", channel.name());
   Ok(())
}

fn persist_channel(
   current: &Mutex<Option<LauncherConfig>>,
   channel: Channel,
   persist: impl FnOnce(LauncherConfig) -> Result<(), String>,
) -> Result<(), String> {
   let mut next = snapshot(current);
   next.channel = channel;
   persist(next)?;
   // Keep edits the settings page made while the file was being written.
   let mut current = current.lock().unwrap_or_else(PoisonError::into_inner);
   current.get_or_insert(next).channel = channel;
   drop(current);
   Ok(())
}

/// Saves the current config, logging and toasting what failed.
pub fn save_or_report() {
   report(save());
}

/// Saves a switch that leaves the login entry as it is, so an install
/// without the launcher, where that entry can't be written, saves it too.
pub fn save_switch_or_report() {
   let written = {
      let _writing = SAVE.lock().unwrap_or_else(PoisonError::into_inner);
      write(load())
   };
   report(written);
}

fn report(saved: Result<(), String>) {
   if let Err(err) = saved {
      log::warn!("launcher.conf: {err}");
      phoenix_ui_desktop::toast(&format!("Could not save Sunbird's settings: {err}"));
   }
}

#[cfg(test)]
mod tests {
   use super::{
      AppIcon,
      Channel,
      LauncherConfig,
      Mutex,
      persist_channel,
      snapshot,
   };

   #[test]
   fn channel_is_published_only_after_the_file_write_succeeds() {
      let before = LauncherConfig::default();
      let current = Mutex::new(Some(before));
      let change = Channel::Prerelease;
      let failed = persist_channel(&current, change, |next| {
         assert_eq!(next.channel, change);
         assert_eq!(snapshot(&current), before);
         Err("write failed".to_owned())
      });
      assert!(failed.is_err());
      assert_eq!(snapshot(&current), before);

      persist_channel(&current, change, |next| {
         assert_eq!(next.channel, change);
         current.lock().unwrap().as_mut().unwrap().tray_icon = false;
         Ok(())
      })
      .unwrap();
      assert_eq!(snapshot(&current), LauncherConfig {
         channel: change,
         tray_icon: false,
         ..before
      });
   }

   #[test]
   fn missing_file_means_defaults() {
      assert_eq!(LauncherConfig::parse(""), LauncherConfig::default());
      let defaults = LauncherConfig::default();
      assert!(
         !defaults.onboarded
            && defaults.auto_start
            && !defaults.start_minimized
            && defaults.auto_update
            && !defaults.update_themes
            && defaults.patch_build_expiry
            && !defaults.developer_mode
            && defaults.tray_icon
            && !defaults.wide_composer
            && defaults.channel == Channel::Stable
            && defaults.icon == AppIcon::Default
      );
   }

   #[test]
   fn round_trips_and_skips_junk() {
      let config = LauncherConfig {
         onboarded:          true,
         auto_start:         false,
         start_minimized:    true,
         auto_update:        false,
         update_themes:      true,
         patch_build_expiry: false,
         developer_mode:     true,
         tray_icon:          false,
         wide_composer:      true,
         channel:            Channel::Prerelease,
         icon:               AppIcon::Custom,
      };
      assert_eq!(LauncherConfig::parse(&config.render()), config);
      let parsed = LauncherConfig::parse(
         "# comment\r\nauto_update = false\r\nonboarded=yes\nother=true\nauto_start\n",
      );
      assert_eq!(parsed, LauncherConfig {
         auto_update: false,
         ..LauncherConfig::default()
      });
      assert_eq!(
         LauncherConfig::parse("channel = prerelease\r\n").channel,
         Channel::Prerelease
      );
      assert_eq!(
         LauncherConfig::parse("channel=nightly\n").channel,
         Channel::Stable
      );
      assert_eq!(
         LauncherConfig::parse("icon = discord\r\n").icon,
         AppIcon::Discord
      );
      assert_eq!(LauncherConfig::parse("icon=round\n").icon, AppIcon::Default);
   }
}
