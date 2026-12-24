//! The MP4 of a GIF whose video came as webm. iPhones play none, and Fluxer
//! only names both when it is asked about the GIF's page.

use std::{
   collections::HashMap,
   sync::{Mutex, MutexGuard, PoisonError},
};

use serde_json::Value;

use crate::{
   convert::message::film,
   json::{items, text},
};

/// Whether webm is of no use here.
pub const MP4_ONLY: bool = cfg!(target_os = "ios");

/// How many videos are remembered.
const MOST: usize = 4096;

#[derive(Debug, PartialEq, Eq)]
enum Film {
   /// The page that knows.
   Page(String),
   /// The same while Fluxer is asked.
   Asked(String),
   Mp4(String),
   Missing,
}

/// By the address of the webm, without its query.
#[derive(Default)]
struct Films(HashMap<String, Film>);

static HELD: Mutex<Option<Films>> = Mutex::new(None);

fn bare(url: &str) -> &str {
   url.split(['?', '#']).next().unwrap_or(url)
}

/// Whether `url` leads to a webm, and not to a picture made of one.
#[must_use]
pub fn is_webm(url: &str) -> bool {
   let turned = url.split(['?', '&']).skip(1).any(|pair| pair.starts_with("format="));
   !turned && bare(url).rsplit_once('.').is_some_and(|(_, end)| end.eq_ignore_ascii_case("webm"))
}

impl Films {
   fn meet(&mut self, webm: &str, page: &str) {
      if is_webm(webm) {
         if self.0.len() >= MOST {
            self.0.retain(|_, film| matches!(film, Film::Asked(_)));
         }
         self.0.entry(bare(webm).to_owned()).or_insert_with(|| Film::Page(page.to_owned()));
      }
   }

   fn mp4(&self, url: &str) -> Option<&str> {
      match self.0.get(bare(url))? {
         Film::Mp4(film) => Some(film),
         _ => None,
      }
   }

   fn ask(&mut self, url: &str) -> bool {
      let Some(film) = self.0.get_mut(bare(url)) else {
         return false;
      };
      if let Film::Page(page) = film {
         *film = Film::Asked(std::mem::take(page));
      }
      matches!(film, Film::Asked(_))
   }

   fn waiting(&self) -> Vec<(String, String)> {
      self
         .0
         .iter()
         .filter_map(|(webm, film)| match film {
            Film::Asked(page) => Some((webm.clone(), page.clone())),
            _ => None,
         })
         .collect()
   }

   fn answered(&mut self, asked: &[(String, String)], told: Option<&Value>) {
      let entries: Vec<&Value> = told.into_iter().flat_map(|told| items(told, "entries")).collect();
      for (at, (webm, page)) in asked.iter().enumerate() {
         let mp4 = |entry: &&Value| {
            let link = film(entry).map(|(link, _)| link).filter(|link| !is_webm(link));
            link.map_or(Film::Missing, |link| Film::Mp4(link.to_owned()))
         };
         // without an answer it can be asked again
         let found = entries.get(at).map_or_else(|| Film::Page(page.clone()), mp4);
         self.0.insert(webm.clone(), found);
      }
   }
}

fn held<T>(then: impl FnOnce(&mut Films) -> T) -> T {
   let mut held: MutexGuard<'_, Option<Films>> = HELD.lock().unwrap_or_else(PoisonError::into_inner);
   then(held.get_or_insert_default())
}

/// Remembers which page the video of an `embed` is from.
pub fn meet(embed: &Value) {
   if MP4_ONLY
      && let Some(video) = embed.get("video")
      && let Some(page) = text(embed, "url")
      && let Some(webm) = text(video, "proxy_url").or_else(|| text(video, "url"))
   {
      held(|films| films.meet(webm, page));
   }
}

/// The MP4 for the webm at `url`, once it is known.
#[must_use]
pub fn mp4(url: &str) -> Option<String> {
   (MP4_ONLY && is_webm(url)).then(|| held(|films| films.mp4(url).map(ToOwned::to_owned)))?
}

/// Has the one for `url` be asked for, unless that is of no use.
#[must_use]
pub fn ask(url: &str) -> bool {
   MP4_ONLY && is_webm(url) && held(|films| films.ask(url))
}

/// Whether Fluxer is being asked for the one for `url`.
#[must_use]
pub fn asking(url: &str) -> bool {
   MP4_ONLY && is_webm(url) && held(|films| matches!(films.0.get(bare(url)), Some(Film::Asked(_))))
}

/// The videos that Fluxer has to be asked about, with their pages.
#[must_use]
pub fn waiting() -> Vec<(String, String)> {
   held(|films| films.waiting())
}

/// Takes in what Fluxer `told` about the pages in `asked`, in their order.
pub fn answered(asked: &[(String, String)], told: Option<&Value>) {
   held(|films| films.answered(asked, told));
}

#[cfg(test)]
mod tests {
   use serde_json::json;

   use super::{Films, is_webm};

   #[test]
   fn finds_the_mp4() {
      let mut films = Films::default();
      let webm = "https://m.test/external/s/https/k.test/a.webm";
      films.meet(webm, "https://klipy.com/gifs/a");
      films.meet("https://m.test/b.mp4", "https://klipy.com/gifs/b");
      assert!(films.mp4(webm).is_none() && !films.ask("https://m.test/b.mp4"));
      assert!(films.ask(&format!("{webm}?x=1")) && films.ask(webm));
      let asked = films.waiting();
      assert_eq!(asked, [(webm.to_owned(), "https://klipy.com/gifs/a".to_owned())]);
      // nothing came back, so the next one asks again
      films.answered(&asked, None);
      assert!(films.waiting().is_empty() && films.ask(webm));
      let media = json!({ "mp4": { "src": "https://k.test/a.mp4", "proxy_src": "https://m.test/a.mp4" } });
      films.answered(&asked, Some(&json!({ "entries": [{ "media": media }] })));
      assert_eq!(films.mp4(webm), Some("https://m.test/a.mp4"));
      assert!(!films.ask(webm));
   }

   #[test]
   fn gives_up_on_the_others() {
      let mut films = Films::default();
      films.meet("https://m.test/a.webm", "https://x.test/a");
      assert!(films.ask("https://m.test/a.webm"));
      let asked = films.waiting();
      films.answered(&asked, Some(&json!({ "entries": [{ "media": {} }] })));
      assert!(!films.ask("https://m.test/a.webm") && films.mp4("https://m.test/a.webm").is_none());
      assert!(is_webm("https://m.test/A.WEBM?x") && !is_webm("https://m.test/webm"));
      assert!(!is_webm("https://m.test/a.webm?ex=1&format=webp"));
   }
}
