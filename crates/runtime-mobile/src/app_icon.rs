//! The launcher icon, chosen in Sunbird's settings. The image is drawn into
//! the installed APK with [`patcher::set_icon`], which is signed again and
//! handed to Android's installer the way a loader update is, so nothing is
//! downloaded.

use std::{
   sync::{
      Mutex,
      MutexGuard,
      OnceLock,
      PoisonError,
   },
   thread,
};

use patcher::{
   Icon,
   LauncherIcon,
};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

/// What the installed APK lets the settings offer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Installed {
   /// One APK signed by Sunbird, showing this icon.
   Ready(LauncherIcon),
   /// Why an APK rebuilt here could not install over it.
   Unavailable(&'static str),
}

/// Where a change of icon stands.
#[derive(Clone, PartialEq, Eq)]
pub enum State {
   Idle,
   /// The APK is being rebuilt and signed.
   Preparing,
   /// Android's installer has the rebuilt APK.
   Handed,
   Failed(String),
}

static STATE: Mutex<State> = Mutex::new(State::Idle);

fn state_mut() -> MutexGuard<'static, State> {
   STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn set(state: State) {
   *state_mut() = state;
   phoenix_runtime::refresh_settings();
}

pub fn state() -> State {
   state_mut().clone()
}

/// What the running APK shows, read once, since an install restarts the app.
pub fn installed() -> Installed {
   static INSTALLED: OnceLock<Installed> = OnceLock::new();
   *INSTALLED.get_or_init(|| {
      read().unwrap_or_else(|err| {
         log::warn!("app icon: {err}");
         Installed::Unavailable("The installed APK could not be read.")
      })
   })
}

fn read() -> Result<Installed, String> {
   let base = crate::host::base_apk().map_err(|err| err.to_string())?;
   if crate::loader::installed_from_splits(&base) {
      return Ok(Installed::Unavailable(
         "Discord is installed from split APKs. Patch it into one APK on the site to change its \
          icon here.",
      ));
   }
   match crate::loader::signer() {
      crate::loader::Signer::Sunbird => {},
      crate::loader::Signer::Other => {
         return Ok(Installed::Unavailable(
            "This Discord is signed with another key, so pick the icon in the app that patched it.",
         ));
      },
      crate::loader::Signer::Unknown => {
         return Ok(Installed::Unavailable("The installed APK could not be read."));
      },
   }
   let map = crate::host::Map::open(&base).map_err(|err| format!("{base}: {err}"))?;
   patcher::launcher_icon(map.bytes())
      .map(Installed::Ready)
      .map_err(|err| err.to_string())
}

/// Opens the document picker for the image to use.
pub fn choose() {
   crate::picker::pick(picked);
}

/// Goes back to Discord's own icon.
pub fn restore() {
   thread::spawn(|| apply(None));
}

/// Runs on the picker's thread, which the rebuild keeps for a few seconds.
fn picked(picked: crate::picker::Picked) {
   let png = match picked {
      Ok(Some((_, bytes))) => bytes,
      Ok(None) => return,
      Err(err) => return failed(format!("The file picker failed: {err}")),
   };
   if !png.starts_with(PNG) {
      return failed("The icon has to be a PNG image".to_owned());
   }
   match Icon::from_png(png) {
      Ok(icon) => apply(Some(&icon)),
      Err(patcher::Error::Icon(reason)) => failed(format!("That PNG can't be the icon: {reason}")),
      Err(err) => failed(format!("That PNG can't be the icon: {err}")),
   }
}

fn failed(message: String) {
   log::error!("app icon: {message}");
   let _ = crate::picker::toast(&message);
   set(State::Failed(message));
}

/// Rebuilds the installed APK with `icon`, or with Discord's own for `None`,
/// and opens Android's installer on it. A second one waits for the first.
fn apply(icon: Option<&Icon>) {
   {
      let mut state = state_mut();
      if *state == State::Preparing {
         return;
      }
      *state = State::Preparing;
   }
   phoenix_runtime::refresh_settings();
   match rebuild(icon) {
      Ok(()) => set(State::Handed),
      Err(err) => failed(format!("The icon was not changed: {err}")),
   }
}

fn rebuild(icon: Option<&Icon>) -> Result<(), String> {
   if let Installed::Unavailable(reason) = installed() {
      return Err(reason.to_owned());
   }
   let base = crate::host::base_apk().map_err(|err| err.to_string())?;
   let path = crate::loader::update_path(crate::loader::ICON_UPDATE_APK)?;
   let map = crate::host::Map::open(&base).map_err(|err| format!("{base}: {err}"))?;
   let apk = patcher::set_icon(map.bytes(), icon).map_err(|err| err.to_string())?;
   crate::loader::write_apk(&apk, &path)?;
   crate::install::open(&path)
}
