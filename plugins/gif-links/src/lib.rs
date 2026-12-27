use std::{
   cell::RefCell,
   ops::Range,
};

use exports::sunbird::plugin::discord_write_handler::RequestVerdict;
use sunbird::plugin::{
   discord::{
      Interceptor,
      Method,
      Request,
      Route,
   },
   discord_write::intercept_requests,
   entities::Body,
};
use sunbird_sdk::Api;

/// A label Discord takes and draws nothing for. It takes no link whose label is
/// blank or one of the invisible characters it knows, like U+200B.
const INVISIBLE: &str = "\u{2065}";
const LONGEST_NAME: usize = 32;

#[derive(Clone, Copy, PartialEq, Eq, sunbird_sdk::Choice)]
enum Shown {
   #[choice(value = "picture", label = "Only the picture")]
   Picture,
   #[choice(value = "name", label = "Its name")]
   Name,
   #[choice(value = "address", label = "The whole address")]
   Address,
}

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "shown",
      title = "What shows with a GIF",
      description = "With only the picture, the message looks empty to anyone whose Discord doesn't \
                     load it, and its notification is blank. A name shows in both, and goes away \
                     once a GIF sent on its own loads",
      default = Shown::Picture
   )]
   shown: Shown,
}

/// A GIF's address in a message.
struct Gif<'a> {
   /// What its link takes the place of.
   place: Range<usize>,
   url:   &'a str,
   name:  String,
}

/// The code and spoilers in `text`. A mark nothing closes is ordinary text.
fn closed(text: &str) -> Vec<Range<usize>> {
   let mut found = Vec::new();
   let mut at = 0;
   while let Some(next) = text[at..].find(['`', '|', '\\']) {
      let start = at + next;
      let rest = &text[start..];
      let mark = rest.chars().next().unwrap_or_default();
      let run = rest.len() - rest.trim_start_matches(mark).len();
      let (open, close) = match (mark, run) {
         ('\\', _) => {
            at = start + 1 + rest[1..].chars().next().map_or(0, char::len_utf8);
            continue;
         },
         ('|', 1) => (1, None),
         ('|', _) => (2, spoiler_end(rest)),
         (_, 1 | 2) => (run, code_end(rest, run)),
         _ => (run, rest[3..].find("```").map(|end| end + 6)),
      };
      at = start + close.unwrap_or(open);
      if close.is_some() {
         found.push(start..at);
      }
   }
   found
}

/// Where the spoiler `text` opens ends, past its bars. It hides one letter at
/// least, and an escaped bar doesn't close it.
fn spoiler_end(text: &str) -> Option<usize> {
   let mut at = 2;
   loop {
      at += text[at..].find(['|', '\\'])?;
      let rest = &text[at..];
      if let Some(escaped) = rest.strip_prefix('\\') {
         at += 1 + escaped.chars().next().map_or(0, char::len_utf8);
      } else if at > 2 && rest.starts_with("||") {
         return Some(at + 2);
      } else {
         at += 1;
      }
   }
}

/// Where the code `text` opens with `run` backticks ends, past as many.
fn code_end(text: &str, run: usize) -> Option<usize> {
   let mut at = run;
   loop {
      at += text[at..].find('`')?;
      let ticks = text[at..].len() - text[at..].trim_start_matches('`').len();
      at += ticks;
      if ticks == run {
         return Some(at);
      }
   }
}

fn gifs(text: &str) -> Vec<Gif<'_>> {
   let lower = text.to_ascii_lowercase();
   let closed = closed(text);
   let mut found = Vec::new();
   let mut at = 0;
   while let Some(next) = lower[at..].find("http") {
      let start = at + next;
      at = start + 4;
      if !lower[at..].starts_with("://") && !lower[at..].starts_with("s://") {
         continue;
      }
      let length = text[start..]
         .find(|letter: char| letter.is_whitespace() || "<>()[]|`\\\"".contains(letter))
         .unwrap_or(text.len() - start);
      at = start + length;
      if closed.iter().any(|range| range.contains(&start)) {
         continue;
      }
      let (before, after) = (&text[..start], &text[at..]);
      let (place, url) = if let Some(label) = before.strip_suffix("](") {
         // An edit easily loses the invisible label, and Discord then shows
         // the whole link as text. A label with a line break was never ours.
         let blank = |letter: char| letter.is_whitespace() && letter != '\n';
         match label.trim_end_matches(blank).strip_suffix('[') {
            Some(open) if after.starts_with(')') => (open.len()..at + 1, &text[start..at]),
            _ => continue,
         }
      } else {
         let alone = !before
            .ends_with(|letter: char| letter.is_alphanumeric() || matches!(letter, '<' | '\\'))
            && after
               .chars()
               .next()
               .is_none_or(|letter| letter.is_whitespace() || letter == ')');
         if !alone {
            continue;
         }
         let url =
            text[start..at].trim_end_matches(['.', ',', ':', ';', '!', '?', '\'', '*', '_', '~']);
         (start..start + url.len(), url)
      };
      if let Some(name) = name(url) {
         found.push(Gif { place, url, name });
      }
   }
   found
}

/// The name of the GIF at `url`, or `None` when it leads to no GIF.
fn name(url: &str) -> Option<String> {
   let address = url.split(['?', '#']).next()?;
   let (host, path) = address.split_once("://")?.1.split_once('/')?;
   if host.is_empty() || host.contains('@') {
      return None;
   }
   let host = host.to_ascii_lowercase();
   let path = path.trim_end_matches('/');
   let (folders, last) = path.rsplit_once('/').unwrap_or(("", path));
   let folder = folders.rsplit('/').next().unwrap_or_default();
   let ending = last.len().checked_sub(4).filter(|&at| {
      last
         .get(at..)
         .is_some_and(|ending| ending.eq_ignore_ascii_case(".gif"))
   });
   if let Some(ending) = ending {
      // A wiki's or a repository's page about a file ends like the file.
      let page = folders
         .split('/')
         .any(|folder| matches!(folder, "wiki" | "blob"));
      return (!page).then(|| readable(&decoded(&last[..ending])));
   }
   if last.is_empty() {
      return None;
   }
   let words = match (host.strip_prefix("www.").unwrap_or(&host), folder) {
      ("tenor.com", "view") => {
         let words = before_number(last);
         words.strip_suffix("-gif").unwrap_or(words)
      },
      ("klipy.com", "gifs") => before_number(last),
      ("giphy.com", "gifs") => last.rsplit_once('-').map_or("", |(words, _)| words),
      _ => return None,
   };
   Some(readable(&decoded(words)))
}

/// `slug` without the number that ends it.
fn before_number(slug: &str) -> &str {
   let (words, number) = slug.rsplit_once('-').unwrap_or(("", slug));
   if number.bytes().all(|byte| byte.is_ascii_digit()) {
      words
   } else {
      slug
   }
}

/// `text` with its `%XX` escapes decoded, or as it is when they are no text.
fn decoded(text: &str) -> String {
   let mut bytes = Vec::with_capacity(text.len());
   let mut rest = text.as_bytes();
   while let [first, after @ ..] = rest {
      let escape = (*first == b'%')
         .then(|| after.get(..2))
         .flatten()
         .and_then(|hex| u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok());
      bytes.push(escape.unwrap_or(*first));
      rest = if escape.is_some() { &after[2..] } else { after };
   }
   String::from_utf8(bytes).unwrap_or_else(|_| text.to_owned())
}

/// `stem` as a short file name with nothing in it that Markdown reads.
fn readable(stem: &str) -> String {
   let mut name = String::new();
   for letter in stem.chars() {
      if letter.is_alphanumeric() {
         name.push(letter);
      } else if !name.is_empty() && !name.ends_with(['-', '_']) {
         // Discord leaves an underscore inside a word alone.
         name.push(if letter == '_' { '_' } else { '-' });
      }
   }
   if let Some((cut, _)) = name.char_indices().nth(LONGEST_NAME) {
      let end = if name[cut..].starts_with(['-', '_']) {
         cut
      } else {
         name[..cut].rfind(['-', '_']).unwrap_or(cut)
      };
      name.truncate(end);
   }
   match name.trim_end_matches(['-', '_']) {
      "" | "gif" => "gif".to_owned(),
      name => format!("{name}.gif"),
   }
}

/// Whether only GIFs follow on the line of the first of `gifs`.
fn ends_line(text: &str, gifs: &[Gif<'_>]) -> bool {
   let line = gifs[0].place.start;
   let end = text[line..].find('\n').map_or(text.len(), |end| line + end);
   let mut at = line;
   for gif in gifs.iter().take_while(|gif| gif.place.start < end) {
      if !text[at..gif.place.start].trim().is_empty() {
         return false;
      }
      at = gif.place.end;
   }
   text[at..end].trim().is_empty()
}

/// `text` with its GIFs' addresses behind links, or `None` without one and
/// when the message would get too long. A line with nothing but hidden links
/// would be empty, so it joins the one above.
fn linked(text: &str, shown: Shown) -> Option<String> {
   let gifs = gifs(text);
   if gifs.is_empty() {
      return None;
   }
   let mut out = String::with_capacity(text.len() + gifs.len() * 8);
   let mut at = 0;
   for (index, gif) in gifs.iter().enumerate() {
      let between = &text[at..gif.place.start];
      let kept = between.trim_end();
      let joins = shown == Shown::Picture
         && between[kept.len()..].contains('\n')
         && if kept.is_empty() {
            index > 0
         } else {
            ends_line(text, &gifs[index..])
         };
      if joins {
         out.push_str(kept);
         out.push(' ');
      } else {
         out.push_str(between);
      }
      let label = if shown == Shown::Picture {
         INVISIBLE
      } else {
         &gif.name
      };
      out.extend(["[", label, "](", gif.url, ")"]);
      at = gif.place.end;
   }
   out.push_str(&text[at..]);
   // Nitro raises the limit, which only a text past the lower one tells.
   let limit = if text.chars().count() > 2000 {
      4000
   } else {
      2000
   };
   (out.chars().count() <= limit).then_some(out)
}

thread_local! {
   static HOOKS: RefCell<Vec<Interceptor>> = const { RefCell::new(Vec::new()) };
}

struct GifLinks;

// The requests are hooked, not the message box: a GIF from the picker is in no
// box, and what plugins like gif-names and clear-urls do to a text comes first.
#[sunbird_sdk::plugin(
   settings: Options,
   grants: [discord_write],
   enabled: false,
   description: "Shows the GIFs you send without their address, as the picture alone or with a \
                 short name",
   version: "1.0.0",
   author: "DarkPhilosophy",
)]
impl Plugin for GifLinks {
   async fn init() -> Result<(), String> {
      let post = intercept_requests(0, &Route {
         method:   Some(Method::Post),
         endpoint: Api::Messages.into(),
      });
      let edit = intercept_requests(0, &Route {
         method:   Some(Method::Patch),
         endpoint: Api::Message.into(),
      });
      HOOKS.set(vec![post, edit]);
      Ok(())
   }

   fn discord_request(_tag: u32, _request: Request, body: &Body) -> RequestVerdict {
      let shown = Options::load().shown;
      if shown != Shown::Address {
         for message in body.messages() {
            if let Some(text) = message.content().and_then(|text| linked(&text, shown)) {
               let _ = message.set_content(&text);
            }
         }
      }
      RequestVerdict::Keep
   }
}
