//! Draws the user's image into the files Discord's launcher icon comes from.
//!
//! Only file contents change: the manifest and resource table keep pointing at
//! Discord's icon resources, and each bitmap they list is drawn again at its
//! own size. An adaptive icon keeps its background layer and gets an opaque
//! foreground, so the background never shows. Discord's copy of each file
//! drawn over stays in the APK, so the icon can come off again.

use std::collections::{
   HashMap,
   HashSet,
};

use phoenix_icon::{
   Image,
   Shape,
};

use crate::{
   Error,
   ICON,
   ICON_ORIGINALS,
   arsc::{
      Resources,
      Value,
   },
   manifest::{
      self,
      Tag,
   },
   zip::{
      Entry,
      Record,
   },
};

const ATTR_ICON: u32 = 0x0101_0002;
const ATTR_ROUND_ICON: u32 = 0x0101_052C;
const ATTR_DRAWABLE: u32 = 0x0101_0199;

/// The largest file drawn is a 108 dp foreground at xxxhdpi.
const KEPT_SIDE: u16 = 432;

/// An image to use as the launcher icon.
pub struct Icon(Image);

impl Icon {
   /// Decodes a PNG, cropped to the square at its centre.
   pub fn from_png(png: Vec<u8>) -> Result<Self, Error> {
      Image::from_png(png, KEPT_SIDE).map(Self).map_err(failed)
   }

   /// The image drawn as `shape`, `side` pixels square, as a PNG.
   pub fn render(&self, shape: Shape, side: u16) -> Result<Vec<u8>, Error> {
      self.0.render(shape, side).map_err(failed)
   }
}

#[expect(clippy::needless_pass_by_value, reason = "passed to map_err")]
fn failed(err: phoenix_icon::Error) -> Error {
   Error::Icon(err.to_string())
}

/// A launcher icon file's side in dp.
const fn dp(shape: Shape) -> u32 {
   match shape {
      Shape::Foreground => 108,
      _ => 48,
   }
}

#[derive(Clone, Copy)]
struct Target {
   shape:   Shape,
   density: u16,
}

/// Reads a file from each split that has it, base first.
pub type Files<'f> = dyn FnMut(&str) -> Result<Vec<Vec<u8>>, Error> + 'f;

/// The files of Discord's launcher icon, by path in the APK, and how to draw
/// the icon into each. The default draws nothing.
#[derive(Default)]
pub struct Plan<'a> {
   icon:    Option<&'a Icon>,
   targets: HashMap<String, Target>,
   drawn:   usize,
}

impl<'a> Plan<'a> {
   /// Finds the files `<application>`'s icon and round icon come from.
   pub fn new(
      icon: &'a Icon,
      files: &mut Files<'_>,
      log: &mut dyn FnMut(&str),
   ) -> Result<Self, Error> {
      let manifest = files("AndroidManifest.xml")?
         .into_iter()
         .next()
         .ok_or_else(|| Error::Manifest("no AndroidManifest.xml".into()))?;
      let application = manifest::tags(&manifest)?
         .into_iter()
         .find(|tag| tag.is("application"));
      let tables = files("resources.arsc")?;
      let tables = tables
         .iter()
         .map(|table| Resources::parse(table))
         .collect::<Result<Vec<_>, Error>>()?;

      let mut plan = Self {
         icon:    Some(icon),
         targets: HashMap::new(),
         drawn:   0,
      };
      let mut foregrounds = HashSet::new();
      for (attribute, shape) in [(ATTR_ICON, Shape::Square), (ATTR_ROUND_ICON, Shape::Round)] {
         let Some(id) = application
            .as_ref()
            .and_then(|tag| tag.reference(attribute))
         else {
            continue;
         };
         for (density, path) in resolve(&tables, id)? {
            if is_bitmap(&path) {
               plan.add(path, shape, density);
               continue;
            }
            let Some(xml) = is_extension(&path, "xml")
               .then(|| files(&path))
               .transpose()?
               .and_then(|copies| copies.into_iter().next())
            else {
               continue;
            };
            let tags = manifest::tags(&xml).map_err(|err| {
               let reason = match err {
                  Error::Manifest(reason) => reason,
                  other => other.to_string(),
               };
               Error::Icon(format!("{path}: {reason}"))
            })?;
            let Some(foreground) = adaptive_foreground(&tags) else {
               log(&format!(
                  "icon: left {path} as it is, since it is not an adaptive icon with a foreground \
                   drawable"
               ));
               continue;
            };
            if !foregrounds.insert(foreground) {
               continue;
            }
            for (density, path) in resolve(&tables, foreground)? {
               if is_bitmap(&path) {
                  plan.add(path, Shape::Foreground, density);
               } else {
                  log(&format!(
                     "icon: left {path} as it is, since only bitmaps are drawn"
                  ));
               }
            }
         }
      }
      if plan.targets.is_empty() {
         log("icon: found no launcher icon bitmaps, so Discord's icon stays");
      }
      Ok(plan)
   }

   fn add(&mut self, path: String, shape: Shape, density: u16) {
      // Android scales the default configuration as mdpi. Any-density and
      // no-density bitmaps, and densities outside ldpi to xxxhdpi, stay.
      let density = match density {
         0 => 160,
         120..=640 => density,
         _ => return,
      };
      self
         .targets
         .entry(path)
         .or_insert(Target { shape, density });
   }

   /// The icon drawn for the file at `path`, when it is one of the launcher
   /// icon's.
   pub fn draw(&mut self, path: &str) -> Result<Option<Vec<u8>>, Error> {
      let (Some(icon), Some(target)) = (self.icon, self.targets.get(path)) else {
         return Ok(None);
      };
      let side = (dp(target.shape) * u32::from(target.density) + 80) / 160;
      let png = icon.render(
         target.shape,
         u16::try_from(side).map_err(|_| Error::Overflow)?,
      )?;
      self.drawn += 1;
      Ok(Some(png))
   }

   /// Adds `entry` to `out`, or the icon drawn in its place and then Discord's
   /// own file as [`kept`] when it is a launcher icon file.
   pub fn redraw<'e>(&mut self, entry: Entry<'e>, out: &mut Vec<Entry<'e>>) -> Result<(), Error> {
      match self.draw(&entry.name)? {
         Some(png) => {
            out.push(Entry::stored(entry.name.clone(), png)?);
            out.push(kept(entry));
         },
         None => out.push(entry),
      }
      Ok(())
   }

   /// Whether the launcher icon comes from no file this can draw.
   pub fn is_empty(&self) -> bool {
      self.targets.is_empty()
   }

   /// The image as given, kept in the APK so an in-app Discord update can
   /// draw it again.
   pub fn asset(&self) -> Result<Option<Entry<'static>>, Error> {
      (!self.targets.is_empty())
         .then_some(self.icon)
         .flatten()
         .map(|icon| Entry::stored(ICON.to_owned(), icon.0.png().to_vec()))
         .transpose()
   }

   pub fn report(&self, log: &mut dyn FnMut(&str)) {
      if self.icon.is_some() {
         log(&format!("icon: replaced {} file(s)", self.drawn));
      }
   }
}

/// A launcher icon file as the copy kept of it, compressed as it was, for
/// [`crate::set_icon`] to put back.
pub fn kept(entry: Entry<'_>) -> Entry<'_> {
   Entry {
      name: format!("{ICON_ORIGINALS}{}", entry.name),
      ..entry
   }
}

/// [`kept`] for a file still in its archive.
pub fn kept_record(record: &Record) -> Record {
   Record {
      name:   format!("{ICON_ORIGINALS}{}", record.name),
      method: record.method,
      crc:    record.crc,
      size:   record.size,
      data:   record.data.clone(),
      attrs:  record.attrs,
   }
}

/// The strings resource `id` holds in every table and configuration, with
/// each configuration's density, following references.
fn resolve(tables: &[Resources<'_>], id: u32) -> Result<Vec<(u16, String)>, Error> {
   let (mut pending, mut seen, mut found) = (vec![id], HashSet::new(), Vec::new());
   while let Some(id) = pending.pop() {
      if !seen.insert(id) {
         continue;
      }
      for table in tables {
         for (density, value) in table.values(id)? {
            match value {
               Value::String(path) => found.push((density, path)),
               Value::Reference(next) => pending.push(next),
            }
         }
      }
   }
   Ok(found)
}

fn adaptive_foreground(tags: &[Tag]) -> Option<u32> {
   if !tags.first()?.is("adaptive-icon") {
      return None;
   }
   tags
      .iter()
      .find(|tag| tag.is("foreground"))?
      .reference(ATTR_DRAWABLE)
}

/// Android's bitmap decoder reads a PNG under either name. A nine-patch needs
/// chunks this drawing lacks.
fn is_bitmap(path: &str) -> bool {
   match path.rsplit_once('.') {
      Some((stem, extension)) if extension.eq_ignore_ascii_case("png") => !stem.ends_with(".9"),
      _ => is_extension(path, "webp"),
   }
}

fn is_extension(path: &str, wanted: &str) -> bool {
   path
      .rsplit_once('.')
      .is_some_and(|(_, extension)| extension.eq_ignore_ascii_case(wanted))
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn empty_plan_omits_icon_asset() {
      let mut png = Vec::new();
      let mut encoder = png::Encoder::new(&mut png, 2, 2);
      encoder.set_color(png::ColorType::Rgba);
      let mut writer = encoder.write_header().unwrap();
      writer.write_image_data(&[200; 16]).unwrap();
      writer.finish().unwrap();
      let icon = Icon::from_png(png).unwrap();
      let plan = Plan {
         icon:    Some(&icon),
         targets: HashMap::new(),
         drawn:   0,
      };
      assert!(plan.asset().unwrap().is_none());
   }
}
