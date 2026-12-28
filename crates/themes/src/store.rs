//! Disk storage for Sunbird's `themes/` folder and `themes.json` config.

use std::{
   collections::BTreeMap,
   fs,
   io::{
      self,
      ErrorKind,
   },
   path::{
      Path,
      PathBuf,
   },
};

use serde::{
   Deserialize,
   Serialize,
};

use crate::{
   css::ThemeMeta,
   params::Picked,
   spec::ThemeSpec,
};

/// Sunbird's own settings for a theme, beside its `@param`s.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LookSettings {
   /// Radius scale in percent, 100 leaving radii as Discord draws them.
   #[serde(default, skip_serializing_if = "Option::is_none")]
   pub radius: Option<u16>,
}

/// Persisted theme configuration in `<sunbird-home>/themes.json`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThemeConfig {
   #[serde(default, skip_serializing_if = "Option::is_none")]
   pub active:    Option<String>,
   #[serde(default, skip_serializing_if = "String::is_empty")]
   pub quick_css: String,
   /// What was picked for each theme's `@param`s, by file. A theme keeps
   /// its own while another shows.
   #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
   pub settings:  BTreeMap<String, Picked>,
   /// Sunbird's own settings for each theme, by file.
   #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
   pub looks:     BTreeMap<String, LookSettings>,
}

impl ThemeConfig {
   /// What was picked for `file`'s `@param`s.
   #[must_use]
   pub fn picked(&self, file: &str) -> Picked {
      self.settings.get(file).cloned().unwrap_or_default()
   }

   /// `theme` with the quick CSS over it, or either alone.
   #[must_use]
   pub fn with_quick_css(&self, theme: Option<ThemeSpec>) -> Option<ThemeSpec> {
      if self.quick_css.trim().is_empty() {
         return theme;
      }
      let quick = ThemeSpec::parse_css(&self.quick_css);
      Some(match theme {
         Some(theme) => theme.merge(&quick),
         None => quick,
      })
   }

   /// Sunbird's own settings for `file`.
   #[must_use]
   pub fn look(&self, file: &str) -> LookSettings {
      self.looks.get(file).copied().unwrap_or_default()
   }

   /// `file`'s radius scale in percent.
   #[must_use]
   pub fn radius(&self, file: &str) -> u16 {
      self.look(file).radius.unwrap_or(100)
   }
}

/// One installed `.theme.css` or `.theme.json` file discovered in `themes/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledTheme {
   pub file: String,
   pub meta: ThemeMeta,
}

fn strip_theme_ext(file: &str) -> Option<&str> {
   let lower = file.to_ascii_lowercase();
   if lower.ends_with(".theme.css") {
      Some(&file[..file.len() - ".theme.css".len()])
   } else if lower.ends_with(".theme.json") {
      Some(&file[..file.len() - ".theme.json".len()])
   } else {
      None
   }
}

/// Returns whether `file` is a safe single-segment theme filename.
#[must_use]
pub fn valid_theme_file(file: &str) -> bool {
   if file.is_empty()
      || file.contains(['/', '\\', ':', '\0'])
      || file.starts_with('.')
      || file.contains("..")
   {
      return false;
   }
   strip_theme_ext(file).is_some_and(|stem| !stem.is_empty())
}

pub(crate) fn folder_entry(name: &str) -> bool {
   valid_theme_file(name)
      || matches!(
         name.to_ascii_lowercase().as_str(),
         "theme.css" | "main.css" | "index.css" | "theme.json"
      )
}

pub(crate) fn safe_part(part: &str) -> bool {
   !part.is_empty()
      && !part.starts_with('.')
      && !part.ends_with([' ', '.'])
      && !part.contains(['/', '\\', ':', '\0'])
}

/// Nested IDs always use '/', even on Windows. Never follow a link when
/// opening a theme for editing or removing it.
#[must_use]
pub fn theme_path(dir: &Path, file: &str) -> Option<PathBuf> {
   let root = dir.canonicalize().ok()?;
   let mut path = root.clone();
   if let Some((folder, name)) = file.split_once('/') {
      if !safe_part(folder) || !folder_entry(name) {
         return None;
      }
      path.push(folder);
      if !path.symlink_metadata().ok()?.is_dir() {
         return None;
      }
      path.push(name);
   } else if valid_theme_file(file) {
      path.push(file);
   } else {
      return None;
   }
   (path.symlink_metadata().ok()?.is_file() && path.canonicalize().ok()?.starts_with(root))
      .then_some(path)
}

/// Reads the same files the Themes page lists.
pub fn read_contained_theme(dir: &Path, file: &str) -> Result<String, String> {
   let path = theme_path(dir, file).ok_or_else(|| format!("no theme {file}"))?;
   fs::read_to_string(path).map_err(|err| format!("reading {file}: {err}"))
}

/// Lists standalone themes and the entry files in each theme folder, sorted by
/// filename.
#[must_use]
pub fn list_themes(dir: &Path) -> Vec<InstalledTheme> {
   let Ok(canonical_dir) = fs::canonicalize(dir) else {
      return Vec::new();
   };
   let mut out = Vec::new();
   let mut add = |file: String, stem: &str| {
      let Some(path) = theme_path(&canonical_dir, &file) else {
         return;
      };
      let mut meta = fs::read_to_string(path)
         .ok()
         .and_then(|raw| ThemeSpec::parse_file(&file, &raw).ok())
         .map_or_default(|spec| spec.meta);
      if meta.name.is_empty() {
         stem.clone_into(&mut meta.name);
      }
      out.push(InstalledTheme { file, meta });
   };
   for entry in fs::read_dir(&canonical_dir).into_iter().flatten().flatten() {
      let Ok(name) = entry.file_name().into_string() else {
         continue;
      };
      if !safe_part(&name) {
         continue;
      }
      if entry.file_type().is_ok_and(|ty| ty.is_dir())
         && entry
            .path()
            .canonicalize()
            .is_ok_and(|path| path.starts_with(&canonical_dir))
      {
         for child in fs::read_dir(entry.path()).into_iter().flatten().flatten() {
            let Ok(leaf) = child.file_name().into_string() else {
               continue;
            };
            if folder_entry(&leaf) {
               add(
                  format!("{name}/{leaf}"),
                  strip_theme_ext(&leaf).unwrap_or(&name),
               );
            }
         }
      } else if let Some(stem) = strip_theme_ext(&name) {
         add(name.clone(), stem);
      }
   }
   out.sort_by(|a, b| a.file.cmp(&b.file));
   out
}

/// Reads `themes.json`, returning defaults when missing or unreadable.
#[must_use]
pub fn load_config(path: &Path) -> ThemeConfig {
   read_config(path).unwrap_or_default()
}

/// Edits must not replace an unreadable configuration with defaults.
pub fn read_config(path: &Path) -> io::Result<ThemeConfig> {
   match fs::read_to_string(path) {
      Ok(raw) => serde_json::from_str(&raw).map_err(Into::into),
      Err(err) if err.kind() == ErrorKind::NotFound => Ok(ThemeConfig::default()),
      Err(err) => Err(err),
   }
}

/// Atomically writes `themes.json` via a same-directory temp file + sync +
/// rename so a crash or concurrent launch cannot leave a truncated config.
pub fn save_config(path: &Path, config: &ThemeConfig) -> io::Result<()> {
   use std::io::Write as _;

   if let Some(parent) = path.parent() {
      fs::create_dir_all(parent)?;
   }
   let json = serde_json::to_string_pretty(config)
      .map_err(|err| io::Error::new(ErrorKind::InvalidData, err))?;
   let stamp = std::time::SystemTime::now()
      .duration_since(std::time::UNIX_EPOCH)
      .map_or(0, |d| d.as_nanos());
   let tmp_name = format!(
      ".{}.{}.{stamp}.tmp",
      path.file_name()
         .and_then(|n| n.to_str())
         .unwrap_or("themes.json"),
      std::process::id(),
   );
   let tmp = path.with_file_name(tmp_name);
   let write_res = (|| -> io::Result<()> {
      let mut file = fs::File::create(&tmp)?;
      file.write_all(json.as_bytes())?;
      file.sync_all()?;
      Ok(())
   })();
   if let Err(err) = write_res {
      let _ = fs::remove_file(&tmp);
      return Err(err);
   }
   if let Err(err) = fs::rename(&tmp, path) {
      let _ = fs::remove_file(&tmp);
      return Err(err);
   }
   Ok(())
}

/// Loads the active theme from `themes_dir` and layers `config.quick_css` on
/// top if non-empty. Returns `None` when neither produces any active overrides.
#[must_use]
pub fn load_active_spec(themes_dir: &Path, config: &ThemeConfig) -> Option<ThemeSpec> {
   let base = config
      .active
      .as_deref()
      .and_then(|file| {
         let raw = read_contained_theme(themes_dir, file).ok()?;
         let spec = ThemeSpec::parse_file(file, &raw).ok()?;
         Some(spec.with_picked(config.picked(file)))
      });
   config
      .with_quick_css(base)
      .filter(ThemeSpec::is_active)
}

#[cfg(test)]
mod tests {
   use std::time::{
      SystemTime,
      UNIX_EPOCH,
   };

   use super::*;
   use crate::{
      color::{
         Color,
         parse_css_color,
      },
      css::ThemeMode,
   };

   fn temp_dir(tag: &str) -> std::path::PathBuf {
      let stamp = SystemTime::now()
         .duration_since(UNIX_EPOCH)
         .expect("clock")
         .as_nanos();
      let dir = std::env::temp_dir().join(format!(
         "phoenix-themes-{tag}-{}-{stamp}",
         std::process::id()
      ));
      fs::create_dir_all(&dir).expect("mkdir");
      dir
   }

   #[test]
   fn parses_css_colors_and_wcag_contrast() {
      assert_eq!(parse_css_color("#f0a"), Some(Color::rgb(0xff, 0x00, 0xaa)));
      assert_eq!(
         parse_css_color("#f0a8"),
         Some(Color::rgba(0xff, 0x00, 0xaa, 0x88))
      );
      assert_eq!(
         parse_css_color("#1e1e2e"),
         Some(Color::rgb(0x1e, 0x1e, 0x2e))
      );
      assert_eq!(
         parse_css_color("rgb(30 30 46 / 50%)"),
         Some(Color::rgba(30, 30, 46, 128))
      );
      assert_eq!(
         parse_css_color("rgba(122, 162, 247, 0.5)"),
         Some(Color::rgba(122, 162, 247, 128))
      );
      assert_eq!(parse_css_color("transparent"), Some(Color::TRANSPARENT));
      // BetterDiscord channel triplets (Dark Matter --accent: 37, 172, 232).
      assert_eq!(
         parse_css_color("37, 172, 232"),
         Some(Color::rgb(37, 172, 232))
      );
      assert_eq!(parse_css_color("0,0,0"), Some(Color::rgb(0, 0, 0)));
      assert_eq!(parse_css_color("300, 400, 0"), None);
      assert_eq!(parse_css_color("37, 172"), None);
      assert_eq!(parse_css_color("32px"), None);
      assert_eq!(parse_css_color("inset 0 -1px 0 0 rgba(0, 0, 0, 0.3)"), None);
      assert_eq!(parse_css_color("url('https://example.com/bg.png')"), None);
      // oklch (Midnight accent scale).
      assert_eq!(parse_css_color("oklch(1 0 0)"), Some(Color::WHITE));
      assert_eq!(parse_css_color("oklch(0 0 0)"), Some(Color::rgb(0, 0, 0)));
      assert_eq!(
         parse_css_color("oklch(0.5 0 0)"),
         Some(Color::rgb(99, 99, 99))
      );
      assert_eq!(
         parse_css_color("oklch(70% 0.15 240)"),
         Some(Color::rgb(38, 169, 241))
      );
      assert_eq!(
         parse_css_color("oklch(0.5 0 0 / 50%)"),
         Some(Color::rgba(99, 99, 99, 128))
      );
      assert_eq!(parse_css_color("oklch(0.5 0)"), None);
      // CSS whitespace (tab, newline) separates oklch arguments too.
      assert_eq!(
         parse_css_color("oklch(70%\n0.15\t240)"),
         parse_css_color("oklch(70% 0.15 240)")
      );
      // color-mix in hsl (Midnight derived accents).
      assert_eq!(
         parse_css_color("color-mix(in hsl, #ff0000 50%, #0000ff)"),
         Some(Color::rgba(255, 0, 255, 255))
      );
      assert_eq!(
         parse_css_color("color-mix(in hsl, #ff0000 25%, #0000ff)"),
         Some(Color::rgba(128, 0, 255, 255))
      );
      assert_eq!(
         parse_css_color("color-mix(in srgb, #ff0000, #0000ff)"),
         None
      );
      // Prelude spacing is whitespace, not the exact string "in hsl".
      assert_eq!(
         parse_css_color("color-mix(in  hsl, #ff0000 50%, #0000ff)"),
         Some(Color::rgba(255, 0, 255, 255))
      );
      assert_eq!(
         parse_css_color("color-mix(in\thsl, #ff0000 50%, #0000ff)"),
         parse_css_color("color-mix(in hsl, #ff0000 50%, #0000ff)")
      );
      assert_eq!(
         parse_css_color("color-mix(in hsl longer, #ff0000, #0000ff)"),
         None
      );
      let hsl = parse_css_color("hsl(240deg, 100%, 50%)").expect("hsl");
      assert_eq!(hsl, Color::rgb(0, 0, 255));
      assert_eq!(Color::rgb(20, 20, 30).readable_foreground(), Color::WHITE);
      assert_eq!(
         Color::rgb(245, 240, 120).readable_foreground(),
         Color::DARK_INK
      );
   }

   #[test]
   fn resolves_scoped_vars_cycles_and_direct_precedence() {
      let css = r"
         /**
          * @name Catppuccin Dual
          * @author Sunbird
          * @version 1.0.0
          * @description Adaptive dark and light palette
          */
         :root {
            --accent-base: #cba6f7;
            --accent-color: var(--accent-base);
            --cycle-a: var(--cycle-b, #112233);
            --cycle-b: var(--cycle-a);
            --radius-scale: 125%;
         }
         .theme-dark {
            --bg-primary: #1e1e2e;
            --background-base-low: #191928 !important;
         }
         .theme-light {
            --bg-primary: #eff1f5;
            --accent-color: var(--missing, #8839ef);
         }
      ";

      let spec = ThemeSpec::parse_css(css);
      assert_eq!(spec.meta.name, "Catppuccin Dual");
      assert_eq!(spec.meta.author.as_deref(), Some("Sunbird"));
      assert_eq!(spec.meta.version.as_deref(), Some("1.0.0"));
      assert_eq!(spec.radius_scale, Some(1.25));

      // Direct `--background-base-low` beats derived `--bg-primary`.
      let dark = spec.resolve(ThemeMode::Dark);
      assert_eq!(dark.mode, ThemeMode::Dark);
      assert_eq!(
         dark.tokens.get("background-base-low"),
         Some(&Color::rgb(0x19, 0x19, 0x28))
      );
      assert_eq!(
         dark.tokens.get("background-brand"),
         Some(&Color::rgb(0xcb, 0xa6, 0xf7))
      );
      // Light mode uses `.theme-light` + fallback `var()`.
      let light = spec.resolve(ThemeMode::Light);
      assert_eq!(light.mode, ThemeMode::Light);
      assert_eq!(
         light.tokens.get("background-base-low"),
         Some(&Color::rgb(0xef, 0xf1, 0xf5))
      );
      assert_eq!(
         light.tokens.get("background-brand"),
         Some(&Color::rgb(0x88, 0x39, 0xef))
      );
      // Light mode derives darker secondary than primary; dark mode derives
      // darker secondary than primary too, while elevated moves opposite.
      let dark_elev = dark.tokens["background-surface-high"].to_hsla().l;
      let dark_prim = Color::rgb(0x1e, 0x1e, 0x2e).to_hsla().l;
      assert!(dark_elev > dark_prim);
      let light_elev = light.tokens["background-surface-high"].to_hsla().l;
      let light_prim = light.tokens["background-base-low"].to_hsla().l;
      assert!(light_elev < light_prim);
   }

   #[test]
   fn parses_json_manifest_and_quick_css_merge() {
      let json = r##"{
         "name": "Midnight JSON",
         "author": "coco",
         "mode": "dark",
         "tokens": {
            "bg-primary": "#141825",
            "accent-color": "#7289da"
         }
      }"##;
      let base = ThemeSpec::parse_json(json).expect("manifest");
      let quick = ThemeSpec::parse_css("--text-brand: #ff79c6;");
      let merged = base.merge(&quick);
      let resolved = merged.resolve(ThemeMode::Light);
      // Explicit `mode: "dark"` overrides Discord's light base mode.
      assert_eq!(resolved.mode, ThemeMode::Dark);
      assert_eq!(
         resolved.tokens.get("background-base-low"),
         Some(&Color::rgb(0x14, 0x18, 0x25))
      );
      assert_eq!(
         resolved.tokens.get("text-brand"),
         Some(&Color::rgb(0xff, 0x79, 0xc6))
      );
   }

   #[test]
   fn theme_folders_keep_their_own_files_and_settings() {
      let dir = temp_dir("folders");
      let pack = dir.join("Dawn");
      fs::create_dir_all(pack.join("assets")).unwrap();
      let css = ":root { --bg-primary: #123456; }";
      fs::write(pack.join("theme.css"), css).unwrap();
      fs::write(pack.join("assets/hidden.theme.css"), css).unwrap();
      fs::write(pack.join("Night.theme.css"), css).unwrap();
      fs::write(dir.join("theme.css"), css).unwrap();
      let listed = list_themes(&dir);
      assert_eq!(listed.len(), 2);
      assert_eq!(listed[1].meta.name, "Dawn");
      let file = "Dawn/theme.css";
      let cfg = ThemeConfig {
         active: Some(file.into()),
         ..ThemeConfig::default()
      };
      save_config(&dir.join("themes.json"), &cfg).unwrap();
      assert!(load_active_spec(&dir, &load_config(&dir.join("themes.json"))).is_some());
      for unsafe_id in [
         "../theme.css",
         "Dawn/../theme.css",
         "Dawn/assets/hidden.theme.css",
         "Dawn\\theme.css",
         "/theme.css",
      ] {
         assert!(read_contained_theme(&dir, unsafe_id).is_err());
         assert!(crate::import::delete(&dir, unsafe_id).is_err());
      }
      crate::import::delete(&dir, file).unwrap();
      assert_eq!(list_themes(&dir)[0].file, "Dawn/Night.theme.css");
      assert!(pack.join("assets/hidden.theme.css").exists());
      fs::remove_dir_all(dir).unwrap();
   }

   #[test]
   fn validates_filenames_and_persists_store() {
      assert!(valid_theme_file("dracula.theme.css"));
      assert!(valid_theme_file("nord.theme.json"));
      assert!(!valid_theme_file(".theme.css"));
      assert!(!valid_theme_file("../escape.theme.css"));
      assert!(!valid_theme_file("sub/a.theme.css"));
      assert!(!valid_theme_file("plain.css"));

      let dir = temp_dir("store");
      let themes_dir = dir.join("themes");
      fs::create_dir_all(&themes_dir).expect("mkdir themes");
      fs::write(
         themes_dir.join("dracula.theme.css"),
         "/* @name Dracula */\n:root { --bg-primary: #282a36; }",
      )
      .expect("write css");
      fs::write(themes_dir.join("ignored.txt"), "nope").expect("write txt");

      let listed = list_themes(&themes_dir);
      assert_eq!(listed.len(), 1);
      assert_eq!(listed[0].file, "dracula.theme.css");
      assert_eq!(listed[0].meta.name, "Dracula");

      let cfg_path = dir.join("themes.json");
      let mut cfg = ThemeConfig {
         active:    Some("dracula.theme.css".to_owned()),
         quick_css: "--accent-color: #bd93f9;".to_owned(),
         settings:  BTreeMap::new(),
         looks:     BTreeMap::from([("dracula.theme.css".to_owned(), LookSettings {
            radius: Some(0),
         })]),
      };
      save_config(&cfg_path, &cfg).expect("save");
      let loaded = load_config(&cfg_path);
      assert_eq!(loaded.radius("dracula.theme.css"), 0);
      assert_eq!(loaded.radius("other.theme.css"), 100);
      assert_eq!(loaded, cfg);

      let spec = load_active_spec(&themes_dir, &loaded).expect("active spec");
      let palette = spec.resolve(ThemeMode::Dark);
      assert_eq!(
         palette.tokens.get("background-base-low"),
         Some(&Color::rgb(0x28, 0x2a, 0x36))
      );
      assert_eq!(
         palette.tokens.get("background-brand"),
         Some(&Color::rgb(0xbd, 0x93, 0xf9))
      );

      cfg.active = None;
      cfg.quick_css.clear();
      assert!(load_active_spec(&themes_dir, &cfg).is_none());

      let _ = fs::remove_dir_all(&dir);
   }

   #[test]
   fn imports_and_reloads_themes_and_icon_packs_with_a_utf8_bom() {
      use crate::{
         icon_packs,
         import,
      };

      let home = temp_dir("bom");
      let themes = home.join("themes");
      for (name, content) in [
         ("ink.css", ":root { --text-default: #123456; }"),
         ("ink.json", r##"{"tokens":{"text-default":"#123456"}}"##),
      ] {
         let source = format!("\u{feff}{content}");
         assert!(!icon_packs::is_manifest(source.as_bytes()));
         let theme = import::prepare(name, source.as_bytes()).expect("import theme");
         import::save(&themes, &theme).expect("save theme");
         assert_eq!(fs::read(themes.join(&theme.file)).unwrap(), source.as_bytes());
         let config = ThemeConfig {
            active: Some(theme.file),
            ..ThemeConfig::default()
         };
         let spec = load_active_spec(&themes, &config).expect("reload theme");
         assert_eq!(
            spec.resolve(ThemeMode::Dark).tokens["text-default"],
            Color::rgb(0x12, 0x34, 0x56)
         );
      }

      let pack =
         b"\xEF\xBB\xBF{\"name\":\"Ink\",\"icons\":{\"home\":\"data:image/svg+xml,<svg/>\"}}";
      assert!(icon_packs::is_manifest(pack));
      icon_packs::install_self_contained(&home, "pack", pack).expect("install pack");
      let found = icon_packs::find(&home, |_, _| None);
      let (dir, manifest) = &found.manifests["ink"];
      assert_eq!(manifest.name, "Ink");
      assert_eq!(fs::read(dir.join("manifest.json")).unwrap(), pack);
      let _ = fs::remove_dir_all(home);
   }

   #[test]
   fn editing_distinguishes_a_missing_config_from_a_broken_one() {
      let dir = temp_dir("read-config");
      let path = dir.join("themes.json");
      assert_eq!(read_config(&path).expect("new config"), ThemeConfig::default());
      fs::write(&path, "{").expect("broken config");
      assert!(read_config(&path).is_err());
      assert_eq!(load_config(&path), ThemeConfig::default());
      let _ = fs::remove_dir_all(dir);
   }

   #[test]
   fn gives_the_active_theme_its_saved_settings() {
      let dir = temp_dir("settings");
      let themes_dir = dir.join("themes");
      fs::create_dir_all(&themes_dir).expect("mkdir themes");
      fs::write(
         themes_dir.join("ink.theme.css"),
         "/* @param bg color #282a36 Background */\n:root { --bg-primary: var(--param-bg); }",
      )
      .expect("write css");
      let cfg_path = dir.join("themes.json");
      let cfg = ThemeConfig {
         active:    Some("ink.theme.css".to_owned()),
         quick_css: String::new(),
         settings:  BTreeMap::from([(
            "ink.theme.css".to_owned(),
            Picked::from([("bg".to_owned(), serde_json::json!("#101010"))]),
         )]),
         looks:     BTreeMap::new(),
      };
      save_config(&cfg_path, &cfg).expect("save");
      let saved = fs::read_to_string(&cfg_path).expect("read");
      assert!(saved.contains(r##""bg": "#101010""##), "{saved}");
      let loaded = load_config(&cfg_path);
      assert_eq!(loaded, cfg);
      // A config an older Sunbird wrote reads with nothing picked.
      assert_eq!(
         serde_json::from_str::<ThemeConfig>(r#"{ "active": "ink.theme.css" }"#)
            .expect("parses")
            .picked("ink.theme.css"),
         Picked::new()
      );

      let spec = load_active_spec(&themes_dir, &loaded).expect("active spec");
      assert_eq!(
         spec
            .resolve(ThemeMode::Dark)
            .tokens
            .get("background-base-low"),
         Some(&Color::rgb(0x10, 0x10, 0x10))
      );
      let _ = fs::remove_dir_all(&dir);
   }

   #[test]
   fn handles_light_hierarchy_css_edge_cases_and_fanout_budget() {
      use std::fmt::Write as _;

      // Light mode: secondary and tertiary must darken, never wash out to white.
      let light_only = ThemeSpec::parse_css(":root { --bg-primary: #eff1f5; --accent: red; }");
      let light = light_only.resolve(ThemeMode::Light);
      let l_primary = light.tokens["background-base-low"].to_hsla().l;
      let l_secondary = light.tokens["background-base-lower"].to_hsla().l;
      let l_tertiary = light.tokens["background-base-lowest"].to_hsla().l;
      assert!(l_secondary < l_primary);
      assert!(l_tertiary < l_secondary);
      assert_eq!(
         light.tokens.get("background-brand"),
         Some(&Color::rgb(255, 0, 0))
      );

      // Selector lists, media queries, component exclusion, VAR(), quoted !important.
      let css = r#"
         :root, .theme-light {
            --base: white;
            --bg-primary: VAR(--base);
            --quoted-var: "Not !important Value";
         }
         .sidebar {
            --bg-primary: #ff0000;
         }
         @media (prefers-color-scheme: light) {
            :root { --accent-color: blue; }
         }
         @media (prefers-color-scheme: dark) {
            :root { --accent-color: lime; }
         }
      "#;
      let spec = ThemeSpec::parse_css(css);
      let dark = spec.resolve(ThemeMode::Dark);
      assert_eq!(dark.tokens["background-base-low"], Color::WHITE);
      assert_eq!(dark.tokens["background-brand"], Color::rgb(0, 255, 0));
      assert_eq!(
         spec.root.get("--quoted-var").map(String::as_str),
         Some("\"Not !important Value\"")
      );
      let light2 = spec.resolve(ThemeMode::Light);
      assert_eq!(light2.tokens["background-brand"], Color::rgb(0, 0, 255));

      // Exponential 4-way fan-out chain of depth 10 must finish instantaneously.
      let mut fanout = String::from(":root {\n--v0: #112233;\n");
      for i in 1..=10 {
         let prev = i - 1;
         let _ = writeln!(
            fanout,
            "--v{i}: var(--v{prev}) var(--v{prev}) var(--v{prev}) var(--v{prev});"
         );
      }
      fanout.push_str("--bg-primary: var(--v0);\n}");
      let start = std::time::Instant::now();
      let resolved = ThemeSpec::parse_css(&fanout).resolve(ThemeMode::Dark);
      assert!(start.elapsed().as_millis() < 500);
      assert_eq!(
         resolved.tokens.get("background-base-low"),
         Some(&Color::rgb(0x11, 0x22, 0x33))
      );

      // Optional manifest name + case-insensitive theme filenames.
      let nameless = ThemeSpec::parse_json(r##"{"tokens":{"bg-primary":"#101010"}}"##)
         .expect("nameless json");
      assert_eq!(nameless.meta.name, "");
      assert!(valid_theme_file("UPPER.THEME.CSS"));
      assert!(valid_theme_file("UPPER.THEME.JSON"));

      // `@import` and `@charset` before and between blocks must not drop rules.
      let import_css = r#"
         @charset "utf-8";
         @import url("https://example.com/base.css");
         :root { --bg-primary: #112233; }
         @import url("https://example.com/extra.css");
         .theme-dark { --accent: #445566; }
      "#;
      let imported = ThemeSpec::parse_css(import_css).resolve(ThemeMode::Dark);
      assert_eq!(
         imported.tokens.get("background-base-low"),
         Some(&Color::rgb(0x11, 0x22, 0x33))
      );
      assert_eq!(
         imported.tokens.get("background-brand"),
         Some(&Color::rgb(0x44, 0x55, 0x66))
      );

      // Deeply nested valid `@media` blocks must terminate quickly (depth cap).
      let mut nested = String::new();
      for _ in 0..2000 {
         nested.push_str("@media (prefers-color-scheme: dark) { ");
      }
      nested.push_str(":root { --bg-primary: #123456; }");
      for _ in 0..2000 {
         nested.push_str(" }");
      }
      let t0 = std::time::Instant::now();
      let _ = ThemeSpec::parse_css(&nested);
      assert!(t0.elapsed().as_millis() < 200);
   }
}
