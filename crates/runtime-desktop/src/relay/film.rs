//! Videos of other servers, which Phoenix loads in parts.
//!
//! Spacebar's file servers send the whole file whatever part is asked for, so
//! a video stopped where Phoenix went ahead or lost its connection. The relay
//! keeps such a video in a file and sends the parts out of it. A server that
//! sends parts itself is only passed on, with a link that still works.

use std::{
   collections::HashSet,
   fmt::Write as _,
   fs::{self, File, OpenOptions},
   io::{self, Write},
   net::TcpStream,
   path::{Path, PathBuf},
   sync::{
      Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError,
      atomic::{AtomicU64, Ordering},
   },
   thread,
   time::{Duration, Instant},
};

use phoenix_runtime::fetch::{Request, Response};

use super::media::{answer, base, refuses};

pub const PREFIX: &str = "/v/";
const KINDS: [&str; 5] = ["mp4", "m4v", "mov", "webm", "mkv"];
/// How long a part may take to come.
const PATIENCE: Duration = Duration::from_secs(30);
/// How long a video keeps loading after its last part was sent.
const IDLE: Duration = Duration::from_secs(20);
/// One this small loads to its end anyway.
const SMALL: u64 = 16 << 20;
/// How often a video is asked for again without any more of it coming.
const TRIES: u32 = 5;
/// What the kept videos may take on disk, and how many there are.
const ROOM: u64 = 1 << 30;
const MOST: usize = 24;

type Headers = Vec<(String, String)>;

fn lock<T>(held: &Mutex<T>) -> MutexGuard<'_, T> {
   held.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The host of `url`, with its port.
fn host_in(url: &str) -> &str {
   url.split_once("://").map_or("", |(_, rest)| host_of(rest))
}

/// Whether the file at `rest`, an address without its scheme, is a video.
pub fn is_video(rest: &str) -> bool {
   let path = rest.split(['?', '#']).next().unwrap_or(rest);
   path.rsplit_once('.').is_some_and(|(_, kind)| KINDS.iter().any(|known| kind.eq_ignore_ascii_case(known)))
}

/// `url` as the relay's own addresses have it: its scheme as a folder.
pub fn as_path(url: &str) -> Option<String> {
   let (scheme, rest) = url.split_once("://")?;
   matches!(scheme, "http" | "https").then(|| format!("{scheme}/{rest}"))
}

/// The address behind [`as_path`]'s, when its host is another server's.
pub fn address(path: &str) -> Option<String> {
   let (scheme, rest) = path.split_once('/')?;
   (matches!(scheme, "http" | "https") && is_theirs(host_of(rest))).then(|| format!("{scheme}://{rest}"))
}

fn host_of(rest: &str) -> &str {
   rest.split(['/', '?']).next().unwrap_or_default()
}

fn is_theirs(host: &str) -> bool {
   refuses(host) || phoenix_spacebar::media::serves_media(host)
}

/// The video at `url` through the relay, when it is on another server.
pub fn route(url: &str) -> Option<String> {
   let (_, rest) = url.split_once("://")?;
   if !is_theirs(host_of(rest)) {
      return None;
   }
   Some(format!("{}{PREFIX}{}", base()?, as_path(url)?))
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
   headers.iter().find(|(held, _)| held.eq_ignore_ascii_case(name)).map(|(_, value)| value.as_str())
}

/// The bytes a `Range` header asks for out of `total`, as first and last.
/// `None` when there are none like that.
fn part_of(range: &str, total: u64) -> Option<(u64, u64)> {
   let (first, last) = range.trim().strip_prefix("bytes=")?.split(',').next()?.trim().split_once('-')?;
   let end = total.checked_sub(1)?;
   if first.is_empty() {
      let count: u64 = last.parse().ok()?;
      return (count > 0).then(|| (total.saturating_sub(count), end));
   }
   let first = first.parse().ok()?;
   let last = if last.is_empty() { end } else { last.parse::<u64>().ok()?.min(end) };
   (first <= last).then_some((first, last))
}

/// A video on its way into a file.
pub struct Film {
   /// Its address without the signature, which changes.
   name:    String,
   url:     String,
   headers: Headers,
   path:    PathBuf,
   file:    File,
   state:   Mutex<State>,
   moved:   Condvar,
}

struct State {
   /// 0 before the server answered.
   status:  i32,
   kind:    String,
   total:   Option<u64>,
   /// How much of its start is in the file.
   got:     u64,
   loading: bool,
   /// When a part was last wanted.
   wanted:  Instant,
}

impl State {
   fn all(&self) -> bool {
      self.total == Some(self.got)
   }
}

impl Drop for Film {
   fn drop(&mut self) {
      let _ = fs::remove_file(&self.path);
   }
}

static FILMS: Mutex<Vec<Arc<Film>>> = Mutex::new(Vec::new());
/// Hosts that only send whole files.
static WHOLE: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// Where the videos are kept, emptied of the last run's.
fn folder() -> io::Result<&'static Path> {
   static FOLDER: OnceLock<PathBuf> = OnceLock::new();
   let folder = FOLDER.get_or_init(|| {
      let folder = crate::endpoints::data_dir().join("sunbird").join("cache").join("videos");
      let _ = fs::remove_dir_all(&folder);
      folder
   });
   fs::create_dir_all(folder)?;
   Ok(folder)
}

/// The kept video at `url`, when all of it is there.
fn kept(url: &str) -> Option<Arc<Film>> {
   let name = url.split('?').next().unwrap_or(url);
   lock(&FILMS).iter().find(|film| film.name == name && lock(&film.state).all()).cloned()
}

/// The kept video at `url`, or a new one that nothing was loaded of.
pub fn get(url: &str, headers: &Headers) -> io::Result<Arc<Film>> {
   static NEXT: AtomicU64 = AtomicU64::new(0);
   let name = url.split('?').next().unwrap_or(url);
   let mut films = lock(&FILMS);
   // one that its server didn't send is asked for anew
   films.retain(|film| film.name != name || matches!(lock(&film.state).status, 0 | 200));
   if let Some(at) = films.iter().position(|film| film.name == name) {
      let film = films.remove(at);
      films.push(Arc::clone(&film));
      return Ok(film);
   }
   let kind = name.rsplit_once('.').map(|(_, kind)| kind.to_ascii_lowercase());
   let kind = kind.filter(|kind| KINDS.contains(&kind.as_str())).unwrap_or_else(|| "mp4".to_owned());
   let path = folder()?.join(format!("{}.{kind}", NEXT.fetch_add(1, Ordering::Relaxed)));
   let film = Arc::new(Film {
      name: name.to_owned(),
      url: url.to_owned(),
      headers: headers.clone(),
      file: OpenOptions::new().read(true).write(true).create_new(true).open(&path)?,
      path,
      state: Mutex::new(State {
         status:  0,
         kind:    String::new(),
         total:   None,
         got:     0,
         loading: false,
         wanted:  Instant::now(),
      }),
      moved: Condvar::new(),
   });
   films.push(Arc::clone(&film));
   make_room(&mut films);
   drop(films);
   Ok(film)
}

/// Forgets the oldest videos when there are too many.
fn make_room(films: &mut Vec<Arc<Film>>) {
   let size = |film: &Arc<Film>| lock(&film.state).got;
   let mut room = films.iter().map(size).sum::<u64>();
   let mut count = films.len();
   films.retain(|film| {
      // not one that somebody holds
      let goes = (room > ROOM || count > MOST) && Arc::strong_count(film) == 1;
      if goes {
         room -= size(film);
         count -= 1;
      }
      !goes
   });
}

#[cfg(windows)]
fn write_at(file: &File, mut bytes: &[u8], mut at: u64) -> io::Result<()> {
   use std::os::windows::fs::FileExt;
   while !bytes.is_empty() {
      let wrote = file.seek_write(bytes, at)?;
      if wrote == 0 {
         return Err(io::ErrorKind::WriteZero.into());
      }
      bytes = &bytes[wrote..];
      at += wrote as u64;
   }
   Ok(())
}

#[cfg(windows)]
fn read_at(file: &File, into: &mut [u8], at: u64) -> io::Result<usize> {
   std::os::windows::fs::FileExt::seek_read(file, into, at)
}

#[cfg(unix)]
fn write_at(file: &File, bytes: &[u8], at: u64) -> io::Result<()> {
   std::os::unix::fs::FileExt::write_all_at(file, bytes, at)
}

#[cfg(unix)]
fn read_at(file: &File, into: &mut [u8], at: u64) -> io::Result<usize> {
   std::os::unix::fs::FileExt::read_at(file, into, at)
}

impl Film {
   pub fn path(&self) -> &Path {
      &self.path
   }

   pub fn is_whole(&self) -> bool {
      lock(&self.state).all()
   }

   /// Has it load on, when it isn't.
   fn load(self: &Arc<Self>, state: &mut State) {
      state.wanted = Instant::now();
      if state.loading || state.all() {
         return;
      }
      state.loading = true;
      let film = Arc::clone(self);
      let spawned = thread::Builder::new().name("sunbird-video".to_owned()).spawn(move || {
         film.fill();
         lock(&film.state).loading = false;
         film.moved.notify_all();
      });
      if let Err(err) = spawned {
         log::warn!("videos: {err}");
         state.loading = false;
      }
   }

   fn fill(&self) {
      let mut tries = 0;
      let mut had = lock(&self.state).got;
      while tries < TRIES {
         let ended = self.ask();
         let (all, refused, got) = {
            let state = lock(&self.state);
            (state.all(), !matches!(state.status, 0 | 200), state.got)
         };
         match ended {
            _ if all || refused => return,
            // nobody wants more of it now
            Ok(true) => return,
            Ok(false) => {},
            Err(err) => log::info!("videos: broke off after {} KB: {err}", got >> 10),
         }
         tries = if got > had { 0 } else { tries + 1 };
         had = got;
         thread::sleep(Duration::from_millis(250 << tries));
      }
   }

   /// Asks its server for what is missing. `true` when it stopped by itself.
   fn ask(&self) -> Result<bool, String> {
      let from = lock(&self.state).got;
      let mut headers = self.headers.clone();
      if from > 0 {
         headers.push(("Range".to_owned(), format!("bytes={from}-")));
      }
      let request = Request {
         url: phoenix_spacebar::links::working(&self.url).unwrap_or_else(|| self.url.clone()),
         method: "GET".to_owned(),
         headers,
         body: None,
         follow_redirects: true,
      };
      // where the next piece belongs, once the answer said where it starts
      let mut at = None;
      let mut stopped = false;
      let mut failed = None;
      let answer = crate::fetch::stream(&request, &mut |answer, piece| {
         let start = match at {
            Some(at) => at,
            None => match self.begins(answer, from) {
               Some(start) => start,
               None => return false,
            },
         };
         at = Some(start + piece.len() as u64);
         match self.keep(start, piece) {
            Ok(more) => {
               stopped = !more;
               more
            },
            Err(err) => {
               failed = Some(err.to_string());
               false
            },
         }
      });
      if let Some(err) = failed {
         return Err(err);
      }
      let answer = answer.map_err(|err| err.to_string())?;
      if at.is_none() {
         // an answer without a body, or not the video
         self.begins(&answer, from);
      } else if !stopped {
         let mut state = lock(&self.state);
         if state.total.is_none() {
            state.total = Some(state.got);
         }
      }
      self.moved.notify_all();
      Ok(stopped)
   }

   /// Notes what `answer` says of the video, and where its body starts in it.
   fn begins(&self, answer: &Response, from: u64) -> Option<u64> {
      let length = |name| header(&answer.headers, name);
      let (start, total) = match answer.status {
         200 => (0, length("content-length").and_then(|length| length.parse().ok())),
         206 => (from, length("content-range").and_then(|range| range.rsplit_once('/')?.1.parse().ok())),
         status => {
            let mut state = lock(&self.state);
            if state.got == 0 {
               state.status = status;
            }
            drop(state);
            return None;
         },
      };
      let mut state = lock(&self.state);
      if state.status != 200 {
         state.status = 200;
         length("content-type").unwrap_or("video/mp4").clone_into(&mut state.kind);
         state.total = total;
         if let Some(total) = total {
            // whole from the start, so a player that reads the file believes it
            let _ = self.file.set_len(total);
         }
         drop(state);
         self.moved.notify_all();
      }
      Some(start)
   }

   /// Saves `piece`, which belongs at `start`, and says whether to go on.
   fn keep(&self, start: u64, piece: &[u8]) -> io::Result<bool> {
      let got = lock(&self.state).got;
      let have = usize::try_from(got.saturating_sub(start)).unwrap_or(usize::MAX);
      if let Some(new) = piece.get(have..).filter(|new| !new.is_empty()) {
         write_at(&self.file, new, got)?;
         lock(&self.state).got = got + new.len() as u64;
         self.moved.notify_all();
      }
      let state = lock(&self.state);
      Ok(state.total.is_some_and(|total| total <= SMALL) || state.wanted.elapsed() < IDLE)
   }

   /// Waits until `enough` says so, for as long as something still comes.
   #[expect(clippy::significant_drop_tightening, reason = "the wait takes the lock and gives it back")]
   pub fn wait(self: &Arc<Self>, mut enough: impl FnMut(i32, u64, Option<u64>) -> bool) -> bool {
      let mut state = lock(&self.state);
      let mut had = (state.status, state.got);
      let mut since = Instant::now();
      loop {
         if enough(state.status, state.got, state.total) {
            return true;
         }
         if !matches!(state.status, 0 | 200) || since.elapsed() > PATIENCE {
            return false;
         }
         self.load(&mut state);
         state = self.moved.wait_timeout(state, Duration::from_secs(1)).unwrap_or_else(PoisonError::into_inner).0;
         if state.all() && !enough(state.status, state.got, state.total) {
            return false;
         }
         if had != (state.status, state.got) {
            had = (state.status, state.got);
            since = Instant::now();
         }
      }
   }

   /// Reads what is there of the start, up to `most` bytes.
   pub fn start(&self, most: usize) -> Vec<u8> {
      let got = lock(&self.state).got;
      let mut start = vec![0; usize::try_from(got).unwrap_or(most).min(most)];
      let read = read_at(&self.file, &mut start, 0).unwrap_or(0);
      start.truncate(read);
      start
   }

   fn send(self: &Arc<Self>, stream: &mut TcpStream, range: Option<&str>, head: bool) -> io::Result<()> {
      if !self.wait(|status, got, total| status == 200 && (total.is_some() || got > 0) || !matches!(status, 0 | 200)) {
         return answer(stream, 504, "text/plain", b"");
      }
      // one without a length is known when it is whole
      self.wait(|_, _, total| total.is_some());
      let (status, kind, total) = {
         let state = lock(&self.state);
         (state.status, state.kind.replace(['\r', '\n'], ""), state.total)
      };
      let (200, Some(total)) = (status, total) else {
         return answer(stream, u16::try_from(status).unwrap_or(502), "text/plain", b"");
      };
      let part = range.map(|range| part_of(range, total));
      let (first, last) = match part {
         Some(Some(part)) => part,
         Some(None) => {
            return write!(
               stream,
               "HTTP/1.1 416 Relayed\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
         },
         None => (0, total.saturating_sub(1)),
      };
      let length = if total == 0 { 0 } else { last + 1 - first };
      let status = if range.is_some() { 206 } else { 200 };
      let mut says = format!(
         "HTTP/1.1 {status} Relayed\r\nContent-Type: {kind}\r\nAccept-Ranges: bytes\r\nContent-Length: {length}\r\n"
      );
      if range.is_some() {
         let _ = write!(says, "Content-Range: bytes {first}-{last}/{total}\r\n");
      }
      stream.write_all((says + "Connection: close\r\n\r\n").as_bytes())?;
      if head {
         return Ok(());
      }
      let mut at = first;
      let mut piece = vec![0; 64 << 10];
      while at < first + length {
         if !self.wait(|_, got, _| got > at) {
            return Err(io::Error::other("the video stopped coming"));
         }
         let have = {
            let mut state = lock(&self.state);
            state.wanted = Instant::now();
            state.got
         };
         let left = have.min(first + length) - at;
         let count = usize::try_from(left).unwrap_or(usize::MAX).min(piece.len());
         let read = read_at(&self.file, &mut piece[..count], at)?;
         if read == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
         }
         stream.write_all(&piece[..read])?;
         at += read as u64;
      }
      stream.flush()
   }
}

/// How a server took a request for a part.
enum Passed {
   /// The answer went to Phoenix.
   On,
   /// It started on the whole file, which was left.
   Whole,
}

/// Has the server send the part itself.
fn pass_on(stream: &mut TcpStream, url: &str, headers: &Headers, range: Option<&str>) -> io::Result<Passed> {
   let mut headers = headers.clone();
   headers.push(("Range".to_owned(), range.unwrap_or("bytes=0-").to_owned()));
   let request = Request {
      url: phoenix_spacebar::links::working(url).unwrap_or_else(|| url.to_owned()),
      method: "GET".to_owned(),
      headers,
      body: None,
      follow_redirects: true,
   };
   let mut whole = false;
   let mut wrote = None;
   let answered = crate::fetch::stream(&request, &mut |answer, piece| {
      whole = answer.status == 200;
      if whole {
         return false;
      }
      let sent = if wrote.is_none() { opening(stream, answer, range.is_some()) } else { Ok(()) };
      let sent = sent.and_then(|()| stream.write_all(piece));
      let goes = sent.is_ok();
      wrote = Some(sent);
      goes
   });
   if whole {
      return Ok(Passed::Whole);
   }
   match (wrote, answered) {
      (Some(wrote), _) => wrote.map(|()| Passed::On),
      (None, Ok(answered)) => opening(stream, &answered, range.is_some()).map(|()| Passed::On),
      (None, Err(err)) => {
         log::warn!("videos: {err}");
         answer(stream, 502, "text/plain", b"").map(|()| Passed::On)
      },
   }
}

/// What comes ahead of the body of `answer`.
fn opening(stream: &mut TcpStream, answer: &Response, asked: bool) -> io::Result<()> {
   // one that didn't ask for a part gets all of it as if it was
   let status = if answer.status == 206 && !asked { 200 } else { answer.status };
   let mut says = format!("HTTP/1.1 {status} Relayed\r\n");
   for name in ["Content-Type", "Content-Length", "Content-Range", "Accept-Ranges"] {
      if let Some(value) = header(&answer.headers, name).filter(|_| asked || name != "Content-Range") {
         let _ = write!(says, "{name}: {value}\r\n");
      }
   }
   stream.write_all((says + "Connection: close\r\n\r\n").as_bytes())
}

/// Answers a request for the video at `target`, [`as_path`]'s, or the `range`
/// of it.
pub fn serve(stream: &mut TcpStream, target: &str, sent: Headers, range: Option<&str>, head: bool) -> io::Result<()> {
   let Some(url) = address(target) else {
      return answer(stream, 403, "text/plain", b"");
   };
   let headers = headers_for(&url, sent);
   let host = host_in(&url);
   if let Some(film) = kept(&url) {
      return film.send(stream, range, head);
   }
   let whole = lock(&WHOLE).get_or_insert_default().contains(host);
   if !whole {
      match pass_on(stream, &url, &headers, range)? {
         Passed::On => return Ok(()),
         Passed::Whole => {
            log::info!("videos: {host} only sends whole files");
            lock(&WHOLE).get_or_insert_default().insert(host.to_owned());
         },
      }
   }
   get(&url, &headers)?.send(stream, range, head)
}

/// What to ask for `url` with. Spacebar can tie a link to who asked for it.
pub fn headers_for(url: &str, sent: Headers) -> Headers {
   if refuses(host_in(url)) {
      vec![("User-Agent".to_owned(), phoenix_spacebar::fluxer::agent())]
   } else {
      sent
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn tells_videos_by_their_end() {
      assert!(is_video("a.b/attachments/1/2/Clip.MP4?ex=1&hm=2"));
      assert!(is_video("a.b/x.webm"));
      assert!(!is_video("a.b/x.png?y=.mp4"));
      assert!(!is_video("a.mp4.b/x"));
   }

   #[test]
   fn reads_the_part_that_is_asked_for() {
      assert_eq!(part_of("bytes=0-", 10), Some((0, 9)));
      assert_eq!(part_of("bytes=4-6", 10), Some((4, 6)));
      assert_eq!(part_of("bytes=4-60", 10), Some((4, 9)));
      assert_eq!(part_of("bytes=-3", 10), Some((7, 9)));
      assert_eq!(part_of("bytes=-30", 10), Some((0, 9)));
      for none in ["bytes=10-", "bytes=6-4", "bytes=-0", "bytes=a-", "items=0-1", "bytes=0"] {
         assert_eq!(part_of(none, 10), None, "{none}");
      }
      assert_eq!(part_of("bytes=0-", 0), None);
   }

   #[test]
   fn keeps_the_scheme_in_the_path() {
      assert_eq!(as_path("https://a.b/c.mp4?x=1").as_deref(), Some("https/a.b/c.mp4?x=1"));
      assert_eq!(as_path("ftp://a.b/c.mp4"), None);
      assert_eq!(address("https/unknown.test/c.mp4"), None);
   }
}
