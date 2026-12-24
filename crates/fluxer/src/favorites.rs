//! Favourite GIFs: Fluxer's list of them, and the part of Discord's settings
//! that Phoenix knows them from.

use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use crate::{
   convert::message::{film, picture},
   json::{escape, id, id_at, items, text, unescape},
   media::{is_video, still},
   settings::proto::{Field, Message, from_base64, to_base64},
   state::State,
};

/// Discord's number for the settings that hold them.
pub const KIND: u64 = 2;

// the fields on the way there
const VERSIONS: u32 = 1;
const VERSION: u32 = 3;
const GIFS: u32 = 2;
const ENTRY: u32 = 1;
/// Fluxer's id of a GIF, which Discord has no field for.
const ID: u32 = 900;

const PICTURE: u64 = 1;
const FILM: u64 = 2;

/// Whether the picker only shows pictures, and leaves a video blank.
const PICTURES: bool = cfg!(any(target_os = "android", target_os = "ios"));

/// Phoenix takes GIFs out one by one. When it leaves out more of them than
/// this, it lost its list.
const GONE_AT_ONCE: usize = 10;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Gif {
   /// What a message sends. Phoenix tells GIFs apart by it.
   pub url:    String,
   /// The file that is shown.
   pub src:    String,
   pub format: u64,
   pub width:  u64,
   pub height: u64,
   /// The newest has the highest.
   pub order:  u64,
   /// Fluxer's own, once it has the GIF.
   pub id:     Option<u64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Reading {
   #[default]
   Never,
   Now,
   Done,
}

/// How far Fluxer, the settings and Phoenix agree.
#[derive(Default, Debug)]
pub struct Favorites {
   /// Whether Fluxer's list is in the settings.
   pub reading: Reading,
   /// Whether something changed that nobody told us.
   pub missed:  bool,
   /// Counts the changes that Phoenix has to hear of.
   pub changes: u64,
   /// Fluxer's mark for how its list was last.
   pub version: Option<String>,
   /// The links Phoenix had last.
   told:        HashSet<String>,
   /// Links that are on their way to Fluxer, by nonce.
   sent:        HashMap<String, String>,
}

/// What stays the same when a link to a GIF changes: its name at the provider,
/// or the file at Fluxer, whose links are signed again and again.
fn place(url: &str) -> String {
   let whole = url.split('#').next().unwrap_or_default();
   let parts: Vec<&str> = whole.split('?').next().unwrap_or_default().split('/').collect();
   let host = parts.get(2).map(|host| host.trim_start_matches("www.").to_ascii_lowercase());
   match (host.as_deref(), &parts[3.min(parts.len())..]) {
      (Some("klipy.com"), ["gif" | "gifs" | "clip" | "clips", slug, ..]) => format!("klipy {}", unescape(slug)),
      (Some("tenor.com"), [.., "view", slug]) => format!("tenor {}", unescape(slug)),
      (Some(_), rest) if rest.contains(&"attachments") => match file(url) {
         Some((id, name)) => format!("file {id} {name}"),
         None => whole.to_owned(),
      },
      _ => whole.to_owned(),
   }
}

/// The id and name of the uploaded file that `url` leads to.
#[must_use]
pub fn file(url: &str) -> Option<(u64, &str)> {
   let mut parts = url.split(['?', '#']).next()?.rsplit('/');
   let name = parts.next()?;
   let id = parts.next()?.parse().ok()?;
   parts.any(|part| part == "attachments").then_some((id, name))
}

impl Gif {
   /// Fluxer's `item`, unless it is something else than a GIF.
   #[must_use]
   pub fn of(item: &Value) -> Option<Self> {
      Self::shown(item, PICTURES)
   }

   fn shown(item: &Value, pictures: bool) -> Option<Self> {
      let moves = item.get("is_gifv").and_then(Value::as_bool) == Some(true);
      if !moves && text(item, "kind") != Some("gif") {
         return None;
      }
      let link = |found: Option<&str>| found.filter(|link| !link.is_empty()).map(ToOwned::to_owned);
      let from = |key: &str| item.pointer(&format!("/source/{key}")).and_then(Value::as_str);
      let own = link(text(item, "url"));
      // the provider's page is what unfolds into the GIF
      let page = link(from("url").filter(|_| from("provider").is_some()));
      let found = if pictures { picture(item) } else { film(item) };
      let plays = |src: &str| {
         is_video(src) || found.is_none() && text(item, "content_type").is_some_and(|kind| kind.starts_with("video/"))
      };
      let (src, shown) = match found {
         Some((src, shown)) => (src.to_owned(), shown),
         None => (link(text(item, "proxy_url")).or_else(|| own.clone())?, item),
      };
      let film = plays(&src);
      let src = if film && pictures { still(&src) } else { src };
      let size = |key| shown.get(key).and_then(Value::as_u64).unwrap_or(0);
      Some(Self {
         url: page.or(own)?,
         src,
         format: if film && !pictures { FILM } else { PICTURE },
         width: size("width"),
         height: size("height"),
         order: 0,
         id: Some(id_at(item, "id")?),
      })
   }

   /// The body that adds it to Fluxer's list.
   #[must_use]
   pub fn request(&self, nonce: &str) -> Value {
      // the type is what makes it a GIF there, the rest Fluxer looks up
      let mut preview = json!({ "width": self.width, "height": self.height, "content_type": "image/gif" });
      if self.src.starts_with("https://") {
         preview["proxy_url"] = json!(self.src);
      }
      json!({ "source": { "type": "url", "url": self.url }, "preview": preview, "nonce": nonce })
   }

   fn read(entry: &Field) -> Option<Self> {
      let Field::Bytes(entry) = entry else {
         return None;
      };
      let entry = Message::read(entry)?;
      let held = entry.message(2).unwrap_or_default();
      let number = |field| held.number(field).unwrap_or(0);
      Some(Self {
         url:    entry.text(1)?.to_owned(),
         src:    held.text(2).unwrap_or_default().to_owned(),
         format: number(1),
         width:  number(3),
         height: number(4),
         order:  number(5),
         id:     held.number(ID),
      })
   }

   fn write(&self) -> Field {
      let words = |text: &str| Field::Bytes(text.as_bytes().to_vec());
      let mut held = Message(vec![
         (1, Field::Varint(self.format)),
         (2, words(&self.src)),
         (3, Field::Varint(self.width)),
         (4, Field::Varint(self.height)),
         (5, Field::Varint(self.order)),
      ]);
      if let Some(id) = self.id {
         held.push(ID, Field::Varint(id));
      }
      Field::Bytes(Message(vec![(1, words(&self.url)), (2, Field::Bytes(held.write()))]).write())
   }

   fn seen(&self) -> (&str, &str) {
      (&self.url, &self.src)
   }

   /// Takes the file from `item` when a picker of `pictures` can't show this
   /// one's well. A starred GIF comes with the video from the chat.
   fn improve(&mut self, item: &Value, pictures: bool) {
      if !pictures || !is_video(&self.src) {
         return;
      }
      // the page of a GIF is no picture, and all there is until Fluxer looked it up
      if let Some(new) = Self::shown(item, pictures).filter(|new| new.src != new.url) {
         let Self { src, format, width, height, .. } = new;
         (self.src, self.format, self.width, self.height) = (src, format, width, height);
      } else if self.format != PICTURE {
         self.src = still(&self.src);
         self.format = PICTURE;
      }
   }
}

fn message(settings: &str) -> Option<Message> {
   Message::read(&from_base64(settings)?)
}

/// The GIFs in `settings`, oldest first. `None` when they say nothing of any.
#[must_use]
pub fn read(settings: &str) -> Option<Vec<Gif>> {
   let part = message(settings)?.message(GIFS)?;
   let mut gifs: Vec<Gif> = part.all(ENTRY).filter_map(Gif::read).collect();
   gifs.sort_by_key(|gif| gif.order);
   Some(gifs)
}

/// `patch` over `held`: each part of it replaces the whole part there.
#[must_use]
pub fn replaced(held: &str, patch: &str) -> Option<String> {
   let patch = message(patch)?;
   let mut out = message(held).unwrap_or_default();
   let version = out.message(VERSIONS).and_then(|versions| versions.number(VERSION)).unwrap_or(0);
   for (number, _) in &patch.0 {
      out.remove(*number);
   }
   for (number, field) in &patch.0 {
      out.push(*number, field.clone());
   }
   out.edit(VERSIONS, |versions| versions.set(VERSION, Field::Varint(version.saturating_add(1))));
   Some(to_base64(&out.write()))
}

impl State {
   /// Discord's settings of `kind`, which Fluxer has no place for.
   pub fn other(&mut self, kind: u64) -> &mut String {
      self.others.entry(kind).or_default()
   }

   pub fn gifs(&mut self) -> Vec<Gif> {
      read(self.other(KIND)).unwrap_or_default()
   }

   /// Puts `gifs` into the settings, and notes when Phoenix has to hear of it.
   pub fn keep_gifs(&mut self, gifs: &[Gif]) {
      let before = self.gifs();
      if before == gifs {
         return;
      }
      if !before.iter().map(Gif::seen).eq(gifs.iter().map(Gif::seen)) {
         self.favorites.changes += 1;
      }
      let mut part = message(self.other(KIND)).and_then(|held| held.message(GIFS)).unwrap_or_default();
      part.remove(ENTRY);
      for gif in gifs {
         part.push(ENTRY, gif.write());
      }
      let patch = to_base64(&Message(vec![(GIFS, Field::Bytes(part.write()))]).write());
      if let Some(new) = replaced(self.other(KIND), &patch) {
         *self.other(KIND) = new;
      }
   }

   /// Fluxer's whole list, newest first.
   pub fn read_gifs(&mut self, found: Vec<Gif>) {
      let held = self.gifs();
      let by_id: HashMap<u64, usize> = held.iter().enumerate().filter_map(|(at, gif)| Some((gif.id?, at))).collect();
      let by_place: HashMap<String, usize> = held.iter().enumerate().map(|(at, gif)| (place(&gif.url), at)).collect();
      let mut met = HashSet::new();
      let mut gifs = Vec::new();
      for mut gif in found.into_iter().rev() {
         let known = gif.id.and_then(|id| by_id.get(&id)).or_else(|| by_place.get(&place(&gif.url)));
         if let Some(&at) = known {
            met.insert(at);
            // Phoenix finds it again by the link it had, but a file needs a fresh one
            if file(&gif.url).is_none() {
               let known = &held[at];
               // Fluxer can't say more than its page
               if gif.src == gif.url {
                  gif.src.clone_from(&known.src);
                  (gif.format, gif.width, gif.height) = (known.format, known.width, known.height);
               }
               gif.url.clone_from(&known.url);
            }
         }
         gifs.push(gif);
      }
      // the ones Fluxer hasn't heard of
      gifs.extend(held.into_iter().enumerate().filter(|(at, gif)| gif.id.is_none() && !met.contains(at)).map(|(_, gif)| gif));
      let mut links = HashSet::new();
      gifs.retain(|gif| links.insert(gif.url.clone()));
      for (gif, order) in gifs.iter_mut().zip(1..) {
         gif.order = order;
      }
      self.keep_gifs(&gifs);
   }

   /// The list as Phoenix has it now. Gives the GIFs it took out.
   pub fn change_gifs(&mut self, wanted: Vec<Gif>) -> Vec<Gif> {
      let held = self.gifs();
      let ids: HashMap<&str, Option<u64>> = held.iter().map(|gif| (gif.url.as_str(), gif.id)).collect();
      let mut gifs = wanted;
      for gif in &mut gifs {
         gif.id = ids.get(gif.url.as_str()).copied().flatten();
      }
      let links: HashSet<&str> = gifs.iter().map(|gif| gif.url.as_str()).collect();
      // it can only take out what it had
      let (mut gone, mut unseen): (Vec<Gif>, Vec<Gif>) = held
         .iter()
         .filter(|gif| !links.contains(gif.url.as_str()))
         .cloned()
         .partition(|gif| self.favorites.told.contains(&gif.url));
      if gone.len() > GONE_AT_ONCE {
         log::warn!("fluxer: {} favourite GIFs were missing at once and stay", gone.len());
         unseen.append(&mut gone);
      }
      gifs.extend(unseen);
      gifs.sort_by_key(|gif| gif.order);
      self.keep_gifs(&gifs);
      gone
   }

   /// Fluxer has `item` for the GIF with the link `url` now.
   pub fn took_gif(&mut self, url: &str, item: &Value) {
      let mut gifs = self.gifs();
      if let Some(known) = id_at(item, "id")
         && gifs.iter().any(|gif| gif.url == url)
      {
         // the same GIF under another link
         gifs.retain(|gif| gif.url == url || gif.id != Some(known));
         for gif in gifs.iter_mut().filter(|gif| gif.url == url) {
            gif.id = Some(known);
            gif.improve(item, PICTURES);
         }
         self.keep_gifs(&gifs);
      }
   }

   /// Notes that `gif` goes out, and gives the nonce for it.
   pub fn sends_gif(&mut self, gif: &Gif) -> String {
      let nonce = format!("sunbird-{}-{}", self.favorites.changes, gif.order);
      self.favorites.sent.insert(nonce.clone(), gif.url.clone());
      nonce
   }

   pub fn sent_gif(&mut self, nonce: &str) {
      self.favorites.sent.remove(nonce);
   }

   /// What Fluxer says about its list.
   pub fn follow_gifs(&mut self, event: &str, data: &Value) {
      match self.favorites.reading {
         Reading::Never => return,
         Reading::Now => {
            self.favorites.missed = true;
            return;
         },
         Reading::Done => {},
      }
      if let Some(version) = text(data, "version") {
         self.favorites.version = Some(version.to_owned());
      }
      let mut gifs = self.gifs();
      match event {
         "FAVORITES_STATE_UPDATE" => {
            self.favorites.missed |= data.get("resync").and_then(Value::as_bool) == Some(true);
         },
         "FAVORITE_ITEM_DELETE" => {
            let gone: HashSet<u64> = items(data, "item_ids").filter_map(id).collect();
            gifs.retain(|gif| gif.id.is_none_or(|id| !gone.contains(&id)));
         },
         _ => {
            let sent = text(data, "nonce").and_then(|nonce| self.favorites.sent.get(nonce));
            for item in data.get("item").into_iter().chain(items(data, "items")) {
               heard(&mut gifs, item, sent);
            }
         },
      }
      self.keep_gifs(&gifs);
   }

   /// A new session. `now` is how Fluxer's list is. Phoenix starts with what
   /// it had the last time, and only asks once the picker is open.
   pub fn compare_gifs(&mut self, now: Option<&Value>) {
      let now = now.and_then(|now| text(now, "version")).map(ToOwned::to_owned);
      if now.is_some() && self.favorites.version != now {
         self.favorites.missed = true;
      }
      self.favorites.version = now;
   }

   /// Notes that Phoenix has the GIFs in the settings.
   pub fn told_gifs(&mut self) {
      self.favorites.told = self.gifs().into_iter().map(|gif| gif.url).collect();
   }

   /// The settings with the GIFs for Phoenix, which has them from here on.
   pub fn tell_gifs(&mut self) -> String {
      self.told_gifs();
      self.other(KIND).clone()
   }
}

/// Puts Fluxer's `item` among `gifs`. `sent` is its link when it came from here.
fn heard(gifs: &mut Vec<Gif>, item: &Value, sent: Option<&String>) {
   let (Some(known), new) = (id_at(item, "id"), Gif::of(item)) else {
      return;
   };
   let spot = new.as_ref().map(|gif| place(&gif.url));
   let held = gifs
      .iter()
      .position(|gif| gif.id == Some(known))
      .or_else(|| gifs.iter().position(|gif| Some(&gif.url) == sent))
      .or_else(|| gifs.iter().position(|gif| gif.id.is_none() && Some(place(&gif.url)) == spot));
   match (held, new) {
      (Some(at), _) => {
         gifs[at].id = Some(known);
         gifs[at].improve(item, PICTURES);
      },
      (None, Some(mut gif)) => {
         gif.order = gifs.iter().map(|gif| gif.order).max().unwrap_or(0) + 1;
         gifs.push(gif);
      },
      (None, None) => {},
   }
}

/// Where Fluxer lists its GIFs, `after` the page that ended with that cursor.
#[must_use]
pub fn page(after: Option<&str>) -> String {
   let after = after.map_or_else(String::new, |cursor| format!("&cursor={}", escape(cursor)));
   format!("/users/@me/favorites?kind=gif&limit=500{after}")
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use super::{FILM, Gif, KIND, PICTURE, Reading, file, place, read};
   use crate::state::State;

   fn item(id: &str, url: &str) -> Value {
      json!({
         "id": id, "kind": "gif", "name": "x", "url": url, "proxy_url": format!("{url}?p"), "width": 9, "height": 8,
         "content_type": "image/gif", "is_gifv": true, "media": null, "source": { "type": "url", "provider": null, "url": url },
      })
   }

   fn gif(url: &str, order: u64) -> Gif {
      Gif { url: url.to_owned(), src: "https://x.test/s".to_owned(), order, ..Gif::default() }
   }

   fn links(state: &mut State) -> Vec<(String, Option<u64>)> {
      state.gifs().into_iter().map(|gif| (gif.url, gif.id)).collect()
   }

   fn state(found: &[Value]) -> State {
      let mut state = State::default();
      state.read_gifs(found.iter().filter_map(Gif::of).collect());
      state.favorites.reading = Reading::Done;
      state.tell_gifs();
      state
   }

   #[test]
   fn knows_the_same_gif_again() {
      let signed = "https://m.test/attachments/1/22/a.gif?ex=1&hm=2";
      assert_eq!(place(signed), place("https://api.test/v1/channels/1/attachments/22/a.gif?mid=5#favourite"));
      assert_eq!(place("https://www.klipy.com/gif/a-cat?x"), place("https://klipy.com/gifs/a%2Dcat"));
      assert_eq!(place("https://tenor.com/de/view/cat-1"), place("https://tenor.com/view/cat-1"));
      assert_ne!(place("https://x.test/a.gif?v=1"), place("https://x.test/a.gif?v=2"));
      assert_eq!((file(signed), file("https://x.test/22/a.gif")), (Some((22, "a.gif")), None));
      assert_eq!(place(""), "");
   }

   #[test]
   fn shows_fluxers_items() {
      let mut provided = item("5", "https://k.test/file.mp4");
      provided["source"] = json!({ "provider": "klipy", "slug": "a-cat", "url": "https://klipy.com/gifs/a-cat" });
      provided["media"] = json!({
         "gif": { "src": "https://k.test/a.gif", "proxy_src": "https://m.test/a.gif", "width": 1, "height": 1 },
         "mp4": { "src": "https://k.test/a.mp4", "proxy_src": "https://m.test/a.mp4", "width": 80, "height": 40 },
      });
      let shown = Gif::shown(&provided, false).unwrap();
      assert_eq!((shown.url.as_str(), shown.src.as_str()), ("https://klipy.com/gifs/a-cat", "https://m.test/a.mp4"));
      assert_eq!((shown.format, shown.width, shown.height, shown.id), (FILM, 80, 40, Some(5)));
      let shown = Gif::shown(&provided, true).unwrap();
      assert_eq!((shown.src.as_str(), shown.format, shown.width), ("https://m.test/a.gif", PICTURE, 1));
      let plain = Gif::of(&item("6", "https://x.test/a.gif")).unwrap();
      assert_eq!((plain.src.as_str(), plain.format, plain.width), ("https://x.test/a.gif?p", PICTURE, 9));
      let mut film = item("7", "https://x.test/a.mp4");
      film["content_type"] = json!("video/mp4");
      film["proxy_url"] = Value::Null;
      let shown = Gif::shown(&film, false).unwrap();
      assert_eq!((shown.src.as_str(), shown.format), ("https://x.test/a.mp4", FILM));
      let shown = Gif::shown(&film, true).unwrap();
      assert_eq!((shown.src.as_str(), shown.format), ("https://x.test/a.mp4?format=webp", PICTURE));
      // starred in a chat, which plays the video
      let mut starred = gif("https://klipy.com/gifs/a-cat", 1);
      (starred.src, starred.format) = ("https://m.test/a.webm".to_owned(), FILM);
      starred.improve(&provided, false);
      assert_eq!(starred.src, "https://m.test/a.webm");
      let page = json!({ "provider": "klipy", "url": "https://klipy.com/gifs/a-cat" });
      let unknown = json!({ "id": "5", "kind": "gif", "url": "https://klipy.com/gifs/a-cat", "source": page });
      for _ in 0..2 {
         starred.improve(&unknown, true);
         assert_eq!(starred.src, "https://m.test/a.webm?format=webp");
      }
      starred.improve(&film, true);
      assert_eq!(starred.src, "https://x.test/a.mp4?format=webp");
      starred.improve(&provided, true);
      starred.improve(&film, true);
      assert_eq!((starred.src.as_str(), starred.order), ("https://m.test/a.gif", 1));
      assert!(Gif::of(&json!({ "id": "8", "kind": "image", "url": "https://x.test/a.png", "is_gifv": false })).is_none());
   }

   #[test]
   fn reads_the_whole_list() {
      let mut state = State::default();
      // one that Fluxer has under another link, one it never heard of and one that is gone
      let mut held = vec![gif("https://klipy.com/gif/a", 7), gif("https://x.test/new.gif", 9), gif("https://x.test/old.gif", 8)];
      held[2].id = Some(4);
      state.keep_gifs(&held);
      let found = [item("6", "https://x.test/b.gif"), item("5", "https://klipy.com/gifs/a")];
      state.read_gifs(found.iter().filter_map(Gif::of).collect());
      let now = [("https://klipy.com/gif/a", Some(5)), ("https://x.test/b.gif", Some(6)), ("https://x.test/new.gif", None)];
      assert_eq!(links(&mut state), now.map(|(url, id)| (url.to_owned(), id)));
      let changes = state.favorites.changes;
      state.read_gifs(found.iter().filter_map(Gif::of).collect());
      assert_eq!(state.favorites.changes, changes);
      assert_eq!(state.gifs().iter().map(|gif| gif.order).collect::<Vec<_>>(), [1, 2, 3]);
   }

   #[test]
   fn keeps_the_picture_fluxer_cannot_find() {
      let page = "https://klipy.com/gifs/a";
      let mut state = State::default();
      let known = Gif { format: PICTURE, width: 7, ..gif(page, 1) };
      state.keep_gifs(&[known]);
      let source = json!({ "provider": "klipy", "url": page });
      let lost = json!({ "id": "5", "kind": "gif", "url": page, "status": "unavailable", "source": source });
      state.read_gifs(vec![Gif::of(&lost).unwrap()]);
      let now = &state.gifs()[0];
      assert_eq!((now.id, now.src.as_str(), now.width), (Some(5), "https://x.test/s", 7));
   }

   #[test]
   fn a_file_gets_its_fresh_link() {
      let old = "https://m.test/attachments/1/22/a.gif?ex=1";
      let mut state = state(&[item("5", old)]);
      let new = "https://m.test/attachments/1/22/a.gif?ex=2";
      state.read_gifs(vec![Gif::of(&item("5", new)).unwrap()]);
      assert_eq!(links(&mut state), [(new.to_owned(), Some(5))]);
   }

   #[test]
   fn takes_in_what_phoenix_did() {
      let mut state = state(&[item("6", "https://x.test/b.gif"), item("5", "https://x.test/a.gif")]);
      // came in between, so Phoenix can't mean it
      state.follow_gifs("FAVORITE_ITEM_CREATE", &json!({ "item": item("7", "https://x.test/c.gif"), "version": "2" }));
      let gone = state.change_gifs(vec![gif("https://x.test/b.gif", 2), gif("https://x.test/d.gif", 4)]);
      assert_eq!(gone.iter().map(|gif| gif.id).collect::<Vec<_>>(), [Some(5)]);
      let now = [("https://x.test/b.gif", Some(6)), ("https://x.test/c.gif", Some(7)), ("https://x.test/d.gif", None)];
      assert_eq!(links(&mut state), now.map(|(url, id)| (url.to_owned(), id)));
      // Fluxer had the last one under another link
      state.took_gif("https://x.test/d.gif", &item("7", "https://x.test/c.gif"));
      assert_eq!(links(&mut state).last().unwrap(), &("https://x.test/d.gif".to_owned(), Some(7)));
      assert_eq!(state.gifs().len(), 2);
   }

   #[test]
   fn knows_what_phoenix_had_before_a_restart() {
      let mut held = gif("https://x.test/a.gif", 1);
      held.id = Some(5);
      let mut state = State::default();
      state.keep_gifs(&[held.clone()]);
      state.told_gifs();
      state.read_gifs(vec![held]);
      assert_eq!(state.change_gifs(Vec::new()).len(), 1);
      assert_eq!(state.gifs(), []);
   }

   #[test]
   fn never_loses_the_whole_list() {
      let many: Vec<Value> = (1..20).map(|at| item(&at.to_string(), &format!("https://x.test/{at}.gif"))).collect();
      let mut state = state(&many);
      assert_eq!(state.change_gifs(vec![gif("https://x.test/new.gif", 1)]), []);
      assert_eq!(state.gifs().len(), 20);
   }

   #[test]
   fn follows_other_devices() {
      let mut state = State::default();
      let a = item("5", "https://x.test/a.gif");
      state.follow_gifs("FAVORITE_ITEM_CREATE", &json!({ "item": a }));
      assert!(state.gifs().is_empty() && !state.favorites.missed);
      state.favorites.reading = Reading::Now;
      state.follow_gifs("FAVORITE_ITEM_CREATE", &json!({ "item": a }));
      assert!(state.favorites.missed);
      state.favorites.reading = Reading::Done;
      state.follow_gifs("FAVORITE_ITEM_CREATE", &json!({ "item": a }));
      state.follow_gifs("FAVORITE_ITEMS_UPDATE", &json!({ "items": [a, { "id": "9", "kind": "image", "url": "x" }] }));
      assert_eq!((state.gifs().len(), state.favorites.changes), (1, 1));
      // our own, which Phoenix has already
      state.change_gifs(vec![gif("https://x.test/a.gif", 1), gif("https://klipy.com/gifs/b", 2)]);
      let nonce = state.sends_gif(&gif("https://klipy.com/gifs/b", 2));
      let changes = state.favorites.changes;
      state.follow_gifs("FAVORITE_ITEM_CREATE", &json!({ "item": item("6", "https://k.test/b.mp4"), "nonce": nonce }));
      assert_eq!(state.favorites.changes, changes);
      assert_eq!(links(&mut state)[1], ("https://klipy.com/gifs/b".to_owned(), Some(6)));
      state.follow_gifs("FAVORITE_ITEM_DELETE", &json!({ "item_ids": ["5", "77"] }));
      assert_eq!((state.gifs().len(), state.favorites.changes), (1, changes + 1));
      state.follow_gifs("FAVORITES_STATE_UPDATE", &json!({ "version": "8", "resync": true }));
      assert!(state.favorites.missed);
   }

   #[test]
   fn notices_a_change_while_away() {
      let mut fresh = State::default();
      fresh.compare_gifs(None);
      assert!(!fresh.favorites.missed);
      fresh.compare_gifs(Some(&json!({ "version": "8" })));
      assert!(fresh.favorites.missed);
      let mut state = state(&[]);
      state.follow_gifs("FAVORITES_STATE_UPDATE", &json!({ "version": "8" }));
      state.compare_gifs(Some(&json!({ "version": "8" })));
      assert!(!state.favorites.missed);
      state.compare_gifs(Some(&json!({ "version": "9" })));
      assert!(state.favorites.missed);
   }

   #[test]
   fn leaves_the_rest_of_the_settings() {
      let mut state = State::default();
      // field 5 with 08 01 in it, and the tooltip that was closed
      *state.other(KIND) = "KgIIARICEAE=".to_owned();
      assert_eq!(read(state.other(KIND)), Some(Vec::new()));
      state.keep_gifs(&[gif("https://x.test/a.gif", 1)]);
      let held = super::message(state.other(KIND)).unwrap();
      assert_eq!((held.message(5).unwrap().number(1), held.message(2).unwrap().number(2)), (Some(1), Some(1)));
      assert_eq!(read(state.other(KIND)).unwrap(), [gif("https://x.test/a.gif", 1)]);
      assert_eq!(read("KgIIAQ=="), None);
   }
}
