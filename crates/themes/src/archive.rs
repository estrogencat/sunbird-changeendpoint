//! Import one theme folder, optionally wrapped in a directory inside the ZIP.

use std::{
   fs,
   io::{
      self,
      Cursor,
      Read as _,
      Write as _,
   },
   path::Path,
   time::{
      SystemTime,
      UNIX_EPOCH,
   },
};

use zip::ZipArchive;

use crate::{
   import,
   store,
};

pub const MAX_ZIP_BYTES: usize = 32 << 20;
const MAX_EXPANDED: u64 = 64 << 20;

#[must_use]
pub fn is_zip(name: &str, bytes: &[u8]) -> bool {
   bytes.starts_with(b"PK\x03\x04")
      || import::source_name(name)
         .to_ascii_lowercase()
         .ends_with(".zip")
}

/// Publish a complete, validated directory in one rename. Never merge into a
/// user's existing folder, which may hold local edits or links.
pub fn install(dir: &Path, name: &str, bytes: &[u8]) -> Result<String, String> {
   if bytes.len() > MAX_ZIP_BYTES {
      return Err("Theme ZIP exceeds 32 MiB".into());
   }
   let name = import::source_name(name);
   let stem = import::slug(name.rsplit_once('.').map_or(name, |(stem, _)| stem));
   let stem = if stem.is_empty() { "theme" } else { &stem };
   let stamp = SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .unwrap_or_default()
      .as_nanos();
   let stage = dir.join(format!(".import-{}-{stamp}", std::process::id()));
   fs::create_dir_all(dir)
      .and_then(|()| fs::create_dir(&stage))
      .map_err(|e| e.to_string())?;
   let result = unpack(&stage, bytes).and_then(|()| {
      let mut folder = stem.to_owned();
      let mut n = 1;
      while dir.join(&folder).try_exists()? {
         n += 1;
         folder = format!("{stem}-{n}");
      }
      fs::rename(&stage, dir.join(&folder))?;
      Ok(format!("Imported {folder}"))
   });
   result.map_err(|err| {
      let _ = fs::remove_dir_all(stage);
      format!("Could not import theme ZIP: {err}")
   })
}

fn unpack(stage: &Path, bytes: &[u8]) -> io::Result<()> {
   let mut zip = ZipArchive::new(Cursor::new(bytes))?;
   if zip.len() > 256 {
      return Err(io::Error::other("more than 256 entries"));
   }
   let mut folder = None;
   let mut files = Vec::new();
   for i in 0..zip.len() {
      let entry = zip.by_index_data(i)?;
      let path = entry.name()?;
      let name = path.trim_start_matches("./");
      if name.is_empty() && entry.is_dir() {
         continue;
      }
      if name.starts_with("__MACOSX/")
         || name
            .split('/')
            .any(|part| part.starts_with('.') && part != "." && part != "..")
      {
         continue;
      }
      if entry.is_symlink()
         || name.len() > 1024
         || name.split('/').count() > 32
         || !name.trim_end_matches('/').split('/').all(store::safe_part)
      {
         return Err(io::Error::other("unsafe path or link"));
      }
      if entry.is_dir() {
         continue;
      }
      let leaf = name.rsplit('/').next().unwrap_or_default();
      let theme = store::folder_entry(leaf);
      if theme {
         let prefix = &name[..name.len() - leaf.len()];
         if folder.get_or_insert_with(|| prefix.to_owned()) != prefix {
            return Err(io::Error::other(
               "put the theme files together in one folder",
            ));
         }
      } else {
         let ext = leaf.rsplit_once('.').map_or("", |(_, ext)| ext);
         if !matches!(
            ext.to_ascii_lowercase().as_str(),
            "ttf" | "otf" | "ttc" | "png" | "jpg" | "jpeg"
         ) {
            continue;
         }
      }
      files.push((i, name.to_owned(), theme));
   }
   let folder = folder.ok_or_else(|| io::Error::other("no theme found"))?;
   let mut left = MAX_EXPANDED;
   for (i, name, theme) in files {
      let Some(relative) = name.strip_prefix(&folder) else {
         continue;
      };
      let entry = zip.by_index(i)?;
      let limit = if theme {
         left.min(import::MAX_THEME_BYTES as u64)
      } else {
         left
      };
      if entry.size() > limit {
         return Err(io::Error::other("theme or ZIP is too large"));
      }
      let path = stage.join(relative);
      fs::create_dir_all(path.parent().expect("file in staging folder"))?;
      let mut out = fs::File::create_new(path)?;
      let mut reader = entry.take(limit + 1);
      let size = if theme {
         let mut data = Vec::new();
         reader.read_to_end(&mut data)?;
         import::prepare(relative, &data).map_err(io::Error::other)?;
         out.write_all(&data)?;
         data.len() as u64
      } else {
         io::copy(&mut reader, &mut out)?
      };
      left = left
         .checked_sub(size)
         .ok_or_else(|| io::Error::other("ZIP expands past 64 MiB"))?;
   }
   Ok(())
}

#[cfg(test)]
mod tests {
   use zip::{
      CompressionMethod,
      ZipWriter,
      write::SimpleFileOptions,
   };

   use super::*;
   use crate::{
      ThemeConfig,
      list_themes,
      load_active_spec,
   };

   const CSS: &[u8] = b":root { --bg-primary: #123456; }";

   fn package(files: &[(&str, &[u8])]) -> Vec<u8> {
      let mut zip = ZipWriter::new(Cursor::new(Vec::new()));
      for &(name, bytes) in files {
         let method = if name.to_ascii_lowercase().ends_with(".png") {
            CompressionMethod::Stored
         } else {
            CompressionMethod::Deflated
         };
         let options = SimpleFileOptions::default().compression_method(method);
         zip.start_file(name, options).unwrap();
         zip.write_all(bytes).unwrap();
      }
      zip.finish().unwrap().into_inner()
   }

   #[test]
   fn installs_themes_and_fonts_without_replacing_local_files() {
      let dir = std::env::temp_dir().join(format!("sunbird-zip-{}", std::process::id()));
      fs::create_dir(&dir).unwrap();
      let bytes = package(&[
         (
            "pack/theme.json",
            br##"{"tokens":{"bg-primary":"#123456"}}"##,
         ),
         ("pack/fonts/sub/a.ttf", b"font"),
         ("pack/images/sky.png", b"sky"),
         ("pack/.gitignore", b"ignored"),
         ("pack/extra.exe", b"ignored"),
      ]);
      assert!(is_zip("", &bytes));
      let link = "https://example.com/Blue.ZIP?raw=1";
      assert!(is_zip(link, &[]));
      install(&dir, link, &bytes).unwrap();
      install(&dir, "Blue.zip", &package(&[("main.css", CSS)])).unwrap();
      assert_eq!(list_themes(&dir).len(), 2);
      assert_eq!(fs::read(dir.join("Blue/fonts/sub/a.ttf")).unwrap(), b"font");
      assert_eq!(fs::read(dir.join("Blue/images/sky.png")).unwrap(), b"sky");
      assert!(!dir.join("Blue/extra.exe").exists());
      for file in ["Blue/theme.json", "Blue-2/main.css"] {
         let cfg = ThemeConfig {
            active: Some(file.into()),
            ..ThemeConfig::default()
         };
         assert!(load_active_spec(&dir, &cfg).is_some());
      }
      fs::remove_dir_all(dir).unwrap();
   }

   #[test]
   fn rejects_bad_packages_without_leaving_partial_installs() {
      let dir = std::env::temp_dir().join(format!("sunbird-zip-bad-{}", std::process::id()));
      fs::create_dir(&dir).unwrap();
      let huge = vec![b'x'; import::MAX_THEME_BYTES + 1];
      let mut linked = ZipWriter::new(Cursor::new(Vec::new()));
      linked
         .add_symlink("theme.css", "../outside", SimpleFileOptions::default())
         .unwrap();
      for bytes in [
         linked.finish().unwrap().into_inner(),
         package(&[("theme.css", CSS), ("../escape.ttf", b"font")]),
         package(&[("theme.css", CSS), ("bad.theme.json", b"{")]),
         package(&[("theme.css", &huge)]),
         package(&[("a/theme.css", CSS), ("b/theme.css", CSS)]),
         package(&[("readme.txt", b"text")]),
      ] {
         assert!(install(&dir, "Bad.zip", &bytes).is_err());
         assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
      }
      fs::remove_dir(dir).unwrap();
   }
}
