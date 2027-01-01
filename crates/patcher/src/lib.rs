//! Patches Discord's split APKs so Phoenix starts with phoenix inside it, for
//! the command line and, built to wasm, the site.
//!
//! - The base split's launcher always picks Phoenix.
//! - The host library's access gate returns true, and its `DT_NEEDED`
//!   `liblog.so` becomes the loader.
//! - The loader, the libraries it needs and the plugin bundle land next to the
//!   host library in its ABI split.
//! - [`Gate::Stock`] skips the patches above for Discord as it ships, which
//!   still installs from one merged APK.
//! - Output is signed with phoenix's key, either split by split for `adb
//!   install-multiple` or merged into one APK, which is what a browser download
//!   can install.

mod arsc;
mod bytes;
mod dex;
pub mod frida;
mod host;
mod icon;
mod icon_aliases;
pub mod ios;
pub mod manifest;
mod sign;
pub mod zip;

use std::{
   borrow::Cow,
   collections::{
      BTreeMap,
      HashMap,
      HashSet,
   },
   fmt::{
      self,
      Write,
   },
   io::Read,
   iter,
   ops::Range,
   str::FromStr,
};

use base64::{
   Engine,
   prelude::BASE64_STANDARD,
};
pub use dex::FontResolver;
use flate2::read::GzDecoder;
pub use icon::Icon;
use phoenix_sigs::{
   PLUGIN_BUNDLE,
   WASM_SUFFIX,
   file::{
      FileError,
      Machine,
   },
};

use crate::{
   icon_aliases::Format,
   zip::{
      Entry,
      Method,
      Record,
   },
};

const FONT_RESOLVER: &str = "assets/sunbird/font-resolver-v1.json";
const ICON: &str = "assets/sunbird/icon.png";
/// Discord's own copy of each launcher icon file [`ICON`] is drawn over, under
/// this and the file's path in the APK, to put back when the icon goes.
const ICON_ORIGINALS: &str = "assets/sunbird/icon/";
/// Files a patch writes anew, dropped from its input.
const GENERATED: [&str; 2] = [FONT_RESOLVER, ICON];

fn is_generated(name: &str) -> bool {
   GENERATED.contains(&name) || name.starts_with(ICON_ORIGINALS)
}

/// Finds the Android text renderer's Java font caches in the installed APK.
pub fn font_resolver(apk: &[u8]) -> Result<Option<FontResolver>, Error> {
   let records = zip::read(apk)?;
   if let Some(record) = records.iter().find(|record| record.name == FONT_RESOLVER)
      && let Ok(bytes) = record.entry(apk).data()
      && let Ok(resolver) = serde_json::from_slice(&bytes)
   {
      return Ok(Some(resolver));
   }
   scan_font_resolver(apk, &records)
}

fn scan_font_resolver(apk: &[u8], records: &[Record]) -> Result<Option<FontResolver>, Error> {
   for record in records.iter().filter(|record| is_dex(&record.name)) {
      let dex = dex::parse(record.entry(apk).data()?.into_owned())?;
      if let Some(resolver) = dex::font_resolver(&dex)? {
         return Ok(Some(resolver));
      }
   }
   Ok(None)
}

/// Where one split's search for the font resolver stands. Any failure ends it
/// without one, since the resolver is optional.
enum FontSearch {
   Looking,
   Found(FontResolver),
   Stopped,
}

impl FontSearch {
   /// The resolver as an APK entry. The same DEX files go into the signed APK,
   /// so the runtime can read it directly instead of discovering it at launch.
   fn into_entry<'a>(self) -> Result<Option<Entry<'a>>, Error> {
      if let Self::Found(resolver) = self
         && let Ok(bytes) = serde_json::to_vec(&resolver)
      {
         return Ok(Some(Entry::stored(FONT_RESOLVER.to_owned(), bytes)?));
      }
      Ok(None)
   }
}

/// Inflates and parses one dex once for both searches: `font` and, unless
/// `launcher_found`, the launcher, returned patched when this dex holds it.
/// Only the launcher's failures fail the patch.
fn patch_dex_with(
   load: impl FnOnce() -> Result<Vec<u8>, Error>,
   launcher_found: bool,
   font: &mut FontSearch,
) -> Result<Option<Vec<u8>>, Error> {
   if launcher_found && !matches!(font, FontSearch::Looking) {
      return Ok(None);
   }
   let dex = match load().and_then(dex::parse) {
      Ok(dex) => dex,
      Err(_) if launcher_found => {
         *font = FontSearch::Stopped;
         return Ok(None);
      },
      Err(error) => return Err(error),
   };
   if matches!(font, FontSearch::Looking) {
      *font = match dex::font_resolver(&dex) {
         Ok(Some(resolver)) => FontSearch::Found(resolver),
         Ok(None) => FontSearch::Looking,
         Err(_) => FontSearch::Stopped,
      };
   }
   if launcher_found {
      return Ok(None);
   }
   dex::patch(dex)
}

fn patch_dex(
   entry: &Entry<'_>,
   launcher_found: bool,
   font: &mut FontSearch,
) -> Result<Option<Vec<u8>>, Error> {
   patch_dex_with(|| entry.data().map(Cow::into_owned), launcher_found, font)
}

/// The numbers Phoenix's host name table gives `names` in `apk`.
///
/// `apk` is the base APK or one merged from the splits, and a name the build
/// lacks gets `None`. Host calls, events and their fields go by these numbers,
/// which a Discord build can renumber.
pub fn host_names(apk: &[u8], names: &[&str]) -> Result<Vec<Option<u16>>, Error> {
   let mut numbers = vec![None; names.len()];
   for record in zip::read(apk)?
      .into_iter()
      .filter(|record| is_dex(&record.name))
   {
      dex::host_numbers(record.entry(apk).data()?.into_owned(), names, &mut numbers)?;
   }
   Ok(numbers)
}

/// Sunbird's own classes, which the manifest names, after the app's last dex.
/// Built from `java/` by its `build.sh`.
fn own_dex<'a>(names: &HashSet<String>, gate: Gate) -> Result<Option<Entry<'a>>, Error> {
   const CLASSES: &[u8] = include_bytes!("../sunbird.dex");
   if gate != Gate::Open {
      return Ok(None);
   }
   // Android stops at the first gap, so the next number it is.
   let next = (2..100)
      .map(|number| format!("classes{number}.dex"))
      .find(|name| !names.contains(name))
      .ok_or(Error::Overflow)?;
   Entry::stored(next, CLASSES).map(Some)
}

fn is_dex(name: &str) -> bool {
   name
      .strip_prefix("classes")
      .and_then(|rest| rest.strip_suffix(".dex"))
      .is_some()
}

/// The package, versionCode and text label in `apk`'s manifest.
pub fn manifest_info(apk: &[u8]) -> Result<manifest::Info, Error> {
   let record = zip::read(apk)?
      .into_iter()
      .find(|record| record.name == "AndroidManifest.xml")
      .ok_or_else(|| Error::Manifest("no AndroidManifest.xml".into()))?;
   manifest::read(&record.entry(apk).data()?)
}

/// Whether `apk` is signed with Sunbird's key, so an update this crate signs
/// installs over it.
pub fn signed_by_sunbird(apk: &[u8]) -> Result<bool, Error> {
   sign::by_phoenix(apk)
}

/// The launcher icon `apk` was merged with, so an update can draw it again.
pub fn icon(apk: &[u8]) -> Result<Option<Icon>, Error> {
   zip::read(apk)?
      .into_iter()
      .find(|record| record.name == ICON)
      .map(|record| Icon::from_png(record.entry(apk).data()?.into_owned()))
      .transpose()
}

/// Whose launcher icon an APK this patcher merged shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LauncherIcon {
   /// Discord's own.
   Discord,
   /// A chosen image, with Discord's files kept to go back to.
   Custom,
   /// A chosen image from a patcher that kept none of Discord's files, so
   /// only another image can take its place.
   CustomUnkept,
}

impl LauncherIcon {
   fn of(records: &[Record]) -> Self {
      let has = |wanted: &dyn Fn(&str) -> bool| records.iter().any(|record| wanted(&record.name));
      if !has(&|name| name == ICON) {
         Self::Discord
      } else if has(&|name| name.starts_with(ICON_ORIGINALS)) {
         Self::Custom
      } else {
         Self::CustomUnkept
      }
   }
}

/// Which icon `apk` shows, and whether [`set_icon`] can put Discord's back.
pub fn launcher_icon(apk: &[u8]) -> Result<LauncherIcon, Error> {
   Ok(LauncherIcon::of(&zip::read(apk)?))
}

/// The loader's name in the APK.
pub const LOADER: &str = host::INJECTED;

#[derive(Debug, flub::Error)]
pub enum Error {
   #[error("input truncated")]
   Truncated,
   #[error("a size or offset passes 4 GiB")]
   Overflow,
   #[error("{0}")]
   Zip(String),
   #[error("{name}: {source}")]
   Inflate {
      name:   String,
      source: std::io::Error,
   },
   #[error("dex: {0}")]
   Dex(String),
   #[error("dex: {0}")]
   Parse(pokedex::error::Error),
   #[error("{0}")]
   Host(String),
   #[error(transparent)]
   Elf(FileError),
   #[error("resources.arsc: {0}")]
   Resources(String),
   #[error("AndroidManifest.xml: {0}")]
   Manifest(String),
   #[error("signing key: {0}")]
   Key(String),
   #[error("{name}: {source}")]
   Apk { name: String, source: Box<Self> },
   #[error(
      "incomplete, launcher patched: {dex}, host library patched: {host}. Pass base.apk and the \
       ABI split."
   )]
   Incomplete { dex: bool, host: bool },
   #[error("{0}")]
   Input(String),
   #[error("icon: {0}")]
   Icon(String),
}

/// A library to add next to the host library of the same machine.
pub struct Library {
   name:    String,
   machine: Machine,
   bytes:   Vec<u8>,
}

impl Library {
   pub fn new(name: impl Into<String>, bytes: Vec<u8>) -> Result<Self, Error> {
      let name = name.into();
      Ok(Self {
         machine: host::machine(&name, &bytes)?,
         name,
         bytes,
      })
   }

   #[must_use]
   pub fn bytes(&self) -> &[u8] {
      &self.bytes
   }
}

/// Phoenix Unlock's plugin runtime: the loader, the libraries it needs and the
/// plugins to bundle, by name.
pub struct Runtime {
   pub libraries: Vec<Library>,
   pub plugins:   BTreeMap<String, Bundled>,
}

/// A plugin to bundle.
pub enum Bundled {
   Js(String),
   /// A component built by `plugin-pack`.
   Wasm(Vec<u8>),
}

/// The [`PLUGIN_BUNDLE`] JSON for `plugins`.
pub(crate) fn bundle(plugins: &BTreeMap<String, Bundled>) -> Result<Vec<u8>, Error> {
   let entries = plugins
      .iter()
      .map(|(name, plugin)| {
         match plugin {
            Bundled::Js(source) => (Cow::Borrowed(name.as_str()), Cow::Borrowed(source.as_str())),
            Bundled::Wasm(bytes) => {
               (
                  Cow::Owned(format!("{name}{WASM_SUFFIX}")),
                  Cow::Owned(BASE64_STANDARD.encode(bytes)),
               )
            },
         }
      })
      .collect::<BTreeMap<_, _>>();
   serde_json::to_vec(&entries).map_err(|source| Error::Input(format!("plugin bundle: {source}")))
}

pub struct Frida {
   gadget: Library,
   script: String,
}

impl Frida {
   /// `gadget` may be gzipped, the way the site ships it. `script` comes from
   /// [`frida::script`].
   pub fn new(gadget: Vec<u8>, script: String) -> Result<Self, Error> {
      let gadget = if gadget.starts_with(&[0x1F, 0x8B]) {
         let mut unpacked = Vec::new();
         GzDecoder::new(&*gadget)
            .read_to_end(&mut unpacked)
            .map_err(|source| {
               Error::Inflate {
                  name: frida::GADGET.to_owned(),
                  source,
               }
            })?;
         unpacked
      } else {
         gadget
      };
      Ok(Self {
         gadget: Library::new(frida::GADGET, gadget)?,
         script,
      })
   }
}

/// What the APK does with Discord's client-access gate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Gate {
   /// The access evaluator returns true and the launcher always picks
   /// Phoenix.
   #[default]
   Open,
   /// Discord as it ships, only merged and signed, so the gate and launcher
   /// follow Discord's own rollout. It takes no runtime or Frida.
   Stock,
}

/// What goes into the APK beyond the access patches.
#[derive(Default)]
pub struct Payload {
   pub runtime: Option<Runtime>,
   pub frida:   Option<Frida>,
   pub gate:    Gate,
}

/// An Android package name, which also has to fit the 127 UTF-16 units of a
/// resource table's package name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackageName(String);

impl PackageName {
   fn is_original(&self) -> bool {
      self.0 == manifest::ORIGINAL
   }
}

impl Default for PackageName {
   fn default() -> Self {
      Self(manifest::ORIGINAL.to_owned())
   }
}

impl FromStr for PackageName {
   type Err = Error;

   fn from_str(name: &str) -> Result<Self, Error> {
      let part = |part: &str| {
         let mut chars = part.chars();
         chars
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic())
            && chars.all(|char| char.is_ascii_alphanumeric() || char == '_')
      };
      if name.len() > 127 || name.split('.').count() < 2 || !name.split('.').all(part) {
         return Err(Error::Input(format!(
            "invalid package name {name}, it must look like com.example.app"
         )));
      }
      Ok(Self(name.to_owned()))
   }
}

impl fmt::Display for PackageName {
   fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
      formatter.write_str(&self.0)
   }
}

/// A [`Payload`] ready to add: the loader loads the gadget when both ride
/// along, and the plugins are serialized once. Output borrows its libraries.
pub struct Prepared {
   gate:      Gate,
   needed:    Option<&'static str>,
   libraries: Vec<Library>,
   bundle:    Option<Vec<u8>>,
   plugins:   Option<Vec<String>>,
   frida:     Option<Frida>,
}

impl Prepared {
   fn libraries_for(
      &self,
      machine: Machine,
      dir: &str,
   ) -> Result<impl Iterator<Item = &Library>, Error> {
      let libraries = self
         .libraries
         .iter()
         .filter(move |library| library.machine == machine);
      if !libraries.clone().any(|library| library.name == LOADER) {
         return Err(Error::Input(format!(
            "no {LOADER} (loader) built for {dir}"
         )));
      }
      Ok(libraries)
   }

   /// Store the user's official catalog selections, to be installed on the
   /// device.
   pub fn select_plugins(
      &mut self,
      names: &std::collections::BTreeSet<String>,
   ) -> Result<(), Error> {
      if names.is_empty() {
         return Ok(());
      }
      if self.needed != Some(LOADER) || self.bundle.is_some() {
         return Err(Error::Input(
            "catalog selections require a runtime without embedded plugins".into(),
         ));
      }
      if names.iter().any(|name| {
         name.is_empty()
            || !name
               .bytes()
               .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
      }) {
         return Err(Error::Input("invalid catalog plugin name".into()));
      }
      self.bundle = Some(serde_json::to_vec(names).map_err(|err| Error::Input(err.to_string()))?);
      self.plugins = Some(names.iter().cloned().collect());
      Ok(())
   }
}

impl Payload {
   pub fn prepare(self) -> Result<Prepared, Error> {
      let Self {
         runtime,
         frida,
         gate,
      } = self;
      if gate == Gate::Stock && (runtime.is_some() || frida.is_some()) {
         return Err(Error::Input(
            "stock Discord takes no plugin runtime or Frida".into(),
         ));
      }
      let Some(Runtime {
         mut libraries,
         plugins,
      }) = runtime
      else {
         return Ok(Prepared {
            gate,
            needed: frida.as_ref().map(|_| frida::GADGET),
            libraries: Vec::new(),
            bundle: None,
            plugins: None,
            frida,
         });
      };
      if frida.is_some() {
         for library in libraries
            .iter_mut()
            .filter(|library| library.name == LOADER)
         {
            host::rename_needed(&library.name, &mut library.bytes, frida::GADGET)?;
         }
      }
      Ok(Prepared {
         gate,
         needed: Some(LOADER),
         libraries,
         bundle: (!plugins.is_empty()).then(|| bundle(&plugins)).transpose()?,
         plugins: Some(plugins.into_keys().collect()),
         frida,
      })
   }
}

#[derive(Default)]
struct Progress {
   dex:  bool,
   host: Vec<Machine>,
}

impl Progress {
   /// A stock build patches nothing, so it has nothing to check.
   fn check(&self, gate: Gate) -> Result<(), Error> {
      if gate == Gate::Stock || (self.dex && !self.host.is_empty()) {
         return Ok(());
      }
      Err(Error::Incomplete {
         dex:  self.dex,
         host: !self.host.is_empty(),
      })
   }
}

/// JAR signature files and the source stamp, both stale once patched.
fn is_stale(name: &str) -> bool {
   if name == "stamp-cert-sha256" {
      return true;
   }
   let Some(file) = name.strip_prefix("META-INF/") else {
      return false;
   };
   !file.contains('/')
      && (file == "MANIFEST.MF"
         || [".SF", ".RSA", ".DSA", ".EC"]
            .iter()
            .any(|suffix| file.ends_with(suffix)))
}

/// One split's entries with the launcher forced in the first dex that holds
/// it, every host library patched and the payload added next to each. A stored
/// host library is patched in `apk` itself, which saves a 100 MB copy.
fn patch_split<'a>(
   apk: &'a mut [u8],
   prepared: &'a Prepared,
   progress: &mut Progress,
   log: &mut dyn FnMut(&str),
) -> Result<Vec<Entry<'a>>, Error> {
   let records = zip::read(apk)?;
   let mut replaced: Vec<Option<Option<Vec<u8>>>> = vec![None; records.len()];
   let mut dirs = Vec::new();
   let mut font = if prepared.needed == Some(LOADER) {
      FontSearch::Looking
   } else {
      FontSearch::Stopped
   };

   let library = host::library(&records.iter().map(|record| record.name.as_str()));
   for (index, record) in records.iter().enumerate() {
      if is_stale(&record.name) {
         continue;
      }
      let name = &record.name;
      let open = prepared.gate == Gate::Open;
      if open && let Some(dir) = library.and_then(|library| host::lib_dir(name, library)) {
         let (patched, owned) = if record.method == Method::Stored {
            let data = &mut apk[record.data.clone()];
            (host::patch(name, data, prepared.needed)?, None)
         } else {
            let mut data = record.entry(apk).data()?.into_owned();
            (host::patch(name, &mut data, prepared.needed)?, Some(data))
         };
         let renamed = prepared
            .needed
            .map_or_else(String::new, |needed| format!(", liblog.so -> {needed}"));
         log(&format!(
            "{name}: access evaluator {:#x} returns true, voice without DAVE {}{renamed}",
            patched.access,
            if patched.voice { "allowed" } else { "not found" }
         ));
         dirs.push((dir.to_owned(), patched.machine));
         progress.host.push(patched.machine);
         replaced[index] = Some(owned);
      } else if open
         && is_dex(name)
         && let Some(data) = patch_dex(&record.entry(apk), progress.dex, &mut font)?
      {
         log(&format!("{name}: launcher returns true"));
         progress.dex = true;
         replaced[index] = Some(Some(data));
      } else if prepared.needed == Some(LOADER)
         && name == icon_aliases::PATH
         && let Some(data) = icon_aliases::restore(&record.entry(apk).data()?, Format::Android)
      {
         log("resources: restored missing plugin icon aliases");
         replaced[index] = Some(Some(data));
      }
   }

   let apk: &'a [u8] = apk;
   let mut out = Vec::with_capacity(records.len() + 8);
   for (record, replacement) in records.iter().zip(replaced) {
      if is_stale(&record.name) || is_generated(&record.name) {
         continue;
      }
      out.push(match replacement {
         None => record.entry(apk),
         Some(None) => Entry::stored(record.name.clone(), &apk[record.data.clone()])?,
         Some(Some(data)) => Entry::stored(record.name.clone(), data)?,
      });
   }

   out.extend(font.into_entry()?);

   let names = records
      .iter()
      .map(|record| record.name.as_str())
      .collect::<HashSet<&str>>();
   for (dir, machine) in dirs {
      let mut add = |name: &str, data: Cow<'a, [u8]>| -> Result<(), Error> {
         let path = format!("{dir}{name}");
         if names.contains(path.as_str()) {
            return Err(Error::Input(format!("{path} is already in the APK")));
         }
         log(&format!("added {path}"));
         out.push(Entry::stored(path, data)?);
         Ok(())
      };
      if prepared.needed == Some(LOADER) {
         for library in prepared.libraries_for(machine, &dir)? {
            add(&library.name, Cow::Borrowed(&library.bytes))?;
         }
         if let Some(bundle) = &prepared.bundle {
            add(PLUGIN_BUNDLE, Cow::Borrowed(bundle))?;
         }
      }
      if let Some(frida) = &prepared.frida {
         if frida.gadget.machine != machine {
            return Err(Error::Input(format!("frida-gadget is not built for {dir}")));
         }
         for (name, data) in frida::files(&frida.gadget.bytes, &frida.script) {
            add(name, data)?;
         }
      }
   }
   Ok(out)
}

/// A signed APK as parts that borrow the inputs and the [`Prepared`] payload,
/// in file order.
pub struct Apk<'a>(Vec<Cow<'a, [u8]>>);

impl<'a> Apk<'a> {
   pub fn parts(&self) -> impl Iterator<Item = &[u8]> {
      self.0.iter().map(|part| &**part)
   }

   /// The parts, borrowed where they come from the inputs or the payload.
   #[must_use]
   pub fn into_parts(self) -> Vec<Cow<'a, [u8]>> {
      self.0
   }
}

/// Swaps the loader of an APK this patcher made, one merged from the splits,
/// for `loader` and signs it again, so the install updates in place.
pub fn swap_loader<'a>(apk: &'a [u8], loader: &'a Library) -> Result<Apk<'a>, Error> {
   swap(apk, loader, true)
}

/// The running Android loader has already moved plugin selections and legacy
/// bundles into app storage. The update only needs native libraries.
pub fn swap_installed_loader<'a>(apk: &'a [u8], loader: &'a Library) -> Result<Apk<'a>, Error> {
   swap(apk, loader, false)
}

fn swap<'a>(apk: &'a [u8], loader: &'a Library, keep_plugins: bool) -> Result<Apk<'a>, Error> {
   let mut swapped = false;
   let mut entries = Vec::new();
   for record in zip::read(apk)? {
      let entry = record.entry(apk);
      if !keep_plugins && record.name.starts_with("lib/") && record.name.rsplit('/').next() == Some(PLUGIN_BUNDLE) {
         continue;
      }
      let is_loader = record
         .name
         .strip_suffix(LOADER)
         .is_some_and(|dir| dir.starts_with("lib/") && dir.ends_with('/'));
      if is_loader && host::machine(&record.name, &entry.data()?)? == loader.machine {
         entries.push(Entry::stored(record.name, &loader.bytes[..])?);
         swapped = true;
      } else if record.name == icon_aliases::PATH
         && let Some(data) = icon_aliases::restore(&entry.data()?, Format::Android)
      {
         entries.push(Entry::stored(record.name, data)?);
      } else {
         entries.push(entry);
      }
   }
   if !swapped {
      return Err(Error::Input(format!(
         "no {LOADER} for this machine in the APK"
      )));
   }
   signed(entries)
}

/// Draws `icon` as the launcher icon of an APK this patcher merged, or puts
/// Discord's own back for `None`, and signs it again, so the install updates
/// in place. Every other file stays as it is.
pub fn set_icon<'a>(apk: &'a [u8], icon: Option<&Icon>) -> Result<Apk<'a>, Error> {
   let records = zip::read(apk)?;
   let shown = LauncherIcon::of(&records);
   let originals = records
      .iter()
      .filter_map(|record| Some((record.name.strip_prefix(ICON_ORIGINALS)?, record)))
      .collect::<HashMap<&str, &Record>>();
   let mut icons = match icon {
      Some(icon) => {
         let plan = icon::Plan::new(
            icon,
            &mut |name| {
               records
                  .iter()
                  .filter(|record| record.name == name)
                  .map(|record| record.entry(apk).data().map(Cow::into_owned))
                  .collect()
            },
            &mut |_| {},
         )?;
         if plan.is_empty() {
            return Err(Error::Icon("found no launcher icon bitmaps to draw".into()));
         }
         plan
      },
      None if shown == LauncherIcon::CustomUnkept => {
         return Err(Error::Icon(
            "Discord's icon files were not kept when this APK was patched".into(),
         ));
      },
      None => icon::Plan::default(),
   };

   let mut entries = Vec::with_capacity(records.len() + 1);
   for record in &records {
      if record.name == ICON || record.name.starts_with(ICON_ORIGINALS) {
         continue;
      }
      let original = originals
         .get(record.name.as_str())
         .map_or_else(|| record.entry(apk), |kept| kept.entry(apk));
      match icons.draw(&record.name)? {
         Some(png) => {
            entries.push(Entry::stored(record.name.clone(), png)?);
            // Without Discord's files there is only an earlier drawing here.
            if shown != LauncherIcon::CustomUnkept {
               entries.push(icon::kept(Entry {
                  name: record.name.clone(),
                  ..original
               }));
            }
         },
         None => {
            entries.push(Entry {
               name: record.name.clone(),
               ..original
            });
         },
      }
   }
   entries.extend(icons.asset()?);
   signed(entries)
}

fn signed(entries: Vec<Entry<'_>>) -> Result<Apk<'_>, Error> {
   let mut archive = zip::write(entries)?;
   sign::sign(&mut archive)?;
   Ok(Apk(archive.parts))
}

/// Patches and signs every split on its own, for `adb install-multiple`.
/// Returns the signed splits by name, in input order.
pub fn splits<'a>(
   apks: &'a mut [(String, Vec<u8>)],
   prepared: &'a Prepared,
   log: &mut dyn FnMut(&str),
) -> Result<Vec<(&'a str, Apk<'a>)>, Error> {
   let mut progress = Progress::default();
   let patched = apks
      .iter_mut()
      .map(|(name, apk)| {
         patch_split(apk, prepared, &mut progress, log)
            .map(|entries| (name.as_str(), entries))
            .map_err(|source| {
               Error::Apk {
                  name:   name.clone(),
                  source: Box::new(source),
               }
            })
      })
      .collect::<Result<Vec<_>, Error>>()?;
   progress.check(prepared.gate)?;

   patched
      .into_iter()
      .map(|(name, entries)| {
         let apk = signed(entries)?;
         log(&format!("signed {name}"));
         Ok((name, apk))
      })
      .collect()
}

enum Role {
   Base,
   Abi,
   Config,
   Other,
}

fn role(records: &[Record]) -> Role {
   let has = |wanted: &dyn Fn(&str) -> bool| records.iter().any(|record| wanted(&record.name));
   if has(&|name| name == "classes.dex") {
      Role::Base
   } else if host::library(&records.iter().map(|record| record.name.as_str())).is_some() {
      Role::Abi
   } else if has(&|name| name == "resources.arsc") {
      Role::Config
   } else {
      Role::Other
   }
}

/// The base split's manifest made to install merged as `package`, with what
/// changed logged.
fn patch_manifest(
   data: &[u8],
   package: &PackageName,
   label: Option<&str>,
   gate: Gate,
   log: &mut dyn FnMut(&str),
) -> Result<Vec<u8>, Error> {
   let patched = manifest::patch(data, &package.0, label, gate)?;
   let mut line = format!(
      "manifest: removed {} split attribute(s), splits.required=false: {}",
      patched.removed, patched.flipped
   );
   let _ = write!(
      line,
      ", {} permission(s) and {} service(s) added",
      patched.added_permissions, patched.services
   );
   if patched.renamed > 0 {
      let _ = write!(line, ", {} value(s) renamed to {package}", patched.renamed);
      if let Some(shown) = label {
         let _ = write!(line, " / \"{shown}\"");
      }
   }
   log(&line);
   Ok(patched.data)
}

/// Patches base and the ABI split into one signed APK with the config splits'
/// resources.
///
/// It installs as `package` and, with `label`, shows under that name, and with
/// `icon`, shows that image as its launcher icon. The splits come in any order,
/// told apart by their contents.
pub fn merge<'a>(
   apks: &'a mut [Vec<u8>],
   prepared: &'a Prepared,
   package: &PackageName,
   label: Option<&str>,
   icon: Option<&Icon>,
   log: &mut dyn FnMut(&str),
) -> Result<Apk<'a>, Error> {
   let (mut base, mut abi, mut configs) = (None, None, Vec::new());
   for apk in apks.iter_mut() {
      match role(&zip::read(apk)?) {
         Role::Base if base.is_none() => base = Some(apk),
         Role::Abi if abi.is_none() => abi = Some(apk),
         Role::Base | Role::Abi => {
            return Err(Error::Input("pass one base and one ABI split".into()));
         },
         Role::Config => configs.push(&**apk),
         Role::Other => log("skipped a file that is not a Discord split"),
      }
   }
   let (Some(base), Some(abi)) = (base, abi) else {
      return Err(Error::Input("need base.apk and the ABI split".into()));
   };

   log(&match &prepared.plugins {
      None if prepared.gate == Gate::Stock => "stock Discord: no patches".to_owned(),
      None => "plugin runtime: off".to_owned(),
      Some(names) if names.is_empty() => "plugins: none".to_owned(),
      Some(names) => format!("plugins: {}", names.join(", ")),
   });
   let mut progress = Progress::default();
   let base_entries = patch_split(base, prepared, &mut progress, log)?;
   let abi_entries = patch_split(abi, prepared, &mut progress, log)?;
   progress.check(prepared.gate)?;

   let config_entries = configs
      .iter()
      .map(|config| {
         Ok(zip::read(config)?
            .iter()
            .map(|record| record.entry(config))
            .collect())
      })
      .collect::<Result<Vec<Vec<Entry<'_>>>, Error>>()?;
   let mut icons = match icon {
      Some(icon) => {
         let splits = iter::once(&base_entries)
            .chain(&config_entries)
            .collect::<Vec<_>>();
         icon::Plan::new(
            icon,
            &mut |name| {
               splits
                  .iter()
                  .filter_map(|entries| entries.iter().find(|entry| entry.name == name))
                  .map(|entry| entry.data().map(Cow::into_owned))
                  .collect()
            },
            log,
         )?
      },
      None => icon::Plan::default(),
   };
   let mut names = base_entries
      .iter()
      .map(|entry| entry.name.clone())
      .collect::<HashSet<String>>();

   let mut out = Vec::with_capacity(base_entries.len() + abi_entries.len());
   for entry in base_entries {
      match entry.name.as_str() {
         "AndroidManifest.xml" => {
            let patched = patch_manifest(&entry.data()?, package, label, prepared.gate, log)?;
            out.push(Entry::stored(entry.name, patched)?);
         },
         "resources.arsc" => {
            let tables = config_entries
               .iter()
               .filter_map(|entries| entries.iter().find(|entry| entry.name == "resources.arsc"))
               .map(Entry::data)
               .collect::<Result<Vec<Cow<'_, [u8]>>, Error>>()?;
            let rename = (!package.is_original()).then_some(package.0.as_str());
            let merged = arsc::merge(&entry.data()?, &tables, rename)?;
            log(&format!(
               "resources: merged {} config split table(s)",
               tables.len()
            ));
            out.push(Entry::stored(entry.name, merged)?);
         },
         _ => icons.redraw(entry, &mut out)?,
      }
   }
   out.extend(own_dex(&names, prepared.gate)?.into_iter().chain(icons.asset()?));
   out.extend(
      abi_entries
         .into_iter()
         .filter(|entry| entry.name.starts_with("lib/") && !names.contains(&entry.name)),
   );
   let mut added = 0;
   for entry in config_entries.into_iter().flatten() {
      if entry.name.starts_with("res/") && names.insert(entry.name.clone()) {
         icons.redraw(entry, &mut out)?;
         added += 1;
      }
   }
   log(&format!(
      "resources: added {added} file(s) from config splits"
   ));
   icons.report(log);

   log("signing");
   signed(out)
}

/// A piece of a streamed merged APK, in file order.
pub enum MergePart<'a> {
   /// `range` of input split `source`, unchanged.
   Copy { source: usize, range: Range<usize> },
   /// Newly generated or patched bytes.
   Bytes(Cow<'a, [u8]>),
}

struct ApkStream<F> {
   writer:      zip::Writer,
   signer:      sign::Signer,
   entries_len: usize,
   emit:        F,
}

impl<'a, F> ApkStream<F>
where
   F: FnMut(MergePart<'a>) -> Result<(), Error>,
{
   fn new(emit: F) -> Result<Self, Error> {
      Ok(Self {
         writer: zip::Writer::default(),
         signer: sign::Signer::new()?,
         entries_len: 0,
         emit,
      })
   }

   fn emit_bytes(&mut self, bytes: Cow<'a, [u8]>) -> Result<(), Error> {
      self.entries_len = self
         .entries_len
         .checked_add(bytes.len())
         .ok_or(Error::Overflow)?;
      self.signer.update(&bytes)?;
      (self.emit)(MergePart::Bytes(bytes))
   }

   fn emit_entry(&mut self, entry: Entry<'a>) -> Result<(), Error> {
      let local = self.writer.local(
         &entry.name,
         entry.method,
         entry.crc,
         entry.size,
         entry.raw.len(),
      )?;
      self.emit_bytes(Cow::Owned(local))?;
      self.emit_bytes(entry.raw)
   }

   fn emit_copy<S: zip::Source + ?Sized>(
      &mut self,
      source_idx: usize,
      source: &S,
      record: &Record,
   ) -> Result<(), Error> {
      let local = self.writer.local(
         &record.name,
         record.method,
         record.crc,
         record.size,
         record.data.len(),
      )?;
      self.emit_bytes(Cow::Owned(local))?;
      self.entries_len = self
         .entries_len
         .checked_add(record.data.len())
         .ok_or(Error::Overflow)?;
      self.signer.update_source(source, record.data.clone())?;
      (self.emit)(MergePart::Copy {
         source: source_idx,
         range:  record.data.clone(),
      })
   }

   fn finish(mut self) -> Result<(), Error> {
      let [central, mut end] = self.writer.finish()?;
      let block = self.signer.finish(self.entries_len, &central, &mut end)?;
      (self.emit)(MergePart::Bytes(Cow::Owned(block)))?;
      (self.emit)(MergePart::Bytes(Cow::Owned(central)))?;
      (self.emit)(MergePart::Bytes(Cow::Owned(end)))
   }
}

/// Streams a merged, signed APK from `apks` to `emit` in file order, holding
/// only one patched file in memory at a time so a phone's browser can patch
/// without copying every split into wasm memory.
pub fn merge_stream<'a, S: zip::Source + ?Sized>(
   apks: &[&S],
   prepared: &'a Prepared,
   package: &PackageName,
   label: Option<&str>,
   icon: Option<&Icon>,
   log: &mut dyn FnMut(&str),
   emit: impl FnMut(MergePart<'a>) -> Result<(), Error>,
) -> Result<(), Error> {
   let (mut base, mut abi, mut configs) = (None, None, Vec::new());
   for (index, &apk) in apks.iter().enumerate() {
      let records = zip::read_from(apk)?;
      match role(&records) {
         Role::Base if base.is_none() => base = Some((index, records)),
         Role::Abi if abi.is_none() => abi = Some((index, records)),
         Role::Base | Role::Abi => {
            return Err(Error::Input("pass one base and one ABI split".into()));
         },
         Role::Config => configs.push((index, records)),
         Role::Other => log("skipped a file that is not a Discord split"),
      }
   }
   let (Some((base_idx, base_records)), Some((abi_idx, abi_records))) = (base, abi) else {
      return Err(Error::Input("need base.apk and the ABI split".into()));
   };

   log(&match &prepared.plugins {
      None if prepared.gate == Gate::Stock => "stock Discord: no patches".to_owned(),
      None => "plugin runtime: off".to_owned(),
      Some(names) if names.is_empty() => "plugins: none".to_owned(),
      Some(names) => format!("plugins: {}", names.join(", ")),
   });

   // The table comes after the icon files in zip order, so the files to draw
   // are found before anything is emitted.
   let mut icons = match icon {
      Some(icon) => {
         let splits = iter::once((base_idx, &base_records))
            .chain(configs.iter().map(|(index, records)| (*index, records)))
            .collect::<Vec<_>>();
         icon::Plan::new(
            icon,
            &mut |name| {
               splits
                  .iter()
                  .filter_map(|&(index, records)| {
                     records
                        .iter()
                        .find(|record| record.name == name)
                        .map(|record| record.contents(apks[index]))
                  })
                  .collect()
            },
            log,
         )?
      },
      None => icon::Plan::default(),
   };
   let mut stream = ApkStream::new(emit)?;
   let mut progress = Progress::default();
   let mut names = emit_base_split(
      &mut stream,
      apks,
      base_idx,
      &base_records,
      &configs,
      prepared,
      package,
      label,
      &mut icons,
      &mut progress,
      log,
   )?;
   emit_abi_split(
      &mut stream,
      abi_idx,
      apks[abi_idx],
      &abi_records,
      &names,
      prepared,
      &mut progress,
      log,
   )?;
   progress.check(prepared.gate)?;

   let mut added = 0;
   for (cfg_idx, cfg_records) in &configs {
      let cfg_src = apks[*cfg_idx];
      for record in cfg_records {
         if record.name.starts_with("res/") && names.insert(record.name.clone()) {
            if let Some(png) = icons.draw(&record.name)? {
               stream.emit_entry(Entry::stored(record.name.clone(), png)?)?;
               stream.emit_copy(*cfg_idx, cfg_src, &icon::kept_record(record))?;
            } else {
               stream.emit_copy(*cfg_idx, cfg_src, record)?;
            }
            added += 1;
         }
      }
   }
   log(&format!(
      "resources: added {added} file(s) from config splits"
   ));
   icons.report(log);

   log("signing");
   stream.finish()
}

#[expect(
   clippy::too_many_arguments,
   reason = "streams the base split alongside the config tables it merges"
)]
fn emit_base_split<'a, S, F>(
   stream: &mut ApkStream<F>,
   apks: &[&S],
   base_idx: usize,
   records: &[Record],
   configs: &[(usize, Vec<Record>)],
   prepared: &'a Prepared,
   package: &PackageName,
   label: Option<&str>,
   icons: &mut icon::Plan<'_>,
   progress: &mut Progress,
   log: &mut dyn FnMut(&str),
) -> Result<HashSet<String>, Error>
where
   S: zip::Source + ?Sized,
   F: FnMut(MergePart<'a>) -> Result<(), Error>,
{
   let base_src = apks[base_idx];
   let mut names = HashSet::with_capacity(records.len() + 8);
   let mut font = if prepared.needed == Some(LOADER) {
      FontSearch::Looking
   } else {
      FontSearch::Stopped
   };

   for record in records {
      if is_stale(&record.name) || is_generated(&record.name) {
         continue;
      }
      names.insert(record.name.clone());
      match record.name.as_str() {
         "AndroidManifest.xml" => {
            let patched =
               patch_manifest(&record.contents(base_src)?, package, label, prepared.gate, log)?;
            stream.emit_entry(Entry::stored(record.name.clone(), patched)?)?;
         },
         "resources.arsc" => {
            let base_table = record.contents(base_src)?;
            let tables = configs
               .iter()
               .filter_map(|(cfg_idx, cfg_records)| {
                  cfg_records
                     .iter()
                     .find(|entry| entry.name == "resources.arsc")
                     .map(|entry| entry.contents(apks[*cfg_idx]).map(Cow::Owned))
               })
               .collect::<Result<Vec<Cow<'_, [u8]>>, Error>>()?;
            let rename = (!package.is_original()).then_some(package.0.as_str());
            let merged = arsc::merge(&base_table, &tables, rename)?;
            log(&format!(
               "resources: merged {} config split table(s)",
               tables.len()
            ));
            stream.emit_entry(Entry::stored(record.name.clone(), merged)?)?;
         },
         name if prepared.gate == Gate::Open && is_dex(name) => {
            if let Some(data) =
               patch_dex_with(|| record.contents(base_src), progress.dex, &mut font)?
            {
               log(&format!("{name}: launcher returns true"));
               progress.dex = true;
               stream.emit_entry(Entry::stored(record.name.clone(), data)?)?;
            } else {
               stream.emit_copy(base_idx, base_src, record)?;
            }
         },
         name if prepared.needed == Some(LOADER) && name == icon_aliases::PATH => {
            let data = record.contents(base_src)?;
            if let Some(restored) = icon_aliases::restore(&data, Format::Android) {
               log("resources: restored missing plugin icon aliases");
               stream.emit_entry(Entry::stored(record.name.clone(), restored)?)?;
            } else {
               stream.emit_copy(base_idx, base_src, record)?;
            }
         },
         name => {
            if let Some(png) = icons.draw(name)? {
               stream.emit_entry(Entry::stored(record.name.clone(), png)?)?;
               stream.emit_copy(base_idx, base_src, &icon::kept_record(record))?;
            } else {
               stream.emit_copy(base_idx, base_src, record)?;
            }
         },
      }
   }

   for entry in font.into_entry()?.into_iter().chain(icons.asset()?) {
      names.insert(entry.name.clone());
      stream.emit_entry(entry)?;
   }
   if let Some(entry) = own_dex(&names, prepared.gate)? {
      names.insert(entry.name.clone());
      stream.emit_entry(entry)?;
   }
   Ok(names)
}

#[expect(
   clippy::too_many_arguments,
   reason = "streams the ABI split's libraries and appended payload"
)]
fn emit_abi_split<'a, S, F>(
   stream: &mut ApkStream<F>,
   abi_idx: usize,
   abi_src: &S,
   records: &[Record],
   base_names: &HashSet<String>,
   prepared: &'a Prepared,
   progress: &mut Progress,
   log: &mut dyn FnMut(&str),
) -> Result<(), Error>
where
   S: zip::Source + ?Sized,
   F: FnMut(MergePart<'a>) -> Result<(), Error>,
{
   let abi_names = records
      .iter()
      .map(|record| record.name.as_str())
      .collect::<HashSet<&str>>();
   let mut dirs = Vec::new();
   let library = host::library(&records.iter().map(|record| record.name.as_str()));

   for record in records {
      if is_stale(&record.name)
         || is_generated(&record.name)
         || !record.name.starts_with("lib/")
         || base_names.contains(&record.name)
      {
         continue;
      }
      if prepared.gate == Gate::Open
         && let Some(dir) = library.and_then(|library| host::lib_dir(&record.name, library))
      {
         let mut data = record.contents(abi_src)?;
         let patched = host::patch(&record.name, &mut data, prepared.needed)?;
         let renamed = prepared
            .needed
            .map_or_else(String::new, |needed| format!(", liblog.so -> {needed}"));
         log(&format!(
            "{}: access evaluator {:#x} returns true, voice without DAVE {}{renamed}",
            record.name,
            patched.access,
            if patched.voice { "allowed" } else { "not found" }
         ));
         dirs.push((dir.to_owned(), patched.machine));
         progress.host.push(patched.machine);
         stream.emit_entry(Entry::stored(record.name.clone(), data)?)?;
      } else {
         stream.emit_copy(abi_idx, abi_src, record)?;
      }
   }

   for (dir, machine) in dirs {
      let mut add = |name: &str, data: Cow<'a, [u8]>| -> Result<(), Error> {
         let path = format!("{dir}{name}");
         if abi_names.contains(path.as_str()) {
            return Err(Error::Input(format!("{path} is already in the APK")));
         }
         log(&format!("added {path}"));
         if !base_names.contains(&path) {
            stream.emit_entry(Entry::stored(path, data)?)?;
         }
         Ok(())
      };
      if prepared.needed == Some(LOADER) {
         for library in prepared.libraries_for(machine, &dir)? {
            add(&library.name, Cow::Borrowed(&library.bytes))?;
         }
         if let Some(bundle) = &prepared.bundle {
            add(PLUGIN_BUNDLE, Cow::Borrowed(bundle))?;
         }
      }
      if let Some(frida) = &prepared.frida {
         if frida.gadget.machine != machine {
            return Err(Error::Input(format!("frida-gadget is not built for {dir}")));
         }
         for (name, data) in frida::files(&frida.gadget.bytes, &frida.script) {
            add(name, data)?;
         }
      }
   }
   Ok(())
}

#[cfg(test)]
mod plugin_update_tests {
   use super::*;

   #[test]
   fn in_app_loader_update_leaves_bundled_code_out_of_the_signed_apk() {
      let mut elf = vec![0; 20];
      elf[..5].copy_from_slice(b"\x7fELF\x02");
      elf[18] = 183; // ELF EM_AARCH64
      let loader = Library::new(LOADER, elf.clone()).unwrap();
      let path = format!("lib/arm64-v8a/{LOADER}");
      let bundle = format!("lib/arm64-v8a/{PLUGIN_BUNDLE}");
      let apk = signed(vec![
         Entry::stored(path.clone(), elf).unwrap(),
         Entry::stored(bundle.clone(), &b"{}"[..]).unwrap(),
      ]).unwrap().into_parts().concat();
      let updated = swap_installed_loader(&apk, &loader).unwrap().into_parts().concat();
      let records = zip::read(&updated).unwrap();
      assert!(records.iter().any(|entry| entry.name == path));
      assert!(records.iter().all(|entry| entry.name != bundle));
   }
}

#[cfg(test)]
mod icon_tests {
   use std::io::Write as _;

   use flate2::{
      Compression,
      write::DeflateEncoder,
   };

   use super::*;
   use crate::arsc::tests::{
      entry,
      pool,
      table,
      type_chunk,
   };

   const MDPI: &str = "res/mipmap/icon.png";
   const XXHDPI: &str = "res/mipmap-xxhdpi/icon.png";
   const OTHER: &str = "res/drawable/other.png";

   fn crcs(apk: &[u8]) -> HashMap<String, u32> {
      zip::read(apk)
         .unwrap()
         .into_iter()
         .map(|record| (record.name, record.crc))
         .collect()
   }

   fn image(width: u32, height: u32, shade: u8) -> Vec<u8> {
      let mut png = Vec::new();
      let mut encoder = png::Encoder::new(&mut png, width, height);
      encoder.set_color(png::ColorType::Rgba);
      let mut writer = encoder.write_header().unwrap();
      writer
         .write_image_data(&vec![shade; (4 * width * height) as usize])
         .unwrap();
      writer.finish().unwrap();
      png
   }

   fn side(png: &[u8]) -> (u32, u32) {
      png::Decoder::new(std::io::Cursor::new(png))
         .read_info()
         .unwrap()
         .info()
         .size()
   }

   /// A manifest whose `<application>` has `android:icon="@0x7F010000"`.
   fn manifest() -> Vec<u8> {
      let words = |words: &[u32]| {
         words
            .iter()
            .flat_map(|word| word.to_le_bytes())
            .collect::<Vec<u8>>()
      };
      let strings = pool(&["icon", "application"]);
      // The resource map gives string 0 the id of `android:icon`.
      let map = words(&[0x0008_0180, 12, 0x0101_0002]);
      let element = [
         words(&[0x0010_0102, 56, 1, u32::MAX, u32::MAX, 1]),
         // Attributes start 20 bytes in and take 20 each, and there is one.
         [20u16, 20, 1, 0, 0, 0]
            .iter()
            .flat_map(|half| half.to_le_bytes())
            .collect(),
         words(&[u32::MAX, 0, u32::MAX, 0x0100_0008, 0x7F01_0000]),
      ]
      .concat();
      let size = u32::try_from(8 + strings.len() + map.len() + element.len()).unwrap();
      [words(&[0x0008_0003, size]), strings, map, element].concat()
   }

   /// An APK whose launcher icon is `MDPI`, stored, and `XXHDPI`, deflated.
   fn apk() -> Vec<u8> {
      let resources = table(&[MDPI, XXHDPI], &[
         type_chunk(160, 0, 1, &[0; 4], &entry(0)),
         type_chunk(480, 0, 1, &[0; 4], &entry(1)),
      ]);
      let original = b"discord's xxhdpi icon, as many bytes as deflate takes to shrink it";
      let mut deflated = DeflateEncoder::new(Vec::new(), Compression::default());
      deflated.write_all(original).unwrap();
      let stored = |name: &str, data: Vec<u8>| Entry::stored(name.to_owned(), data).unwrap();
      signed(vec![
         stored("AndroidManifest.xml", manifest()),
         stored(MDPI, b"discord's mdpi icon".to_vec()),
         Entry {
            method: Method::Deflated,
            raw: Cow::Owned(deflated.finish().unwrap()),
            ..stored(XXHDPI, original.to_vec())
         },
         stored(OTHER, b"not an icon".to_vec()),
         stored("resources.arsc", resources),
      ])
      .unwrap()
      .into_parts()
      .concat()
   }

   /// Where two APKs first differ, which says more than their bytes would.
   fn differs_at(left: &[u8], right: &[u8]) -> Option<usize> {
      let same = left.iter().zip(right).take_while(|(a, b)| a == b).count();
      (same < left.len().max(right.len())).then_some(same)
   }

   fn with_icon(apk: &[u8], icon: Option<&Icon>) -> Vec<u8> {
      set_icon(apk, icon).unwrap().into_parts().concat()
   }

   /// What `apk` holds of `name`: how it is compressed and its bytes as
   /// stored.
   fn stored(apk: &[u8], name: &str) -> Option<(Method, Vec<u8>)> {
      zip::read(apk)
         .unwrap()
         .into_iter()
         .find(|record| record.name == name)
         .map(|record| (record.method, apk[record.data].to_vec()))
   }

   #[test]
   fn an_installed_apk_takes_an_icon_and_gives_discords_back() {
      let plain = apk();
      assert_eq!(launcher_icon(&plain).unwrap(), LauncherIcon::Discord);
      assert!(signed_by_sunbird(&plain).unwrap());

      let first = Icon::from_png(image(3, 2, 200)).unwrap();
      let custom = with_icon(&plain, Some(&first));
      assert_eq!(launcher_icon(&custom).unwrap(), LauncherIcon::Custom);
      assert!(signed_by_sunbird(&custom).unwrap());
      assert!(icon(&custom).unwrap().is_some());
      let drawn = |apk: &[u8], name: &str| {
         let (method, png) = stored(apk, name).unwrap();
         assert_eq!(method, Method::Stored);
         side(&png)
      };
      assert_eq!(drawn(&custom, MDPI), (48, 48));
      assert_eq!(drawn(&custom, XXHDPI), (144, 144));
      for name in [MDPI, XXHDPI] {
         assert_eq!(
            stored(&custom, &format!("{ICON_ORIGINALS}{name}")),
            stored(&plain, name)
         );
      }
      let (before, after) = (crcs(&plain), crcs(&custom));
      assert_eq!(after.len(), before.len() + 3);
      for name in ["AndroidManifest.xml", "resources.arsc", OTHER] {
         assert_eq!(stored(&custom, name), stored(&plain, name));
      }

      // A second image is drawn over the first, and Discord's files stay kept.
      let second = Icon::from_png(image(2, 2, 90)).unwrap();
      let again = with_icon(&custom, Some(&second));
      assert_eq!(launcher_icon(&again).unwrap(), LauncherIcon::Custom);
      assert_ne!(stored(&again, MDPI), stored(&custom, MDPI));
      assert_eq!(stored(&again, ICON).unwrap().1, image(2, 2, 90));
      for name in [MDPI, XXHDPI] {
         assert_eq!(
            stored(&again, &format!("{ICON_ORIGINALS}{name}")),
            stored(&plain, name)
         );
      }
      assert_eq!(crcs(&again).len(), after.len());

      assert_eq!(with_icon(&again, None), plain);
      assert_eq!(with_icon(&plain, None), plain);
   }

   #[test]
   fn an_icon_without_discords_files_only_takes_another_image() {
      let first = Icon::from_png(image(2, 2, 200)).unwrap();
      let custom = with_icon(&apk(), Some(&first));
      // What a patcher that kept nothing wrote: the drawings and the image.
      let unkept = signed(
         zip::read(&custom)
            .unwrap()
            .iter()
            .filter(|record| !record.name.starts_with(ICON_ORIGINALS))
            .map(|record| record.entry(&custom))
            .collect(),
      )
      .unwrap()
      .into_parts()
      .concat();
      assert_eq!(launcher_icon(&unkept).unwrap(), LauncherIcon::CustomUnkept);
      assert!(matches!(set_icon(&unkept, None), Err(Error::Icon(_))));

      let second = Icon::from_png(image(2, 2, 90)).unwrap();
      let again = with_icon(&unkept, Some(&second));
      assert_eq!(launcher_icon(&again).unwrap(), LauncherIcon::CustomUnkept);
      assert_ne!(stored(&again, MDPI), stored(&unkept, MDPI));
      assert_eq!(crcs(&again).len(), crcs(&unkept).len());
   }

   #[test]
   fn a_later_patch_drops_what_an_earlier_one_kept() {
      let icon = Icon::from_png(image(2, 2, 200)).unwrap();
      let mut inputs = [("base.apk".to_owned(), with_icon(&apk(), Some(&icon)))];
      let prepared = Payload {
         gate: Gate::Stock,
         ..Payload::default()
      }
      .prepare()
      .unwrap();
      let patched = splits(&mut inputs, &prepared, &mut |_| {}).unwrap();
      let patched = patched[0].1.parts().collect::<Vec<_>>().concat();
      let names = crcs(&patched);
      assert!(names.contains_key(MDPI));
      assert!(
         names
            .keys()
            .all(|name| !name.starts_with("assets/sunbird/"))
      );
   }

   /// `PHOENIX_SPLITS=<splits dir> cargo test -p patcher -- --ignored`
   #[test]
   #[ignore = "needs Discord's splits"]
   fn both_merges_draw_the_same_icon_files() {
      let dir = std::env::var("PHOENIX_SPLITS").unwrap();
      let apks = std::fs::read_dir(dir)
         .unwrap()
         .map(|entry| entry.unwrap().path())
         .filter(|path| path.extension().is_some_and(|ext| ext == "apk"))
         .map(|path| std::fs::read(path).unwrap())
         .collect::<Vec<_>>();
      let mut png = Vec::new();
      let mut encoder = png::Encoder::new(&mut png, 3, 2);
      encoder.set_color(png::ColorType::Rgba);
      let mut writer = encoder.write_header().unwrap();
      writer.write_image_data(&[200; 24]).unwrap();
      writer.finish().unwrap();
      let icon = Icon::from_png(png).unwrap();
      let prepared = Payload::default().prepare().unwrap();
      let package = PackageName::default();
      let merged = |icon| {
         merge(
            &mut apks.clone(),
            &prepared,
            &package,
            None,
            icon,
            &mut |line| {
               println!("{line}");
            },
         )
         .unwrap()
         .into_parts()
         .concat()
      };
      let (drawn, plain) = (merged(Some(&icon)), merged(None));

      let sources = apks.iter().map(Vec::as_slice).collect::<Vec<_>>();
      let mut streamed = Vec::new();
      merge_stream(
         &sources,
         &prepared,
         &package,
         None,
         Some(&icon),
         &mut |_| {},
         |part| {
            match part {
               MergePart::Copy { source, range } => {
                  streamed.extend_from_slice(&sources[source][range]);
               },
               MergePart::Bytes(bytes) => streamed.extend_from_slice(&bytes),
            }
            Ok(())
         },
      )
      .unwrap();
      assert_eq!(drawn, streamed);

      let before = crcs(&plain);
      let mut changed = Vec::new();
      for record in zip::read(&drawn).unwrap() {
         if before.get(&record.name) == Some(&record.crc)
            || record.name == ICON
            || record.name.starts_with(ICON_ORIGINALS)
         {
            continue;
         }
         let data = record.entry(&drawn).data().unwrap().into_owned();
         let info = png::Decoder::new(std::io::Cursor::new(data))
            .read_info()
            .unwrap()
            .info()
            .size();
         assert_eq!(info.0, info.1, "{}", record.name);
         println!("{} {}x{}", record.name, info.0, info.1);
         changed.push(record.name);
      }
      assert_ne!(changed.len(), 0);
      let after = crcs(&drawn);
      assert!(after.contains_key(ICON));
      assert!(super::icon(&drawn).unwrap().is_some());
      assert!(super::icon(&plain).unwrap().is_none());
      assert_eq!(after.len(), before.len() + 1 + changed.len());
      for name in &changed {
         assert_eq!(
            stored(&drawn, &format!("{ICON_ORIGINALS}{name}")),
            stored(&plain, name),
            "{name}"
         );
      }

      // The installed APK takes the icon as the merge draws it, and gives
      // Discord's back to the byte.
      assert_eq!(launcher_icon(&drawn).unwrap(), LauncherIcon::Custom);
      assert_eq!(crcs(&with_icon(&plain, Some(&icon))), after);
      assert_eq!(differs_at(&with_icon(&drawn, None), &plain), None);
   }
}
