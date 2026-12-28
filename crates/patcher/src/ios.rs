//! Patches a decrypted iOS IPA so Phoenix opens without the client-access
//! gate or a build expiry and loads the plugin runtime, the build the site
//! hands the user to sideload.

mod plist;

use std::{
   borrow::Cow,
   collections::BTreeMap,
   ops::Range,
};

use phoenix_icon::Shape;
use phoenix_sigs::{
   PLUGIN_BUNDLE,
   file::MachOFile,
   index::{
      Index,
      Isa,
   },
   ios,
   locate,
};

use crate::{
   Bundled,
   Error,
   host::NOP,
   Icon,
   icon_aliases,
   ios::plist::Value,
   zip::{
      self,
      Attributes,
      Entry,
      Source,
      Writer,
   },
};

/// `mov w0, #1; ret`, which makes an evaluator report access.
const RETURN_TRUE: [u8; 8] = [0x20, 0x00, 0x80, 0x52, 0xC0, 0x03, 0x5F, 0xD6];
/// `str wzr, [x8]; ret`, which makes the expiry check report a valid build.
const RETURN_VALID: [u8; 8] = [0x1F, 0x01, 0x00, 0xB9, 0xC0, 0x03, 0x5F, 0xD6];

/// The Mach-O inside the framework, by the suffix of its archive path.
const FRAMEWORK: &str = "PhoenixFatClient.framework/PhoenixFatClient";
/// The Hermes bundle holding the Phoenix switch experiment.
const JS_BUNDLE: &str = "Payload/Discord.app/main.jsbundle";
/// The app's executable, which gets the load command for [`LOADER`].
const EXECUTABLE: &str = "Payload/Discord.app/Discord";
/// The app's `Info.plist`, where thinned IPAs list `UISupportedDevices`.
const INFO_PLIST: &str = "Payload/Discord.app/Info.plist";
/// Where the loader and, beside it, [`PLUGIN_BUNDLE`] go.
const FRAMEWORKS: &str = "Payload/Discord.app/Frameworks/";
const LOADER: &str = "libphoenix.dylib";
/// The path [`EXECUTABLE`] loads [`LOADER`] from.
const LOADER_PATH: &str = "@executable_path/Frameworks/libphoenix.dylib";
/// Discord 358.0 asks for iOS 18.0 in its `Info.plist`, but every Mach-O in
/// the app is built for 16.0 and weak-links the newer frameworks.
const MINIMUM_OS: &str = "16.0";
/// Where the app's loose icon files go.
const APP: &str = "Payload/Discord.app/";
/// The files a chosen icon is drawn into, with each one's side in pixels:
/// the Home Screen icon of an iPhone at 2x and 3x, an iPad and an iPad Pro.
/// iOS adds the scale and `~ipad` to an [`ICON_LISTS`] name itself. The names
/// are Xcode's but for the last, since iOS 27 finds no file for a name with a
/// dot in it like `AppIcon83.5x83.5`.
const ICON_FILES: [(&str, u16); 4] = [
   ("AppIcon60x60@2x.png", 120),
   ("AppIcon60x60@3x.png", 180),
   ("AppIcon76x76@2x~ipad.png", 152),
   ("AppIcon83x83@2x~ipad.png", 167),
];
/// The `Info.plist` dictionaries an iPhone and an iPad read their icon from,
/// and the [`ICON_FILES`] each one's `CFBundleIconFiles` lists.
const ICON_LISTS: [(&str, &[&str]); 2] = [
   ("CFBundleIcons", &["AppIcon60x60"]),
   ("CFBundleIcons~ipad", &[
      "AppIcon60x60",
      "AppIcon76x76",
      "AppIcon83x83",
   ]),
];

/// A piece of the patched IPA, in file order.
pub enum Part<'a> {
   /// This range of the input, unchanged.
   Copy(Range<usize>),
   Bytes(Cow<'a, [u8]>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Target {
   Framework,
   Bundle,
   Executable,
   InfoPlist,
   /// Absent from builds that predate it, so not required.
   Aliases,
}

impl Target {
   const REQUIRED: [Self; 3] = [Self::Framework, Self::Bundle, Self::Executable];

   fn of(name: &str) -> Option<Self> {
      match name {
         JS_BUNDLE => Some(Self::Bundle),
         EXECUTABLE => Some(Self::Executable),
         INFO_PLIST => Some(Self::InfoPlist),
         _ if name.contains("/Frameworks/") && name.ends_with(FRAMEWORK) => Some(Self::Framework),
         _ if name.contains("/Frameworks/") && name.ends_with(icon_aliases::IOS_PATH) => {
            Some(Self::Aliases)
         },
         _ => None,
      }
   }

   const fn path(self) -> &'static str {
      match self {
         Self::Framework => FRAMEWORK,
         Self::Bundle => JS_BUNDLE,
         Self::Executable => EXECUTABLE,
         Self::InfoPlist => INFO_PLIST,
         Self::Aliases => icon_aliases::IOS_PATH,
      }
   }
}

/// Opens the access gate, offers the Phoenix switch and adds `loader` with
/// `plugins` to a decrypted IPA, handing the result to `emit` in order. An
/// `icon` becomes the app's icon in place of Discord's.
///
/// The patched and added files are stored uncompressed, and every other entry
/// is a [`Part::Copy`] of its bytes in `ipa`. Only one patched file is in
/// memory at a time, so a phone's browser can patch a 230 MB IPA.
pub fn build_patched_ipa<'a, S: Source + ?Sized>(
   ipa: &S,
   loader: &'a [u8],
   plugins: &BTreeMap<String, Bundled>,
   icon: Option<&Icon>,
   mut emit: impl FnMut(Part<'a>) -> Result<(), Error>,
) -> Result<(), Error> {
   let records = zip::read_from(ipa)?;
   let added = [LOADER, PLUGIN_BUNDLE].map(|name| format!("{FRAMEWORKS}{name}"));
   let icons = icon.map(icon_files).transpose()?.unwrap_or_default();
   // Without its `Info.plist` edit the icon files would go unused.
   for target in Target::REQUIRED
      .into_iter()
      .chain(icon.map(|_| Target::InfoPlist))
   {
      if !records
         .iter()
         .any(|record| Target::of(&record.name) == Some(target))
      {
         return Err(Error::Host(format!(
            "{} not found in the IPA",
            target.path()
         )));
      }
   }

   let shared = records
      .iter()
      .find(|record| {
         record.name.contains("/Frameworks/") && record.name.ends_with(icon_aliases::IOS_SHARED)
      })
      .map(|record| record.contents(ipa))
      .transpose()?
      .unwrap_or_default();
   let shared = String::from_utf8_lossy(&shared);

   let mut writer = Writer::unaligned();
   for record in records.iter().filter(|record| {
      !added.contains(&record.name) && icons.iter().all(|icon| icon.name != record.name)
   }) {
      let Some(target) = Target::of(&record.name) else {
         let local = writer.local_with_attrs(
            &record.name,
            record.method,
            record.crc,
            record.size,
            record.data.len(),
            record.attrs,
         )?;
         emit(Part::Bytes(Cow::Owned(local)))?;
         emit(Part::Copy(record.data.clone()))?;
         continue;
      };
      let mut data = record.contents(ipa)?;
      match target {
         Target::Framework => patch_framework(&record.name, &mut data)?,
         Target::Bundle => offer_switch(&mut data),
         Target::Executable => load_weak(&record.name, &mut data, LOADER_PATH)?,
         Target::InfoPlist => {
            strip_supported_devices(&mut data);
            lower_minimum_os(&mut data);
            if icon.is_some() {
               data = list_icon_files(&data)?;
            }
         },
         Target::Aliases => {
            if let Some(restored) =
               icon_aliases::restore(&data, icon_aliases::Format::Ios { shared: &shared })
            {
               data = restored;
            }
         },
      }
      stored(
         &mut writer,
         Entry::stored(record.name.clone(), data)?.with_attrs(record.attrs),
         &mut emit,
      )?;
   }

   let bundle = crate::bundle(plugins)?;
   let [loader_name, bundle_name] = added;
   stored(
      &mut writer,
      Entry::stored(loader_name, loader)?.with_attrs(Attributes::unix(0o100_755)),
      &mut emit,
   )?;
   stored(
      &mut writer,
      Entry::stored(bundle_name, bundle)?.with_attrs(Attributes::unix(0o100_644)),
      &mut emit,
   )?;
   for icon in icons {
      stored(&mut writer, icon, &mut emit)?;
   }

   for part in writer.finish()? {
      emit(Part::Bytes(Cow::Owned(part)))?;
   }
   Ok(())
}

fn stored<'a>(
   writer: &mut Writer,
   entry: Entry<'a>,
   emit: &mut impl FnMut(Part<'a>) -> Result<(), Error>,
) -> Result<(), Error> {
   let local = writer.local_with_attrs(
      &entry.name,
      entry.method,
      entry.crc,
      entry.size,
      entry.raw.len(),
      entry.attrs,
   )?;
   emit(Part::Bytes(Cow::Owned(local)))?;
   emit(Part::Bytes(entry.raw))
}

/// `icon` drawn as each of [`ICON_FILES`], which replace the IPA's own files
/// of those names. Opaque, since iOS shows an icon's clear pixels black.
fn icon_files(icon: &Icon) -> Result<Vec<Entry<'static>>, Error> {
   ICON_FILES
      .into_iter()
      .map(|(name, side)| {
         let png = icon.render(Shape::Opaque, side)?;
         Ok(Entry::stored(format!("{APP}{name}"), png)?.with_attrs(Attributes::unix(0o100_644)))
      })
      .collect()
}

/// Points an `Info.plist`'s primary icon at [`ICON_FILES`] in place of the
/// asset catalog's icon, which `CFBundleIconName` names and iOS prefers. The
/// alternate icons Discord's own picker offers stay in the catalog.
fn list_icon_files(data: &[u8]) -> Result<Vec<u8>, Error> {
   let edit = || {
      let (mut info, format) = plist::parse(data)?;
      for (icons, files) in ICON_LISTS {
         let primary = info.dict(icons)?.dict("CFBundlePrimaryIcon")?;
         primary.remove("CFBundleIconName")?;
         let files = files
            .iter()
            .map(|&file| Value::String(file.to_owned()))
            .collect();
         primary.set("CFBundleIconFiles", Value::Array(files))?;
      }
      plist::write(&info, format)
   };
   edit().map_err(|err: plist::Error| Error::Icon(format!("Info.plist: {err}")))
}

const MH_MAGIC_64: u32 = 0xFEED_FACF;
const LC_SEGMENT_64: u32 = 0x19;
const LC_LOAD_DYLIB: u32 = 0xC;
const LC_LOAD_WEAK_DYLIB: u32 = 0x8000_0018;
const HEADER: usize = 32;
/// `cmd`, `cmdsize`, the name's offset, timestamp and both versions.
const DYLIB_COMMAND: u32 = 24;

/// Adds an `LC_LOAD_WEAK_DYLIB` for `dylib` to a thin arm64 Mach-O, in the
/// padding between its load commands and its first section. Weak, so a
/// missing loader leaves Discord running without plugins. Does nothing when
/// the binary already loads `dylib`.
fn load_weak(path: &str, data: &mut [u8], dylib: &str) -> Result<(), Error> {
   let fail = |what: &str| Error::Host(format!("{path}: {what}"));
   let word = |data: &[u8], at: usize| {
      data
         .get(at..at + 4)
         .map(|bytes| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
         .ok_or_else(|| fail("load commands run past the file"))
   };
   if word(data, 0)? != MH_MAGIC_64 {
      return Err(fail("not a thin 64-bit Mach-O"));
   }
   let count = word(data, 16)?;
   let size = word(data, 20)?;

   let mut at = HEADER;
   let mut first_section = usize::MAX;
   for _ in 0..count {
      let (cmd, cmdsize) = (word(data, at)?, word(data, at + 4)? as usize);
      match cmd {
         LC_SEGMENT_64 => {
            for section in 0..word(data, at + 64)? as usize {
               let offset = word(data, at + 72 + section * 80 + 48)? as usize;
               if offset != 0 {
                  first_section = first_section.min(offset);
               }
            }
         },
         LC_LOAD_DYLIB | LC_LOAD_WEAK_DYLIB => {
            let name = data
               .get(at + word(data, at + 8)? as usize..at + cmdsize)
               .ok_or_else(|| fail("a dylib name runs past its command"))?;
            if name.split(|&byte| byte == 0).next() == Some(dylib.as_bytes()) {
               return Ok(());
            }
         },
         _ => {},
      }
      at += cmdsize;
   }

   let name = DYLIB_COMMAND as usize;
   let cmdsize = (name + dylib.len() + 1).next_multiple_of(8);
   let cmdsize_word = u32::try_from(cmdsize).map_err(|_| fail("the dylib path is too long"))?;
   let end = HEADER + size as usize;
   let free = data
      .get_mut(end..end + cmdsize)
      .filter(|_| end + cmdsize <= first_section)
      .filter(|free| free.iter().all(|&byte| byte == 0))
      .ok_or_else(|| fail("no room for another load command"))?;
   let fields = [
      LC_LOAD_WEAK_DYLIB,
      cmdsize_word,
      DYLIB_COMMAND,
      2,
      0x1_0000,
      0x1_0000,
   ];
   for (slot, field) in free.as_chunks_mut::<4>().0.iter_mut().zip(fields) {
      *slot = field.to_le_bytes();
   }
   free[name..name + dylib.len()].copy_from_slice(dylib.as_bytes());

   data[16..20].copy_from_slice(&(count + 1).to_le_bytes());
   data[20..24].copy_from_slice(&(size + cmdsize_word).to_le_bytes());
   Ok(())
}

/// Makes the Phoenix switch experiment's default config its enabled variation,
/// so Settings offers the switch without the staff flag.
///
/// The switch is a convenience, so a bundle it does not decode in is left as
/// is rather than failing the whole patch.
fn offer_switch(data: &mut [u8]) {
   let Ok(switch) = ios::switch_entrypoint(data) else {
      return;
   };
   let enabled = switch.enabled_config;
   data.copy_within(
      enabled..enabled + ios::OBJECT_BUFFERS,
      switch.default_config,
   );
}

/// Makes both `ClientAccessGate` evaluators return true and the build expiry
/// check report a valid build in a thin arm64 `PhoenixFatClient`. Both
/// evaluators are patched because they share a lock and patching one crashes
/// the client. A canary build otherwise disconnects and shows "Build expired"
/// 14 days after it was built. The media viewer's favorite star patches, the
/// ones that lift the account limit, the one that lets voice go without DAVE
/// and the detour for color themes go in too, since signed iOS code cannot be
/// patched at runtime, and a build they miss on is left without them.
fn patch_framework(path: &str, data: &mut [u8]) -> Result<(), Error> {
   let writes = {
      let file = MachOFile::parse(path, data).map_err(Error::Elf)?;
      let ix = Index::new(&file.image, Isa::Aarch64);
      let gates = locate::mobile::access_gate(&ix).map_err(Error::Host)?;
      let expiry = locate::mobile::build_expiry(&ix).map_err(Error::Host)?;
      let star = locate::mobile::viewer_star(&ix).map_or_else(|_| Vec::new(), Vec::from);
      let limit = locate::mobile::account_limit(&ix).map_or_else(|_| Vec::new(), Vec::from);
      let dave = locate::mobile::dave_downgrade_allow(&file.image).ok();
      [
         ("access gate", gates[0], &RETURN_TRUE[..]),
         ("access gate", gates[1], &RETURN_TRUE[..]),
         ("build expiry", expiry, &RETURN_VALID[..]),
      ]
      .into_iter()
      .chain(
         star
            .iter()
            .map(|patch| ("viewer star", patch.site, &patch.patched[..patch.len])),
      )
      .chain(
         limit
            .iter()
            .map(|patch| ("account limit", patch.site, &patch.patched[..patch.len])),
      )
      .chain(dave.map(|check| ("voice without DAVE", check, &NOP[..])))
      .map(|(what, vaddr, code)| {
         file
            .file_offset(vaddr)
            .map(|at| (what, at, code.to_vec()))
            .ok_or_else(|| Error::Host(format!("{path}: {what} {vaddr:#x} has no file backing")))
      })
      .chain(theme_detour(&file, &ix, data).into_iter().flatten().map(Ok))
      .collect::<Vec<_>>()
   };

   for write in writes {
      let (what, at, code) = write?;
      data
         .get_mut(at..at + code.len())
         .ok_or_else(|| Error::Host(format!("{path}: {what} at {at:#x} runs past the file")))?
         .copy_from_slice(&code);
   }
   Ok(())
}

/// A piece of code, where it goes in the file and what it is for.
type Write = (&'static str, usize, Vec<u8>);

/// 32-bit phones only carry the patcher to update their own app.
#[cfg(target_arch = "arm")]
const fn theme_detour(_: &MachOFile<'_>, _: &Index<'_>, _: &[u8]) -> Option<[Write; 2]> {
   None
}

/// The detour the runtime unlocks color themes through, see [`ios::detour`].
#[cfg(not(target_arch = "arm"))]
fn theme_detour(file: &MachOFile<'_>, ix: &Index<'_>, data: &[u8]) -> Option<[Write; 2]> {
   const WHAT: &str = "color theme perk";
   let perk = locate::stream::theme_perk(ix).ok()?;
   let room = ios::detour::Room::of(data)?;
   let start = file.file_offset(perk.perks)?;
   let first = u32::from_le_bytes(*data.get(start..)?.first_chunk()?);
   let (from, to) = (u32::try_from(perk.user.0).ok()?, u32::try_from(perk.user.1).ok()?);
   let facts = [perk.field.into(), from, to, 0];
   let (detour, jump) = room.detour(&ios::detour::THEME_PERK, facts, perk.perks, first)?;
   data
      .get(room.file..room.file + detour.len())?
      .iter()
      .all(|&byte| byte == 0)
      .then(|| [(WHAT, room.file, detour.to_vec()), (WHAT, start, jump.to_vec())])
}

/// Removes `UISupportedDevices` from an XML `Info.plist` so thinned iPad IPAs
/// can be sideloaded onto iPhones (which `UIDeviceFamily` already allows).
fn strip_supported_devices(data: &mut Vec<u8>) {
   let Ok(text) = std::str::from_utf8(data) else {
      return;
   };
   let Some(key_at) = text.find("<key>UISupportedDevices</key>") else {
      return;
   };
   let line_start = text[..key_at].rfind('\n').map_or(key_at, |pos| pos + 1);
   let rest = &text[key_at..];
   let Some(end_rel) = rest.find("</array>") else {
      return;
   };
   let mut remove_end = key_at + end_rel + "</array>".len();
   if text[remove_end..].starts_with('\r') {
      remove_end += 1;
   }
   if text[remove_end..].starts_with('\n') {
      remove_end += 1;
   }
   data.drain(line_start..remove_end);
}

/// Sets `MinimumOSVersion` in an XML `Info.plist` to [`MINIMUM_OS`] when it
/// asks for a newer iOS.
fn lower_minimum_os(data: &mut Vec<u8>) {
   let Ok(text) = std::str::from_utf8(data) else {
      return;
   };
   let Some(key_at) = text.find("<key>MinimumOSVersion</key>") else {
      return;
   };
   let Some(open) = text[key_at..].find("<string>").map(|pos| key_at + pos + "<string>".len())
   else {
      return;
   };
   let Some(close) = text[open..].find("</string>").map(|pos| open + pos) else {
      return;
   };
   let major = |version: &str| version.split('.').next()?.trim().parse::<u32>().ok();
   if major(&text[open..close]) <= major(MINIMUM_OS) {
      return;
   }
   data.splice(open..close, MINIMUM_OS.bytes());
}

#[cfg(test)]
mod tests {
   use super::*;

   const INFO: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>CFBundleIcons</key>
	<dict>
		<key>CFBundleAlternateIcons</key>
		<dict>
			<key>AngryIcon</key>
			<dict>
				<key>CFBundleIconName</key>
				<string>AngryIcon</string>
			</dict>
		</dict>
		<key>CFBundlePrimaryIcon</key>
		<dict>
			<key>CFBundleIconFiles</key>
			<array>
				<string>AppIcon60x60</string>
			</array>
			<key>CFBundleIconName</key>
			<string>AppIcon</string>
			<key>UIPrerenderedIcon</key>
			<false/>
		</dict>
	</dict>
	<key>CFBundleName</key>
	<string>Discord</string>
</dict>
</plist>
"#;

   /// A PNG that is clear on its left half.
   fn half_clear() -> Vec<u8> {
      let mut png = Vec::new();
      let mut encoder = png::Encoder::new(&mut png, 64, 64);
      encoder.set_color(png::ColorType::Rgba);
      let mut writer = encoder.write_header().unwrap();
      let pixels = (0..64 * 64)
         .flat_map(|at| {
            if at % 64 < 32 {
               [0; 4]
            } else {
               [200, 40, 40, 255]
            }
         })
         .collect::<Vec<_>>();
      writer.write_image_data(&pixels).unwrap();
      writer.finish().unwrap();
      png
   }

   /// A PNG's side and RGBA pixels.
   fn decode(png: &[u8]) -> (u32, Vec<[u8; 4]>) {
      let mut reader = png::Decoder::new(std::io::Cursor::new(png))
         .read_info()
         .unwrap();
      let mut buffer = vec![0; reader.output_buffer_size().unwrap()];
      let frame = reader.next_frame(&mut buffer).unwrap();
      assert_eq!(frame.color_type, png::ColorType::Rgba);
      assert_eq!(frame.width, frame.height);
      (frame.width, buffer.as_chunks::<4>().0.to_vec())
   }

   fn strings(names: &[&str]) -> Value {
      Value::Array(
         names
            .iter()
            .map(|&name| Value::String(name.to_owned()))
            .collect(),
      )
   }

   /// What `CFBundlePrimaryIcon` holds under `icons` once the files are listed.
   fn primary(info: &Value, icons: &str) -> Value {
      info
         .get(icons)
         .and_then(|icons| icons.get("CFBundlePrimaryIcon"))
         .unwrap()
         .clone()
   }

   #[test]
   fn lists_the_icon_files_in_xml_and_binary_plists() {
      let (parsed, _) = plist::parse(INFO.as_bytes()).unwrap();
      let binary = plist::write(&parsed, plist::Format::Binary).unwrap();
      for (info, format) in [
         (INFO.as_bytes(), plist::Format::Xml),
         (&binary[..], plist::Format::Binary),
      ] {
         let listed = list_icon_files(info).unwrap();
         let (listed, written) = plist::parse(&listed).unwrap();
         assert_eq!(written, format);
         assert_eq!(
            primary(&listed, "CFBundleIcons"),
            Value::Dict(vec![
               ("CFBundleIconFiles".to_owned(), strings(&["AppIcon60x60"])),
               ("UIPrerenderedIcon".to_owned(), Value::Bool(false)),
            ])
         );
         // The dictionary iPads read was missing.
         assert_eq!(
            primary(&listed, "CFBundleIcons~ipad"),
            Value::Dict(vec![(
               "CFBundleIconFiles".to_owned(),
               strings(&["AppIcon60x60", "AppIcon76x76", "AppIcon83x83"])
            )])
         );
         let icons = |info: &Value| info.get("CFBundleIcons").cloned().unwrap();
         assert_eq!(
            icons(&listed).get("CFBundleAlternateIcons"),
            icons(&parsed).get("CFBundleAlternateIcons")
         );
         assert_eq!(listed.get("CFBundleName"), parsed.get("CFBundleName"));
      }
   }

   #[test]
   fn every_listed_name_has_a_file() {
      for (_, names) in ICON_LISTS {
         for name in names {
            assert!(!name.contains('.'));
            assert!(ICON_FILES.iter().any(|(file, _)| {
               file
                  .strip_prefix(name)
                  .is_some_and(|rest| rest.starts_with('@'))
            }));
         }
      }
   }

   #[test]
   fn refuses_an_info_plist_it_cannot_edit() {
      let message = |info: &[u8]| list_icon_files(info).unwrap_err().to_string();
      assert_eq!(
         message(b"{ CFBundleName = Discord; }"),
         "icon: Info.plist: neither an XML nor a bplist00 property list"
      );
      assert_eq!(
         message(b"<plist><dict><key>CFBundleIcons</key><string/></dict></plist>"),
         "icon: Info.plist: CFBundleIcons is not a dictionary"
      );
   }

   #[test]
   fn draws_each_icon_file_opaque_at_its_size() {
      let icon = Icon::from_png(half_clear()).unwrap();
      let files = icon_files(&icon).unwrap();
      assert_eq!(
         files
            .iter()
            .map(|file| file.name.as_str())
            .collect::<Vec<_>>(),
         [
            "Payload/Discord.app/AppIcon60x60@2x.png",
            "Payload/Discord.app/AppIcon60x60@3x.png",
            "Payload/Discord.app/AppIcon76x76@2x~ipad.png",
            "Payload/Discord.app/AppIcon83x83@2x~ipad.png",
         ]
      );
      for (file, (_, side)) in files.iter().zip(ICON_FILES) {
         let (drawn, pixels) = decode(&file.data().unwrap());
         assert_eq!(drawn, u32::from(side));
         // The clear half is white, not the black iOS would show.
         assert_eq!(pixels[0], [255; 4]);
         assert_eq!(pixels[pixels.len() - 1], [200, 40, 40, 255]);
         assert!(pixels.iter().all(|pixel| pixel[3] == 255));
      }
   }

   /// `PHOENIX_IPA=<ipa> cargo test -p patcher -- --ignored ipa` patches a
   /// decrypted IPA with and without an icon. `PHOENIX_ICON=<png>` is the
   /// icon to draw, and `PHOENIX_IPA_OUT=<ipa>` keeps the IPA with the icon.
   #[test]
   #[ignore = "needs a decrypted Discord IPA"]
   fn draws_the_icon_into_an_ipa() {
      let ipa = std::fs::read(std::env::var("PHOENIX_IPA").unwrap()).unwrap();
      let png = std::env::var("PHOENIX_ICON")
         .map_or_else(|_| half_clear(), |path| std::fs::read(path).unwrap());
      let icon = Icon::from_png(png).unwrap();
      let loader = b"loader";
      let patched = |icon| {
         let mut out = Vec::new();
         build_patched_ipa(&ipa[..], loader, &BTreeMap::new(), icon, |part| {
            match part {
               Part::Copy(range) => out.extend_from_slice(&ipa[range]),
               Part::Bytes(bytes) => out.extend_from_slice(&bytes),
            }
            Ok(())
         })
         .unwrap();
         out
      };
      let (plain, drawn) = (patched(None), patched(Some(&icon)));
      if let Ok(path) = std::env::var("PHOENIX_IPA_OUT") {
         std::fs::write(path, &drawn).unwrap();
      }

      let contents = |archive: &[u8]| {
         zip::read(archive)
            .unwrap()
            .into_iter()
            .map(|record| (record.name.clone(), record.contents(archive).unwrap()))
            .collect::<BTreeMap<_, _>>()
      };
      let (plain, mut drawn) = (contents(&plain), contents(&drawn));
      for (name, side) in ICON_FILES {
         let file = drawn.remove(&format!("{APP}{name}")).unwrap();
         assert_eq!(decode(&file).0, u32::from(side));
      }
      let info = drawn.remove(INFO_PLIST).unwrap();
      assert_eq!(info, list_icon_files(&plain[INFO_PLIST]).unwrap());
      let (before, format) = plist::parse(&plain[INFO_PLIST]).unwrap();
      let (after, written) = plist::parse(&info).unwrap();
      assert_eq!(written, format);
      for (icons, names) in ICON_LISTS {
         let primary = primary(&after, icons);
         assert_eq!(primary.get("CFBundleIconFiles"), Some(&strings(names)));
         assert_eq!(primary.get("CFBundleIconName"), None);
         let alternates = |info: &Value| {
            info
               .get(icons)
               .and_then(|icons| icons.get("CFBundleAlternateIcons"))
               .cloned()
         };
         assert_eq!(alternates(&after), alternates(&before));
      }
      // Nothing else differs, apart from the files the icon replaced.
      for (name, bytes) in &drawn {
         assert!(plain.get(name) == Some(bytes), "{name} changed");
      }
      for name in plain.keys() {
         assert!(
            drawn.contains_key(name)
               || name == INFO_PLIST
               || ICON_FILES
                  .iter()
                  .any(|(file, _)| name.strip_prefix(APP) == Some(file)),
            "{name} is gone"
         );
      }
   }

   #[test]
   fn strips_ui_supported_devices_from_xml_plist() {
      let mut plist = br#"<?xml version="1.0" encoding="UTF-8"?>
<dict>
	<key>CFBundleName</key>
	<string>Discord</string>
	<key>UISupportedDevices</key>
	<array>
		<string>iPad14,1</string>
	</array>
	<key>UIDeviceFamily</key>
	<array>
		<integer>1</integer>
	</array>
</dict>
"#
      .to_vec();
      strip_supported_devices(&mut plist);
      let out = String::from_utf8(plist).unwrap();
      assert!(!out.contains("UISupportedDevices"));
      assert!(!out.contains("iPad14,1"));
      assert!(out.contains("UIDeviceFamily"));
   }
}
