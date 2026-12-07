//! The Themes tab: the themes folder's files with a switch each, and the
//! buttons that import, delete and reveal them. One theme shows at a time, as
//! `themes.json` keeps one, so turning one on turns the others off.

use std::{
   io::Read as _,
   sync::{
      Arc,
      Mutex,
      PoisonError,
   },
};

use phoenix_runtime::fetch::{
   self,
   Request,
};
use phoenix_themes::import::{
   self,
   MAX_THEME_BYTES,
};

use super::{
   Action,
   BtnSize,
   BtnVariant,
   Builder,
   RawDiv,
   plugins::{
      card_text,
      frame,
      grid,
   },
};
use crate::{
   gpui_theme::{
      self,
      ThemeFile,
   },
   looks::{
      self,
      Owner,
   },
   mana_theme,
};

/// What the last action did, shown above the themes until the next one.
enum Notice {
   Done(String),
   Failed(String),
}

static NOTICE: Mutex<Option<Notice>> = Mutex::new(None);

/// Shows `result` on the tab, and a failure as a toast too in case the page
/// is gone, then redraws the page.
fn report(result: Result<String, String>) {
   let notice = match result {
      Ok(done) => {
         log::info!("sunbird themes: {done}");
         Notice::Done(done)
      },
      Err(err) => {
         log::warn!("sunbird themes: {err}");
         phoenix_ui_desktop::toast(&err);
         Notice::Failed(err)
      },
   };
   *NOTICE.lock().unwrap_or_else(PoisonError::into_inner) = Some(notice);
   crate::settings::refresh();
}

/// Turns `file` on, replacing the theme showing, or off, back to Discord's
/// own colors. Applying writes `themes.json`, so it runs off the UI thread.
pub(super) fn toggle(file: String, on: bool) {
   std::thread::spawn(move || {
      let result = if on {
         looks::apply_file(Owner::Settings, &file).map(|()| format!("Theme {file} on"))
      } else if looks::active_file().as_deref() == Some(file.as_str()) {
         looks::clear_theme();
         Ok(format!("Theme {file} off"))
      } else {
         Ok(format!("Theme {file} is off"))
      };
      report(result);
   });
}

pub(super) fn delete(file: String) {
   std::thread::spawn(move || {
      if looks::active_file().as_deref() == Some(file.as_str()) {
         looks::clear_theme();
      }
      let result = import::delete(&looks::themes_dir(), &file)
         .map(|()| format!("Deleted {file}"))
         .map_err(|err| err.to_string());
      report(result);
   });
}

/// Checks `bytes` imported as `name` and saves them into the themes folder.
fn save(name: &str, bytes: &[u8]) -> Result<String, String> {
   let theme = import::prepare(name, bytes).map_err(|err| format!("Not imported: {err}"))?;
   let replaced = import::save(&looks::themes_dir(), &theme).map_err(|err| err.to_string())?;
   let verb = if replaced { "Updated" } else { "Imported" };
   Ok(format!("{verb} {}", theme.file))
}

pub(super) fn import_file() {
   std::thread::spawn(|| {
      let Some(path) = phoenix_ui_desktop::pick_path(&phoenix_ui_desktop::Pick::THEME) else {
         return;
      };
      let name = path
         .file_name()
         .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
      // One byte past the cap is enough to refuse it without reading it all.
      let mut bytes = Vec::new();
      let read = std::fs::File::open(&path).and_then(|file| {
         file
            .take(MAX_THEME_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
      });
      let result = match read {
         Ok(_) => save(&name, &bytes),
         Err(err) => Err(format!("Reading {name}: {err}")),
      };
      report(result);
   });
}

/// Asks for a link and imports the theme it serves, over HTTPS only and
/// without Discord's session.
pub(super) fn import_url() {
   crate::modal::open_prompt(crate::modal::Prompt {
      title:     "Theme link (https://.../name.theme.css)".to_owned(),
      on_submit: Arc::new(|url| report(download(&url))),
   });
}

fn download(url: &str) -> Result<String, String> {
   if !url.starts_with("https://") {
      return Err("Theme links must start with https://".to_owned());
   }
   let request = Request {
      url:              url.to_owned(),
      method:           "GET".to_owned(),
      headers:          Vec::new(),
      body:             None,
      follow_redirects: false,
   };
   let response = fetch::send_within(request, |next| next.starts_with("https://"))
      .map_err(|err| format!("Downloading the theme: {err}"))?;
   if !(200..300).contains(&response.status) {
      return Err(format!("Downloading the theme: HTTP {}", response.status));
   }
   save(url, &response.body)
}

pub(super) fn open_folder() {
   let dir = looks::themes_dir();
   std::thread::spawn(move || gpui_theme::open_dir(&dir));
}

/// The import buttons and the last action's result, then a card per theme.
pub(super) fn render_tab(b: &Builder, root: RawDiv) -> RawDiv {
   let supported = mana_theme::is_supported();
   let root = b.push_div(root, toolbar(b, supported));
   let active = looks::active_file();
   let cards = gpui_theme::list(&looks::themes_dir())
      .into_iter()
      .map(|theme| card(b, theme, active.as_deref(), supported))
      .collect();
   b.push_div(
      root,
      grid(
         b,
         "Themes",
         cards,
         "Import a .theme.css file or link, or put one in the themes folder.",
      ),
   )
}

/// What the switches do, the import and folder buttons, and the last
/// action's result.
fn toolbar(b: &Builder, supported: bool) -> RawDiv {
   let mut bar = b.card(10.0, 12.0, 10.0, 0.22);
   let mut row = b.h_row(10.0, true);
   if let Some(about) = b.text_line(
      "One theme shows at a time. Turning it off brings back Discord's colors.",
      b.theme.muted,
      13.0,
   ) {
      row = b.push_div(row, about);
   }
   let mut actions = b.h_row(6.0, false);
   for (id, label, variant, action) in [
      (
         "sunbird-theme-import-file",
         "+ File",
         BtnVariant::Primary,
         Action::ImportThemeFile,
      ),
      (
         "sunbird-theme-import-url",
         "+ URL",
         BtnVariant::Secondary,
         Action::ImportThemeUrl,
      ),
      (
         "sunbird-theme-folder",
         "Open Folder",
         BtnVariant::Secondary,
         Action::OpenThemesFolder,
      ),
   ] {
      actions = b.push_button(actions, id, label, variant, BtnSize::Small, action);
   }
   row = b.push_div(row, actions);
   bar = b.push_div(bar, row);

   let notice = NOTICE
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .as_ref()
      .map(|notice| {
         match notice {
            Notice::Done(text) => (text.clone(), b.theme.positive),
            Notice::Failed(text) => (text.clone(), b.theme.danger),
         }
      });
   let unsupported = (!supported).then(|| {
      (
         "This Discord build can't be themed, so themes can be managed but not shown.".to_owned(),
         b.theme.danger,
      )
   });
   for (text, color) in unsupported.into_iter().chain(notice) {
      if let Some(line) = b.text_line(&text, color, 13.0) {
         bar = b.push_div(bar, line);
      }
   }
   bar
}

/// A theme's name, description, author and file, with its delete button and
/// switch.
fn card(b: &Builder, theme: ThemeFile, active: Option<&str>, supported: bool) -> RawDiv {
   let mut desc = theme.description.unwrap_or_default();
   for part in theme
      .author
      .map(|author| format!("by {author}"))
      .into_iter()
      .chain([theme.file.clone()])
   {
      if !desc.is_empty() {
         desc.push_str(" · ");
      }
      desc.push_str(&part);
   }
   let text = card_text(b, &theme.name, &desc, None);
   let mut controls = b.h_row(8.0, false);
   controls = b.push_button(
      controls,
      &format!("sunbird-theme-delete-{}", theme.file),
      "Delete",
      BtnVariant::Critical,
      BtnSize::Small,
      Action::DeleteTheme(theme.file.clone()),
   );
   if supported {
      controls = b.push_div(
         controls,
         b.switch_row(
            &format!("sunbird-theme-{}", theme.file),
            "",
            None,
            active == Some(theme.file.as_str()),
            Action::ToggleTheme(theme.file),
         ),
      );
   }
   frame(b, text, controls)
}
