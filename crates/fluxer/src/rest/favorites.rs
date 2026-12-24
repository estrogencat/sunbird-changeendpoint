//! Favourite GIFs, which Fluxer has a list of.

use serde_json::{Value, json};

use super::{Ask, Reply, settings::wrapped};
use crate::{
   Answer,
   errors,
   favorites::{self, Gif, KIND, Reading},
   json::{items, text},
   kept,
   state::State,
};

/// How many pages are read, of 500 each.
const PAGES: usize = 10;
/// How many GIFs that Fluxer hasn't heard of go out at once.
const AT_ONCE: usize = 25;

/// The settings that hold them.
pub(super) fn settings(ask: &Ask) -> Answer {
   let _editing = ask.account.editing();
   if up_to_date(ask).is_ok() {
      send_new(ask);
   }
   told(ask)
}

pub(super) fn edit(ask: &Ask) -> Reply {
   let _editing = ask.account.editing();
   let patch = text(&ask.call.body, "settings").unwrap_or_default();
   let wanted = favorites::read(patch);
   if wanted.is_some()
      && let Err(refused) = up_to_date(ask)
      && refused == errors::unreachable()
   {
      return Err(refused);
   }
   let gone = ask.with(|state| {
      let before = state.gifs();
      let Some(new) = favorites::replaced(state.other(KIND), patch) else {
         return Vec::new();
      };
      *state.other(KIND) = new;
      let Some(wanted) = wanted else {
         return Vec::new();
      };
      state.keep_gifs(&before);
      state.change_gifs(wanted)
   });
   if ask.state().favorites.reading == Reading::Done {
      for id in gone.iter().filter_map(|gif| gif.id) {
         // one that is gone already is fine too
         if let Err(refused) = ask.send("DELETE", &format!("/users/@me/favorites/{id}"), None)
            && refused.status != 404
         {
            log::warn!("fluxer: a favourite GIF couldn't be taken out: {}", refused.status);
         }
      }
      send_new(ask);
   }
   Ok(told(ask))
}

/// Reads Fluxer's list when what is known of it may be old.
fn up_to_date(ask: &Ask) -> Result<(), Answer> {
   let current = ask.with(|state| {
      let current = state.favorites.reading == Reading::Done && !state.favorites.missed;
      if !current {
         state.favorites.reading = Reading::Now;
         state.favorites.missed = false;
      }
      current
   });
   if current {
      return Ok(());
   }
   let found = list(ask);
   ask.with(|state| match found {
      Ok(found) => {
         state.favorites.reading = Reading::Done;
         state.read_gifs(found);
         Ok(())
      },
      Err(refused) => {
         log::warn!("fluxer: the favourite GIFs couldn't be read: {}", refused.status);
         state.favorites.reading = Reading::Never;
         // so that the next session tries again
         state.favorites.version = None;
         Err(refused)
      },
   })
}

fn list(ask: &Ask) -> Result<Vec<Gif>, Answer> {
   let mut found = Vec::new();
   let mut after: Option<String> = None;
   for _ in 0..PAGES {
      let page = ask.get(&favorites::page(after.as_deref()))?;
      found.extend(items(&page, "items").filter_map(Gif::of));
      after = text(&page, "next_cursor").map(ToOwned::to_owned);
      if after.is_none() {
         break;
      }
   }
   Ok(found)
}

/// Adds the GIFs that Fluxer doesn't have. One it refuses stays on this device.
fn send_new(ask: &Ask) {
   let new: Vec<Gif> = ask.with(State::gifs).into_iter().filter(|gif| gif.id.is_none()).collect();
   for gif in new.iter().take(AT_ONCE) {
      let nonce = ask.with(|state| state.sends_gif(gif));
      let took = ask.send("POST", "/users/@me/favorites", Some(&gif.request(&nonce)));
      let unreachable = took.as_ref().is_err_and(|refused| *refused == errors::unreachable());
      ask.with(|state| {
         state.sent_gif(&nonce);
         match &took {
            Ok(item) => state.took_gif(&gif.url, item),
            Err(refused) => log::warn!("fluxer: a favourite GIF was refused with {}", refused.status),
         }
      });
      if unreachable {
         break;
      }
   }
}

/// The settings for Phoenix, which are kept for the next start too.
fn told(ask: &Ask) -> Answer {
   let proto = ask.with(State::tell_gifs);
   kept::write(ask.account.user, KIND, &proto);
   wrapped(&proto)
}

/// Reads the list again after changes nobody told us of. The connection tells
/// Phoenix.
pub(super) fn catch_up(ask: &Ask) {
   if ask.state().favorites.missed {
      let _editing = ask.account.editing();
      let _ = up_to_date(ask);
   }
}

/// A message that is only the link to a favourite file, signed again as the
/// one Phoenix has may be too old.
pub(super) fn signed_again(ask: &Ask, content: &str) -> Option<Value> {
   let link = content.trim();
   favorites::file(link)?;
   if !ask.with(State::gifs).iter().any(|gif| gif.url == link) {
      return None;
   }
   let told = ask.send("POST", "/attachments/refresh-urls", Some(&json!({ "attachment_urls": [link] }))).ok()?;
   items(&told, "refreshed_urls").next()?.get("refreshed").filter(|fresh| fresh.is_string()).cloned()
}

#[cfg(test)]
mod tests {
   use serde_json::{Value, json};

   use crate::{
      favorites::{self, Gif},
      rest::testing::{Fake, call},
      settings::proto::{Field, Message, to_base64},
   };

   const PATH: &str = "/users/@me/settings-proto/2";
   const LIST: &str = "GET /users/@me/favorites?kind=gif&limit=500";

   fn item(id: &str, url: &str) -> Value {
      json!({ "id": id, "kind": "gif", "url": url, "is_gifv": true, "source": { "url": url } })
   }

   /// What Phoenix sends when these are its favourites.
   fn patch(links: &[(&str, u64)]) -> Value {
      let words = |text: &str| Field::Bytes(text.as_bytes().to_vec());
      let entries = links.iter().map(|(url, order)| {
         let gif = Message(vec![(1, Field::Varint(1)), (2, words("https://x.test/s")), (5, Field::Varint(*order))]);
         (1, Field::Bytes(Message(vec![(1, words(url)), (2, Field::Bytes(gif.write()))]).write()))
      });
      let part = Message(entries.collect());
      json!({ "settings": to_base64(&Message(vec![(2, Field::Bytes(part.write()))]).write()) })
   }

   fn gifs(answer: &Value) -> Vec<Gif> {
      favorites::read(answer["settings"].as_str().unwrap()).unwrap_or_default()
   }

   fn links(answer: &Value) -> Vec<String> {
      gifs(answer).into_iter().map(|gif| gif.url).collect()
   }

   #[test]
   fn reads_the_list_once() {
      let second = "GET /users/@me/favorites?kind=gif&limit=500&cursor=6";
      let fake = Fake::new(&[
         (LIST, 200, json!({ "items": [item("6", "https://x.test/b.gif")], "next_cursor": "6" })),
         (second, 200, json!({ "items": [item("5", "https://x.test/a.gif")], "next_cursor": null })),
      ]);
      for _ in 0..2 {
         let answer = fake.serve(&call("GET", PATH, &Value::Null));
         assert_eq!(links(&answer.body), ["https://x.test/a.gif", "https://x.test/b.gif"]);
      }
      assert_eq!(fake.asked().len(), 2);
   }

   #[test]
   fn adds_and_takes_out() {
      let fake = Fake::new(&[
         (LIST, 200, json!({ "items": [item("5", "https://x.test/a.gif")], "next_cursor": null })),
         ("POST /users/@me/favorites", 201, item("6", "https://x.test/b.gif")),
      ]);
      fake.serve(&call("GET", PATH, &Value::Null));
      let both = [("https://x.test/a.gif", 1), ("https://x.test/b.gif", 2)];
      let answer = fake.serve(&call("PATCH", PATH, &patch(&both)));
      assert_eq!(gifs(&answer.body).iter().map(|gif| gif.id).collect::<Vec<_>>(), [Some(5), Some(6)]);
      let (what, body) = fake.asked().pop().unwrap();
      assert_eq!((what.as_str(), &body["source"]["url"]), ("POST /users/@me/favorites", &json!("https://x.test/b.gif")));
      let answer = fake.serve(&call("PATCH", PATH, &patch(&both[1..])));
      assert_eq!(links(&answer.body), ["https://x.test/b.gif"]);
      assert_eq!(fake.asked().pop().unwrap().0, "DELETE /users/@me/favorites/5");
      assert_eq!(fake.asked().len(), 3);
      // nothing about GIFs in it
      let other = json!({ "settings": to_base64(&Message(vec![(6, Field::Bytes(vec![8, 1]))]).write()) });
      let answer = fake.serve(&call("PATCH", PATH, &other));
      assert_eq!((links(&answer.body).len(), fake.asked().len()), (1, 3));
   }

   #[test]
   fn keeps_them_here_without_a_list() {
      let fake = Fake::new(&[(LIST, 404, json!({ "code": "NOT_FOUND" }))]);
      let answer = fake.serve(&call("PATCH", PATH, &patch(&[("https://x.test/a.gif", 1)])));
      assert_eq!((answer.status, links(&answer.body).len(), fake.asked().len()), (200, 1, 1));
      let offline = Fake::offline();
      assert_eq!(offline.serve(&call("PATCH", PATH, &patch(&[("https://x.test/a.gif", 1)]))).status, 503);
      assert_eq!(offline.serve(&call("GET", PATH, &Value::Null)).status, 200);
   }

   #[test]
   fn catches_up() {
      let fake = Fake::new(&[(LIST, 200, json!({ "items": [item("5", "https://x.test/a.gif")] }))]);
      fake.serve(&call("GET", "/users/@me/notes", &Value::Null));
      let before = fake.asked().len();
      fake.account.state().favorites.missed = true;
      fake.serve(&call("GET", "/users/@me/notes", &Value::Null));
      let state = fake.account.state();
      assert_eq!((state.favorites.missed, state.favorites.changes), (false, 1));
      drop(state);
      assert_eq!(fake.asked().iter().skip(before).filter(|(what, _)| what == LIST).count(), 1);
   }

   #[test]
   fn signs_a_file_again() {
      let old = "https://m.test/attachments/1/22/a.gif?ex=1";
      let new = "https://m.test/attachments/1/22/a.gif?ex=2";
      let fake = Fake::new(&[
         (LIST, 200, json!({ "items": [item("5", old)] })),
         ("POST /attachments/refresh-urls", 200, json!({ "refreshed_urls": [{ "original": old, "refreshed": new }] })),
         ("POST /channels/11/messages", 200, json!({ "id": "1", "channel_id": "11", "content": new, "author": { "id": "1" } })),
      ]);
      fake.serve(&call("GET", PATH, &Value::Null));
      fake.serve(&call("POST", "/channels/11/messages", &json!({ "content": old })));
      assert_eq!(fake.asked().pop().unwrap().1["content"], new);
      let count = fake.asked().len();
      fake.serve(&call("POST", "/channels/11/messages", &json!({ "content": "hi" })));
      assert_eq!(fake.asked().len(), count + 1);
   }
}
