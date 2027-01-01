//! Merges the phone's Discord splits with the site's loader under the installed
//! package and label. Only Developer Mode can pick a build outside the pin.

use std::{
   collections::{
      BTreeMap,
      HashSet,
   },
   ffi::CStr,
   sync::{
      Mutex,
      MutexGuard,
      OnceLock,
      PoisonError,
   },
   thread,
   time::Instant,
};

use patcher::{
   Gate,
   Icon,
   LOADER,
   Library,
   PackageName,
   Payload,
   Runtime,
   frida,
   manifest::Info,
   zip,
};
pub use phoenix_runtime::update::android::Build;
use phoenix_runtime::{
   developer_mode,
   fetch,
   update::android::{
      self,
      DENSITIES,
      Download,
   },
};
use phoenix_sigs::PLUGIN_BUNDLE;
use sha2::{
   Digest,
   Sha256,
};

/// Under [`fetch::LIMIT`], which caps one response.
const CHUNK: usize = 4 << 20;
/// Mobile networks stall for longer than the read timeout mid-split, and a
/// range costs little to fetch again.
const RETRIES: u32 = 3;
const RETRY_WAIT: std::time::Duration = std::time::Duration::from_secs(2);
/// This phone's ABI split and the directory its libraries sit in.
const ABI: (&str, &str) = if cfg!(target_arch = "x86_64") {
   ("config.x86_64", "x86_64")
} else if cfg!(target_arch = "arm") {
   ("config.armeabi_v7a", "armeabi-v7a")
} else {
   ("config.arm64_v8a", "arm64-v8a")
};

/// A running update: its steps in order, the one under way, and the bytes
/// downloaded of all its splits.
#[derive(Clone)]
pub struct Progress {
   pub steps:   Vec<Step>,
   pub at:      usize,
   pub done:    usize,
   pub total:   usize,
   /// When the downloads began, for their speed.
   pub started: Option<Instant>,
}

#[derive(Clone)]
pub struct Step {
   /// What it does, like "Download native libraries".
   pub label: String,
   /// The bytes a download fetches.
   pub size:  Option<usize>,
}

impl Progress {
   /// The bytes step `index` has fetched.
   #[must_use]
   pub fn fetched(&self, index: usize) -> usize {
      let before = self.steps[..index.min(self.steps.len())]
         .iter()
         .filter_map(|step| step.size)
         .sum::<usize>();
      let size = self
         .steps
         .get(index)
         .and_then(|step| step.size)
         .unwrap_or(0);
      self.done.saturating_sub(before).min(size)
   }

   /// How much of the download is done, from 0 to 1.
   #[must_use]
   pub fn fraction(&self) -> f64 {
      #[expect(
         clippy::cast_precision_loss,
         reason = "a bar's width needs no byte precision"
      )]
      let fraction = if self.total == 0 {
         0.0
      } else {
         self.done as f64 / self.total as f64
      };
      fraction.clamp(0.0, 1.0)
   }

   #[must_use]
   pub fn percent(&self) -> u32 {
      #[expect(
         clippy::cast_possible_truncation,
         clippy::cast_sign_loss,
         reason = "a percentage between 0 and 100"
      )]
      let percent = (self.fraction() * 100.0).round() as u32;
      percent
   }

   /// Bytes a second so far, and the seconds left at that pace.
   #[must_use]
   pub fn pace(&self) -> Option<(f64, u64)> {
      let seconds = self.started?.elapsed().as_secs_f64();
      if seconds < 1.0 || self.done == 0 || self.done >= self.total {
         return None;
      }
      #[expect(
         clippy::cast_precision_loss,
         reason = "a download's speed needs no byte precision"
      )]
      let speed = self.done as f64 / seconds;
      #[expect(
         clippy::cast_precision_loss,
         clippy::cast_possible_truncation,
         clippy::cast_sign_loss,
         reason = "whole seconds left, never negative"
      )]
      let left = ((self.total - self.done) as f64 / speed).ceil() as u64;
      Some((speed, left))
   }
}

#[derive(Clone)]
pub enum State {
   /// Unchecked, or no newer build.
   Current,
   Available(Build),
   Running(Build, Progress),
   Failed {
      build:    Build,
      error:    String,
      /// How far it got, which the page marks the failed step in.
      progress: Option<Progress>,
   },
   /// Android's installer has it.
   Handed(Build),
}

static STATE: Mutex<State> = Mutex::new(State::Current);
static INSTALLED: OnceLock<Info> = OnceLock::new();
/// Set by the banner, so the update page opens once Settings shows.
static OPEN_PAGE: Mutex<Option<Instant>> = Mutex::new(None);

fn state_mut() -> MutexGuard<'static, State> {
   STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

fn set(state: State) {
   *state_mut() = state;
   phoenix_runtime::refresh_settings();
}

#[must_use]
pub fn state() -> State {
   state_mut().clone()
}

/// The installed Discord's version name, once checked.
#[must_use]
pub fn installed_name() -> &'static str {
   INSTALLED.get().map_or("", |info| &info.version_name)
}

pub fn downgrade(build: &Build) -> bool {
   INSTALLED
      .get()
      .is_some_and(|info| build.version_code < info.version_code)
}

/// The bytes this phone downloads for `build`.
#[must_use]
pub fn download_size(build: &Build) -> usize {
   wanted(build).map_or(0, |splits| splits.iter().map(|split| split.size).sum())
}

/// Whether Settings should open the update page, once.
pub fn take_open_page() -> bool {
   /// Settings shows well within this after the banner's tap.
   const FRESH: std::time::Duration = std::time::Duration::from_secs(15);
   OPEN_PAGE
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .take()
      .is_some_and(|tapped| tapped.elapsed() < FRESH)
}

/// Opens Settings, which then shows the update page.
pub fn open_page() {
   *OPEN_PAGE.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
   if let Err(err) = crate::install::open_in_app("discord://app/settings") {
      *OPEN_PAGE.lock().unwrap_or_else(PoisonError::into_inner) = None;
      log::warn!("discord update: opening Settings: {err}");
   }
}

/// Looks for a newer checked build, and offers it once no other banner shows.
pub fn check() {
   match newer() {
      Ok(Some(build)) => {
         log::info!("discord update: {} is ready", build.version_code);
         let name = build.version_name.clone();
         let code = build.version_code;
         {
            let mut state = state_mut();
            if matches!(*state, State::Running(..))
               || matches!(&*state, State::Failed { build, .. } | State::Handed(build) if build.manual)
            {
               return;
            }
            *state = State::Available(build);
         }
         phoenix_runtime::refresh_settings();
         // The Updater page keeps offering it after the banner's one showing.
         if !phoenix_runtime::first_time("discord-build-notice", &code.to_string()) {
            return;
         }
         // A banner replaces the one showing, so this waits its turn.
         for _ in 0..60 {
            if !crate::patches::banners::busy() {
               break;
            }
            thread::sleep(std::time::Duration::from_millis(500));
         }
         crate::patches::banners::show_banner(
            "Discord update available".to_owned(),
            Some(format!("{name}, checked for Sunbird. Tap to update")),
            Some("res://ic_mana_puzzle_piece_retry".to_owned()),
            Some(crate::ACCENT),
            // Stays until tapped, since it shows once per build.
            0,
            crate::patches::banners::BannerAction::OpenDiscordUpdate,
         );
      },
      Ok(None) => {},
      Err(err) => log::info!("discord update check: {err}"),
   }
}

fn newer() -> Result<Option<Build>, String> {
   let code = installed()?.version_code;
   Ok(checked_build()?.filter(|build| build.version_code > code))
}

fn can_replace() -> Result<(), String> {
   if cfg!(target_arch = "x86_64") {
      return Err("No Sunbird loader is available for x86_64.".to_owned());
   }
   match crate::loader::signer() {
      crate::loader::Signer::Sunbird => Ok(()),
      crate::loader::Signer::Other => {
         Err("Signed with another key, so this update cannot replace Discord.".to_owned())
      },
      crate::loader::Signer::Unknown => {
         Err("Could not verify the APK's signer, so this update cannot replace Discord.".to_owned())
      },
   }
}

fn checked_build() -> Result<Option<Build>, String> {
   can_replace()?;
   android::pinned()
}

/// The running Discord's version name and code, as its manifest says.
pub fn running() -> Option<String> {
   installed()
      .ok()
      .map(|info| format!("{} ({})", info.version_name, info.version_code))
}

/// What the running APK's manifest says.
fn installed() -> Result<&'static Info, String> {
   if let Some(info) = INSTALLED.get() {
      return Ok(info);
   }
   let base = crate::host::base_apk().map_err(|err| err.to_string())?;
   let map = crate::host::Map::open(&base).map_err(|err| format!("{base}: {err}"))?;
   let info = patcher::manifest_info(map.bytes()).map_err(|err| err.to_string())?;
   Ok(INSTALLED.get_or_init(|| info))
}

pub fn disable_developer_mode() {
   {
      let mut state = state_mut();
      match &*state {
         State::Running(build, _) if build.manual => {
            drop(state);
            let _ = crate::picker::toast("Wait for the Discord download to finish.");
            return;
         },
         State::Failed { build, .. } | State::Handed(build) if build.manual => {
            *state = State::Current;
         },
         _ => {},
      }
   }
   phoenix_runtime::set_developer_mode(false);
   thread::spawn(check);
}

/// The icon the installed APK was patched with. One that can't be read leaves
/// the update with Discord's own icon rather than stopping it.
fn installed_icon() -> Option<Icon> {
   let icon = crate::host::base_apk()
      .map_err(|err| err.to_string())
      .and_then(|base| {
         let map = crate::host::Map::open(&base).map_err(|err| format!("{base}: {err}"))?;
         patcher::icon(map.bytes()).map_err(|err| err.to_string())
      });
   icon.unwrap_or_else(|err| {
      log::warn!("discord update: the installed icon is unreadable, so Discord's stays: {err}");
      None
   })
}

/// Starts the update the page offers, unless one runs. One already handed to
/// the installer opens it again.
pub fn start(selected: Option<u32>) {
   let build = {
      let mut state = state_mut();
      let build = match (&*state, selected) {
         (State::Running(..), _) | (State::Current, None) => return,
         (_, Some(code)) => {
            if !developer_mode() {
               return;
            }
            Build::selected(code)
         },
         (State::Handed(build), None) => {
            if let Ok(path) = crate::loader::update_path(crate::loader::DISCORD_UPDATE_APK)
               && path.exists()
            {
               let build = build.clone();
               drop(state);
               if let Err(err) = crate::install::open(&path) {
                  set(State::Failed {
                     build,
                     error: err,
                     progress: None,
                  });
               }
               return;
            }
            build.clone()
         },
         (State::Available(build) | State::Failed { build, .. }, None) => build.clone(),
      };
      *state = State::Running(build.clone(), Progress {
         steps:   vec![Step {
            label: "Get ready".to_owned(),
            size:  None,
         }],
         at:      0,
         done:    0,
         total:   0,
         started: None,
      });
      build
   };
   phoenix_runtime::refresh_settings();
   thread::spawn(move || {
      let mut build = build;
      let result = if build.manual {
         can_replace().and_then(|()| {
            build.apply_pin(android::pinned().ok().flatten());
            update(&build)
         })
      } else {
         // Automatic updates follow the newest pin even on retry.
         build = newer().ok().flatten().unwrap_or(build);
         update(&build)
      };
      match result {
         Ok(()) => set(State::Handed(build)),
         Err(error) => {
            log::error!("discord update: {error}");
            let progress = match state() {
               State::Running(_, progress) => Some(progress),
               _ => None,
            };
            set(State::Failed {
               build,
               error,
               progress,
            });
         },
      }
   });
}

/// What a split holds, for the step list.
fn label(name: &str) -> String {
   match name.strip_prefix("config.") {
      None => "Discord".to_owned(),
      Some(config) if config == ABI.0.trim_start_matches("config.") => {
         "Native libraries".to_owned()
      },
      Some(config) if DENSITIES.iter().any(|(density, _)| *density == config) => {
         "Images for your screen".to_owned()
      },
      Some(language) => format!("Language pack ({language})"),
   }
}

fn update(build: &Build) -> Result<(), String> {
   let installed = installed()?;
   let splits = wanted(build)?;
   let mut progress = Progress {
      steps:   splits
         .iter()
         .map(|split| {
            let name = split.name.as_str();
            Step {
               label: if name == "base" {
                  "Download Discord".to_owned()
               } else {
                  format!("Download {}", label(name).to_lowercase())
               },
               size:  Some(split.size),
            }
         })
         .chain(
            [
               "Download the Sunbird loader",
               "Patch and sign",
               "Open the installer",
            ]
            .map(|label| {
               Step {
                  label: label.to_owned(),
                  size:  None,
               }
            }),
         )
         .collect(),
      at:      0,
      done:    0,
      total:   splits.iter().map(|split| split.size).sum(),
      started: Some(Instant::now()),
   };
   let mut apks = Vec::with_capacity(splits.len());
   for (at, split) in splits.iter().enumerate() {
      progress.at = at;
      set(State::Running(build.clone(), progress.clone()));
      let apk = download(build, split, &mut progress)?;
      if split.sha256.is_none() {
         let info = patcher::manifest_info(&apk).map_err(|err| format!("{}: {err}", split.name))?;
         let wrong_version = split.name == "base" && info.version_code != build.version_code;
         if wrong_version || info.package != "com.discord" {
            return Err(format!(
               "{} is not Discord {}",
               split.name, build.version_code
            ));
         }
      }
      apks.push(apk);
   }

   progress.at = splits.len();
   set(State::Running(build.clone(), progress.clone()));
   let loader = crate::loader::download()?;
   // `wanted` puts the ABI split second.
   let mut libraries = carried(&apks[1])?;
   libraries.push(loader);
   let prepared = Payload {
      runtime: Some(Runtime { libraries, plugins: BTreeMap::new() }),
      frida:   None,
      gate:    Gate::Open,
   }
   .prepare()
   .map_err(|err| err.to_string())?;
   let package = installed
      .package
      .parse::<PackageName>()
      .map_err(|err| err.to_string())?;

   let icon = installed_icon();

   progress.at += 1;
   set(State::Running(build.clone(), progress.clone()));
   let apk = patcher::merge(
      &mut apks,
      &prepared,
      &package,
      installed.label.as_deref(),
      icon.as_ref(),
      &mut |line| log::info!("discord update: {line}"),
   )
   .map_err(|err| err.to_string())?;
   let path = crate::loader::update_path(crate::loader::DISCORD_UPDATE_APK)?;
   crate::loader::write_apk(&apk, &path)?;
   drop(apk);
   drop(apks);

   progress.at += 1;
   set(State::Running(build.clone(), progress));
   crate::install::open(&path)
}

/// The libraries the installed APK carries beside the loader that Discord's
/// own ABI split lacks, like `ShadowHook`'s probe, so the update keeps them.
/// The loader and the plugin bundle are made anew. The site's Frida gadget
/// stays behind, since its script still bundles the plugins it was patched
/// with.
fn carried(abi: &[u8]) -> Result<Vec<Library>, String> {
   let base = crate::host::base_apk().map_err(|err| err.to_string())?;
   // An install from separate splits keeps its libraries in the ABI split
   // beside the base.
   let split = std::path::Path::new(&base)
      .with_file_name(format!("split_{}.apk", ABI.0))
      .to_str()
      .map(str::to_owned)
      .filter(|split| std::path::Path::new(split).exists());
   let dir = format!("lib/{}/", ABI.1);
   let shipped = zip::read(abi)
      .map_err(|err| err.to_string())?
      .into_iter()
      .map(|record| record.name)
      .collect::<HashSet<String>>();
   let mut libraries = Vec::new();
   for path in std::iter::once(base).chain(split) {
      let map = crate::host::Map::open(&path).map_err(|err| format!("{path}: {err}"))?;
      let installed = map.bytes();
      for record in zip::read(installed).map_err(|err| err.to_string())? {
         let Some(name) = record.name.strip_prefix(&dir) else {
            continue;
         };
         if name == LOADER || name == PLUGIN_BUNDLE || shipped.contains(&record.name) {
            continue;
         }
         if frida::FILES.contains(&name) {
            log::info!("discord update: leaving out the Frida gadget's {name}");
            continue;
         }
         let data = record
            .entry(installed)
            .data()
            .map_err(|err| err.to_string())?
            .into_owned();
         libraries.push(Library::new(name, data).map_err(|err| format!("{name}: {err}"))?);
      }
   }
   Ok(libraries)
}

fn wanted(build: &Build) -> Result<Vec<Download<'_>>, String> {
   let dpi = property(c"ro.sf.lcd_density")
      .and_then(|value| value.parse::<u32>().ok())
      .unwrap_or(480);
   let locale = property(c"persist.sys.locale").or_else(|| property(c"ro.product.locale"));
   build.wanted(ABI.0, dpi, locale.as_deref().unwrap_or("en"))
}

/// A system property, or `None` when unset.
pub fn property(name: &CStr) -> Option<String> {
   let mut value = [0u8; libc::PROP_VALUE_MAX as usize];
   // SAFETY: `value` holds PROP_VALUE_MAX bytes, the most the call writes,
   // NUL included.
   let len = unsafe { libc::__system_property_get(name.as_ptr(), value.as_mut_ptr().cast()) };
   if len <= 0 {
      return None;
   }
   CStr::from_bytes_until_nul(&value)
      .ok()?
      .to_str()
      .ok()
      .map(str::to_owned)
}

/// Downloads one split in ranges and checks its hash when pinned.
fn download(
   build: &Build,
   split: &Download<'_>,
   progress: &mut Progress,
) -> Result<Vec<u8>, String> {
   let name = &split.name;
   let url = format!("{}{name}", build.url);
   let mut bytes = Vec::new();
   bytes
      .try_reserve_exact(split.size)
      .map_err(|_| format!("Not enough memory for {name}"))?;
   let mut hash = split.sha256.map(|expected| (expected, Sha256::new()));
   while bytes.len() < split.size {
      let end = (bytes.len() + CHUNK).min(split.size) - 1;
      let range = format!("bytes={}-{end}", bytes.len());
      let mut tries = 1..=RETRIES;
      let chunk = loop {
         match fetch::get_with(&url, vec![("Range".to_owned(), range.clone())]) {
            Err(fetch::FetchError::Platform { message, .. }) if tries.next().is_some() => {
               log::warn!(
                  "discord update: {name} at {}: {message}, retrying",
                  bytes.len()
               );
               thread::sleep(RETRY_WAIT);
            },
            result => break result,
         }
      }
      .map_err(|err| {
         match err {
            fetch::FetchError::Status { status, .. } => {
               format!(
                  "{} did not download: Discord's server answered {status}",
                  label(name)
               )
            },
            other => format!("{} did not download: {other}", label(name)),
         }
      })?;
      if chunk.is_empty() || bytes.len() + chunk.len() > split.size {
         return Err(format!("{name}: the server sent {} bytes", chunk.len()));
      }
      if let Some((_, hash)) = &mut hash {
         hash.update(&chunk);
      }
      bytes.extend_from_slice(&chunk);
      progress.done += chunk.len();
      set(State::Running(build.clone(), progress.clone()));
   }
   if let Some((expected, hash)) = hash
      && phoenix_runtime::hex(&hash.finalize()) != expected
   {
      return Err(format!(
         "{} differs from the build Sunbird checked",
         label(name)
      ));
   }
   Ok(bytes)
}
