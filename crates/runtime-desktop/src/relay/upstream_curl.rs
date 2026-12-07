//! The server side of the relay through libcurl's websockets, so TLS,
//! certificates and the proxy are the system's, as for `fetch`. libcurl is
//! loaded with `dlopen` like there, and needs 7.86 or newer.

use std::{
   ffi::{CStr, CString, c_char, c_int, c_long, c_uint, c_void},
   io,
   ptr,
   sync::{Mutex, OnceLock, PoisonError},
};

use super::wire::Message;
use crate::fetch::curl::sym;

const LIBCURL: &CStr = c"libcurl.so.4";

const CURL_GLOBAL_DEFAULT: c_long = 3;
const CURLOPT_URL: c_int = 10_002;
const CURLOPT_USERAGENT: c_int = 10_018;
const CURLOPT_HTTPHEADER: c_int = 10_023;
const CURLOPT_NOSIGNAL: c_int = 99;
const CURLOPT_CONNECT_ONLY: c_int = 141;
const CURLOPT_CONNECTTIMEOUT_MS: c_int = 156;
const CURLOPT_PROTOCOLS_STR: c_int = 10_318;
const CURLINFO_ACTIVESOCKET: c_int = 0x0050_002C;

const CURLE_AGAIN: c_int = 81;

const CURLWS_TEXT: c_uint = 1;
const CURLWS_BINARY: c_uint = 2;
const CURLWS_CONT: c_uint = 4;
const CURLWS_CLOSE: c_uint = 8;
const CURLWS_PING: c_uint = 16;

const CONNECT_TIMEOUT_MS: c_long = 15_000;
const POLL_MS: c_int = 1000;
const CHUNK: usize = 64 << 10;
const LIMIT: usize = 32 << 20;

type Easy = *mut c_void;
type Slist = *mut c_void;

/// `struct curl_ws_frame`.
#[repr(C)]
struct Frame {
   age: c_int,
   flags: c_int,
   offset: i64,
   bytesleft: i64,
   len: usize,
}

struct Api {
   easy_init: unsafe extern "C" fn() -> Easy,
   easy_setopt: unsafe extern "C" fn(Easy, c_int, ...) -> c_int,
   easy_perform: unsafe extern "C" fn(Easy) -> c_int,
   easy_getinfo: unsafe extern "C" fn(Easy, c_int, ...) -> c_int,
   easy_cleanup: unsafe extern "C" fn(Easy),
   easy_strerror: unsafe extern "C" fn(c_int) -> *const c_char,
   slist_append: unsafe extern "C" fn(Slist, *const c_char) -> Slist,
   slist_free_all: unsafe extern "C" fn(Slist),
   ws_send: unsafe extern "C" fn(Easy, *const c_void, usize, *mut usize, i64, c_uint) -> c_int,
   ws_recv: unsafe extern "C" fn(Easy, *mut c_void, usize, *mut usize, *mut *const Frame) -> c_int,
}

fn api() -> io::Result<&'static Api> {
   static API: OnceLock<Option<Api>> = OnceLock::new();
   API.get_or_init(|| {
      // SAFETY: each symbol is read with its type from `curl/curl.h` and
      // `curl/websockets.h`, and libcurl stays loaded for the life of the
      // process.
      unsafe {
         let lib = libc::dlopen(LIBCURL.as_ptr(), libc::RTLD_NOW);
         if lib.is_null() {
            return None;
         }
         let global_init: unsafe extern "C" fn(c_long) -> c_int = sym(lib, c"curl_global_init")?;
         if global_init(CURL_GLOBAL_DEFAULT) != 0 {
            return None;
         }
         Some(Api {
            easy_init: sym(lib, c"curl_easy_init")?,
            easy_setopt: sym(lib, c"curl_easy_setopt")?,
            easy_perform: sym(lib, c"curl_easy_perform")?,
            easy_getinfo: sym(lib, c"curl_easy_getinfo")?,
            easy_cleanup: sym(lib, c"curl_easy_cleanup")?,
            easy_strerror: sym(lib, c"curl_easy_strerror")?,
            slist_append: sym(lib, c"curl_slist_append")?,
            slist_free_all: sym(lib, c"curl_slist_free_all")?,
            ws_send: sym(lib, c"curl_ws_send")?,
            ws_recv: sym(lib, c"curl_ws_recv")?,
         })
      }
   })
   .as_ref()
   .ok_or_else(|| io::Error::other("libcurl 7.86 or newer is not installed"))
}

impl Api {
   fn error(&self, code: c_int, context: &str) -> io::Error {
      // SAFETY: `curl_easy_strerror` returns a static NUL-terminated string.
      let text = unsafe { CStr::from_ptr((self.easy_strerror)(code)) };
      io::Error::other(format!("{context}: {}", text.to_string_lossy()))
   }
}

struct Inner {
   api: &'static Api,
   easy: Easy,
   headers: Slist,
}

impl Drop for Inner {
   fn drop(&mut self) {
      // SAFETY: `easy` is a live handle and `headers` null or a list built by
      // `curl_slist_append`, both owned here.
      unsafe {
         (self.api.easy_cleanup)(self.easy);
         (self.api.slist_free_all)(self.headers);
      }
   }
}

/// One websocket to a gateway. libcurl's handle is not thread safe, so each
/// call holds the lock, and waiting for the socket never does: the relay has
/// one thread sending and one receiving.
pub struct Socket {
   inner: Mutex<Inner>,
   fd: c_int,
}

// SAFETY: libcurl handles may move between threads when used by one at a time,
// which the lock sees to.
unsafe impl Send for Inner {}

fn cstring(text: &str, what: &str) -> io::Result<CString> {
   CString::new(text).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, format!("{what} has a NUL")))
}

impl Socket {
   pub fn connect(url: &str, headers: &[(String, String)]) -> io::Result<Self> {
      if !url.starts_with("wss://") && !url.starts_with("ws://") {
         return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a ws:// or wss:// URL",
         ));
      }
      let api = api()?;
      // SAFETY: `curl_easy_init` has no preconditions.
      let easy = unsafe { (api.easy_init)() };
      if easy.is_null() {
         return Err(io::Error::other("curl_easy_init failed"));
      }
      let mut inner = Inner {
         api,
         easy,
         headers: ptr::null_mut(),
      };
      for (name, value) in headers {
         if [name, value]
            .iter()
            .any(|part| part.contains(['\r', '\n', '\0']))
         {
            continue;
         }
         let line = cstring(&format!("{name}: {value}"), "a header")?;
         // SAFETY: `line` is NUL-terminated, and libcurl copies it.
         let list = unsafe { (api.slist_append)(inner.headers, line.as_ptr()) };
         if list.is_null() {
            return Err(io::Error::other("curl_slist_append failed"));
         }
         inner.headers = list;
      }
      let url = cstring(url, "the URL")?;
      let set = |option: c_int, value: *const c_void, context: &str| {
         // SAFETY: each option is given the type `curl_easy_setopt` documents
         // for it, and strings and the header list outlive the handle's use.
         let code = unsafe { (api.easy_setopt)(easy, option, value) };
         if code == 0 { Ok(()) } else { Err(api.error(code, context)) }
      };
      let long = |option: c_int, value: c_long, context: &str| {
         // SAFETY: as above, for the options that take a `long`.
         let code = unsafe { (api.easy_setopt)(easy, option, value) };
         if code == 0 { Ok(()) } else { Err(api.error(code, context)) }
      };
      set(CURLOPT_URL, url.as_ptr().cast(), "CURLOPT_URL")?;
      set(CURLOPT_PROTOCOLS_STR, c"ws,wss".as_ptr().cast(), "CURLOPT_PROTOCOLS_STR")?;
      set(CURLOPT_USERAGENT, c"Sunbird".as_ptr().cast(), "CURLOPT_USERAGENT")?;
      set(CURLOPT_HTTPHEADER, inner.headers.cast_const(), "CURLOPT_HTTPHEADER")?;
      long(CURLOPT_NOSIGNAL, 1, "CURLOPT_NOSIGNAL")?;
      long(CURLOPT_CONNECTTIMEOUT_MS, CONNECT_TIMEOUT_MS, "CURLOPT_CONNECTTIMEOUT_MS")?;
      long(CURLOPT_CONNECT_ONLY, 2, "CURLOPT_CONNECT_ONLY")?;
      // SAFETY: the handle is configured, and this is its only user.
      let code = unsafe { (api.easy_perform)(easy) };
      if code != 0 {
         return Err(api.error(code, "websocket upgrade"));
      }
      let mut fd: c_int = -1;
      // SAFETY: `CURLINFO_ACTIVESOCKET` writes a `curl_socket_t`, an int here.
      let code = unsafe { (api.easy_getinfo)(easy, CURLINFO_ACTIVESOCKET, &raw mut fd) };
      if code != 0 || fd < 0 {
         return Err(api.error(code, "CURLINFO_ACTIVESOCKET"));
      }
      Ok(Self {
         inner: Mutex::new(inner),
         fd,
      })
   }

   fn wait(&self, events: i16) -> io::Result<()> {
      let mut poll = libc::pollfd {
         fd: self.fd,
         events,
         revents: 0,
      };
      // SAFETY: `poll` is one valid `pollfd`.
      if unsafe { libc::poll(&raw mut poll, 1, POLL_MS) } < 0 {
         let err = io::Error::last_os_error();
         if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
         }
      }
      Ok(())
   }

   fn send_frame(&self, flags: c_uint, data: &[u8]) -> io::Result<()> {
      let mut done = 0;
      while done < data.len() || (data.is_empty() && done == 0) {
         let rest = &data[done..];
         let (code, sent) = {
            let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let mut sent = 0usize;
            // SAFETY: `rest` is valid for its length, and the handle is
            // locked.
            let code = unsafe {
               (inner.api.ws_send)(inner.easy, rest.as_ptr().cast(), rest.len(), &raw mut sent, 0, flags)
            };
            (code, sent)
         };
         done += sent;
         match code {
            0 if data.is_empty() => return Ok(()),
            0 => {},
            CURLE_AGAIN => self.wait(libc::POLLOUT)?,
            _ => return Err(api()?.error(code, "curl_ws_send")),
         }
      }
      Ok(())
   }

   pub fn send(&self, message: &Message) -> io::Result<()> {
      match message {
         Message::Text(data) => self.send_frame(CURLWS_TEXT, data),
         Message::Binary(data) => self.send_frame(CURLWS_BINARY, data),
         Message::Close(code, reason) => {
            self.shutdown(*code, reason);
            Ok(())
         },
      }
   }

   /// The next whole message from the server.
   pub fn receive(&self) -> io::Result<Message> {
      let mut data = Vec::new();
      let mut chunk = vec![0u8; CHUNK];
      let mut kind = 0;
      loop {
         let (code, got, flags, left) = {
            let inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            let mut got = 0usize;
            let mut meta: *const Frame = ptr::null();
            // SAFETY: `chunk` is writable for its length, the handle is
            // locked, and `meta` is read before the next call.
            let code = unsafe {
               (inner.api.ws_recv)(inner.easy, chunk.as_mut_ptr().cast(), chunk.len(), &raw mut got, &raw mut meta)
            };
            // SAFETY: on success `meta` points at the frame, valid until the
            // next call on the handle.
            let (flags, left) = unsafe { meta.as_ref() }
               .map_or((0, 0), |frame| (frame.flags.cast_unsigned(), frame.bytesleft));
            (code, got, flags, left)
         };
         match code {
            0 => {},
            CURLE_AGAIN => {
               self.wait(libc::POLLIN)?;
               continue;
            },
            _ => return Err(api()?.error(code, "curl_ws_recv")),
         }
         if flags & CURLWS_CLOSE != 0 {
            let payload = &chunk[..got];
            let status = payload
               .first_chunk::<2>()
               .map_or(1005, |code| u16::from_be_bytes(*code));
            return Ok(Message::Close(status, payload.get(2..).unwrap_or_default().to_vec()));
         }
         // Pings are answered by libcurl itself.
         if flags & CURLWS_PING != 0
            || (flags & (CURLWS_TEXT | CURLWS_BINARY) == 0 && flags & CURLWS_CONT == 0)
         {
            continue;
         }
         if kind == 0 {
            kind = flags & (CURLWS_TEXT | CURLWS_BINARY);
         }
         if data.len() + got > LIMIT {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "message too large"));
         }
         data.extend_from_slice(&chunk[..got]);
         if left == 0 && flags & CURLWS_CONT == 0 {
            return Ok(if kind == CURLWS_TEXT {
               Message::Text(data)
            } else {
               Message::Binary(data)
            });
         }
      }
   }

   /// Sends a close without waiting for the server's, which the receiving
   /// thread reads.
   pub fn shutdown(&self, code: u16, reason: &[u8]) {
      let code = if matches!(code, 1000 | 1001 | 3000..5000) {
         code
      } else {
         4000
      };
      let mut payload = code.to_be_bytes().to_vec();
      payload.extend_from_slice(&reason[..reason.len().min(123)]);
      if let Err(err) = self.send_frame(CURLWS_CLOSE, &payload) {
         log::debug!("relay: close upstream: {err}");
      }
   }
}
