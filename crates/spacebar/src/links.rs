//! Fresh links for Spacebar attachments.
//!
//! Spacebar signs attachment links for a short time (rory: 15 minutes) and
//! writes their expiry in milliseconds where Discord writes seconds, so
//! Phoenix reads them as never expiring. Messages it saved or kept from
//! earlier then load images and file previews from links that stopped
//! working, and the CDN answers 404. A request for an expired link goes out
//! with the newest link seen for that file instead, or waits for the server
//! to sign it again.

use std::{
   collections::HashMap,
   panic,
   sync::{
      LazyLock,
      Mutex,
      PoisonError,
      mpsc::{
         self,
         Sender,
      },
   },
   task::Waker,
   thread,
   time::{
      Duration,
      Instant,
      SystemTime,
      UNIX_EPOCH,
   },
};

use crate::servers::{
   self,
   Identity,
   Kind,
   Server,
};

/// A link this close to expiring counts as expired, so its file still loads.
const MARGIN_MS: u64 = 30_000;
/// The most files whose link is kept.
const MOST: usize = 4096;
/// How long a refresh waits for more links to ask about at once.
const GATHER: Duration = Duration::from_millis(100);
/// How long a file the server didn't sign again is left alone.
const ASK_AGAIN: Duration = Duration::from_secs(30);
const SIGNATURE: [&str; 3] = ["ex", "is", "hm"];

/// The newest signed link of each file, by its address without the query.
static LINKS: LazyLock<Mutex<HashMap<String, (String, u64)>>> = LazyLock::new(Mutex::default);
/// Files asked about, and the requests waiting for them.
static ASKED: LazyLock<Mutex<HashMap<String, Ask>>> = LazyLock::new(Mutex::default);
static REFRESHER: LazyLock<Option<Mutex<Sender<String>>>> = LazyLock::new(|| {
   let (sender, receiver) = mpsc::channel::<String>();
   thread::Builder::new()
      .name("sunbird-attachment-links".to_owned())
      .spawn(move || {
         while let Ok(first) = receiver.recv() {
            let mut files = vec![first];
            let until = Instant::now() + GATHER;
            while let Some(left) = until.checked_duration_since(Instant::now()) {
               match receiver.recv_timeout(left) {
                  Ok(file) => files.push(file),
                  Err(_) => break,
               }
            }
            // Requests wait until this ends, so a panic must not skip it.
            let _ = panic::catch_unwind(|| refresh(&files));
            finished(&files);
         }
      })
      .map_err(|err| log::warn!("attachment links: {err}"))
      .ok()?;
   Some(Mutex::new(sender))
});

struct Ask {
   at:      Instant,
   done:    bool,
   waiting: Vec<Waker>,
}

fn now_ms() -> u64 {
   SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .map_or(0, |since| u64::try_from(since.as_millis()).unwrap_or(u64::MAX))
}

fn param<'a>(query: &'a str, name: &str) -> Option<&'a str> {
   query.split('&').find_map(|pair| {
      let (key, value) = pair.split_once('=')?;
      (key == name).then_some(value)
   })
}

/// When a link's signature runs out, in milliseconds. Discord writes seconds
/// and Spacebar milliseconds, which take 11 hex digits from 1973 on.
fn expiry(query: &str) -> Option<u64> {
   let hex = param(query, "ex")?;
   let value = u64::from_str_radix(hex, 16).ok()?;
   Some(if hex.len() >= 11 {
      value
   } else {
      value.saturating_mul(1000)
   })
}

/// The hosts of a server's CDN, with their ports.
fn cdn_hosts(server: &Server) -> impl Iterator<Item = &str> {
   [&server.cdn, &server.media]
      .into_iter()
      .flatten()
      .filter_map(|url| url.split_once("://")?.1.split('/').next())
}

/// The server whose CDN is `host`.
pub(crate) fn server_of(host: &str) -> Option<Server> {
   let routes = servers::routes();
   routes
      .servers()
      .map(|(_, server)| server)
      .find(|server| cdn_hosts(server).any(|cdn| cdn == host))
      .cloned()
}

/// A signed attachment link on a Spacebar server's CDN, split into the
/// file's address and the query.
fn signed(url: &str) -> Option<(&str, &str)> {
   if !url.contains("/attachments/") || !url.contains("hm=") {
      return None;
   }
   let (file, query) = url.split_once('?')?;
   let (scheme, rest) = file.split_once("://")?;
   let (host, path) = rest.split_once('/')?;
   (matches!(scheme, "http" | "https") && path.starts_with("attachments/") && param(query, "hm").is_some() && server_of(host).is_some())
      .then_some((file, query))
}

/// An expired signed link, split like [`signed`].
fn expired(url: &str) -> Option<(&str, &str)> {
   let (file, query) = signed(url)?;
   expiry(query)
      .is_none_or(|expires| expires <= now_ms() + MARGIN_MS)
      .then_some((file, query))
}

/// The newest kept link of `file`, while it still works.
fn kept(file: &str) -> Option<String> {
   let limit = now_ms() + MARGIN_MS;
   LINKS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .get(file)
      .filter(|&&(_, expires)| expires > limit)
      .map(|(kept, _)| kept.clone())
}

/// Keeps the signed attachment links in a Spacebar answer.
pub fn remember(body: &[u8]) {
   const START: &[u8] = b"\"http";
   if !body.windows(13).any(|window| window == b"/attachments/") {
      return;
   }
   let now = now_ms();
   let mut found = Vec::new();
   let mut at = 0;
   while let Some(hit) = body[at..].windows(START.len()).position(|window| window == START) {
      let start = at + hit + 1;
      let len = body[start..].iter().position(|&byte| byte == b'"').unwrap_or(0);
      at = start + len;
      let Ok(text) = std::str::from_utf8(&body[start..at]) else {
         continue;
      };
      let url = text.replace("\\/", "/").replace("\\u0026", "&");
      let Some((file, query)) = signed(&url) else {
         continue;
      };
      if let Some(expires) = expiry(query).filter(|&expires| expires > now) {
         found.push((file.to_owned(), url.clone(), expires));
      }
   }
   let mut links = LINKS.lock().unwrap_or_else(PoisonError::into_inner);
   for (file, url, expires) in found {
      if links.get(&file).is_none_or(|&(_, kept)| kept < expires) {
         links.insert(file, (url, expires));
      }
   }
   if links.len() > MOST {
      links.retain(|_, &mut (_, expires)| expires > now);
      if links.len() > MOST {
         links.clear();
      }
   }
}

/// A working link in place of an expired `url`, keeping the options Phoenix
/// added to it.
#[must_use]
pub fn fresh(url: &str) -> Option<String> {
   let (file, query) = expired(url)?;
   let extra = query
      .split('&')
      .filter(|pair| !SIGNATURE.contains(&pair.split('=').next().unwrap_or(pair)))
      .fold(String::new(), |extra, pair| extra + "&" + pair);
   Some(kept(file)? + &extra)
}

/// The file a request for an expired `url` waits for, once its server is
/// asked to sign it again. `None` when a working link is kept, or the server
/// was asked lately and didn't sign it.
#[must_use]
pub fn wait_for(url: &str) -> Option<String> {
   let (file, _) = expired(url)?;
   if kept(file).is_some() {
      return None;
   }
   {
      let mut asked = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
      match asked.get(file) {
         Some(ask) if !ask.done => return Some(file.to_owned()),
         Some(ask) if ask.at.elapsed() < ASK_AGAIN => return None,
         _ => {},
      }
      asked.retain(|_, ask| !ask.done || ask.at.elapsed() < ASK_AGAIN);
      asked.insert(
         file.to_owned(),
         Ask {
            at:      Instant::now(),
            done:    false,
            waiting: Vec::new(),
         },
      );
   }
   let sent = REFRESHER.as_ref().is_some_and(|sender| {
      sender
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .send(file.to_owned())
         .is_ok()
   });
   if !sent {
      finished(&[file.to_owned()]);
      return None;
   }
   Some(file.to_owned())
}

/// Whether a request waiting for `file` can go, else `waker` wakes it once
/// it can.
#[must_use]
pub fn ready(file: &str, waker: &Waker) -> bool {
   if kept(file).is_some() {
      return true;
   }
   let mut asked = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
   let Some(ask) = asked
      .get_mut(file)
      .filter(|ask| !ask.done)
   else {
      return true;
   };
   if !ask.waiting.iter().any(|known| known.will_wake(waker)) {
      ask.waiting.push(waker.clone());
   }
   drop(asked);
   false
}

/// Whether `text` is nothing but a picked GIF or video on a server's CDN whose
/// link runs out. Discord uploads what other people send, and so does this.
#[must_use]
pub fn is_lone(text: &str) -> bool {
   const KINDS: [&str; 4] = [".gif", ".webp", ".mp4", ".webm"];
   !text.contains(char::is_whitespace)
      && signed(text).is_some_and(|(file, _)| {
         let file = file.to_ascii_lowercase();
         KINDS.iter().any(|kind| file.ends_with(kind))
      })
}

/// A link to `url`'s file that works and gives the file as it was sent. Asks
/// its server when there is none yet, which takes a moment.
#[must_use]
pub fn working(url: &str) -> Option<String> {
   const PATIENCE: Duration = Duration::from_secs(10);
   let begun = Instant::now();
   if wait_for(url).is_some() {
      while asking(url) && begun.elapsed() < PATIENCE {
         thread::sleep(Duration::from_millis(50));
      }
   }
   let link = match expired(url) {
      Some((file, _)) => kept(file)?,
      None => url.to_owned(),
   };
   let (file, query) = signed(&link)?;
   let signature: Vec<&str> = query
      .split('&')
      .filter(|pair| SIGNATURE.contains(&pair.split('=').next().unwrap_or(pair)))
      .collect();
   Some(format!("{file}?{}", signature.join("&")))
}

/// Whether a server is being asked to sign `url` again.
#[must_use]
pub fn asking(url: &str) -> bool {
   let file = url.split('?').next().unwrap_or(url);
   ASKED
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .get(file)
      .is_some_and(|ask| !ask.done)
}

/// Marks `files` as answered and wakes the requests waiting for them.
fn finished(files: &[String]) {
   let mut wakers = Vec::new();
   {
      let mut asked = ASKED.lock().unwrap_or_else(PoisonError::into_inner);
      for file in files {
         if let Some(ask) = asked.get_mut(file) {
            ask.done = true;
            wakers.append(&mut ask.waiting);
         }
      }
   }
   for waker in wakers {
      waker.wake();
   }
}

#[derive(serde::Serialize)]
struct RefreshRequest<'a> {
   attachment_urls: &'a [String],
}

/// Has each file's server sign it again, as one of that server's accounts.
fn refresh(files: &[String]) {
   let mut by_host: HashMap<&str, Vec<String>> = HashMap::new();
   for file in files {
      if let Some(host) = file
         .split_once("://")
         .map(|(_, rest)| rest)
         .and_then(|rest| rest.split('/').next())
      {
         by_host.entry(host).or_default().push(file.clone());
      }
   }
   let Some(platform) = crate::host() else {
      return;
   };
   let routes = servers::routes();
   for (host, files) in by_host {
      let Some(server) = server_of(host) else {
         continue;
      };
      let holds = |credential: &str| {
         matches!(servers::identity(credential), Identity::Jwt(id)
            if routes.home(id).is_some_and(|own| own.api == server.api))
      };
      for chunk in files.chunks(50) {
         if server.kind == Kind::Fluxer {
            if let Some(answer) = crate::fluxer::signed_again(&server, chunk) {
               remember(&answer);
            }
            continue;
         }
         let Ok(body) = serde_json::to_vec(&RefreshRequest {
            attachment_urls: chunk,
         }) else {
            continue;
         };
         let url = format!("{}/attachments/refresh-urls", server.api);
         let headers = vec![("content-type".to_owned(), "application/json".to_owned())];
         match (platform.send_as)(&holds, "POST", &url, headers, body) {
            Ok(answer) if (200..300).contains(&answer.status) => {
               remember(&answer.body);
            },
            Ok(answer) => log::warn!("attachment links: {host} answered {}", answer.status),
            Err(err) => log::warn!("attachment links: {host}: {err}"),
         }
      }
   }
}

#[cfg(test)]
mod tests {
   use super::{
      expiry,
      param,
   };

   #[test]
   fn reads_both_expiry_units() {
      assert_eq!(expiry("ex=1a252827947&is=1a25274bda7"), Some(0x1a2_5282_7947));
      assert_eq!(expiry("ex=6b18723b&is=6b1720bb"), Some(0x6b18_723b * 1000));
      assert_eq!(expiry("is=1"), None);
      assert_eq!(param("a=1&hm=ff", "hm"), Some("ff"));
   }
}
