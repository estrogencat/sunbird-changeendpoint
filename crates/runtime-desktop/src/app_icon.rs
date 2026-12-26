//! The App Icon setting: the install's own icon, Discord's where that is
//! Sunbird's mark, or an image of the user's.
//!
//! The choice is `icon=` in `launcher.conf`. A chosen PNG is drawn into
//! `icon-<crc>` beside it as the one file this OS reads, an `.icns`, an `.ico`
//! or a square PNG, named after its contents because Explorer and Linux
//! desktops cache an icon by its path. `phoenix_ui_desktop::set_app_icon`
//! shows it for this run, and the macOS and Linux launchers read both to draw
//! the copy of Discord and the menu entries they write.

use std::path::{
   Path,
   PathBuf,
};

use phoenix_icon::Image;
use phoenix_ui_desktop::Pick;

use crate::config::{
   self,
   AppIcon,
};

/// The largest size drawn: an `.icns` holds 1024 pixels a side.
const KEEP: u16 = 1024;
/// A 4096 pixel square of noise stays under this, so anything larger is no
/// icon and is refused before it is read into memory.
const MAX_BYTES: u64 = 96 << 20;

#[cfg(target_os = "macos")]
const EXTENSION: &str = "icns";
#[cfg(windows)]
const EXTENSION: &str = "ico";
#[cfg(target_os = "linux")]
const EXTENSION: &str = "png";

const PICK: Pick = Pick {
   title:      "Choose an App Icon (.png)",
   label:      "PNG Images",
   extensions: &["png"],
};

fn home() -> Option<PathBuf> {
   phoenix_runtime::state().map(|state| state.home.clone())
}

fn is_drawn(path: &Path) -> bool {
   path.extension().is_some_and(|ext| ext == EXTENSION)
      && path
         .file_stem()
         .and_then(|stem| stem.to_str())
         .and_then(|stem| stem.strip_prefix("icon-"))
         .is_some_and(|crc| crc.len() == 8 && crc.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Every drawn icon in `home`: the chosen image's, and any a crash left.
fn drawn(home: &Path) -> Vec<PathBuf> {
   std::fs::read_dir(home)
      .into_iter()
      .flatten()
      .filter_map(Result::ok)
      .map(|entry| entry.path())
      .filter(|path| is_drawn(path))
      .collect()
}

/// The chosen image's drawn icon: the newest, when a crash left an older one.
fn chosen(home: &Path) -> Option<PathBuf> {
   drawn(home).into_iter().max_by_key(|path| {
      std::fs::metadata(path)
         .and_then(|meta| meta.modified())
         .ok()
   })
}

/// `image` as the file this OS takes an icon from.
fn draw(image: &Image) -> Result<Vec<u8>, phoenix_icon::Error> {
   #[cfg(target_os = "macos")]
   return phoenix_icon::icns(image);
   #[cfg(windows)]
   return phoenix_icon::ico(image);
   // Menus and panels scale it, and none draws an app's icon larger.
   #[cfg(target_os = "linux")]
   return image.render(phoenix_icon::Shape::Square, 512);
}

/// What the setting's row says under its title.
pub fn description() -> String {
   let on = match config::load().icon {
      AppIcon::Custom => "Your image is on.",
      AppIcon::Discord if cfg!(target_os = "macos") => "Discord's icon is on.",
      _ if cfg!(windows) => "Discord's icon is on.",
      _ => "Sunbird's icon is on.",
   };
   let place = if cfg!(target_os = "macos") {
      "A PNG you choose shows in the Dock at once, and in Finder and Launchpad once Sunbird starts \
       again. That start asks for your keychain password, as one after a Discord update does."
   } else if cfg!(windows) {
      "A PNG you choose shows on the shortcuts that start Sunbird at once, and on the taskbar once \
       Discord starts again."
   } else {
      "A PNG you choose shows on Sunbird's entries in your app menu, which your desktop also draws \
       on the taskbar."
   };
   format!("{on} {place}")
}

/// Asks for a PNG and makes it the icon. Blocks on the picker, so it runs on
/// a thread of its own.
pub fn choose() {
   std::thread::spawn(|| {
      let Some(path) = phoenix_ui_desktop::pick_path(&PICK) else {
         return;
      };
      report(set_image(&path), "App icon changed.");
   });
}

/// Goes back to the install's own icon, or to Discord's.
pub fn reset(to: AppIcon) {
   std::thread::spawn(move || {
      let done = home()
         .ok_or_else(|| "the runtime has not started".to_owned())
         .and_then(|home| {
            config::save_icon(to)?;
            let shown = show(live(to, &home).as_deref());
            if shown.is_ok() {
               // Shortcuts and entries stop naming the file before it goes.
               for old in drawn(&home) {
                  let _ = std::fs::remove_file(old);
               }
            }
            shown
         });
      report(done, "App icon changed.");
   });
}

fn report(done: Result<(), String>, changed: &str) {
   match done {
      Ok(()) => phoenix_ui_desktop::toast(changed),
      Err(err) => {
         log::warn!("app icon: {err}");
         phoenix_ui_desktop::toast(&format!("Could not change the app icon: {err}"));
      },
   }
   crate::settings::refresh();
}

fn set_image(path: &Path) -> Result<(), String> {
   let home = home().ok_or("the runtime has not started")?;
   let read = |err: std::io::Error| format!("{}: {err}", path.display());
   if std::fs::metadata(path).map_err(read)?.len() > MAX_BYTES {
      return Err(format!("{} is too large for an icon", path.display()));
   }
   let image = Image::from_png(std::fs::read(path).map_err(read)?, KEEP)
      .map_err(|err| format!("Sunbird cannot draw that PNG: {err}"))?;
   let data = draw(&image).map_err(|err| err.to_string())?;
   let file = home.join(format!("icon-{:08x}.{EXTENSION}", crc32fast::hash(&data)));
   // Written aside and moved, so a launcher never reads half an icon.
   let tmp = file.with_extension("tmp");
   std::fs::write(&tmp, data)
      .and_then(|()| std::fs::rename(&tmp, &file))
      .map_err(|err| format!("{}: {err}", file.display()))?;
   config::save_icon(AppIcon::Custom)?;
   let shown = show(Some(&file));
   if shown.is_ok() {
      // This file and no other: the last image's is still beside it, and the
      // Dock reads its file only after this returns.
      for old in drawn(&home).into_iter().filter(|old| *old != file) {
         let _ = std::fs::remove_file(old);
      }
   }
   shown
}

/// Shows `file` for this run wherever this OS lets a running app, or what
/// the install has for `None`.
fn show(file: Option<&Path>) -> Result<(), String> {
   match phoenix_ui_desktop::set_app_icon(file) {
      Ok(()) | Err(phoenix_ui_desktop::Error::Unsupported) => Ok(()),
      Err(err) => Err(err.to_string()),
   }
}

/// The file to show for `icon`, or `None` for what the install has.
#[cfg(not(target_os = "macos"))]
fn live(icon: AppIcon, home: &Path) -> Option<PathBuf> {
   (icon == AppIcon::Custom).then(|| chosen(home)).flatten()
}

/// The file to put in the Dock for `icon`, or `None` when this copy of
/// Discord already has it.
///
/// `sunbird-macos.sh` draws the copy when it next starts it: `Custom.icns`
/// for a chosen image, Discord's own by leaving `CFBundleIconName` (its asset
/// catalog's icon, which outranks any file), else `Sunbird.icns`. Until then
/// the copy shows the last choice, so the Dock tile is set from the file.
#[cfg(target_os = "macos")]
fn live(icon: AppIcon, home: &Path) -> Option<PathBuf> {
   let catalog = phoenix_ui_desktop::bundle_info("CFBundleIconName").is_some();
   let named = phoenix_ui_desktop::bundle_info("CFBundleIconFile");
   // <launcher's home>/Sunbird.app/Contents/MacOS/<executable>
   let executable = std::env::current_exe().ok()?;
   let contents = executable.parent()?.parent()?;
   let file = match icon {
      AppIcon::Custom => chosen(home)?,
      AppIcon::Discord if catalog => return None,
      // Discord ships one, and the launcher adds only these two.
      AppIcon::Discord => {
         std::fs::read_dir(contents.join("Resources"))
            .ok()?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| {
               path.extension().is_some_and(|ext| ext == "icns")
                  && !path
                     .file_stem()
                     .is_some_and(|stem| stem == "Sunbird" || stem == "Custom")
            })?
      },
      AppIcon::Default if !catalog && named.as_deref() == Some("Sunbird") => return None,
      AppIcon::Default => contents.parent()?.parent()?.join("Sunbird.icns"),
   };
   file.is_file().then_some(file)
}

/// Shows the saved choice when this run starts without it: on macOS whatever
/// the copy of Discord was not drawn with yet, and elsewhere a chosen image
/// on the shortcuts and entries written since it was chosen.
pub fn start() {
   let icon = config::load().icon;
   if icon != AppIcon::Custom && !cfg!(target_os = "macos") {
      return;
   }
   std::thread::spawn(move || {
      let Some(home) = home() else {
         return;
      };
      if let Some(file) = live(icon, &home)
         && let Err(err) = phoenix_ui_desktop::set_app_icon(Some(&file))
      {
         log::info!("app icon: {err}");
      }
   });
}

#[cfg(test)]
mod tests {
   use std::path::Path;

   use super::{
      EXTENSION,
      is_drawn,
   };

   #[test]
   fn only_drawn_icons_are_removed() {
      assert!(is_drawn(Path::new(&format!(
         "/home/icon-00c0ffee.{EXTENSION}"
      ))));
      for name in [
         "icon-original",
         "icon-abc",
         "icon-0000000z",
         "icon-012345678",
      ] {
         assert!(!is_drawn(Path::new(&format!("/home/{name}.{EXTENSION}"))));
      }
      assert!(!is_drawn(Path::new("/home/icon-00c0ffee.tmp")));
      assert!(!is_drawn(Path::new(&format!("/home/launcher.{EXTENSION}"))));
      assert!(!is_drawn(Path::new("/home/launcher.conf")));
   }
}
