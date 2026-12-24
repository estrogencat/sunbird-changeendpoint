//! The account's settings: JSON at Fluxer, Discord's protobuf in Phoenix.

pub mod proto;

use std::collections::{BTreeSet, HashSet};

use serde_json::{Map, Value, json};

use self::proto::{Field, Message, from_base64, to_base64};
use crate::{
   json::{id, id_at, items, text},
   login::time,
};

/// Where Fluxer's settings may hold the last answer to Phoenix, so that what
/// Fluxer has no place for stays, see [`crate::kept`].
pub const KEPT: &str = "kept_proto";

// the parts of `PreloadedUserSettings`
const VERSIONS: u32 = 1;
const VOICE: u32 = 5;
const TEXT: u32 = 6;
const PRIVACY: u32 = 8;
const STATUS: u32 = 11;
const LOCALIZATION: u32 = 12;
const APPEARANCE: u32 = 13;
const FOLDERS: u32 = 14;

#[derive(Clone, Copy)]
enum Kind {
   Bool,
   /// A number between two bounds.
   Number(u64, u64),
   Spoilers,
}

/// Settings that are one wrapped value: Fluxer's name, then Discord's part and
/// field.
const PLAIN: &[(&str, u32, u32, Kind)] = &[
   ("afk_timeout", VOICE, 6, Kind::Number(60, 600)),
   ("render_spoilers", TEXT, 4, Kind::Spoilers),
   ("inline_attachment_media", TEXT, 9, Kind::Bool),
   ("inline_embed_media", TEXT, 10, Kind::Bool),
   ("gif_auto_play", TEXT, 11, Kind::Bool),
   ("render_embeds", TEXT, 12, Kind::Bool),
   ("render_reactions", TEXT, 13, Kind::Bool),
   ("animate_emoji", TEXT, 14, Kind::Bool),
   ("animate_stickers", TEXT, 15, Kind::Number(0, 2)),
   ("message_display_compact", TEXT, 17, Kind::Bool),
];

/// Fluxer's 0, 1 and 2.
const SPOILERS: [&str; 3] = ["ALWAYS", "ON_CLICK", "IF_MODERATOR"];

/// The languages that both Discord and Fluxer have.
const LOCALES: [&str; 32] = [
   "bg", "cs", "da", "de", "el", "en-GB", "en-US", "es-419", "es-ES", "fi", "fr", "hi", "hr", "hu", "id", "it", "ja",
   "ko", "lt", "nl", "no", "pl", "pt-BR", "ro", "ru", "sv-SE", "th", "tr", "uk", "vi", "zh-CN", "zh-TW",
];

/// Parts that Phoenix sends whole when the first fields are there, so that the
/// last ones are gone when they aren't.
const CLEARED: &[(u32, &[u32], &[u32])] =
   &[(PRIVACY, &[SOURCES], &[QUIET, QUIET_NEW]), (STATUS, &[1, 3], &[2, 4]), (APPEARANCE, &[1], &[2, COLORS])];

// what `PrivacySettings` has: servers whose members can't write to the person,
// whether new ones start like that, and who can ask to be friends
const QUIET: u32 = 3;
const QUIET_NEW: u32 = 4;
const SOURCES: u32 = 11;

/// Where `AppearanceSettings` has the picked color theme.
const COLORS: u32 = 3;
const LIGHT: u64 = 2;
const DARK: u64 = 1;

/// Fluxer's folder for the servers that are in none.
const LOOSE: i64 = -1;

#[derive(Debug, PartialEq, Eq)]
struct Folder {
   id:     i64,
   name:   Option<String>,
   color:  u64,
   flags:  u64,
   icon:   String,
   guilds: Vec<u64>,
}

/// Discord's `PreloadedUserSettings` in base64, holding what Fluxer's
/// `settings` say: folders and their order, status, custom status, theme and
/// the like.
#[must_use]
pub fn to_proto(settings: &Value) -> String {
   let mut root = text(settings, KEPT).and_then(read).unwrap_or_default();
   root.edit(VERSIONS, |versions| {
      let version = version_after(versions.number(3));
      versions.set(3, Field::Varint(version));
   });
   for &(key, part, field, kind) in PLAIN {
      if let Some(value) = settings.get(key).and_then(|value| wrap(kind, value)) {
         root.edit(part, |part| part.set(field, value));
      }
   }
   root.edit(PRIVACY, |privacy| write_privacy(privacy, settings));
   root.edit(STATUS, |status| write_status(status, settings));
   root.edit(LOCALIZATION, |localization| {
      let locale = text(settings, "locale");
      if locale.is_some() || !localization.has(1) {
         localization.set(1, string(shown_locale(locale.unwrap_or_default())));
      }
   });
   root.edit(APPEARANCE, |appearance| write_appearance(appearance, settings));
   if settings.get("guild_folders").is_some() || !root.has(FOLDERS) {
      root.set(FOLDERS, Field::Bytes(folders_proto(&folders(settings)).write()));
   }
   to_base64(&root.write())
}

/// The part of Fluxer's settings that `proto` changes, Phoenix's base64 patch
/// of some of Discord's. `held` are Fluxer's current ones. `None` when nothing
/// of it means something to Fluxer.
#[must_use]
pub fn from_proto(proto: &str, held: &Value) -> Option<Value> {
   let patch = read(proto)?;
   let mut out = Map::new();
   for &(key, part, field, kind) in PLAIN {
      let value = patch
         .message(part)
         .and_then(|part| part.message(field))
         .and_then(|wrapper| unwrap(kind, &wrapper));
      if let Some(value) = value
         && held.get(key) != Some(&value)
      {
         out.insert(key.to_owned(), value);
      }
   }
   if let Some(privacy) = patch.message(PRIVACY) {
      read_privacy(&privacy, held, &mut out);
   }
   if let Some(status) = patch.message(STATUS) {
      read_status(&status, held, &mut out);
   }
   let locale = patch
      .message(LOCALIZATION)
      .and_then(|part| part.message(1))
      .and_then(|wrapper| LOCALES.into_iter().find(|&known| wrapper.text(1) == Some(known)));
   if let Some(locale) = locale
      && locale != shown_locale(text(held, "locale").unwrap_or_default())
   {
      out.insert("locale".to_owned(), locale.into());
   }
   if let Some(appearance) = patch.message(APPEARANCE) {
      read_appearance(&appearance, held, &mut out);
   }
   // a list without a single folder says nothing about them
   if let Some(part) = patch.message(FOLDERS)
      && part.has(1)
   {
      let old = folders(held);
      let new = folders_from(&part, &old);
      if new != old {
         out.insert("guild_folders".to_owned(), Value::Array(new.iter().map(folder_json).collect()));
      }
   }
   (!out.is_empty()).then_some(Value::Object(out))
}

/// Phoenix's `patch` laid over `current`, both base64, for the answer to a
/// change. Also keeps what Fluxer has no place for.
#[must_use]
pub fn laid_over(current: &str, patch: &str) -> String {
   let Some(patch) = read(patch) else {
      return current.to_owned();
   };
   let mut out = read(current).unwrap_or_default();
   let mut done = HashSet::new();
   for &(number, ref field) in &patch.0 {
      if !done.insert(number) {
         continue;
      }
      // folders are one list, so they are never mixed
      match patch.message(number) {
         Some(theirs) if number != FOLDERS => out.edit(number, |ours| lay(ours, &theirs, number)),
         Some(theirs) => out.set(number, Field::Bytes(theirs.write())),
         None => out.set(number, field.clone()),
      }
   }
   out.edit(VERSIONS, |versions| {
      let version = version_after(versions.number(3));
      versions.set(3, Field::Varint(version));
   });
   to_base64(&out.write())
}

fn read(proto: &str) -> Option<Message> {
   Message::read(&from_base64(proto)?)
}

/// Each field of `theirs` replaces ours.
fn lay(ours: &mut Message, theirs: &Message, part: u32) {
   for &(_, whole, gone) in CLEARED.iter().filter(|(found, ..)| *found == part) {
      if whole.iter().all(|&field| theirs.has(field)) {
         for &field in gone {
            ours.remove(field);
         }
      }
   }
   for &(number, _) in &theirs.0 {
      ours.remove(number);
   }
   ours.0.extend(theirs.0.iter().cloned());
}

/// A version above `held`, so that Phoenix takes what has it over its own.
fn version_after(held: Option<u64>) -> u64 {
   let now = time::now_ms() / 1000;
   now.max(held.map_or(0, |held| held.saturating_add(1))).min(u64::from(u32::MAX))
}

fn string(value: &str) -> Field {
   Message::wrapped(Field::Bytes(value.as_bytes().to_vec()))
}

fn wrap(kind: Kind, value: &Value) -> Option<Field> {
   Some(Message::wrapped(match kind {
      Kind::Bool => Field::Varint(u64::from(value.as_bool()?)),
      Kind::Number(..) => Field::Varint(id(value)?),
      Kind::Spoilers => {
         let said = SPOILERS.get(usize::try_from(id(value)?).ok()?)?;
         Field::Bytes(said.as_bytes().to_vec())
      },
   }))
}

fn unwrap(kind: Kind, wrapper: &Message) -> Option<Value> {
   match kind {
      Kind::Bool => Some(Value::Bool(wrapper.number(1).unwrap_or(0) != 0)),
      Kind::Number(least, most) => Some(wrapper.number(1).unwrap_or(0).clamp(least, most).into()),
      Kind::Spoilers => SPOILERS.iter().position(|&said| wrapper.text(1) == Some(said)).map(Value::from),
   }
}

fn shown_locale(locale: &str) -> &'static str {
   LOCALES.into_iter().find(|&known| known == locale).unwrap_or("en-US")
}

/// The time at `key`, when it is still ahead.
fn ahead(value: &Value, key: &str) -> Option<u64> {
   text(value, key).and_then(time::unix_ms).filter(|&until| until > time::now_ms())
}

fn quiet(settings: &Value) -> BTreeSet<u64> {
   items(settings, "restricted_guilds").filter_map(id).collect()
}

fn write_privacy(privacy: &mut Message, settings: &Value) {
   if settings.get("restricted_guilds").is_some() {
      privacy.remove(QUIET);
      let quiet: Vec<u64> = quiet(settings).into_iter().collect();
      if !quiet.is_empty() {
         privacy.set(QUIET, packed(&quiet));
      }
   }
   if let Some(on) = settings.get("default_guilds_restricted").and_then(Value::as_bool) {
      privacy.remove(QUIET_NEW);
      if on {
         privacy.set(QUIET_NEW, Field::Varint(1));
      }
   }
   // friends of friends, people in the same servers and everyone, one bit apart
   if let Some(sources) = id_at(settings, "friend_source_flags") {
      privacy.set(SOURCES, Message::wrapped(Field::Varint((sources & 7) << 1)));
   }
}

fn read_privacy(privacy: &Message, held: &Value, out: &mut Map<String, Value>) {
   let sources = privacy.message(SOURCES).map(|wrapper| (wrapper.number(1).unwrap_or(0) >> 1) & 7);
   // empty and off are left out, so only a whole part can say so
   let whole = sources.is_some();
   if whole || privacy.has(QUIET) {
      let new: BTreeSet<u64> = privacy.fixed64s(QUIET).into_iter().collect();
      if new != quiet(held) {
         out.insert("restricted_guilds".to_owned(), new.iter().map(|guild| json!(guild.to_string())).collect());
      }
   }
   if whole || privacy.has(QUIET_NEW) {
      let on = privacy.number(QUIET_NEW).unwrap_or(0) != 0;
      if on != held.get("default_guilds_restricted").and_then(Value::as_bool).unwrap_or(false) {
         out.insert("default_guilds_restricted".to_owned(), on.into());
      }
   }
   if let Some(sources) = sources
      && id_at(held, "friend_source_flags").is_none_or(|held| held & 7 != sources)
   {
      out.insert("friend_source_flags".to_owned(), sources.into());
   }
}

fn write_status(status: &mut Message, settings: &Value) {
   let chosen = text(settings, "status");
   if chosen.is_some() || !status.has(1) {
      status.set(1, string(chosen.unwrap_or("online")));
   }
   if let Some(custom) = settings.get("custom_status") {
      status.remove(2);
      if let Some(custom) = custom_status(custom) {
         status.set(2, Field::Bytes(custom_proto(&custom).write()));
      }
   }
   if settings.get("status_resets_at").is_some() {
      status.remove(4);
      if let Some(until) = ahead(settings, "status_resets_at") {
         status.set(4, Field::Fixed64(until));
      }
   }
   // not Fluxer's, and on unless turned off
   if !status.has(3) {
      status.set(3, Message::wrapped(Field::Varint(1)));
   }
}

fn read_status(status: &Message, held: &Value, out: &mut Map<String, Value>) {
   let chosen = status.message(1);
   let chosen = chosen
      .as_ref()
      .and_then(|wrapper| wrapper.text(1))
      .filter(|chosen| ["online", "idle", "dnd", "invisible"].contains(chosen));
   if let Some(chosen) = chosen {
      let changed = text(held, "status") != Some(chosen);
      if changed {
         out.insert("status".to_owned(), chosen.into());
      }
      let until = status.number(4).filter(|&until| until > time::now_ms());
      match until {
         Some(until) if changed || ahead(held, "status_resets_at") != Some(until) => {
            out.insert("status_resets_at".to_owned(), time::iso(until).into());
            out.insert("status_resets_to".to_owned(), "online".into());
         },
         None if changed && ahead(held, "status_resets_at").is_some() => {
            out.insert("status_resets_at".to_owned(), Value::Null);
            out.insert("status_resets_to".to_owned(), Value::Null);
         },
         _ => {},
      }
   }
   let new = match status.message(2) {
      Some(custom) => custom_from(&custom),
      // a whole status without one means it was cleared
      None if status.has(1) && status.has(3) => None,
      None => return,
   };
   let new = new.map(without_name);
   let saved = held.get("custom_status").filter(|saved| !saved.is_null());
   let old = saved.and_then(custom_status).map(without_name);
   // one that ran out is still there until it is cleared
   let ran_out = old.is_none() && saved.is_some();
   if new != old || ran_out {
      out.insert("custom_status".to_owned(), new.unwrap_or(Value::Null));
   }
}

/// A custom status with only what says something, or `None` when it is over or
/// empty.
fn custom_status(custom: &Value) -> Option<Value> {
   let until = text(custom, "expires_at").and_then(time::unix_ms);
   if until.is_some_and(|until| until <= time::now_ms()) {
      return None;
   }
   let mut out = Map::new();
   if let Some(said) = text(custom, "text").filter(|said| !said.is_empty()) {
      out.insert("text".to_owned(), said.chars().take(128).collect::<String>().into());
   }
   if let Some(emoji) = id_at(custom, "emoji_id") {
      out.insert("emoji_id".to_owned(), emoji.to_string().into());
   }
   if let Some(name) = text(custom, "emoji_name").filter(|name| !name.is_empty()) {
      out.insert("emoji_name".to_owned(), name.into());
   }
   if out.is_empty() {
      return None;
   }
   if let Some(until) = until {
      out.insert("expires_at".to_owned(), time::iso(until).into());
   }
   Some(Value::Object(out))
}

/// Fluxer takes a server's emoji by id alone, while Phoenix shows it by name.
fn without_name(mut custom: Value) -> Value {
   if let Value::Object(custom) = &mut custom
      && custom.contains_key("emoji_id")
   {
      custom.remove("emoji_name");
   }
   custom
}

fn custom_proto(custom: &Value) -> Message {
   let mut out = Message::default();
   if let Some(said) = text(custom, "text") {
      out.push(1, Field::Bytes(said.as_bytes().to_vec()));
   }
   if let Some(emoji) = id_at(custom, "emoji_id") {
      out.push(2, Field::Fixed64(emoji));
   }
   if let Some(name) = text(custom, "emoji_name") {
      out.push(3, Field::Bytes(name.as_bytes().to_vec()));
   }
   if let Some(until) = text(custom, "expires_at").and_then(time::unix_ms) {
      out.push(4, Field::Fixed64(until));
   }
   out
}

fn custom_from(custom: &Message) -> Option<Value> {
   custom_status(&json!({
      "text": custom.text(1),
      "emoji_id": custom.number(2).filter(|&emoji| emoji != 0),
      "emoji_name": custom.text(3),
      "expires_at": custom.number(4).filter(|&until| until != 0).map(time::iso),
   }))
}

fn theme(settings: &Value) -> u64 {
   if text(settings, "theme") == Some("light") { LIGHT } else { DARK }
}

fn write_appearance(appearance: &mut Message, settings: &Value) {
   if settings.get("theme").is_some() || !appearance.has(1) {
      let new = theme(settings);
      // Discord has more than one dark, which stays as chosen
      let held = appearance.number(1).filter(|&held| held != 0);
      let darker = held.is_some_and(|held| held != LIGHT);
      if !(new == DARK && darker) {
         appearance.set(1, Field::Varint(new));
      }
      // its colors are either light or dark, so it's over when that changed at Fluxer
      if held.is_some() && darker != (new == DARK) {
         appearance.remove(COLORS);
      }
   }
   if let Some(on) = settings.get("developer_mode").and_then(Value::as_bool) {
      appearance.remove(2);
      if on {
         appearance.set(2, Field::Varint(1));
      }
   }
}

fn read_appearance(appearance: &Message, held: &Value, out: &mut Map<String, Value>) {
   let chosen = appearance.number(1).filter(|&chosen| chosen != 0);
   if let Some(chosen) = chosen
      && (chosen == LIGHT) != (theme(held) == LIGHT)
   {
      let name = if chosen == LIGHT { "light" } else { "dark" };
      out.insert("theme".to_owned(), name.into());
   }
   // off is left out, so only a part with a theme can say so
   if appearance.has(2) || chosen.is_some() {
      let on = appearance.number(2).unwrap_or(0) != 0;
      if on != held.get("developer_mode").and_then(Value::as_bool).unwrap_or(false) {
         out.insert("developer_mode".to_owned(), on.into());
      }
   }
}

/// Adds `more` to the run of loose servers at the end, starting one if needed.
fn add_loose(folders: &mut Vec<Folder>, more: Vec<u64>) {
   match folders.last_mut() {
      Some(last) if last.id == LOOSE => last.guilds.extend(more),
      _ => folders.push(Folder {
         id:     LOOSE,
         name:   None,
         color:  0,
         flags:  0,
         icon:   String::new(),
         guilds: more,
      }),
   }
}

/// An id Fluxer takes, which has to fit into 31 bits.
fn folder_id(wanted: u64) -> i64 {
   i64::from(u32::try_from(wanted & 0x7FFF_FFFF).unwrap_or(0))
}

/// The `guild_folders` of Fluxer's settings, each server once.
fn folders(settings: &Value) -> Vec<Folder> {
   let mut seen = HashSet::new();
   let mut out = Vec::new();
   for folder in items(settings, "guild_folders") {
      let guilds: Vec<u64> = items(folder, "guild_ids")
         .filter_map(id)
         .filter(|&guild| seen.insert(guild))
         .collect();
      let Some(&first) = guilds.first() else {
         continue;
      };
      let named = folder.get("id").and_then(|value| value.as_i64().or_else(|| value.as_str()?.parse().ok()));
      if named == Some(LOOSE) {
         add_loose(&mut out, guilds);
      } else {
         out.push(Folder {
            id: named.filter(|&named| named >= 0).unwrap_or_else(|| folder_id(first)),
            name: text(folder, "name").filter(|name| !name.is_empty()).map(str::to_owned),
            color: id_at(folder, "color").unwrap_or(0),
            flags: id_at(folder, "flags").unwrap_or(0),
            icon: text(folder, "icon").unwrap_or("folder").to_owned(),
            guilds,
         });
      }
   }
   out
}

fn folder_json(folder: &Folder) -> Value {
   let guilds: Vec<String> = folder.guilds.iter().map(u64::to_string).collect();
   if folder.id == LOOSE {
      return json!({ "id": LOOSE, "guild_ids": guilds });
   }
   json!({
      "id": folder.id,
      "name": folder.name,
      "color": folder.color,
      "flags": folder.flags,
      "icon": folder.icon,
      "guild_ids": guilds,
   })
}

fn packed(ids: &[u64]) -> Field {
   Field::Bytes(ids.iter().flat_map(|id| id.to_le_bytes()).collect())
}

/// Discord's `GuildFolders`: a loose server is a folder of its own without id.
fn folders_proto(folders: &[Folder]) -> Message {
   let mut out = Message::default();
   for folder in folders {
      if folder.id == LOOSE {
         for &guild in &folder.guilds {
            out.push(1, Field::Bytes(Message(vec![(1, packed(&[guild]))]).write()));
         }
         continue;
      }
      let mut entry = Message(vec![(1, packed(&folder.guilds))]);
      entry.push(2, Message::wrapped(Field::Varint(u64::try_from(folder.id).unwrap_or(0))));
      if let Some(name) = &folder.name {
         entry.push(3, string(name));
      }
      if folder.color != 0 {
         entry.push(4, Message::wrapped(Field::Varint(folder.color)));
      }
      out.push(1, Field::Bytes(entry.write()));
   }
   let order: Vec<u64> = folders.iter().flat_map(|folder| folder.guilds.iter().copied()).collect();
   if !order.is_empty() {
      out.push(2, packed(&order));
   }
   out
}

/// Phoenix's folders as Fluxer's. `old` has what Discord can't hold, and the
/// servers Phoenix may not know of.
fn folders_from(part: &Message, old: &[Folder]) -> Vec<Folder> {
   let mut seen = HashSet::new();
   let mut out = Vec::new();
   for field in part.all(1) {
      let Field::Bytes(bytes) = field else {
         continue;
      };
      let Some(entry) = Message::read(bytes) else {
         continue;
      };
      let guilds: Vec<u64> = entry.fixed64s(1).into_iter().filter(|&guild| seen.insert(guild)).collect();
      let Some(&first) = guilds.first() else {
         continue;
      };
      let named = entry.message(2).map(|wrapper| folder_id(wrapper.number(1).unwrap_or(0)));
      let name = entry.message(3).and_then(|wrapper| wrapper.text(1).map(str::to_owned));
      let color = entry.message(4).map(|wrapper| wrapper.number(1).unwrap_or(0) & 0x00FF_FFFF);
      if named.is_none() && guilds.len() == 1 && name.is_none() && color.is_none() {
         add_loose(&mut out, guilds);
         continue;
      }
      let id = named.unwrap_or_else(|| folder_id(first));
      let before = old.iter().find(|folder| folder.id == id);
      out.push(Folder {
         id,
         name: name.filter(|name| !name.is_empty()).map(|name| name.chars().take(100).collect()),
         color: color.unwrap_or(0),
         flags: before.map_or(0, |folder| folder.flags),
         icon: before.map_or_else(|| "folder".to_owned(), |folder| folder.icon.clone()),
         guilds,
      });
   }
   let unshown: Vec<u64> = old
      .iter()
      .flat_map(|folder| folder.guilds.iter().copied())
      .filter(|guild| !seen.contains(guild))
      .collect();
   if !unshown.is_empty() {
      add_loose(&mut out, unshown);
   }
   out
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use super::{
      Field,
      KEPT,
      Message,
      folders_from,
      from_proto,
      laid_over,
      packed,
      read,
      string,
      time,
      to_base64,
      to_proto,
   };

   const A: u64 = 100_000_000_000_000_001;
   const B: u64 = 100_000_000_000_000_002;
   const C: u64 = 100_000_000_000_000_003;
   const D: u64 = 100_000_000_000_000_004;

   fn settings() -> Value {
      json!({
         "status": "dnd", "theme": "coal", "locale": "de", "developer_mode": true,
         "custom_status": { "text": "busy", "emoji_name": "🙂", "emoji_id": null, "expires_at": null, "emoji_animated": false },
         "status_resets_at": null, "render_spoilers": 1, "gif_auto_play": false, "animate_stickers": 2,
         "message_display_compact": true, "afk_timeout": 600, "synced_preferences": "", "restricted_guilds": [],
         "guild_folders": [
            { "id": -1, "guild_ids": [A.to_string()] },
            { "id": 7, "name": "games", "color": 255, "flags": 2, "icon": "star", "guild_ids": [B.to_string(), C.to_string()] },
            { "id": -1, "guild_ids": [D.to_string()] },
         ],
      })
   }

   fn part(proto: &str, number: u32) -> Message {
      read(proto).unwrap().message(number).unwrap()
   }

   fn wrapped_text(message: &Message, number: u32) -> String {
      message.message(number).unwrap().text(1).unwrap().to_owned()
   }

   fn patch(parts: &[(u32, Message)]) -> String {
      to_base64(&Message(parts.iter().map(|(number, part)| (*number, Field::Bytes(part.write()))).collect()).write())
   }

   fn folder(guilds: &[u64], extra: Vec<(u32, Field)>) -> Field {
      let mut entry = Message(vec![(1, packed(guilds))]);
      entry.0.extend(extra);
      Field::Bytes(entry.write())
   }

   #[test]
   fn writes_discords_settings() {
      let proto = to_proto(&settings());
      assert!(part(&proto, 1).number(3).unwrap() > 1_000_000);
      let status = part(&proto, 11);
      assert_eq!(wrapped_text(&status, 1), "dnd");
      assert_eq!(status.message(2).unwrap().text(1), Some("busy"));
      assert_eq!(status.message(2).unwrap().text(3), Some("🙂"));
      assert!(!status.has(4) && status.message(3).unwrap().number(1) == Some(1));
      assert_eq!(wrapped_text(&part(&proto, 12), 1), "de");
      assert_eq!((part(&proto, 13).number(1), part(&proto, 13).number(2)), (Some(1), Some(1)));
      let shown = part(&proto, 6);
      assert_eq!(wrapped_text(&shown, 4), "ON_CLICK");
      assert_eq!(shown.message(11).unwrap().number(1), None);
      assert_eq!(shown.message(15).unwrap().number(1), Some(2));
      assert_eq!(shown.message(17).unwrap().number(1), Some(1));
      assert!(!shown.has(9));
      assert_eq!(part(&proto, 5).message(6).unwrap().number(1), Some(600));
   }

   #[test]
   fn keeps_who_may_write() {
      let mut held = settings();
      held["friend_source_flags"] = json!(7);
      held["restricted_guilds"] = json!([A.to_string()]);
      let shown = part(&to_proto(&held), super::PRIVACY);
      assert_eq!((shown.fixed64s(3), shown.has(4), shown.message(11).unwrap().number(1)), (vec![A], false, Some(14)));
      let whole = |fields: Vec<(u32, Field)>| to_base64(&Message(vec![(super::PRIVACY, Field::Bytes(Message(fields).write()))]).write());
      let sources = |bits: u64| (11, Message::wrapped(Field::Varint(bits)));
      let quieter = whole(vec![(3, packed(&[A, B])), (4, Field::Varint(1)), sources(2)]);
      let up = json!({ "restricted_guilds": [A.to_string(), B.to_string()], "default_guilds_restricted": true, "friend_source_flags": 1 });
      assert_eq!(from_proto(&quieter, &held), Some(up));
      assert_eq!(from_proto(&whole(vec![sources(14)]), &held), Some(json!({ "restricted_guilds": [] })));
      assert_eq!(from_proto(&whole(vec![(4, Field::Varint(1))]), &held), Some(json!({ "default_guilds_restricted": true })));
   }

   #[test]
   fn clears_a_status_that_ran_out() {
      let mut held = settings();
      held["custom_status"] = json!({ "text": "old", "expires_at": "2001-01-01T00:00:00.000Z" });
      let status = Message(vec![(1, string("dnd")), (3, Message::wrapped(Field::Varint(1)))]);
      let cleared = to_base64(&Message(vec![(super::STATUS, Field::Bytes(status.write()))]).write());
      assert_eq!(from_proto(&cleared, &held), Some(json!({ "custom_status": null })));
      held["custom_status"] = Value::Null;
      assert_eq!(from_proto(&cleared, &held), None);
   }

   #[test]
   fn writes_folders_in_order() {
      let part = part(&to_proto(&settings()), 14);
      let entries: Vec<Message> = part
         .all(1)
         .map(|field| {
            let Field::Bytes(bytes) = field else { panic!() };
            Message::read(bytes).unwrap()
         })
         .collect();
      assert_eq!(entries.len(), 3);
      assert_eq!((entries[0].fixed64s(1), entries[0].has(2)), (vec![A], false));
      assert_eq!(entries[1].fixed64s(1), [B, C]);
      assert_eq!(entries[1].message(2).unwrap().number(1), Some(7));
      assert_eq!(wrapped_text(&entries[1], 3), "games");
      assert_eq!(entries[1].message(4).unwrap().number(1), Some(255));
      assert_eq!(entries[2].fixed64s(1), [D]);
      assert_eq!(part.fixed64s(2), [A, B, C, D]);
   }

   #[test]
   fn has_the_needed_settings_without_any() {
      for none in [Value::Null, json!({}), json!({ "status": null, "theme": 4, "guild_folders": null })] {
         let proto = to_proto(&none);
         assert_eq!(wrapped_text(&part(&proto, 11), 1), "online");
         assert_eq!(wrapped_text(&part(&proto, 12), 1), "en-US");
         assert_eq!(part(&proto, 13).number(1), Some(1));
         assert_eq!(part(&proto, 14), Message::default());
         assert!(part(&proto, 1).number(3).is_some());
         assert_eq!(read(&proto).unwrap().message(6), None);
      }
      assert_eq!(part(&to_proto(&json!({ "theme": "light", "locale": "tok" })), 13).number(1), Some(2));
      assert_eq!(wrapped_text(&part(&to_proto(&json!({ "locale": "tok" })), 12), 1), "en-US");
   }

   #[test]
   fn changes_nothing_when_nothing_changed() {
      let held = settings();
      assert_eq!(from_proto(&to_proto(&held), &held), None);
      let bare = json!({ "status": "online", "theme": "system", "locale": "he", "developer_mode": false });
      assert_eq!(from_proto(&to_proto(&bare), &bare), None);
      assert_eq!(from_proto("", &held), None);
      assert_eq!(from_proto("not base64!", &held), None);
   }

   #[test]
   fn reads_what_was_changed() {
      let status = Message(vec![(1, string("idle"))]);
      let shown = Message(vec![(17, Message::wrapped(Field::Varint(0))), (4, string("ALWAYS"))]);
      let localization = Message(vec![(1, string("fr"))]);
      let appearance = Message(vec![(1, Field::Varint(2))]);
      let out = from_proto(&patch(&[(11, status), (6, shown), (12, localization), (13, appearance)]), &settings());
      assert_eq!(out, Some(json!({
         "status": "idle", "message_display_compact": false, "render_spoilers": 0, "locale": "fr",
         "theme": "light", "developer_mode": false,
      })));
   }

   #[test]
   fn sets_and_clears_the_custom_status() {
      let custom = Message(vec![(1, Field::Bytes(b"hi".to_vec())), (2, Field::Fixed64(A)), (3, Field::Bytes(b"blob".to_vec()))]);
      let status = Message(vec![(2, Field::Bytes(custom.write()))]);
      let out = from_proto(&patch(&[(11, status)]), &settings()).unwrap();
      assert_eq!(out, json!({ "custom_status": { "text": "hi", "emoji_id": A.to_string() } }));
      let whole = Message(vec![(1, string("dnd")), (3, Message::wrapped(Field::Varint(1)))]);
      assert_eq!(from_proto(&patch(&[(11, whole)]), &settings()), Some(json!({ "custom_status": null })));
      let empty = Message(vec![(2, Field::Bytes(Vec::new()))]);
      assert_eq!(from_proto(&patch(&[(11, empty)]), &settings()), Some(json!({ "custom_status": null })));
      let only_status = Message(vec![(1, string("online"))]);
      assert_eq!(from_proto(&patch(&[(11, only_status)]), &settings()), Some(json!({ "status": "online" })));
   }

   #[test]
   fn keeps_the_name_of_a_servers_emoji() {
      let held = json!({ "status": "online", "custom_status": { "emoji_id": A.to_string(), "emoji_name": "blob" } });
      let custom = part(&to_proto(&held), 11).message(2).unwrap();
      assert_eq!((custom.number(2), custom.text(3)), (Some(A), Some("blob")));
      assert_eq!(from_proto(&to_proto(&held), &held), None);
      let nameless = json!({ "status": "online", "custom_status": { "emoji_id": A.to_string() } });
      assert_eq!(from_proto(&to_proto(&held), &nameless), None);
   }

   #[test]
   fn sets_a_status_for_a_while() {
      let until = (time::now_ms() / 1000 + 3600) * 1000;
      let status = Message(vec![(1, string("invisible")), (4, Field::Fixed64(until))]);
      let out = from_proto(&patch(&[(11, status)]), &settings()).unwrap();
      assert_eq!(out["status_resets_at"], time::iso(until));
      assert_eq!(out["status_resets_to"], "online");
      let held = json!({ "status": "dnd", "status_resets_at": time::iso(until) });
      assert_eq!(part(&to_proto(&held), 11).number(4), Some(until));
      let back = from_proto(&patch(&[(11, Message(vec![(1, string("online"))]))]), &held).unwrap();
      assert_eq!(back["status_resets_at"], Value::Null);
   }

   #[test]
   fn turns_folders_back() {
      let part = Message(vec![
         (1, folder(&[D], vec![])),
         (1, folder(&[A], vec![])),
         (1, folder(&[B], vec![(2, Message::wrapped(Field::Varint(7))), (3, string("fun"))])),
         (1, folder(&[C, 5], vec![(2, Message::wrapped(Field::Varint(0x1_8000_0009)))])),
      ]);
      let out = from_proto(&patch(&[(14, part)]), &settings()).unwrap();
      assert_eq!(out["guild_folders"], json!([
         { "id": -1, "guild_ids": [D.to_string(), A.to_string()] },
         { "id": 7, "name": "fun", "color": 0, "flags": 2, "icon": "star", "guild_ids": [B.to_string()] },
         { "id": 9, "name": null, "color": 0, "flags": 0, "icon": "folder", "guild_ids": [C.to_string(), "5"] },
      ]));
   }

   #[test]
   fn keeps_servers_phoenix_left_out() {
      let old = super::folders(&settings());
      let new = folders_from(&Message(vec![(1, folder(&[B], vec![]))]), &old);
      let all: Vec<u64> = new.iter().flat_map(|folder| folder.guilds.clone()).collect();
      assert_eq!(all, [B, A, C, D]);
      assert_eq!(new.len(), 1);
      // nothing at all says nothing about folders
      assert_eq!(from_proto(&patch(&[(14, Message::default())]), &settings()), None);
   }

   #[test]
   fn lays_a_patch_over() {
      let current = to_proto(&settings());
      let change = patch(&[
         (11, Message(vec![(1, string("idle"))])),
         (6, Message(vec![(17, Message::wrapped(Field::Varint(0)))])),
         (99, Message(vec![(1, Field::Varint(5))])),
         (14, Message(vec![(1, folder(&[B], vec![]))])),
      ]);
      let out = laid_over(&current, &change);
      let status = part(&out, 11);
      assert_eq!(wrapped_text(&status, 1), "idle");
      assert_eq!(status.message(2).unwrap().text(1), Some("busy"));
      assert_eq!(part(&out, 6).message(17).unwrap().number(1), None);
      assert_eq!(wrapped_text(&part(&out, 6), 4), "ON_CLICK");
      assert_eq!(part(&out, 99).number(1), Some(5));
      assert_eq!(part(&out, 14).all(1).count(), 1);
      assert_eq!(part(&out, 14).fixed64s(2), [0_u64; 0]);
      assert!(part(&out, 1).number(3).unwrap() > part(&current, 1).number(3).unwrap());
      assert_eq!(laid_over(&current, "!"), current);
   }

   #[test]
   fn lays_whole_parts_over() {
      let whole = patch(&[
         (11, Message(vec![(1, string("dnd")), (3, Message::wrapped(Field::Varint(1)))])),
         (13, Message(vec![(1, Field::Varint(1))])),
      ]);
      let out = laid_over(&to_proto(&settings()), &whole);
      assert!(!part(&out, 11).has(2));
      assert!(!part(&out, 13).has(2));
   }

   #[test]
   fn keeps_what_fluxer_cannot_hold() {
      let mine = patch(&[
         (13, Message(vec![(1, Field::Varint(4))])),
         (11, Message(vec![(3, Message::wrapped(Field::Varint(0)))])),
         (99, Message(vec![(1, Field::Varint(5))])),
      ]);
      let mut held = settings();
      held[KEPT] = json!(laid_over(&to_proto(&held), &mine));
      held["custom_status"] = Value::Null;
      let out = to_proto(&held);
      assert_eq!(part(&out, 99).number(1), Some(5));
      assert_eq!(part(&out, 13).number(1), Some(4));
      assert_eq!(part(&out, 11).message(3).unwrap().number(1), None);
      assert!(!part(&out, 11).has(2));
      held["theme"] = json!("light");
      assert_eq!(part(&to_proto(&held), 13).number(1), Some(2));
   }

   #[test]
   fn keeps_the_color_theme() {
      let theme = |base: u64, preset: Option<u64>| {
         let mut appearance = Message(vec![(1, Field::Varint(base))]);
         if let Some(preset) = preset {
            let picked = Message(vec![(2, Message::wrapped(Field::Varint(preset)))]);
            appearance.push(3, Field::Bytes(picked.write()));
         }
         patch(&[(13, appearance)])
      };
      let shown = |held: &Value| {
         let appearance = part(&to_proto(held), 13);
         (appearance.number(1), appearance.message(3).and_then(|picked| picked.message(2)?.number(1)))
      };
      let mut held = settings();
      held["theme"] = json!("dark");
      held["developer_mode"] = json!(false);
      held[KEPT] = json!(laid_over(&to_proto(&held), &theme(1, Some(7))));
      assert_eq!(shown(&held), (Some(1), Some(7)));
      // another setting leaves it alone
      held["status"] = json!("idle");
      assert_eq!(shown(&held), (Some(1), Some(7)));
      // Fluxer turned light
      held["theme"] = json!("light");
      assert_eq!(shown(&held), (Some(2), None));
      // a light one, which Fluxer hears of as light
      held["theme"] = json!("dark");
      let light = theme(2, Some(9));
      assert_eq!(from_proto(&light, &held), Some(json!({ "theme": "light" })));
      held[KEPT] = json!(laid_over(&to_proto(&held), &light));
      held["theme"] = json!("light");
      assert_eq!(shown(&held), (Some(2), Some(9)));
      // back to a plain one
      held[KEPT] = json!(laid_over(&to_proto(&held), &theme(2, None)));
      assert_eq!(shown(&held), (Some(2), None));
   }
}
