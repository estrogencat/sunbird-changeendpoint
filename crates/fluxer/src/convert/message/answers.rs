//! Answers that hold messages, the search that asks for them, and GIFs.

use std::borrow::Cow;

use serde_json::{
   Map,
   Value,
   json,
};

use super::message;
use crate::{
   convert::thread,
   Answer,
   Call,
   json::{
      escape,
      items,
      mapped,
      text,
   },
   media::{
      is_video,
      still,
   },
   state::State,
};

/// How many results a page of search has on both.
const PAGE: u64 = 25;
/// The last page Fluxer gives.
const LAST_PAGE: u64 = 400;

fn pinned(held: &Value, state: &State) -> Value {
   let mut out = message(held, state);
   if let Value::Object(out) = &mut out {
      out.insert("pinned".to_owned(), json!(true));
   }
   out
}

/// `GET /channels/{id}/messages/pins`, the same path on both.
#[must_use]
pub fn pins(answer: &Value, state: &State) -> Value {
   let items: Vec<Value> = items(answer, "items")
      .filter_map(|item| {
         let held = item.get("message").filter(|held| held.is_object())?;
         Some(json!({ "pinned_at": text(item, "pinned_at")?, "message": pinned(held, state) }))
      })
      .collect();
   json!({ "items": items, "has_more": answer.get("has_more").and_then(Value::as_bool) == Some(true) })
}

/// The older `GET /channels/{id}/pins`, a bare list, from that same answer.
#[must_use]
pub fn old_pins(answer: &Value, state: &State) -> Value {
   items(answer, "items")
      .filter_map(|item| item.get("message").filter(|held| held.is_object()))
      .map(|held| pinned(held, state))
      .collect()
}

/// The body for Fluxer's `POST /search/messages`, from Phoenix's
/// `GET /guilds/{id}/messages/search` or `/channels/{id}/messages/search`.
/// `None` for any other request.
#[must_use]
pub fn search_up(call: &Call) -> Option<Value> {
   // each with the only values Fluxer takes, if it is picky
   const LISTS: &[(&str, &[&str])] = &[
      ("author_id", &[]),
      ("mentions", &[]),
      ("channel_id", &[]),
      ("has", &["image", "sound", "video", "file", "sticker", "embed", "link", "poll", "snapshot"]),
      ("author_type", &["user", "bot", "webhook"]),
      ("embed_type", &["image", "video", "sound", "article"]),
      ("embed_provider", &[]),
      ("link_hostname", &[]),
      ("attachment_extension", &[]),
      ("attachment_filename", &[]),
   ];
   let context = match call.parts()[..] {
      ["guilds", guild, "messages", "search"] => ("context_guild_id", guild.to_owned()),
      ["channels", channel, "messages", "search"] => ("context_channel_id", channel.to_owned()),
      _ => return None,
   };
   let mut out = Map::new();
   out.insert(context.0.to_owned(), json!(context.1));
   out.insert("hits_per_page".to_owned(), json!(PAGE));
   for (key, value) in call.query.iter().filter(|(_, value)| !value.is_empty()) {
      let key = key.as_str();
      match key {
         "content" | "max_id" | "min_id" => {
            out.insert(key.to_owned(), json!(value));
         },
         "sort_by" if matches!(value.as_str(), "timestamp" | "relevance") => {
            out.insert(key.to_owned(), json!(value));
         },
         "sort_order" if matches!(value.as_str(), "asc" | "desc") => {
            out.insert(key.to_owned(), json!(value));
         },
         "pinned" | "mention_everyone" | "include_nsfw" => {
            if let Ok(held) = value.to_ascii_lowercase().parse::<bool>() {
               out.insert(key.to_owned(), json!(held));
            }
         },
         "offset" => {
            if let Ok(offset) = value.parse::<u64>() {
               out.insert("page".to_owned(), json!((offset / PAGE + 1).min(LAST_PAGE)));
            }
         },
         _ => {
            let Some((_, known)) = LISTS.iter().find(|(name, _)| *name == key) else {
               continue;
            };
            // `-image` asks for messages without one
            let (key, value) = value
               .strip_prefix('-')
               .map_or_else(|| (key.to_owned(), value.as_str()), |value| (format!("exclude_{key}"), value));
            if (known.is_empty() || known.contains(&value))
               && let Some(list) = out.entry(key).or_insert_with(|| json!([])).as_array_mut()
            {
               list.push(json!(value));
            }
         },
      }
   }
   Some(Value::Object(out))
}

/// What Discord says while it still makes a search possible.
#[must_use]
pub fn not_ready() -> Answer {
   Answer::of(
      202,
      json!({
         "message": "Still getting search ready. Try again in a moment.",
         "code": 110_000,
         "documents_indexed": 0,
         "retry_after": 2,
      }),
   )
}

/// Phoenix's answer to a search. Each hit is a group of its own, as Fluxer
/// sends none of the messages around it.
#[must_use]
pub fn search(answer: &Value, state: &State) -> Answer {
   if answer.get("indexing").and_then(Value::as_bool) == Some(true) {
      return not_ready();
   }
   let groups = mapped(answer, "messages", |held| {
      let mut hit = message(held, state);
      if let Value::Object(hit) = &mut hit {
         hit.insert("hit".to_owned(), json!(true));
      }
      Value::Array(vec![hit])
   });
   let total = answer
      .get("total")
      .and_then(Value::as_u64)
      .unwrap_or_else(|| items(answer, "messages").count() as u64);
   let mut out = thread::listed(answer, state);
   out["total_results"] = json!(total);
   out["messages"] = groups;
   out["doing_deep_historical_index"] = json!(false);
   Answer::of(200, out)
}

/// The first of Fluxer's `formats` of a GIF, through its own proxy when it can.
fn format_of<'a>(gif: &'a Value, formats: &[&str]) -> Option<(&'a str, &'a Value)> {
   let media = gif.get("media")?;
   formats.iter().find_map(|name| {
      let found = media.get(name)?;
      Some((link(found)?, found))
   })
}

const FILMS: &[&str] = &["mp4", "mediummp4", "tinymp4", "loopedmp4"];
/// Small ones first, for a picker full of them.
const PICTURES: &[&str] = &["tinywebp", "mediumwebp", "webp", "tinygif", "mediumgif", "gif", "nanowebp", "nanogif"];

/// The film of a GIF and what is said of its size.
#[must_use]
pub fn film(gif: &Value) -> Option<(&str, &Value)> {
   format_of(gif, FILMS)
}

/// The same for a picture that moves.
#[must_use]
pub fn picture(gif: &Value) -> Option<(&str, &Value)> {
   format_of(gif, PICTURES)
}

/// Whether Phoenix's `media_format` stands for pictures. Phones show nothing
/// else in the picker, and leave a video blank.
fn wants_pictures(format: Option<&str>) -> bool {
   format.is_some_and(|format| format.ends_with("webp") || format.ends_with("gif"))
}

/// What the picker shows of `gif`: a picture or a film.
fn shown(gif: &Value, pictures: bool) -> Option<(Cow<'_, str>, &Value)> {
   let found = if pictures { picture(gif) } else { film(gif) };
   if let Some((link, shown)) = found {
      return Some((link.into(), shown));
   }
   // Fluxer's own pick, which is a video most of the time
   let link = link(gif)?;
   Some((if pictures && is_video(link) { still(link).into() } else { link.into() }, gif))
}

fn link(held: &Value) -> Option<&str> {
   ["proxy_src", "src"].iter().find_map(|key| text(held, key).filter(|link| !link.is_empty()))
}

/// One GIF of Discord's picker. Its `url` is what a message sends.
fn gif(gif: &Value, pictures: bool) -> Option<Value> {
   let slug = text(gif, "slug").or_else(|| text(gif, "id")).filter(|slug| !slug.is_empty())?;
   // Fluxer's own app sends this address, which Fluxer unfolds into the GIF
   let url = match text(gif, "provider") {
      None | Some("klipy") => format!("https://klipy.com/gifs/{}", escape(slug)),
      Some(_) => text(gif, "url")?.to_owned(),
   };
   let (src, shown) = shown(gif, pictures)?;
   let file = format_of(gif, &["gif", "mediumgif", "tinygif"]).map_or(&*src, |(link, _)| link);
   let preview = format_of(gif, &["tinywebp", "tinygif", "nanowebp", "webp"]).map_or(file, |(link, _)| link);
   let size = |key| shown.get(key).and_then(Value::as_u64).and_then(|size| u32::try_from(size).ok()).unwrap_or(0);
   Some(json!({
      "id": slug,
      "title": text(gif, "title").unwrap_or_default(),
      "url": url,
      "src": src,
      "gif_src": file,
      "width": size("width"),
      "height": size("height"),
      "preview": preview,
   }))
}

/// `GET /gifs/search` and `GET /gifs/trending-gifs`, from Fluxer's
/// `/gifs/search` and `/gifs/trending`. `format` is the `media_format` that
/// Phoenix asks for.
#[must_use]
pub fn gifs(answer: &Value, format: Option<&str>) -> Value {
   let pictures = wants_pictures(format);
   answer.as_array().into_iter().flatten().filter_map(|found| gif(found, pictures)).collect()
}

/// `GET /gifs/trending`, the picker's first page, from Fluxer's
/// `/gifs/featured`.
#[must_use]
pub fn gif_home(answer: &Value, format: Option<&str>) -> Value {
   let pictures = wants_pictures(format);
   let categories: Vec<Value> = items(answer, "categories")
      .filter_map(|category| {
         // its GIF comes in all formats
         let example = category.get("gif").filter(|gif| gif.is_object()).unwrap_or(category);
         let (src, _) = shown(example, pictures).or_else(|| shown(category, pictures))?;
         Some(json!({ "name": text(category, "name")?, "src": src }))
      })
      .collect();
   let found: Vec<Value> = items(answer, "gifs").filter_map(|found| gif(found, pictures)).collect();
   json!({ "categories": categories, "gifs": found })
}

/// `GET /gifs/suggest`, the same path on both. Fluxer has nothing for
/// `/gifs/trending-search`, which gets an empty list.
#[must_use]
pub fn gif_suggestions(answer: &Value) -> Value {
   answer.as_array().into_iter().flatten().filter(|word| word.is_string()).cloned().collect()
}

/// The body for `POST /gifs/register-share`, from that of `POST /gifs/select`.
#[must_use]
pub fn gif_share_up(body: &Value, locale: &str) -> Option<Value> {
   let id = text(body, "id").filter(|id| !id.is_empty())?;
   let mut out = json!({ "id": id, "locale": gif_locale(locale) });
   if let Some(query) = text(body, "q") {
      out["q"] = json!(query);
   }
   Some(out)
}

/// Fluxer's spelling of Phoenix's language for the `locale` of GIF requests,
/// as it refuses ones it doesn't know.
#[must_use]
pub fn gif_locale(locale: &str) -> &'static str {
   const KNOWN: &[&str] = &[
      "ar", "be", "bg", "bn", "ca", "cs", "da", "de", "el", "en-GB", "en-US", "es-ES", "es-419", "fi", "fil", "fr",
      "he", "hi", "hr", "hu", "id", "it", "ja", "ko", "lt", "lv", "nl", "no", "pl", "pt-BR", "pt-PT", "ro", "ru",
      "sk", "sl", "sq", "sv-SE", "th", "tok", "tr", "uk", "vi", "zh-CN", "zh-TW",
   ];
   KNOWN.iter().copied().find(|known| known.eq_ignore_ascii_case(locale)).unwrap_or("en-US")
}

#[cfg(test)]
mod tests {
   use serde_json::{
      Value,
      json,
   };

   use super::{
      gif_home,
      gif_locale,
      gif_share_up,
      gifs,
      old_pins,
      pins,
      search,
      search_up,
   };
   use crate::{
      Call,
      state::State,
   };

   fn held() -> Value {
      json!({ "id": "100", "channel_id": "11", "content": "hi", "author": { "id": "2", "username": "two" } })
   }

   #[test]
   fn lists_pins_both_ways() {
      let pin = json!({ "pinned_at": "2026-01-01T00:00:00.000Z", "message": held() });
      let answer = json!({ "items": [pin, {}], "has_more": false });
      let state = State::default();
      let out = pins(&answer, &state);
      assert_eq!(out["items"].as_array().map(Vec::len), Some(1));
      assert_eq!(out["items"][0]["message"]["pinned"], true);
      assert_eq!(old_pins(&answer, &state)[0]["content"], "hi");
      assert_eq!(pins(&Value::Null, &state), json!({ "items": [], "has_more": false }));
   }

   #[test]
   fn asks_a_search_in_fluxers_way() {
      let call = Call::of(
         "GET",
         "/guilds/10/messages/search?content=a+b&has=image&has=-video&has=nonsense&author_id=1&author_id=2\
          &offset=50&sort_by=timestamp&sort_order=desc&include_nsfw=true&author_type=-bot&new_thing=1&pinned=x",
         b"",
      );
      assert_eq!(search_up(&call).unwrap(), json!({
         "context_guild_id": "10", "hits_per_page": 25, "page": 3, "content": "a b", "has": ["image"],
         "exclude_has": ["video"], "author_id": ["1", "2"], "sort_by": "timestamp", "sort_order": "desc",
         "include_nsfw": true, "exclude_author_type": ["bot"],
      }));
      let call = Call::of("GET", "/channels/11/messages/search?min_id=5", b"");
      assert_eq!(search_up(&call).unwrap()["context_channel_id"], "11");
      assert!(search_up(&Call::of("GET", "/channels/11/messages", b"")).is_none());
   }

   #[test]
   fn groups_search_hits() {
      let state = State::default();
      let out = search(&json!({ "messages": [held()], "channels": [], "total": 30 }), &state);
      assert_eq!((out.status, &out.body["total_results"]), (200, &json!(30)));
      let hit = &out.body["messages"][0][0];
      assert_eq!((&hit["id"], &hit["hit"]), (&json!("100"), &json!(true)));
      assert_eq!(search(&json!({ "indexing": true }), &state).status, 202);
   }

   #[test]
   fn shows_gifs() {
      let gif = json!({
         "id": "i", "slug": "a-cat", "provider": "klipy", "title": "cat", "url": "https://klipy.com/gifs/a-cat",
         "src": "https://k.test/a.webm", "proxy_src": "https://m.test/a.webm", "width": 100, "height": 50,
         "media": {
            "mp4": { "src": "https://k.test/a.mp4", "proxy_src": "https://m.test/a.mp4", "width": 80, "height": 40 },
            "gif": { "src": "https://k.test/a.gif", "proxy_src": "", "width": 90, "height": 45 },
         },
      });
      let out = gifs(&json!([gif, { "title": "no id" }]), None);
      assert_eq!(out, json!([{
         "id": "a-cat", "title": "cat", "url": "https://klipy.com/gifs/a-cat", "src": "https://m.test/a.mp4",
         "gif_src": "https://k.test/a.gif", "width": 80, "height": 40, "preview": "https://k.test/a.gif",
      }]));
      let category = json!({ "name": "hi", "src": "https://k.test/c.webm", "gif": null });
      let known = json!({ "name": "yo", "src": "https://k.test/c.webm", "gif": gif });
      let answer = json!({ "gifs": [gif], "categories": [category, known] });
      let home = gif_home(&answer, Some("mp4"));
      let tiles = |home: &Value| -> Vec<Value> { crate::json::items(home, "categories").map(|tile| tile["src"].clone()).collect() };
      assert_eq!((tiles(&home)[0].as_str(), &home["categories"][0]["name"]), (Some("https://k.test/c.webm"), &json!("hi")));
      assert_eq!((tiles(&home)[1].as_str(), &home["gifs"][0]["id"]), (Some("https://m.test/a.mp4"), &json!("a-cat")));
      assert_eq!(gif_home(&Value::Null, None), json!({ "categories": [], "gifs": [] }));
      // a phone's picker only shows pictures
      let home = gif_home(&answer, Some("tinywebp"));
      assert_eq!(tiles(&home), ["https://k.test/c.webm?format=webp", "https://k.test/a.gif"]);
      assert_eq!((&home["gifs"][0]["src"], &home["gifs"][0]["width"]), (&json!("https://k.test/a.gif"), &json!(90)));
   }

   #[test]
   fn reports_a_picked_gif() {
      assert_eq!(gif_share_up(&json!({ "id": "a-cat", "q": "cat", "provider": "tenor" }), "xx"), Some(json!({
         "id": "a-cat", "q": "cat", "locale": "en-US",
      })));
      assert!(gif_share_up(&json!({}), "de").is_none());
      assert_eq!(gif_locale("PT-br"), "pt-BR");
   }
}
