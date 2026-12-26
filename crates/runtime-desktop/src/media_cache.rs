//! Throws out the big pictures Phoenix saved before the relay made Spacebar's
//! smaller. It would go on using those instead of asking again, and it gets the
//! ones it still wants anew.

use std::{
   fs::{self, File},
   io::{Cursor, Read},
   path::Path,
   time::{Duration, Instant},
};

use image::{ImageFormat, ImageReader};

use crate::servers;

/// Where Phoenix saves pictures, in its data directory.
const SAVED: &str = if cfg!(windows) { "cache/media" } else { "media" };
/// In Sunbird's home once this ran.
const DONE: &str = "media-cache.trimmed";
/// What a GIF and any other picture may have on a side to stay.
const MOVING: u32 = 128;
const STILL: u32 = 256;
/// A picture starts within here in its file, after the answer's own details.
const HEAD: usize = 8192;
/// How much of a file is read, which says how large its picture is.
const READ: u64 = 64 << 10;
/// Discord waits for this, so the rest is left for the next start.
const LONGEST: Duration = Duration::from_secs(2);
/// What a GIF, a PNG, a JPEG and a WebP start with.
const STARTS: [&[u8]; 4] = [b"GIF8", b"\x89PNG", b"\xFF\xD8\xFF", b"RIFF"];

/// Runs once where there is an account on a Spacebar server, from
/// [`crate::prepare`]. Not on a thread: one that reads files while hooks go in
/// can end Discord on Linux.
pub fn trim_once(home: &Path) {
   let done = home.join(DONE);
   let routes = servers::routes();
   let on_spacebar = |key: &str| {
      routes.server(key).is_some_and(|server| server.kind == servers::Kind::Spacebar)
   };
   if done.exists() || !routes.linked().iter().any(|(_, key)| on_spacebar(key)) {
      return;
   }
   let started = Instant::now();
   let mut removed = 0;
   let all = trim(&crate::endpoints::data_dir().join(SAVED), started + LONGEST, &mut removed);
   log::info!("media cache: removed {removed} big pictures in {:?}", started.elapsed());
   if all && let Err(err) = fs::write(&done, "") {
      log::warn!("media cache: {}: {err}", done.display());
   }
}

/// Whether it got through all of `dir` before `until`.
fn trim(dir: &Path, until: Instant, removed: &mut usize) -> bool {
   for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
      let path = entry.path();
      match entry.file_type() {
         Ok(kind) if kind.is_dir() => {
            if !trim(&path, until, removed) {
               return false;
            }
         },
         Ok(kind) if kind.is_file() => {
            if Instant::now() >= until {
               return false;
            }
            if start_of(&path).is_some_and(|file| oversized(&file)) {
               *removed += usize::from(fs::remove_file(&path).is_ok());
            }
         },
         _ => {},
      }
   }
   true
}

fn start_of(path: &Path) -> Option<Vec<u8>> {
   let mut start = Vec::new();
   File::open(path).ok()?.take(READ).read_to_end(&mut start).ok()?;
   Some(start)
}

/// Whether the picture in a saved `file` is larger than it may be.
fn oversized(file: &[u8]) -> bool {
   let head = &file[..file.len().min(HEAD)];
   let start = head.windows(4).position(|bytes| STARTS.iter().any(|start| bytes.starts_with(start)));
   let Some(picture) = start.map(|at| &file[at..]) else {
      return false;
   };
   let Ok(format) = image::guess_format(picture) else {
      return false;
   };
   let most = if format == ImageFormat::Gif { MOVING } else { STILL };
   ImageReader::with_format(Cursor::new(picture), format)
      .into_dimensions()
      .is_ok_and(|(wide, tall)| wide.max(tall) > most)
}

#[cfg(test)]
mod tests {
   use image::DynamicImage;

   use super::*;

   #[test]
   fn goes_through_every_folder_until_time_is_up() {
      let dir = std::env::temp_dir().join(format!("sunbird-media-{}", std::process::id()));
      let deep = dir.join("accounts").join("1");
      fs::create_dir_all(&deep).unwrap();
      let picture = |path: &Path, side| DynamicImage::new_rgb8(side, side).save(path).unwrap();
      picture(&deep.join("large.png"), 400);
      picture(&dir.join("small.png"), 40);
      let mut removed = 0;
      assert!(!trim(&dir, Instant::now(), &mut removed), "no time");
      assert!(trim(&dir, Instant::now() + LONGEST, &mut removed));
      assert_eq!((removed, deep.join("large.png").exists(), dir.join("small.png").exists()), (1, false, true));
      fs::remove_dir_all(&dir).unwrap();
   }

   #[test]
   fn tells_big_pictures_from_the_rest() {
      let file = |format, wide, tall| {
         let mut picture = Cursor::new(Vec::new());
         DynamicImage::new_rgb8(wide, tall).write_to(&mut picture, format).unwrap();
         [vec![7; 858], picture.into_inner()].concat()
      };
      for format in [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::WebP] {
         assert!(oversized(&file(format, 100, 300)), "{format:?}");
         assert!(!oversized(&file(format, 256, 256)), "{format:?}");
      }
      assert!(oversized(&file(ImageFormat::Gif, 200, 100)));
      assert!(!oversized(&file(ImageFormat::Gif, 128, 128)));
      assert!(!oversized(&file(ImageFormat::Png, 300, 300)[..866]), "cut off");
      assert!(!oversized(b"something else"));
      let large = file(ImageFormat::Png, 3000, 3000);
      assert!(oversized(&large[..large.len().min(2000)]), "its start is enough");
   }
}
