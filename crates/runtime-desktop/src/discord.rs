//! Desktop Discord HTTP transport and request/response interception.
//!
//! Desktop Phoenix routes all Discord REST traffic through
//! `libdiscord/crates/http`'s `dyn Transport` (`ReqwestTransport::send(&self,
//! req) -> Pin<Box<dyn Future>>`). [`install`] locates `Transport::send` and
//! the `SendFuture::poll` vtable slots (build-independently via
//! [`http::http_transport`]). The API client calls `send` directly, so
//! `send` gets an inline jump to its detour with a trampoline back, and the
//! poll slots are swapped with [`Image::swap_words`].
//!
//! Captured session headers stay in memory only and `authorization` is never
//! logged or persisted. Plugin requests go out through the same transport
//! ([`outgoing`]).

use std::{
   borrow::Cow,
   collections::HashMap,
   ffi::c_void,
   panic::{
      self,
      AssertUnwindSafe,
   },
   ptr,
   slice,
   str,
   sync::{
      Arc,
      LazyLock,
      Mutex,
      Once,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicPtr,
         Ordering,
      },
   },
};

use phoenix_hook::image::Image;
use phoenix_runtime::{
   console::url_encoded,
   discord::{
      AUTHORIZE_TIMEOUT,
      Account,
      Authorization,
      DiscordError,
      Observed,
      RequestAction,
      api_path,
      hook_response,
      log_response_headers,
      observe_request,
      run_response_hooks,
      session_request,
      take_response,
      track_response,
      watch_logged,
      watch_response,
   },
   fetch::Response,
};
use phoenix_spacebar::{
   answers::{
      self,
      Coming,
   },
   spoilers::{
      self,
      Covering,
   },
};
use phoenix_sigs::locate::http;
use serde::Deserialize;

mod outgoing;
mod uploads;

use crate::{
   clients,
   modal::{
      self,
      ChoiceOption,
      ModalSection,
   },
};

/// Standard HTTP/1.x `http::header::StandardHeader` names in discriminant
/// order (`0..=80`), matching `Discord.exe`'s compiled `http` crate.
const STANDARD_HEADERS: [&str; 81] = [
   "accept",
   "accept-charset",
   "accept-encoding",
   "accept-language",
   "accept-ranges",
   "access-control-allow-credentials",
   "access-control-allow-headers",
   "access-control-allow-methods",
   "access-control-allow-origin",
   "access-control-expose-headers",
   "access-control-max-age",
   "access-control-request-headers",
   "access-control-request-method",
   "age",
   "allow",
   "alt-svc",
   "authorization",
   "cache-control",
   "cache-status",
   "cdn-cache-control",
   "connection",
   "content-disposition",
   "content-encoding",
   "content-language",
   "content-length",
   "content-location",
   "content-range",
   "content-security-policy",
   "content-security-policy-report-only",
   "content-type",
   "cookie",
   "dnt",
   "date",
   "etag",
   "expect",
   "expires",
   "forwarded",
   "from",
   "host",
   "if-match",
   "if-modified-since",
   "if-none-match",
   "if-range",
   "if-unmodified-since",
   "last-modified",
   "link",
   "location",
   "max-forwards",
   "origin",
   "pragma",
   "proxy-authenticate",
   "proxy-authorization",
   "public-key-pins",
   "public-key-pins-report-only",
   "range",
   "referer",
   "referrer-policy",
   "refresh",
   "retry-after",
   "sec-websocket-accept",
   "sec-websocket-extensions",
   "sec-websocket-key",
   "sec-websocket-protocol",
   "sec-websocket-version",
   "server",
   "set-cookie",
   "strict-transport-security",
   "te",
   "trailer",
   "transfer-encoding",
   "user-agent",
   "upgrade",
   "upgrade-insecure-requests",
   "vary",
   "via",
   "warning",
   "www-authenticate",
   "x-content-type-options",
   "x-dns-prefetch-control",
   "x-frame-options",
   "x-xss-protection",
];

const STANDARD_METHODS: [&str; 10] = [
   "OPTIONS", "GET", "POST", "PUT", "DELETE", "HEAD", "TRACE", "CONNECT", "PATCH", "QUERY",
];

// ---------------------------------------------------------------------------
// ABI mirror of Desktop Phoenix's `libdiscord/crates/http` transport types
// (verified against Windows x86_64 `Discord.exe`). These are Rust layouts, so
// the same rustc and crates lay them out alike on Linux x86_64.
// ---------------------------------------------------------------------------

#[repr(C)]
pub struct RawVec {
   pub cap: usize,
   pub ptr: *mut u8,
   pub len: usize,
}

#[repr(C)]
struct RawBytesVtable {
   clone:     unsafe extern "C" fn(&AtomicPtr<()>, *const u8, usize) -> RawBytes,
   to_vec:    unsafe extern "C" fn(*mut (), *const u8, usize) -> RawVec,
   to_mut:    unsafe extern "C" fn(*mut (), *const u8, usize) -> RawBytesMut,
   is_unique: unsafe extern "C" fn(&AtomicPtr<()>) -> bool,
   drop:      unsafe extern "C" fn(*mut (), *const u8, usize),
}

#[repr(C)]
struct RawBytes {
   vtable: *const RawBytesVtable,
   ptr:    *const u8,
   len:    usize,
   data:   AtomicPtr<()>,
}

/// `http::header::map::Bucket<HeaderValue>`.
#[repr(C)]
struct RawHeaderBucket {
   /// `Option<Links>`, 0 for a name with one value.
   tag:       u64,
   links:     [u64; 2],
   value:     RawBytes,
   /// `HeaderValue::is_sensitive` in the low byte.
   sensitive: u64,
   /// `Custom(Bytes)`, or a null vtable with the `StandardHeader` index as its pointer.
   name:      RawBytes,
   /// The `u16` hash.
   hash:      u64,
}
const _: () = assert!(size_of::<RawHeaderBucket>() == 0x68);

/// `http::HeaderMap` in the field order Discord's build uses.
#[repr(C)]
struct RawHeaderMap {
   /// `Danger`, 0 while green.
   danger:      [u64; 3],
   entries_cap: usize,
   entries_ptr: *const RawHeaderBucket,
   entries_len: usize,
   extra_cap:   usize,
   extra_ptr:   *const u8,
   extra_len:   usize,
   /// `Box<[Pos]>`, each a `u16` index then a `u16` hash.
   indices_ptr: *const u32,
   indices_len: usize,
   /// The `u16` mask.
   mask:        u64,
}

#[repr(C)]
struct RawBody {
   tag:   u64,
   bytes: RawBytes,
   _rest: [u64; 2],
}

#[repr(C)]
struct RawMethod {
   bytes: [u8; 24],
}

const _: () = assert!(
   size_of::<RawHeaderMap>() == http::HEADER_MAP_SIZE
      && size_of::<RawBody>() == http::BODY_SIZE
      && size_of::<RawVec>() == http::STRING_SIZE
      && size_of::<RawMethod>() == http::STRING_SIZE
);

/// `send`'s request, at the offsets its build keeps the fields at.
struct HostRequest<'a> {
   headers:   &'a RawHeaderMap,
   body:      &'a mut RawBody,
   url:       &'a mut RawVec,
   method:    &'a RawMethod,
   /// The body tags of no body and of `Bytes`, which builds number apart.
   empty_tag: u64,
   bytes_tag: u64,
}

impl HostRequest<'_> {
   /// # Safety
   ///
   /// `req` is a live request laid out as `layout` says, which
   /// `http::http_transport` checked has no overlapping fields.
   unsafe fn at(req: *mut c_void, layout: http::RequestLayout) -> Self {
      // SAFETY: forwarded from the caller.
      unsafe {
         Self {
            headers:   &*req.cast(),
            body:      &mut *req.byte_add(layout.body).cast(),
            url:       &mut *req.byte_add(layout.url).cast(),
            method:    &*req.byte_add(layout.method).cast(),
            empty_tag: layout.empty_tag,
            bytes_tag: layout.bytes_tag(),
         }
      }
   }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RawPinnedFuture {
   data:   *mut c_void,
   vtable: *const c_void,
}

#[repr(C)]
struct BufferedResult {
   headers: [u64; 12],
   body:    RawVec,
   status:  u16,
   _pad:    [u8; 6],
}
const _: () = assert!(
   size_of::<BufferedResult>() == http::BUFFERED_RESULT_SIZE
      && size_of::<RawHeaderMap>() == size_of::<[u64; 12]>()
);

impl BufferedResult {
   const PENDING_TAG: u64 = u64::MAX - 1;
   const ERR_TAG: u64 = u64::MAX;

   const fn is_pending(&self) -> bool {
      self.headers[0] == Self::PENDING_TAG
   }

   const fn is_ok(&self) -> bool {
      self.headers[0] != Self::PENDING_TAG && self.headers[0] != Self::ERR_TAG
   }
}

/// `poll`'s result on builds that stream the body: `u64::MAX` pending, 2 an
/// error, and the response otherwise, whose status sits at the offset
/// [`http::ResponseLayout::Streamed`] gives.
#[repr(C)]
struct StreamedResult {
   tag:       u64,
   metadata:  [u64; 46],
   /// 1 for the boxed stream that follows.
   body_kind: u64,
   body:      RawPinnedFuture,
   _tail:     [u64; 7],
}
const _: () = assert!(
   size_of::<StreamedResult>() == http::STREAMED_RESULT_SIZE
      && std::mem::offset_of!(StreamedResult, body_kind) == http::STREAMED_BODY
);

impl StreamedResult {
   const PENDING_TAG: u64 = u64::MAX;
   const ERR_TAG: u64 = 2;
   const STREAM_BODY: u64 = 1;

   const fn is_ok(&self) -> bool {
      self.tag != Self::PENDING_TAG && self.tag != Self::ERR_TAG
   }

   const fn has_stream(&self) -> bool {
      self.is_ok() && self.body_kind == Self::STREAM_BODY && !self.body.vtable.is_null()
   }
}

// `send` and `poll` are Rust-ABI trait methods, declared Rust ABI here so the
// same lowering applies on Win64 and SysV: `send` returns its pointer pair
// (`Pin<Box<dyn Future>>`) in RAX:RDX, and `poll` returns its result through a
// hidden sret pointer in the first argument register.
type SendFn = unsafe fn(*const c_void, *mut c_void) -> RawPinnedFuture;
type BufferedPollFn = unsafe fn(*mut c_void, *mut c_void) -> BufferedResult;
type StreamedPollFn = unsafe fn(*mut c_void, *mut c_void) -> StreamedResult;
pub type HostAllocFn = unsafe extern "C" fn(usize, usize) -> *mut u8;
pub type HostDeallocFn = unsafe extern "C" fn(*mut u8, usize, usize);

pub fn host_allocator() -> (Option<HostAllocFn>, Option<HostDeallocFn>) {
   INSTALLED
      .get()
      .map_or((None, None), |i| (i.host_alloc, i.host_dealloc))
}

/// The original `poll`, by how it returns the response.
#[derive(Clone, Copy)]
enum Poll {
   Buffered(BufferedPollFn),
   Streamed {
      poll:   StreamedPollFn,
      status: usize,
   },
}

struct Installed {
   send:         SendFn,
   request:      http::RequestLayout,
   /// `None` when `poll` is left alone, so responses never reach the plugins.
   poll:         Option<Poll>,
   host_alloc:   Option<HostAllocFn>,
   host_dealloc: Option<HostDeallocFn>,
}

static INSTALLED: OnceLock<Installed> = OnceLock::new();

// ---------------------------------------------------------------------------
// Allocator-isolated `bytes::Bytes` vtable for replaced request bodies.
// ---------------------------------------------------------------------------

static OWNED_BYTES_VTABLE: RawBytesVtable = RawBytesVtable {
   clone:     owned_bytes_clone,
   to_vec:    owned_bytes_to_vec,
   to_mut:    owned_bytes_to_mut,
   is_unique: owned_bytes_is_unique,
   drop:      owned_bytes_drop,
};

fn make_owned_bytes(data: Vec<u8>) -> RawBytes {
   let arc = Arc::new(data);
   let ptr = arc.as_ptr();
   let len = arc.len();
   let raw = Arc::into_raw(arc).cast_mut().cast::<()>();
   RawBytes {
      vtable: &raw const OWNED_BYTES_VTABLE,
      ptr,
      len,
      data: AtomicPtr::new(raw),
   }
}

unsafe extern "C" fn owned_bytes_clone(
   data: &AtomicPtr<()>,
   ptr: *const u8,
   len: usize,
) -> RawBytes {
   let raw = data.load(Ordering::Relaxed);
   if !raw.is_null() {
      // SAFETY: `raw` came from `Arc::into_raw` in `make_owned_bytes`.
      unsafe { Arc::increment_strong_count(raw.cast::<Vec<u8>>()) };
   }
   RawBytes {
      vtable: &raw const OWNED_BYTES_VTABLE,
      ptr,
      len,
      data: AtomicPtr::new(raw),
   }
}

/// `size` bytes aligned to `align` from Discord's allocator.
fn host_alloc(size: usize, align: usize) -> Option<*mut u8> {
   INSTALLED
      .get()
      .and_then(|inst| inst.host_alloc)
      // SAFETY: the host's own `__rust_alloc(size, align)`.
      .map(|alloc| unsafe { alloc(size, align) })
      .or_else(|| crate::gpui::host_alloc(size, align))
      .filter(|ptr| !ptr.is_null())
}

/// A copy of `len` bytes at `ptr` in a `Vec` from Discord's allocator, which
/// frees it.
fn host_vec(ptr: *const u8, len: usize) -> RawVec {
   let dst = (len > 0 && !ptr.is_null())
      .then(|| host_alloc(len, 1))
      .flatten();
   let Some(dst) = dst else {
      return RawVec {
         cap: 0,
         ptr: ptr::dangling_mut(),
         len: 0,
      };
   };
   // SAFETY: `ptr` is valid for `len` bytes and `dst` is freshly allocated.
   unsafe { ptr::copy_nonoverlapping(ptr, dst, len) };
   RawVec {
      cap: len,
      ptr: dst,
      len,
   }
}

unsafe extern "C" fn owned_bytes_to_vec(data: *mut (), ptr: *const u8, len: usize) -> RawVec {
   let out = host_vec(ptr, len);
   // SAFETY: `to_vec` consumes the `Bytes` instance.
   unsafe { owned_bytes_drop(data, ptr, len) };
   out
}

/// `bytes::BytesMut`, which `into_mut` returns.
#[repr(C)]
struct RawBytesMut {
   ptr:  *mut u8,
   len:  usize,
   cap:  usize,
   data: usize,
}

/// `BytesMut::from(Vec<u8>)`: a `KIND_VEC` buffer that remembers its
/// capacity's order of magnitude, as `bytes` 1.x encodes it.
unsafe extern "C" fn owned_bytes_to_mut(data: *mut (), ptr: *const u8, len: usize) -> RawBytesMut {
   const KIND_VEC: usize = 1;
   const ORIGINAL_CAPACITY_OFFSET: usize = 2;
   let vec = host_vec(ptr, len);
   // SAFETY: `into_mut` consumes the `Bytes` instance.
   unsafe { owned_bytes_drop(data, ptr, len) };
   let repr = (vec.cap >> 10).bit_width().min(7) as usize;
   RawBytesMut {
      ptr:  vec.ptr,
      len:  vec.len,
      cap:  vec.cap,
      data: repr << ORIGINAL_CAPACITY_OFFSET | KIND_VEC,
   }
}

const unsafe extern "C" fn owned_bytes_is_unique(_data: &AtomicPtr<()>) -> bool {
   false
}

unsafe extern "C" fn owned_bytes_drop(data: *mut (), _ptr: *const u8, _len: usize) {
   if !data.is_null() {
      // SAFETY: matches the `Arc::into_raw` / `increment_strong_count` pair.
      drop(unsafe { Arc::from_raw(data.cast::<Vec<u8>>()) });
   }
}

// ---------------------------------------------------------------------------
// Vtable installation & detours
// ---------------------------------------------------------------------------

/// Whether [`install`] hooked Discord's HTTP send.
pub fn hooked() -> bool {
   INSTALLED.get().is_some()
}

/// Whether responses pass through Sunbird, which response rewrites need.
pub fn rewrites_responses() -> bool {
   INSTALLED.get().is_some_and(|installed| installed.poll.is_some())
}

/// Locates Desktop Phoenix's `ReqwestTransport` and `SendFuture` vtable slots
/// and installs request/response interception.
pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let found = crate::located::get("http::http_transport", || http::http_transport(ix));
   let mut found = match found {
      Ok(found) => found,
      Err(err) => {
         log::warn!("discord desktop: HTTP transport: {err}");
         return;
      },
   };
   if !crate::X86_CODE
      && found.host_alloc.is_none()
      && let Some(alloc_or_oom) = crate::gpui::alloc_or_oom_addr()
   {
      match crate::located::get("http::host_allocator", || {
         http::host_allocator(ix, alloc_or_oom)
      }) {
         Ok((alloc, dealloc)) => {
            found.host_alloc = Some(alloc);
            found.host_dealloc = Some(dealloc);
         },
         Err(err) => log::warn!("discord desktop: {err}, response bodies can't grow"),
      }
   }
   // Discord's API client calls `send` directly rather than through the
   // vtable, so `send` is hooked in place and the detour calls the trampoline.
   // It opens with the same register saves and `sub rsp` as a render frame.
   // SAFETY: runs from `prepare` before Discord's own code, and `send_detour`
   // matches `send`'s Rust ABI.
   let trampoline =
      match unsafe { image.hook_entry(found.send_fn, send_detour as *const () as usize) } {
         Ok(trampoline) => trampoline,
         Err(err) => {
            log::warn!("discord desktop: HTTP send not hooked: {err}");
            return;
         },
      };
   // SAFETY: `http::http_transport` verified every target against
   // `.pdata`, and the trampoline replays `send`'s prologue.
   let poll = match found.response {
      // SAFETY: `poll_fn` returns the result `layout` describes.
      Ok(http::ResponseLayout::Buffered) => {
         Some(Poll::Buffered(unsafe {
            std::mem::transmute::<usize, BufferedPollFn>(found.poll_fn)
         }))
      },
      // SAFETY: as above.
      Ok(http::ResponseLayout::Streamed { status }) => {
         Some(Poll::Streamed {
            poll: unsafe { std::mem::transmute::<usize, StreamedPollFn>(found.poll_fn) },
            status,
         })
      },
      Err(ref err) => {
         log::warn!("discord desktop: responses are left alone: {err}");
         None
      },
   };
   let installed = Installed {
      send: unsafe { std::mem::transmute::<usize, SendFn>(trampoline) },
      request: found.request,
      poll,
      host_alloc: found
         .host_alloc
         .map(|addr| unsafe { std::mem::transmute::<usize, HostAllocFn>(addr) }),
      host_dealloc: found
         .host_dealloc
         .map(|addr| unsafe { std::mem::transmute::<usize, HostDeallocFn>(addr) }),
   };
   if INSTALLED.set(installed).is_err() {
      return;
   }
   outgoing::install(ix, &found);
   let detour = match poll {
      None => return,
      Some(Poll::Buffered(_)) => buffered_poll_detour as *const () as usize,
      Some(Poll::Streamed { .. }) => streamed_poll_detour as *const () as usize,
   };

   let polls = found
      .poll_slots
      .iter()
      .map(|&slot| (slot, detour))
      .collect::<Vec<_>>();
   // SAFETY: every poll slot is an aligned `.rdata` vtable entry pointing to
   // `poll_fn`, and the detour matches its Rust ABI and result.
   match unsafe { image.swap_words(&polls) } {
      Ok(_) => {
         log::info!(
            "discord desktop: hooked HTTP send and {} poll vtable slots",
            found.poll_slots.len(),
         );
      },
      Err(err) => log::error!("discord desktop: failed to hook HTTP transport: {err}"),
   }
}

/// # Safety
///
/// Reads a live `RawVec` (Rust `String`) owned by the host.
unsafe fn read_str<'a>(raw: &RawVec) -> Option<&'a str> {
   if raw.len == 0 {
      return Some("");
   }
   if raw.ptr.is_null() {
      return None;
   }
   // SAFETY: host guarantees valid UTF-8 `String` bytes.
   str::from_utf8(unsafe { slice::from_raw_parts(raw.ptr, raw.len) }).ok()
}

/// # Safety
///
/// Reads a live `RawBytes` owned by the host.
const unsafe fn read_bytes<'a>(raw: &RawBytes) -> &'a [u8] {
   if raw.len == 0 || raw.ptr.is_null() {
      return &[];
   }
   // SAFETY: host guarantees `raw.ptr` is valid for `raw.len` bytes.
   unsafe { slice::from_raw_parts(raw.ptr, raw.len) }
}

/// # Safety
///
/// Reads a live `http::Method` owned by the host.
unsafe fn read_method(raw: &RawMethod) -> Cow<'static, str> {
   let tag = raw.bytes[0];
   if let Some(&name) = STANDARD_METHODS.get(usize::from(tag)) {
      return Cow::Borrowed(name);
   }
   if tag == 10 {
      let len = usize::from(raw.bytes[16]).min(15);
      return Cow::Owned(String::from_utf8_lossy(&raw.bytes[1..=len]).into_owned());
   }
   if tag == 11 {
      let ptr = usize::from_le_bytes(raw.bytes[8..16].try_into().unwrap_or([0; 8])) as *const u8;
      let len = usize::from_le_bytes(raw.bytes[16..24].try_into().unwrap_or([0; 8]));
      if !ptr.is_null() && len <= 64 {
         // SAFETY: `ExtensionAllocated` stores a valid UTF-8 `Box<str>`.
         let bytes = unsafe { slice::from_raw_parts(ptr, len) };
         return Cow::Owned(String::from_utf8_lossy(bytes).into_owned());
      }
   }
   Cow::Borrowed("GET")
}

/// Far above any real request's or response's header count.
const MOST_HEADERS: usize = 256;

/// The live buckets of `map`, none past [`MOST_HEADERS`].
///
/// # Safety
///
/// `map` is a live `http::HeaderMap`.
unsafe fn buckets(map: &RawHeaderMap) -> impl Iterator<Item = &RawHeaderBucket> {
   let all = if map.entries_ptr.is_null() || map.entries_len > MOST_HEADERS {
      &[][..]
   } else {
      // SAFETY: `entries_ptr` holds `entries_len` initialized `RawHeaderBucket`s.
      unsafe { slice::from_raw_parts(map.entries_ptr, map.entries_len) }
   };
   // `Option<Links>` stores its discriminant in the low byte; upper bytes may
   // be padding.
   all.iter().filter(|bucket| bucket.tag & 0xFF != 2)
}

/// # Safety
///
/// Reads header `(name, value)` pairs from the host's `http::HeaderMap`.
unsafe fn read_headers(map: &RawHeaderMap) -> Vec<(String, String)> {
   let mut out = Vec::new();
   // SAFETY: forwarded from the caller.
   for bucket in unsafe { buckets(map) } {
      // SAFETY: forwarded from the caller.
      let Some(name) = (unsafe { header_name(bucket) }) else {
         continue;
      };
      // SAFETY: `bucket.value` is a live `HeaderValue` starting with `Bytes`.
      let val_bytes = unsafe { read_bytes(&bucket.value) };
      if let Ok(value) = str::from_utf8(val_bytes) {
         out.push((name, value.to_owned()));
      }
   }
   out
}

/// A bucket's name: a `StandardHeader` index after a null vtable, else `Custom(Bytes)`.
///
/// # Safety
///
/// `bucket` is in a live `http::HeaderMap`.
unsafe fn header_name(bucket: &RawHeaderBucket) -> Option<String> {
   if bucket.name.vtable.is_null() {
      return STANDARD_HEADERS
         .get((bucket.name.ptr as usize) & 0xFF)
         .map(|&name| name.to_owned());
   }
   // SAFETY: a custom name is a live `Bytes`.
   str::from_utf8(unsafe { read_bytes(&bucket.name) })
      .ok()
      .map(str::to_owned)
}

/// The request fields the hooks read.
struct Fields<'a> {
   method:  String,
   url:     String,
   headers: Vec<(String, String)>,
   body:    &'a [u8],
}

/// # Safety
///
/// `req` is a live request laid out as `layout` says.
unsafe fn fields<'a>(req: *mut c_void, layout: http::RequestLayout) -> Fields<'a> {
   // SAFETY: forwarded from the caller.
   let req = unsafe { HostRequest::at(req, layout) };
   Fields {
      // SAFETY: reading live fields of `req`.
      url:     unsafe { read_str(req.url) }.unwrap_or_default().to_owned(),
      method:  unsafe { read_method(req.method) }.into_owned(),
      headers: unsafe { read_headers(req.headers) },
      body:    if req.body.tag == req.bytes_tag {
         // SAFETY: the bytes tag is `Body::Bytes(RawBytes)`.
         unsafe { read_bytes(&req.body.bytes) }
      } else {
         &[]
      },
   }
}

unsafe fn send_detour(self_ptr: *const c_void, req: *mut c_void) -> RawPinnedFuture {
   let installed = INSTALLED
      .get()
      .expect("send_detour only runs after INSTALLED is set");
   let observed = if req.is_null() {
      None
   } else {
      panic::catch_unwind(AssertUnwindSafe(|| {
         // SAFETY: `req` is a live owned `TransportRequest` passed by
         // `libdiscord_http`, laid out as the locator found.
         let fields = unsafe { fields(req, installed.request) };
         // SAFETY: as above, and `self_ptr` is the transport sending it.
         unsafe { outgoing::observe(self_ptr, req, &fields) };
         if let Some(own) =
            answers::asked(&fields.method, &fields.url, &fields.headers, fields.body)
         {
            return Err(Coming::start(own));
         }
         let stale = (fields.method == "GET")
            .then(|| phoenix_spacebar::links::wait_for(&fields.url))
            .flatten();
         Ok((observe(&fields.method, &fields.url, &fields.headers, fields.body), stale))
      }))
      .inspect_err(|_| log::error!("discord desktop: send_detour panicked"))
      .ok()
   };
   let observed = match observed {
      Some(Err(coming)) => {
         // SAFETY: `req` is the live request `send` was handed to own.
         return match unsafe { deferred::wrap(self_ptr, req, deferred::Waiting::Own(coming)) } {
            Ok(future) => future,
            // SAFETY: as above.
            Err(action) => unsafe { finish(self_ptr, req, action) },
         };
      },
      Some(Ok(observed)) => Some(observed),
      None => None,
   };
   let action = match observed {
      None => RequestAction::Pass,
      Some(((Observed::Now(action), sent), stale)) => {
         let action = with_sent(action, sent);
         // SAFETY: `req` is the live request `send` was handed to own.
         let action = match unsafe { claiming(req, installed, &action) } {
            // SAFETY: as above.
            Some(claim) => match unsafe { deferred::wrap(self_ptr, req, deferred::Waiting::Own(claim)) } {
               Ok(future) => return future,
               Err(action) => action,
            },
            None => action,
         };
         // SAFETY: as above.
         let action = match unsafe { covering(req, installed, &action) } {
            // SAFETY: as above.
            Some(covering) => match unsafe {
               deferred::wrap(self_ptr, req, deferred::Waiting::Spoilers(covering))
            } {
               Ok(future) => return future,
               Err(action) => action,
            },
            None => action,
         };
         match stale {
            Some(file) if !matches!(action, RequestAction::Drop) => {
               // SAFETY: `req` is the live request `send` was handed to own.
               match unsafe { deferred::wrap(self_ptr, req, deferred::Waiting::Link(file, action)) } {
                  Ok(future) => return future,
                  Err(action) => action,
               }
            },
            _ => action,
         }
      },
      Some(((Observed::Later(later), sent), _)) => {
         // SAFETY: as above.
         match unsafe { deferred::wrap(self_ptr, req, deferred::Waiting::Hooks(later, sent)) } {
            Ok(future) => return future,
            Err(action) => action,
         }
      },
   };
   // SAFETY: as above.
   unsafe { finish(self_ptr, req, action) }
}

/// The answer on its way to `req` when it is one for Fluxer, as the hooks'
/// `action` left it.
///
/// # Safety
///
/// `req` is a live request.
unsafe fn claiming(
   req: *mut c_void,
   installed: &Installed,
   action: &RequestAction,
) -> Option<Arc<Coming>> {
   // SAFETY: forwarded from the caller.
   let fields = unsafe { fields(req, installed.request) };
   let (url, body) = match action {
      RequestAction::Pass => (Cow::Borrowed(fields.url.as_str()), fields.body),
      RequestAction::Replace(body) => (Cow::Borrowed(fields.url.as_str()), body.as_slice()),
      RequestAction::Rewrite { path, body } => {
         (Cow::Owned(phoenix_runtime::discord::rewritten_url(&fields.url, path)?), body.as_slice())
      },
      RequestAction::Drop | RequestAction::Respond { .. } => return None,
   };
   let claim = phoenix_spacebar::fluxer::claim(&fields.method, &url, &fields.headers, body)?;
   Some(Coming::start(answers::Own::Fluxer(Box::new(claim))))
}

/// What the message in `req` waits for when a file in it has to be covered as
/// a spoiler first.
///
/// # Safety
///
/// `req` is a live request.
unsafe fn covering(
   req: *mut c_void,
   installed: &Installed,
   action: &RequestAction,
) -> Option<Arc<Covering>> {
   // SAFETY: forwarded from the caller.
   let fields = unsafe { fields(req, installed.request) };
   if fields.method != "POST" || !(fields.url.contains("/messages") || fields.url.contains("/threads")) {
      return None;
   }
   let body = match action {
      RequestAction::Pass => fields.body,
      RequestAction::Replace(body) => body,
      _ => return None,
   };
   let (_, authorization) =
      fields.headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("authorization"))?;
   let to = match crate::servers::route(&fields.method, &fields.url, Some(authorization)) {
      crate::servers::Route::Keep => fields.url,
      crate::servers::Route::Rewrite(to) => to,
      crate::servers::Route::Block => return None,
   };
   (crate::servers::is_spacebar(&to) && spoilers::needs(&fields.method, &to, body))
      .then(|| Covering::start(&to, authorization, body))
}

/// Applies the hooks' `action` to `req` and hands it to Discord's `send`.
///
/// # Safety
///
/// `req` is null or a live request `send` may own, which this consumes.
#[expect(clippy::too_many_lines, reason = "one arm per action, then who waits for the answer")]
unsafe fn finish(
   self_ptr: *const c_void,
   req: *mut c_void,
   action: RequestAction,
) -> RawPinnedFuture {
   let installed = INSTALLED
      .get()
      .expect("send_detour only runs after INSTALLED is set");
   let mut watched = None;
   let mut login = None;
   let mut fix = None;
   if !req.is_null()
      && panic::catch_unwind(AssertUnwindSafe(|| {
         // SAFETY: forwarded from the caller.
         let mut req_ref = unsafe { HostRequest::at(req, installed.request) };
         uploads::keep(&mut req_ref);
         let action = match action {
            RequestAction::Drop => RequestAction::Drop,
            // SAFETY: as above.
            action => {
               let Some(routed) = (unsafe { reroute(req, &mut req_ref, installed, action) }) else {
                  req_ref.url.len = 0;
                  return;
               };
               // An answer Sunbird gives itself logs in nowhere.
               login = routed
                  .login
                  .filter(|_| !matches!(routed.action, RequestAction::Respond { .. }));
               fix = routed.fix;
               routed.action
            },
         };
         match action {
            RequestAction::Pass => {},
            RequestAction::Drop => {
               if !fail_message(&mut req_ref) {
                  // Zeroing `url.len` keeps the host's `String`
                  // capacity/pointer intact so `Url::parse("")` fails cleanly
                  // with zero network I/O and the host drops every owned field
                  // with its own allocator.
                  req_ref.url.len = 0;
               }
               return;
            },
            RequestAction::Respond { status, body } => {
               if !redirect_to_synthetic(&mut req_ref, status, body) {
                  log::error!("discord onRequest: no local listener, dropping the request");
                  if !fail_message(&mut req_ref) {
                     req_ref.url.len = 0;
                  }
               }
               return;
            },
            RequestAction::Replace(new_body) => replace_body(&mut req_ref, new_body),
            RequestAction::Rewrite { path, body } => {
               // SAFETY: reading the live URL of `req`.
               let target = unsafe { read_str(req_ref.url) }
                  .and_then(|url| phoenix_runtime::discord::rewritten_url(url, &path));
               if !target.is_some_and(|target| set_url(&mut req_ref, &target)) {
                  log::error!("discord onRequest: could not send to another path, dropping");
                  if !fail_message(&mut req_ref) {
                     req_ref.url.len = 0;
                  }
                  return;
               }
               replace_body(&mut req_ref, body);
            },
         }
         if installed.poll.is_some() {
            watched = if phoenix_runtime::remote::listening() {
               // SAFETY: the body is the original or the one a hook just put
               // in its place.
               let sent = unsafe { fields(req, installed.request) };
               watch_logged(
                  &sent.method,
                  &sent.url,
                  &sent.headers,
                  sent.body,
                  watch_response(&sent.method, &sent.url),
               )
            } else {
               // With no network log nothing reads the headers or the body,
               // so they are not copied out.
               // SAFETY: reading live fields of `req`.
               let (method, url) = unsafe { (read_method(req_ref.method), read_str(req_ref.url)) };
               watch_response(&method, url.unwrap_or_default())
            };
         }
      }))
      .is_err()
   {
      log::error!("discord desktop: send_detour panicked");
   }

   // SAFETY: forward directly to the original `ReqwestTransport::send`.
   let future = unsafe { (installed.send)(self_ptr, req) };

   if let Some(fix) = fix
      && !future.data.is_null()
   {
      FIXES
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .insert(future.data.addr() as u64, fix);
   }
   if let Some(server) = login
      && !future.data.is_null()
   {
      LOGINS
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .insert(future.data.addr() as u64, server);
   }
   if let Some(in_flight) = watched
      && !future.data.is_null()
   {
      let answers = in_flight.answers();
      track_response(future.data.addr() as u64, in_flight);
      if answers
         && outgoing::frees_responses()
         && matches!(installed.poll, Some(Poll::Streamed { .. }))
      {
         return deferred::hold(future);
      }
   }

   future
}

/// A request sent to its account's server, and what its answer needs.
struct Rerouted {
   action: RequestAction,
   login:  Option<String>,
   fix:    Option<crate::attachments::Fix>,
}

/// Points `req` at its account's server, or `None` when it must not leave.
///
/// # Safety
///
/// `req` is the live request behind `req_ref`, its body still its own.
unsafe fn reroute(
   req: *mut c_void,
   req_ref: &mut HostRequest<'_>,
   installed: &Installed,
   action: RequestAction,
) -> Option<Rerouted> {
   // SAFETY: forwarded from the caller.
   let original = unsafe { fields(req, installed.request) };
   if let Some(fresh) = phoenix_spacebar::links::fresh(&original.url) {
      set_url(req_ref, &fresh);
   }
   let authorization = original
      .headers
      .iter()
      .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
      .map(|(_, value)| value.as_str());
   // What Fluxer said is already here, and nothing goes out.
   if matches!(action, RequestAction::Respond { .. })
      && crate::servers::fluxer_ask(&original.method, &original.url, authorization).is_some()
   {
      return Some(Rerouted {
         action,
         login: None,
         fix: None,
      });
   }
   let login = crate::servers::login_target(&original.method, &original.url, authorization);
   let url = match crate::servers::route(&original.method, &original.url, authorization) {
      crate::servers::Route::Keep => original.url,
      crate::servers::Route::Block => return None,
      crate::servers::Route::Rewrite(routed) => {
         let len = req_ref.url.len;
         // SAFETY: `req_ref.url` is the request's owned host `String`.
         unsafe { replace_host_vec(req_ref.url, len, routed.as_bytes(), installed) };
         // SAFETY: the `String` just written.
         if unsafe { read_str(req_ref.url) } != Some(routed.as_str()) {
            log::warn!("servers: could not reroute a request, blocked");
            return None;
         }
         routed
      },
   };
   Some(Rerouted {
      fix: crate::attachments::Fix::of(&original.method, &url, original.body),
      action: with_attachments(&original.method, &url, original.body, action),
      login,
   })
}

/// Spacebar's attachment request shapes on top of the hooks' `action`.
fn with_attachments(method: &str, url: &str, body: &[u8], action: RequestAction) -> RequestAction {
   match action {
      RequestAction::Pass => crate::attachments::rewrite_request(method, url, body)
         .map_or(RequestAction::Pass, RequestAction::Replace),
      RequestAction::Replace(sent) => RequestAction::Replace(
         crate::attachments::rewrite_request(method, url, &sent).unwrap_or(sent),
      ),
      other @ (RequestAction::Drop
      | RequestAction::Respond { .. }
      | RequestAction::Rewrite { .. }) => other,
   }
}

/// Spacebar requests in flight, by future, whose answers need reshaping.
static FIXES: LazyLock<Mutex<HashMap<u64, crate::attachments::Fix>>> =
   LazyLock::new(Mutex::default);

/// Login requests in flight, by future, and the server each one went to.
static LOGINS: LazyLock<Mutex<HashMap<u64, String>>> = LazyLock::new(Mutex::default);

/// Links the account in a login answer to its server. The token is never
/// logged.
fn record_login(body: &[u8], server: &str) {
   #[derive(serde::Deserialize)]
   struct Answer {
      token: Option<String>,
   }
   if let Ok(Answer { token: Some(token) }) = serde_json::from_slice::<Answer>(body) {
      crate::servers::record_login(&token, server);
   }
}

/// A request held back until its `onRequest` promises settle: a `dyn Future`
/// that is pending until then, and then polls the future Discord's own `send`
/// makes from the request as the hooks left it.
///
/// Where Discord gets a response before its body, it also holds one back until
/// the hooks saw the body, since the status they leave goes out with it.
mod deferred {
   use std::{
      ffi::c_void,
      ptr,
      sync::Arc,
      task::Context,
   };

   use phoenix_runtime::discord::{
      Later,
      RequestAction,
   };

   use phoenix_spacebar::{
      answers::{
         Answer,
         Coming,
      },
      spoilers::Covering,
   };

   pub enum Waiting {
      /// Plugin hooks' promises, then the hooks' action on top of what
      /// `phoenix.messages.onSend` sent.
      Hooks(Later, Option<Vec<u8>>),
      /// The server signing an expired attachment link again, then `action`.
      Link(String, RequestAction),
      /// An answer Sunbird gives itself.
      Own(Arc<Coming>),
      Spoilers(Arc<Covering>),
   }

   impl Waiting {
      /// The action when the request can't be held.
      fn give_up(self) -> RequestAction {
         match self {
            Self::Hooks(later, sent) => with_sent(later.ended(), sent),
            Self::Link(_, action) => action,
            Self::Own(_) | Self::Spoilers(_) => RequestAction::Drop,
         }
      }
   }

   use super::{
      BufferedPollFn,
      BufferedResult,
      INSTALLED,
      Poll,
      RawPinnedFuture,
      RawVec,
      StreamedPollFn,
      StreamedResult,
      body_stream,
      claiming,
      covering,
      finish,
      outgoing,
      with_sent,
   };

   /// A `dyn Future` vtable, whose methods are Rust ABI like `send`.
   #[repr(C)]
   struct Vtable<P> {
      drop:  unsafe fn(*mut c_void),
      size:  usize,
      align: usize,
      poll:  P,
   }

   struct Deferred {
      transport: *const c_void,
      /// The request, moved out of `send`'s argument.
      request:   Vec<u64>,
      waiting:   Option<Waiting>,
      inner:     Option<RawPinnedFuture>,
      /// The response, while its body is still coming.
      held:      Option<StreamedResult>,
   }

   // Size 0 keeps Discord from freeing the box with its allocator, `drop`
   // frees it with ours.
   static BUFFERED: Vtable<BufferedPollFn> = Vtable {
      drop,
      size: 0,
      align: 1,
      poll: poll_buffered,
   };
   static STREAMED: Vtable<StreamedPollFn> = Vtable {
      drop,
      size: 0,
      align: 1,
      poll: poll_streamed,
   };

   /// Moves `req` into a future that waits, or gives up waiting when
   /// responses aren't hooked, since a pending result needs their layout.
   ///
   /// # Safety
   ///
   /// `req` is the live request `send` was handed to own.
   pub unsafe fn wrap(
      transport: *const c_void,
      req: *mut c_void,
      waiting: Waiting,
   ) -> Result<RawPinnedFuture, RequestAction> {
      let Some(installed) = INSTALLED.get() else {
         return Err(waiting.give_up());
      };
      let vtable: *const c_void = match installed.poll {
         Some(Poll::Buffered(_)) => (&raw const BUFFERED).cast(),
         Some(Poll::Streamed { .. }) => (&raw const STREAMED).cast(),
         None => {
            log::warn!("onRequest: responses aren't hooked, so a hook that waits is skipped");
            return Err(waiting.give_up());
         },
      };
      let size = installed.request.size;
      let mut request = vec![0_u64; size.div_ceil(8)];
      // SAFETY: `req` holds `size` bytes of request, which `send` would have
      // moved out of; copying them moves the request here.
      unsafe { ptr::copy_nonoverlapping(req.cast::<u8>(), request.as_mut_ptr().cast(), size) };
      let deferred = Box::new(Deferred {
         transport,
         request,
         waiting: Some(waiting),
         inner: None,
         held: None,
      });
      Ok(RawPinnedFuture {
         data: Box::into_raw(deferred).cast(),
         vtable,
      })
   }

   /// `inner`, Discord's own future for a request already sent, with its
   /// response held back until the hooks answered it.
   pub fn hold(inner: RawPinnedFuture) -> RawPinnedFuture {
      let deferred = Box::new(Deferred {
         transport: ptr::null(),
         request:   Vec::new(),
         waiting:   None,
         inner:     Some(inner),
         held:      None,
      });
      RawPinnedFuture {
         data:   Box::into_raw(deferred).cast(),
         vtable: (&raw const STREAMED).cast(),
      }
   }

   /// Discord's own future once the hooks decided, else `None`, and `cx`'s
   /// waker wakes this when they do.
   unsafe fn ready(this: *mut c_void, cx: *mut c_void) -> Option<RawPinnedFuture> {
      // SAFETY: Discord polls the box `wrap` made.
      let deferred = unsafe { &mut *this.cast::<Deferred>() };
      if let Some(inner) = deferred.inner {
         return Some(inner);
      }
      // SAFETY: `poll` gets Discord's `&mut Context`. Discord's std declares
      // `Context` and `Waker` as ours does, so they're laid out alike.
      let waker = unsafe { &*cx.cast::<Context<'_>>() }.waker();
      let req = deferred.request.as_mut_ptr().cast();
      let action = loop {
         let verdict = match deferred.waiting.as_ref()? {
            Waiting::Hooks(later, _) => later.poll(waker)?,
            Waiting::Link(file, _) => phoenix_spacebar::links::ready(file, waker)
               .then_some(RequestAction::Pass)?,
            Waiting::Own(coming) => {
               let Answer { status, body } = coming.poll(waker)?;
               RequestAction::Respond { status, body }
            },
            Waiting::Spoilers(covering) => {
               covering.poll(waker)?.map_or(RequestAction::Drop, RequestAction::Replace)
            },
         };
         match deferred.waiting.take()? {
            Waiting::Hooks(_, sent) => {
               let action = with_sent(verdict, sent);
               // SAFETY: `req` is the request `wrap` moved here, not sent yet.
               let claim = INSTALLED.get().and_then(|inst| unsafe { claiming(req, inst, &action) });
               if let Some(claim) = claim {
                  deferred.waiting = Some(Waiting::Own(claim));
                  continue;
               }
               // SAFETY: as above.
               let covering =
                  INSTALLED.get().and_then(|inst| unsafe { covering(req, inst, &action) });
               match covering {
                  Some(covering) => deferred.waiting = Some(Waiting::Spoilers(covering)),
                  None => break action,
               }
            },
            Waiting::Link(_, action) => break action,
            Waiting::Own(_) | Waiting::Spoilers(_) => break verdict,
         }
      };
      // SAFETY: `req` is the request `wrap` moved here, sent once.
      let inner = unsafe { finish(deferred.transport, req, action) };
      deferred.inner = Some(inner);
      Some(inner)
   }

   /// The `poll` in Discord's future's vtable, which may be the detour.
   const unsafe fn inner_poll<P: Copy>(inner: RawPinnedFuture) -> P {
      // SAFETY: `inner` is a `SendFuture`, whose vtable has this layout.
      unsafe { (*inner.vtable.cast::<Vtable<P>>()).poll }
   }

   const fn pending_buffered() -> BufferedResult {
      let mut headers = [0; 12];
      headers[0] = BufferedResult::PENDING_TAG;
      BufferedResult {
         headers,
         body: RawVec {
            cap: 0,
            ptr: ptr::null_mut(),
            len: 0,
         },
         status: 0,
         _pad: [0; 6],
      }
   }

   const fn pending_streamed() -> StreamedResult {
      StreamedResult {
         tag:       StreamedResult::PENDING_TAG,
         metadata:  [0; 46],
         body_kind: 0,
         body:      RawPinnedFuture {
            data:   ptr::null_mut(),
            vtable: ptr::null(),
         },
         _tail:     [0; 7],
      }
   }

   unsafe fn poll_buffered(this: *mut c_void, cx: *mut c_void) -> BufferedResult {
      // SAFETY: forwarded from Discord's poll.
      unsafe { ready(this, cx) }.map_or_else(pending_buffered, |inner| {
         // SAFETY: Discord's future is polled with Discord's context.
         unsafe { inner_poll::<BufferedPollFn>(inner)(inner.data, cx) }
      })
   }

   unsafe fn poll_streamed(this: *mut c_void, cx: *mut c_void) -> StreamedResult {
      // SAFETY: Discord polls the box `wrap` or `hold` made.
      let held = unsafe { (*this.cast::<Deferred>()).held.take() };
      let mut result = held.unwrap_or_else(|| {
         // SAFETY: forwarded from Discord's poll.
         unsafe { ready(this, cx) }.map_or_else(pending_streamed, |inner| {
            // SAFETY: Discord's future is polled with Discord's context.
            unsafe { inner_poll::<StreamedPollFn>(inner)(inner.data, cx) }
         })
      });
      let Some(Poll::Streamed { status, .. }) = INSTALLED.get().and_then(|inst| inst.poll) else {
         unreachable!("a streamed future is only made for a streamed poll");
      };
      if !outgoing::frees_responses() {
         return result;
      }
      // SAFETY: the result is a live one from Discord's poll, with its context,
      // and `locate` saw `poll` store its `u16` status at `status`.
      let settled = unsafe { body_stream::settle(&mut result, status, cx) };
      if settled {
         return result;
      }
      // SAFETY: as above.
      unsafe { (*this.cast::<Deferred>()).held = Some(result) };
      pending_streamed()
   }

   unsafe fn drop(this: *mut c_void) {
      // SAFETY: `this` is the box `wrap` leaked, dropped once.
      let mut deferred = unsafe { Box::from_raw(this.cast::<Deferred>()) };
      if let Some(held) = deferred.held.take() {
         // SAFETY: Discord's `poll` handed this response back, and Discord
         // never got it.
         unsafe { outgoing::drop_response(held) };
      }
      let inner = deferred.inner.take().unwrap_or_else(|| {
         // Dropped before the hooks decided: the request still goes through
         // `send`, with no URL, so Discord's own code frees its fields.
         deferred.waiting = None;
         let req = deferred.request.as_mut_ptr().cast();
         // SAFETY: `req` is the request `wrap` moved here, never sent.
         unsafe { finish(deferred.transport, req, RequestAction::Drop) }
      });
      if inner.data.is_null() {
         return;
      }
      // SAFETY: every `dyn` vtable opens with drop, size and align.
      let vtable = unsafe { &*inner.vtable.cast::<Vtable<BufferedPollFn>>() };
      // SAFETY: drops Discord's future in place, once.
      unsafe { (vtable.drop)(inner.data) };
      if vtable.size > 0
         && let Some(dealloc) = INSTALLED.get().and_then(|inst| inst.host_dealloc)
      {
         // SAFETY: Discord boxed the future with its own allocator at this
         // size and alignment.
         unsafe { dealloc(inner.data.cast(), vtable.size, vtable.align) };
      }
   }
}

unsafe fn buffered_poll_detour(future: *mut c_void, cx: *mut c_void) -> BufferedResult {
   let installed = INSTALLED
      .get()
      .expect("poll detours only run after INSTALLED is set");
   let Some(Poll::Buffered(poll)) = installed.poll else {
      unreachable!("the buffered detour is only swapped in for a buffered poll");
   };
   // SAFETY: forward to original `SendFuture::poll`.
   let mut result = unsafe { poll(future, cx) };

   if result.is_pending() {
      return result;
   }

   let login = LOGINS
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .remove(&(future.addr() as u64));
   if let Some(server) = login
      && result.is_ok()
      && (200..300).contains(&result.status)
      && !result.body.ptr.is_null()
   {
      // SAFETY: `Poll::Ready(Ok(resp)).body` is a live `Vec<u8>`.
      let body = unsafe { slice::from_raw_parts(result.body.ptr, result.body.len) };
      record_login(body, &server);
   }

   let fix = FIXES
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .remove(&(future.addr() as u64));
   if let Some(fix) = fix
      && result.is_ok()
      && (200..300).contains(&result.status)
      && !result.body.ptr.is_null()
   {
      // SAFETY: `Poll::Ready(Ok(resp)).body` is a live `Vec<u8>`.
      let body = unsafe { slice::from_raw_parts(result.body.ptr, result.body.len) };
      if let Some(flagged) = fix.apply(body) {
         let len = result.body.len;
         // SAFETY: `result.body` is owned by the Ready response being returned.
         unsafe { replace_host_vec(&mut result.body, len, &flagged, installed) };
      }
   }

   if let Some(in_flight) = take_response(future.addr() as u64)
      && result.is_ok()
      && panic::catch_unwind(AssertUnwindSafe(|| {
         let old_body = if result.body.len == 0 || result.body.ptr.is_null() {
            Vec::new()
         } else {
            // SAFETY: `Poll::Ready(Ok(resp)).body` is a live `Vec<u8>`.
            unsafe { slice::from_raw_parts(result.body.ptr, result.body.len) }.to_vec()
         };
         let orig_len = old_body.len();
         log_response_headers(&in_flight, || {
            // SAFETY: an `Ok` buffered result opens with the response's
            // `http::HeaderMap`, the request's type and size.
            unsafe { read_headers(&*result.headers.as_ptr().cast::<RawHeaderMap>()) }
         });
         let (new_status, new_body) =
            run_response_hooks(in_flight, i32::from(result.status), old_body);
         if let Ok(status) = u16::try_from(new_status) {
            result.status = status;
         }
         // SAFETY: `result.body` is owned by the Ready response being returned.
         unsafe {
            replace_host_vec(&mut result.body, orig_len, &new_body, installed);
         }
      }))
      .is_err()
   {
      log::error!("discord desktop: poll_detour panicked");
   }

   result
}

unsafe fn streamed_poll_detour(future: *mut c_void, cx: *mut c_void) -> StreamedResult {
   let installed = INSTALLED
      .get()
      .expect("poll detours only run after INSTALLED is set");
   let Some(Poll::Streamed { poll, status }) = installed.poll else {
      unreachable!("the streamed detour is only swapped in for a streamed poll");
   };
   // SAFETY: forward to original `SendFuture::poll`.
   let mut result = unsafe { poll(future, cx) };
   if result.tag == StreamedResult::PENDING_TAG {
      return result;
   }
   let key = future.addr() as u64;
   let mut login = LOGINS.lock().unwrap_or_else(PoisonError::into_inner).remove(&key);
   let mut fix = FIXES.lock().unwrap_or_else(PoisonError::into_inner).remove(&key);
   let in_flight = take_response(key);
   if !result.is_ok() {
      return result;
   }
   // SAFETY: `locate` saw `poll` store the `u16` status at `status`, inside the
   // result.
   let status = i32::from(unsafe { ptr::from_ref(&result).byte_add(status).cast::<u16>().read() });
   if !(200..300).contains(&status) {
      login = None;
      fix = None;
   }
   if in_flight.is_none() && login.is_none() && fix.is_none() {
      return result;
   }
   if result.has_stream() {
      result.body = body_stream::wrap(result.body, in_flight, login, fix, status);
   } else if let Some(in_flight) = in_flight {
      // The hooks have no body to change, so Discord doesn't wait for them.
      drop(hook_response(in_flight, status, Vec::new()));
   }
   result
}

/// A response body stream that collects Discord's chunks, links a login's
/// account, reshapes Spacebar's answer, has the response hooks run on the whole
/// body when it ends, and yields what they leave as one chunk. It is pending
/// until then, since the thread that polls it also sends what the hooks ask
/// Discord for. [`settle`](body_stream::settle) reads it before Discord gets
/// the response, so the hooks can change its status too.
mod body_stream {
   use std::{
      ffi::c_void,
      mem,
      ptr,
      slice,
      sync::atomic::{
         AtomicPtr,
         Ordering,
      },
      task::Context,
   };

   use phoenix_runtime::discord::{
      HookedResponse,
      InFlight,
      ResponseDeadline,
      hook_response,
   };

   use crate::{
      attachments::Fix,
      discord::{
         INSTALLED,
         RawBytes,
         RawPinnedFuture,
         StreamedResult,
         make_owned_bytes,
         outgoing,
         record_login,
      },
   };

   /// `Poll<Option<Result<Bytes, Error>>>`.
   #[repr(C)]
   pub struct Item {
      pub tag:   u64,
      pub bytes: RawBytes,
   }
   pub const CHUNK: u64 = 0;
   pub const END: u64 = 2;
   const PENDING: u64 = u64::MAX;

   /// A `dyn Stream` vtable, whose methods are Rust ABI like `poll`.
   #[repr(C)]
   pub struct Vtable {
      pub drop:      unsafe fn(*mut c_void),
      pub size:      usize,
      pub align:     usize,
      pub poll_next: unsafe fn(*mut c_void, *mut c_void) -> Item,
      pub size_hint: unsafe fn(*const c_void) -> (usize, Option<usize>),
   }

   struct Wrapped {
      inner:     RawPinnedFuture,
      body:      Vec<u8>,
      in_flight: Option<InFlight>,
      login:     Option<String>,
      fix:       Option<Fix>,
      /// The whole body, while the hooks run on it.
      hooked:    Option<HookedResponse>,
      status:    i32,
      done:      bool,
      deadline:  Option<ResponseDeadline>,
      /// What [`settle`] read, for Discord's first poll of the body.
      settled:   Option<Item>,
   }

   // Size 0 keeps Discord from freeing the box with its allocator, `drop`
   // frees it with ours.
   static VTABLE: Vtable = Vtable {
      drop,
      size: 0,
      align: 1,
      poll_next,
      size_hint,
   };

   pub fn wrap(
      inner: RawPinnedFuture,
      in_flight: Option<InFlight>,
      login: Option<String>,
      fix: Option<Fix>,
      status: i32,
   ) -> RawPinnedFuture {
      let wrapped = Box::new(Wrapped {
         inner,
         body: Vec::new(),
         deadline: in_flight.as_ref().and_then(InFlight::status_deadline),
         in_flight,
         login,
         fix,
         hooked: None,
         status,
         done: false,
         settled: None,
      });
      RawPinnedFuture {
         data:   Box::into_raw(wrapped).cast(),
         vtable: (&raw const VTABLE).cast(),
      }
   }

   const fn inner_vtable(wrapped: &Wrapped) -> &'static Vtable {
      // SAFETY: `inner` is Discord's own body stream, whose vtable has this
      // layout.
      unsafe { &*wrapped.inner.vtable.cast::<Vtable>() }
   }

   /// Appends a chunk's bytes to `into` and drops the chunk.
   fn take_chunk(item: &Item, into: &mut Vec<u8>) {
      let bytes = &item.bytes;
      if bytes.len > 0 && !bytes.ptr.is_null() {
         // SAFETY: a chunk's `Bytes` holds `len` bytes at `ptr`.
         into.extend_from_slice(unsafe { slice::from_raw_parts(bytes.ptr, bytes.len) });
      }
      drop_chunk(bytes);
   }

   fn drop_chunk(bytes: &RawBytes) {
      // SAFETY: the chunk is ours to drop, once, through its own vtable.
      unsafe { ((*bytes.vtable).drop)(bytes.data.load(Ordering::Relaxed), bytes.ptr, bytes.len) };
   }

   const fn end() -> Item {
      Item {
         tag:   END,
         bytes: RawBytes {
            vtable: ptr::null(),
            ptr:    ptr::null(),
            len:    0,
            data:   AtomicPtr::new(ptr::null_mut()),
         },
      }
   }

   unsafe fn poll_next(this: *mut c_void, cx: *mut c_void) -> Item {
      // SAFETY: Discord polls the box `wrap` made.
      let wrapped = unsafe { &mut *this.cast::<Wrapped>() };
      if let Some(item) = wrapped.settled.take() {
         return item;
      }
      if wrapped.done {
         return end();
      }
      // SAFETY: forwarded from Discord's poll.
      unsafe { gather(wrapped, cx) }
   }

   /// Reads the body of `result` to its end if hooks may change its status,
   /// and gives it the status they leave. False while the body is still
   /// coming.
   ///
   /// # Safety
   ///
   /// `result` is live and came from Discord's `poll`, polled with `cx`, and
   /// has its `u16` status at `at`.
   pub unsafe fn settle(result: &mut StreamedResult, at: usize, cx: *mut c_void) -> bool {
      if !result.has_stream() || !ptr::eq(result.body.vtable, (&raw const VTABLE).cast()) {
         return true;
      }
      // SAFETY: only `wrap` pairs a body with `VTABLE`.
      let wrapped = unsafe { &mut *result.body.data.cast::<Wrapped>() };
      let Some(deadline) = &mut wrapped.deadline else {
         return true;
      };
      // SAFETY: Discord polls this future with a live Context.
      let waiting = deadline.pending(unsafe { &mut *cx.cast::<Context<'_>>() });
      // A hook may have answered on time even if Discord polls us late.
      // After expiry poll only that answer, never the underlying stream.
      if !waiting {
         wrapped.deadline = None;
         if wrapped.hooked.is_none() {
            return true;
         }
      }
      // SAFETY: forwarded from the caller.
      let item = unsafe { gather(wrapped, cx) };
      if item.tag == PENDING {
         return !waiting;
      }
      wrapped.deadline = None;
      wrapped.settled = Some(item);
      if let Ok(status) = u16::try_from(wrapped.status) {
         // SAFETY: forwarded from the caller.
         unsafe {
            ptr::from_mut(result)
               .byte_add(at)
               .cast::<u16>()
               .write(status);
         }
      }
      true
   }

   /// Discord's chunks up to the end as one, changed by the hooks, or its own
   /// pending or error item.
   unsafe fn gather(wrapped: &mut Wrapped, cx: *mut c_void) -> Item {
      loop {
         if let Some(hooked) = &mut wrapped.hooked {
            // SAFETY: `poll_next` gets Discord's `&mut Context`. Discord's std
            // declares `Context` and `Waker` as ours does, so they're laid out
            // alike.
            let waker = unsafe { &*cx.cast::<Context<'_>>() }.waker();
            let Some((status, body)) = hooked.poll(waker) else {
               return Item {
                  tag: PENDING,
                  ..end()
               };
            };
            wrapped.hooked = None;
            wrapped.status = status;
            wrapped.done = true;
            if body.is_empty() {
               return end();
            }
            return Item {
               tag:   CHUNK,
               bytes: make_owned_bytes(body),
            };
         }
         // SAFETY: the inner stream is polled with Discord's own context.
         let item = unsafe { (inner_vtable(wrapped).poll_next)(wrapped.inner.data, cx) };
         match item.tag {
            CHUNK => take_chunk(&item, &mut wrapped.body),
            END => {
               let mut body = mem::take(&mut wrapped.body);
               if let Some(server) = wrapped.login.take() {
                  record_login(&body, &server);
               }
               if let Some(fixed) = wrapped.fix.take().and_then(|fix| fix.apply(&body)) {
                  body = fixed;
               }
               let Some(in_flight) = wrapped.in_flight.take() else {
                  wrapped.done = true;
                  if !body.is_empty() {
                     return Item {
                        tag:   CHUNK,
                        bytes: make_owned_bytes(body),
                     };
                  }
                  return item;
               };
               wrapped.hooked = Some(hook_response(in_flight, wrapped.status, body));
            },
            PENDING => return item,
            _ => {
               wrapped.done = true;
               return item;
            },
         }
      }
   }

   const unsafe fn size_hint(_this: *const c_void) -> (usize, Option<usize>) {
      (0, None)
   }

   pub enum Next {
      Pending,
      Chunk,
      End,
      /// The stream's error, the four words its item held, for the caller to drop.
      Failed([usize; 4]),
   }

   /// Polls Discord's body `stream` once, appending a chunk to `body`.
   ///
   /// # Safety
   ///
   /// `stream` is a live boxed `dyn Stream` of Discord's body chunks, polled with `cx` on a
   /// thread in Discord's runtime.
   pub unsafe fn poll_inner(stream: RawPinnedFuture, cx: *mut c_void, body: &mut Vec<u8>) -> Next {
      // SAFETY: Discord's own body stream, whose vtable has this layout.
      let vtable = unsafe { &*stream.vtable.cast::<Vtable>() };
      // SAFETY: forwarded from the caller.
      let item = unsafe { (vtable.poll_next)(stream.data, cx) };
      match item.tag {
         CHUNK => {
            take_chunk(&item, body);
            Next::Chunk
         },
         END => Next::End,
         PENDING => Next::Pending,
         _ => Next::Failed(error_words(&item)),
      }
   }

   /// The error an error `item` holds.
   const fn error_words(item: &Item) -> [usize; 4] {
      // SAFETY: an error item keeps its error where a chunk keeps its `Bytes`,
      // four words long.
      unsafe { ptr::from_ref(&item.bytes).cast::<[usize; 4]>().read() }
   }

   unsafe fn drop(this: *mut c_void) {
      // SAFETY: `this` is the box `wrap` leaked, dropped once.
      let mut wrapped = unsafe { Box::from_raw(this.cast::<Wrapped>()) };
      // Discord drops bodies it never reads, like a DELETE's 204, so the hooks
      // still see the response, with what arrived of its body.
      if let Some(in_flight) = wrapped.in_flight.take() {
         let body = mem::take(&mut wrapped.body);
         mem::drop(hook_response(in_flight, wrapped.status, body));
      }
      if let Some(item) = wrapped.settled.take() {
         match item.tag {
            CHUNK => drop_chunk(&item.bytes),
            END => {},
            // SAFETY: the stream's error, which Discord never read.
            _ => unsafe { outgoing::drop_error(error_words(&item)) },
         }
      }
      let vtable = inner_vtable(&wrapped);
      // SAFETY: drops Discord's stream in place, once.
      unsafe { (vtable.drop)(wrapped.inner.data) };
      if vtable.size > 0
         && let Some(dealloc) = INSTALLED.get().and_then(|inst| inst.host_dealloc)
      {
         // SAFETY: Discord boxed the stream with its own allocator at this
         // size and alignment.
         unsafe { dealloc(wrapped.inner.data.cast(), vtable.size, vtable.align) };
      }
   }

   #[cfg(test)]
   mod tests {
      use std::{
         cell::Cell,
         sync::{
            Arc,
            Mutex,
            PoisonError,
         },
         task::{
            Wake,
            Waker,
         },
         thread::{
            self,
            Thread,
         },
         time::{
            Duration,
            Instant,
         },
      };

      use super::*;

      /// A stream of Discord's that `poll_next` reads and nothing has to free.
      const fn stream(poll_next: unsafe fn(*mut c_void, *mut c_void) -> Item) -> Vtable {
         unsafe fn drop_nothing(_: *mut c_void) {}
         Vtable {
            drop: drop_nothing,
            size: 0,
            align: 1,
            poll_next,
            size_hint,
         }
      }

      /// A request of Discord's that Free Listen Along answers.
      fn watched(method: &str, url: &str) -> InFlight {
         static SWITCH: Mutex<()> = Mutex::new(());
         let _switch = SWITCH.lock().unwrap_or_else(PoisonError::into_inner);
         phoenix_runtime::discord::premium_spotify(true);
         let watched = phoenix_runtime::discord::watch_response(method, url);
         phoenix_runtime::discord::premium_spotify(false);
         watched.expect("Free Listen Along answers it")
      }

      /// Calls `poll` with a context as Discord's until it has something.
      fn until<T>(mut poll: impl FnMut(*mut c_void) -> Option<T>) -> T {
         const LONG: Duration = Duration::from_secs(5);

         struct Unpark(Thread);
         impl Wake for Unpark {
            fn wake(self: Arc<Self>) {
               self.0.unpark();
            }
         }

         let waker = Waker::from(Arc::new(Unpark(thread::current())));
         let mut cx = Context::from_waker(&waker);
         let started = Instant::now();
         loop {
            if let Some(ready) = poll((&raw mut cx).cast()) {
               return ready;
            }
            thread::park_timeout(LONG);
            assert!(
               started.elapsed() < LONG,
               "the hooks wake the stream's poller"
            );
         }
      }

      const AT: usize = std::mem::offset_of!(StreamedResult, metadata) + size_of::<u64>();

      fn response(inner: RawPinnedFuture, in_flight: InFlight) -> StreamedResult {
         let mut result = StreamedResult {
            tag:       0,
            metadata:  [0; 46],
            body_kind: StreamedResult::STREAM_BODY,
            body:      wrap(inner, Some(in_flight), None, None, 200),
            _tail:     [0; 7],
         };
         result.metadata[1] = 200;
         result
      }

      /// A body that comes in after one pending poll, answered by Free Listen
      /// Along, which turns a 200 with a body into an empty 204.
      #[test]
      fn a_response_waits_for_the_status_its_hooks_leave() {
         unsafe fn next(polls: *mut c_void, cx: *mut c_void) -> Item {
            // SAFETY: the test's own counter.
            let polls = unsafe { &*polls.cast::<Cell<u8>>() };
            polls.set(polls.get() + 1);
            match polls.get() {
               1 => {
                  // SAFETY: the context of `until`.
                  unsafe { &*cx.cast::<Context<'_>>() }.waker().wake_by_ref();
                  Item {
                     tag: PENDING,
                     ..end()
                  }
               },
               2 => {
                  Item {
                     tag:   CHUNK,
                     bytes: make_owned_bytes(b"{}".to_vec()),
                  }
               },
               _ => end(),
            }
         }
         static DISCORDS: Vtable = stream(next);

         let in_flight = watched(
            "PUT",
            "https://api.spotify.com/v1/me/player/repeat?state=off",
         );
         let polls = Cell::new(0_u8);
         let inner = RawPinnedFuture {
            data:   (&raw const polls).cast_mut().cast(),
            vtable: (&raw const DISCORDS).cast(),
         };
         let mut result = response(inner, in_flight);
         let mut waited = 0;
         until(|cx| {
            // SAFETY: a result as Discord's poll leaves it, with its context.
            let settled = unsafe { settle(&mut result, AT, cx) };
            waited += u32::from(!settled);
            settled.then_some(())
         });
         assert!(waited > 0, "the body was still coming");
         assert_eq!(result.metadata[1], 204);
         // SAFETY: the settled body needs no context.
         let body = unsafe { poll_next(result.body.data, ptr::null_mut()) };
         assert_eq!(body.tag, END);
         // SAFETY: made above, dropped once.
         unsafe { super::drop(result.body.data) };
      }

      #[test]
      fn a_late_poll_keeps_an_on_time_answer() {
         unsafe fn next(_: *mut c_void, _: *mut c_void) -> Item {
            panic!("the body was already read")
         }
         static DISCORDS: Vtable = stream(next);
         let inner = RawPinnedFuture {
            data:   ptr::null_mut(),
            vtable: (&raw const DISCORDS).cast(),
         };
         let flight = watched("PUT", "https://api.spotify.com/v1/me/player/repeat");
         let mut result = response(inner, flight);
         // SAFETY: the stream just wrapped by `response`, before any polls.
         let wrapped = unsafe { &mut *result.body.data.cast::<Wrapped>() };
         let flight = wrapped.in_flight.take().unwrap();
         wrapped.hooked = Some(hook_response(flight, 200, b"{}".to_vec()));
         // Let both the answer and the two-second status timer become ready.
         thread::sleep(Duration::from_millis(2100));
         let mut cx = Context::from_waker(Waker::noop());
         // SAFETY: the test response and a live poll context.
         assert!(unsafe { settle(&mut result, AT, (&raw mut cx).cast()) });
         assert_eq!(result.metadata[1], 204);
         // SAFETY: made above, dropped once.
         unsafe { super::drop(result.body.data) };
      }

      #[test]
      fn a_stalled_body_releases_the_status_and_keeps_the_chunks() {
         unsafe fn next(chunks: *mut c_void, _cx: *mut c_void) -> Item {
            // SAFETY: the test's own chunks, the last one first.
            let chunks = unsafe { &mut *chunks.cast::<Vec<Item>>() };
            chunks.pop().unwrap_or_else(|| {
               Item {
                  tag: PENDING,
                  ..end()
               }
            })
         }
         static DISCORDS: Vtable = stream(next);

         let in_flight = watched("GET", "https://api.spotify.com/v1/me");
         let chunk = |bytes: &[u8]| {
            Item {
               tag:   CHUNK,
               bytes: make_owned_bytes(bytes.to_vec()),
            }
         };
         let mut chunks = vec![chunk(br#"{"product":"#)];
         let inner = RawPinnedFuture {
            data:   (&raw mut chunks).cast(),
            vtable: (&raw const DISCORDS).cast(),
         };
         let mut result = response(inner, in_flight);
         until(|cx| {
            // SAFETY: the test response and a live poll context.
            unsafe { settle(&mut result, AT, cx) }.then_some(())
         });
         assert_eq!(result.metadata[1], 200);
         assert!(chunks.is_empty());
         chunks.extend([end(), chunk(br#""free"}"#)]);
         let stream = result.body;
         let poll = || {
            until(|cx| {
               // SAFETY: the stream just made, with a context as Discord's.
               let item = unsafe { poll_next(stream.data, cx) };
               (item.tag != PENDING).then_some(item)
            })
         };

         let (whole, last) = (poll(), poll());
         let mut body = Vec::new();
         take_chunk(&whole, &mut body);
         assert_eq!(body, b"{\"product\":\"premium\"}");
         assert_eq!(last.tag, END);
         // SAFETY: made above, dropped once.
         unsafe { super::drop(stream.data) };
      }
   }
}

/// Replaces `vec`'s contents with `new_body` while staying 100% compatible
/// with `Discord.exe`'s custom `#[global_allocator]`.
///
/// # Safety
///
/// `vec` is an owned host `Vec<u8>`.
unsafe fn replace_host_vec(
   vec: &mut RawVec,
   orig_len: usize,
   new_body: &[u8],
   installed: &Installed,
) {
   // Fast path: unchanged length and identical bytes.
   if new_body.len() == orig_len
      && (orig_len == 0
         || (!vec.ptr.is_null()
            // SAFETY: `vec.ptr` is valid for `orig_len` bytes.
            && unsafe { slice::from_raw_parts(vec.ptr, orig_len) } == new_body))
   {
      return;
   }
   // Fits inside existing host capacity: overwrite in place with zero
   // alloc/dealloc.
   if new_body.len() <= vec.cap && !vec.ptr.is_null() {
      // SAFETY: `vec.ptr` has capacity >= `new_body.len()`.
      unsafe { ptr::copy_nonoverlapping(new_body.as_ptr(), vec.ptr, new_body.len()) };
      vec.len = new_body.len();
      return;
   }
   // Needs growth: use the host's own allocator (`installed.host_alloc` or
   // `gpui::host_alloc`) and `__rust_dealloc`.
   let Some(dealloc) = installed.host_dealloc else {
      log::warn!("discord onResponse: cannot grow response body without host allocator");
      return;
   };
   let new_len = new_body.len();
   let Some(new_ptr) = host_alloc(new_len, 1) else {
      log::warn!("discord onResponse: cannot grow response body without host allocator");
      return;
   };
   // SAFETY: copies `new_len` bytes into freshly allocated host buffer.
   unsafe { ptr::copy_nonoverlapping(new_body.as_ptr(), new_ptr, new_len) };
   if vec.cap > 0 && !vec.ptr.is_null() {
      // SAFETY: frees old host buffer via host's `__rust_dealloc(ptr, cap, 1)`.
      unsafe { dealloc(vec.ptr, vec.cap, 1) };
   }
   vec.cap = new_len;
   vec.ptr = new_ptr;
   vec.len = new_len;
}

// ---------------------------------------------------------------------------
// High-level session capture, hook dispatch & `phoenix.discord.*` transport
// ---------------------------------------------------------------------------

/// Points a canceled message send or edit at a local 404, without its body, so
/// Discord marks the message failed. The network error
/// an empty URL gives makes Discord retry the message for about 45 s instead,
/// holding every later send and edit behind it.
fn fail_message(req: &mut HostRequest<'_>) -> bool {
   // SAFETY: reading live fields of the request.
   let (Some(url), method) = (unsafe { read_str(req.url) }, unsafe {
      read_method(req.method)
   }) else {
      return false;
   };
   api_path(url).is_some_and(|path| writes_message(&method, path)) && redirect_to_missing(req)
}

/// Puts `target` in place of the request's URL. A URL shorter than `target`
/// moves to a buffer from Discord's allocator. False when that fails, and the
/// request is left as it was.
fn set_url(req: &mut HostRequest<'_>, target: &str) -> bool {
   if req.url.ptr.is_null() {
      return false;
   }
   if target.len() > req.url.cap {
      let Some(dealloc) = INSTALLED.get().and_then(|inst| inst.host_dealloc) else {
         return false;
      };
      let grown = host_vec(target.as_ptr(), target.len());
      if grown.len != target.len() {
         return false;
      }
      // SAFETY: the URL is a `String` from Discord's allocator, freed once
      // and replaced by one from the same allocator.
      unsafe { dealloc(req.url.ptr, req.url.cap, 1) };
      *req.url = grown;
   } else {
      // SAFETY: the URL's buffer holds `cap` bytes, and the old URL is no
      // longer read.
      unsafe { ptr::copy_nonoverlapping(target.as_ptr(), req.url.ptr, target.len()) };
      req.url.len = target.len();
   }
   true
}

/// Points an API request at `target`, without its body, so no request reaches
/// Discord. False when the URL can't be replaced, and the request is left as
/// it was.
fn redirect_to_url(req: &mut HostRequest<'_>, target: &str) -> bool {
   if !set_url(req, target) {
      return false;
   }
   if req.body.tag == req.bytes_tag && !req.body.bytes.vtable.is_null() {
      let body = &req.body.bytes;
      // SAFETY: drops the body's `Bytes` via its own vtable, once.
      unsafe { ((*body.vtable).drop)(body.data.load(Ordering::Relaxed), body.ptr, body.len) };
      req.body.tag = req.empty_tag;
   }
   true
}

/// Puts `body` in place of the request's own.
fn replace_body(req: &mut HostRequest<'_>, body: Vec<u8>) {
   if req.body.tag == req.bytes_tag && !req.body.bytes.vtable.is_null() {
      let old_vtable = req.body.bytes.vtable;
      let old_ptr = req.body.bytes.ptr;
      let old_len = req.body.bytes.len;
      let old_data = req.body.bytes.data.load(Ordering::Relaxed);
      // SAFETY: drops the old `Bytes` via its own vtable.
      unsafe { ((*old_vtable).drop)(old_data, old_ptr, old_len) };
      req.body.bytes = make_owned_bytes(body);
   } else if req.body.tag == req.empty_tag {
      req.body.tag = req.bytes_tag;
      req.body.bytes = make_owned_bytes(body);
   }
}

/// Points an API request at [`missing`]'s local 404. False when the listener
/// is down or the URL can't be replaced, and the request is left as it was.
fn redirect_to_missing(req: &mut HostRequest<'_>) -> bool {
   missing::url().is_some_and(|failed| redirect_to_url(req, &failed))
}

/// Points an API request at [`missing`]'s listener, which answers it once
/// with `status` and `body`.
fn redirect_to_synthetic(req: &mut HostRequest<'_>, status: u16, body: Vec<u8>) -> bool {
   let Some(token) = missing::register(status, body) else {
      return false;
   };
   let redirected = missing::url_for(&token).is_some_and(|url| redirect_to_url(req, &url));
   if !redirected {
      missing::forget(&token);
   }
   redirected
}

/// A loopback listener that answers every request the way Discord's API answers
/// an unknown path, or once with a response an `onRequest` hook registered, so
/// a request Sunbird answers itself still gets a response from Discord's
/// transport without leaving the machine. Requests carry the session's
/// `authorization` header, so they are read only to find their end and never
/// kept.
mod missing {
   use std::{
      collections::HashMap,
      io::{
         Read,
         Write,
      },
      net::{
         Ipv4Addr,
         TcpListener,
         TcpStream,
      },
      sync::{
         LazyLock,
         Mutex,
         OnceLock,
         PoisonError,
      },
      thread,
      time::{
         Duration,
         Instant,
      },
   };

   const ANSWER: &[u8] = b"HTTP/1.1 404 Not Found\r\ncontent-type: application/json\r\n\
      content-length: 40\r\nconnection: close\r\n\r\n{\"message\": \"404: Not Found\", \"code\": 0}";
   /// Discord's request heads run a few KB, and a redirected request has no
   /// body.
   const MAX_HEAD: usize = 64 * 1024;
   const WAIT: Duration = Duration::from_secs(2);
   /// A request Discord cancels before sending never claims its response.
   const EXPIRY: Duration = Duration::from_secs(60);
   const MAX_PENDING: usize = 64;

   struct Pending {
      status: u16,
      body:   Vec<u8>,
      at:     Instant,
   }

   static PENDING: LazyLock<Mutex<HashMap<String, Pending>>> = LazyLock::new(Mutex::default);

   fn port() -> Option<u16> {
      static PORT: OnceLock<Option<u16>> = OnceLock::new();
      *PORT.get_or_init(|| {
         let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .inspect_err(|err| log::error!("commands: no local 404 listener: {err}"))
            .ok()?;
         let port = listener.local_addr().ok()?.port();
         thread::Builder::new()
            .name("sunbird-404".to_owned())
            .spawn(move || {
               for stream in listener.incoming().flatten() {
                  thread::spawn(move || answer(stream));
               }
            })
            .inspect_err(|err| log::error!("commands: no local 404 listener: {err}"))
            .ok()?;
         Some(port)
      })
   }

   /// `http://127.0.0.1:<port>/0`, once the listener is up.
   pub fn url() -> Option<String> {
      port().map(|port| format!("http://127.0.0.1:{port}/0"))
   }

   pub fn url_for(token: &str) -> Option<String> {
      port().map(|port| format!("http://127.0.0.1:{port}/s/{token}"))
   }

   /// Holds `status` and `body` for the next request to [`url_for`] the
   /// returned token.
   pub fn register(status: u16, body: Vec<u8>) -> Option<String> {
      let token = phoenix_runtime::remote::random_token();
      let mut pending = PENDING.lock().unwrap_or_else(PoisonError::into_inner);
      pending.retain(|_, held| held.at.elapsed() < EXPIRY);
      if pending.len() >= MAX_PENDING {
         log::error!("discord onRequest: {MAX_PENDING} synthetic responses already wait");
         return None;
      }
      pending.insert(token.clone(), Pending {
         status,
         body,
         at: Instant::now(),
      });
      drop(pending);
      Some(token)
   }

   pub fn forget(token: &str) {
      PENDING
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .remove(token);
   }

   /// The response registered for the request line's `/s/<token>`.
   fn claim(head: &[u8]) -> Option<Pending> {
      let line = head.split(|&byte| byte == b'\r').next()?;
      let path = std::str::from_utf8(line).ok()?.split(' ').nth(1)?;
      let token = path.strip_prefix("/s/")?;
      PENDING
         .lock()
         .unwrap_or_else(PoisonError::into_inner)
         .remove(token)
   }

   fn answer(mut stream: TcpStream) {
      let _ = stream.set_read_timeout(Some(WAIT));
      let _ = stream.set_write_timeout(Some(WAIT));
      // Reading the whole head first keeps the close from resetting the
      // connection before the client reads the answer.
      let mut head = Vec::new();
      let mut chunk = [0; 4096];
      while !head.windows(4).any(|end| end == b"\r\n\r\n") && head.len() < MAX_HEAD {
         match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(read) => head.extend_from_slice(&chunk[..read]),
         }
      }
      let claimed = claim(&head);
      drop(head);
      if let Some(Pending { status, body, .. }) = claimed {
         // HTTP allows an empty reason phrase, and Discord's client ignores it.
         let head = format!(
            "HTTP/1.1 {status} \r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
             connection: close\r\n\r\n",
            body.len()
         );
         let _ = stream.write_all(head.as_bytes());
         let _ = stream.write_all(&body);
      } else {
         let _ = stream.write_all(ANSWER);
      }
      let _ = stream.shutdown(std::net::Shutdown::Write);
      // Waits for the client to close, so the close never resets the answer.
      let _ = stream.read(&mut chunk);
   }
}

/// Whether `method path` sends or edits a message, which Discord sends one
/// after another.
fn writes_message(method: &str, path: &str) -> bool {
   if method.eq_ignore_ascii_case("POST") {
      return send_channel_id(path).is_some();
   }
   let clean = path.split(['?', '#']).next().unwrap_or(path);
   let id = |part: &str| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
   method.eq_ignore_ascii_case("PATCH")
      && clean
         .strip_prefix("/channels/")
         .and_then(|rest| rest.split_once("/messages/"))
         .is_some_and(|(channel, message)| id(channel) && id(message))
}

/// Extracts the channel id from a send-message API path such as
/// `/channels/123456789/messages` (ignoring any query string).
#[must_use]
pub fn send_channel_id(path: &str) -> Option<&str> {
   let clean = path.split(['?', '#']).next().unwrap_or(path);
   let rest = clean.strip_prefix("/channels/")?;
   let id = rest.strip_suffix("/messages")?;
   (!id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())).then_some(id)
}

/// Desktop has no composer hook, so `phoenix.messages.onSend` runs on the
/// request that posts a message, before the request hooks, and its body comes
/// back beside their verdict.
fn observe(
   method: &str,
   url: &str,
   headers: &[(String, String)],
   body: &[u8],
) -> (Observed, Option<Vec<u8>>) {
   // The account switched to starts sending requests at once, whatever page
   // it opens on.
   phoenix_runtime::account::nudge();
   let path = api_path(url);
   let channel = path
      .filter(|_| method.eq_ignore_ascii_case("POST"))
      .and_then(send_channel_id);
   let sent = channel.map_or(RequestAction::Pass, |channel| {
      crate::js::ui::intercept_send_body(channel, body)
   });
   let sent = match sent {
      RequestAction::Pass => None,
      RequestAction::Drop => return (Observed::Now(RequestAction::Drop), None),
      answered @ (RequestAction::Respond { .. } | RequestAction::Rewrite { .. }) => {
         return (Observed::Now(answered), None);
      },
      RequestAction::Replace(body) => Some(body),
   };
   (
      observe_request(method, url, headers, sent.as_deref().unwrap_or(body)),
      sent,
   )
}

/// The request hooks' `action` on top of `onSend`'s body.
fn with_sent(action: RequestAction, sent: Option<Vec<u8>>) -> RequestAction {
   match action {
      RequestAction::Pass => sent.map_or(RequestAction::Pass, RequestAction::Replace),
      action => action,
   }
}

/// The URL and headers of a plugin's request to `path`, with the session of
/// the account in front.
fn front_session(
   path: &str,
   headers: Vec<(String, String)>,
) -> Result<(String, Vec<(String, String)>), DiscordError> {
   // Discord's own record of the account switched to last, the one plugins
   // are told is in front, so a request never goes out as another account
   // than the last switch named.
   let front = phoenix_runtime::state()
      .and_then(|state| phoenix_runtime::store::front_account(&state.files_dir()));
   // What the account's own clients sign in with, compared with each session
   // Discord's requests carried and dropped when this returns.
   let held = front
      .as_deref()
      .filter(|_| clients::kept())
      .map(clients::credentials_of);
   let holds = |credential: &str| {
      held
         .iter()
         .flatten()
         .any(|own| own.as_slice() == credential.as_bytes())
   };
   let account = if held.is_some() {
      Account::Holding(&holds)
   } else {
      static TOLD: Once = Once::new();
      TOLD.call_once(|| {
         let why = if front.is_some() {
            "Client::new is not hooked"
         } else {
            "Discord names no account in front"
         };
         log::warn!("discord desktop: {why}, so plugin requests use the latest session");
      });
      Account::Latest
   };
   session_request(account, path, headers)
}

/// Sends `method path` as the account in front, through Discord's API transport.
pub fn send(
   method: &str,
   path: &str,
   headers: Vec<(String, String)>,
   body: Vec<u8>,
) -> Result<Response, DiscordError> {
   let (url, merged) = front_session(path, headers)?;
   deliver(method, url, merged, body)
}

/// Sends a plugin's request to the server of the account whose session is in
/// `merged`, as it goes past the hook that does this for Discord's own.
fn deliver(
   method: &str,
   url: String,
   merged: Vec<(String, String)>,
   body: Vec<u8>,
) -> Result<Response, DiscordError> {
   if let Some(claim) = phoenix_spacebar::fluxer::claim(method, &url, &merged, &body) {
      return Ok(claim.respond());
   }
   let authorization = merged
      .iter()
      .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
      .map(|(_, value)| value.as_str());
   let url = match crate::servers::route(method, &url, authorization) {
      crate::servers::Route::Keep => url,
      crate::servers::Route::Rewrite(routed) => routed,
      crate::servers::Route::Block => return Err(DiscordError::NoSession),
   };
   outgoing::send(method, &url, merged, body)
}

/// Sends `method url` to any API with the session of an account `holds`
/// names, through Discord's API transport.
pub fn send_holding(
   holds: &dyn Fn(&str) -> bool,
   method: &str,
   url: &str,
   headers: Vec<(String, String)>,
   body: Vec<u8>,
) -> Result<Response, DiscordError> {
   let (_, merged) = session_request(Account::Holding(holds), "/", headers)?;
   if let Some(claim) = phoenix_spacebar::fluxer::claim(method, url, &merged, &body) {
      return Ok(claim.respond());
   }
   // a Fluxer login holds the real token, so it goes nowhere else
   let fluxers = merged.iter().any(|(name, value)| {
      name.eq_ignore_ascii_case("authorization")
         && matches!(crate::servers::identity(value), crate::servers::Identity::Fluxer(_))
   });
   if fluxers {
      return Err(DiscordError::NoSession);
   }
   outgoing::send(method, url, merged, body)
}

/// Sends `method path` as `user`, in front or not, with the session of the
/// requests its own client made. `NoSession` when no client runs as `user`
/// or none of its requests passed yet, never another account's session. Goes to
/// the server of that account.
pub fn send_as(
   user: u64,
   method: &str,
   path: &str,
   headers: Vec<(String, String)>,
   body: Vec<u8>,
) -> Result<Response, DiscordError> {
   if !clients::kept() {
      return Err(DiscordError::NoSession);
   }
   let held = clients::credentials_of(&user.to_string());
   if held.is_empty() {
      return Err(DiscordError::NoSession);
   }
   let holds = |credential: &str| held.iter().any(|own| own.as_slice() == credential.as_bytes());
   let (url, merged) = session_request(Account::Holding(&holds), path, headers)?;
   deliver(method, url, merged, body)
}

/// The app an authorize GET describes.
#[derive(Deserialize)]
struct AuthorizeInfo {
   application: AuthorizeApp,
}

#[derive(Deserialize)]
struct AuthorizeApp {
   name: String,
}

/// Discord's answer to an authorize POST. Phoenix's own authorize gets
/// `location` back on Android, docs.discord.food names it `url`.
#[derive(Deserialize)]
struct Authorized {
   #[serde(alias = "url")]
   location: String,
}

/// Asks the user in a native dialog, then authorizes with Phoenix's session.
/// Desktop has no authorize screen a link can open. The location holds a
/// credential and is never logged.
pub fn authorize(request: &Authorization) -> Result<String, DiscordError> {
   let path = format!(
      "/oauth2/authorize?client_id={}&response_type={}&redirect_uri={}&scope={}",
      url_encoded(&request.client_id),
      url_encoded(&request.response_type),
      url_encoded(&request.redirect_uri),
      url_encoded(&request.scopes.join(" ")),
   );
   let unexpected = |response: &Response| {
      DiscordError::Network {
         path:    "/oauth2/authorize".to_owned(),
         message: format!("unexpected answer, status {}", response.status),
      }
   };
   let info = send("GET", &path, Vec::new(), Vec::new())?;
   let name = serde_json::from_slice::<AuthorizeInfo>(&info.body)
      .map_err(|_| unexpected(&info))?
      .application
      .name;
   let body = format!(
      "{name} asks for: {}. Discord sends you back to {}.",
      request.scopes.join(", "),
      request.redirect_uri,
   );
   let picked = modal::ask(
      format!("Authorize {name}?"),
      Some(ModalSection::Text {
         title: None,
         text:  body,
      }),
      vec![
         ChoiceOption {
            label:  "Authorize".to_owned(),
            danger: false,
         },
         ChoiceOption {
            label:  "Cancel".to_owned(),
            danger: false,
         },
      ],
      AUTHORIZE_TIMEOUT,
   );
   if picked != 0 {
      return Err(DiscordError::Declined);
   }
   let reply = send(
      "POST",
      &path,
      vec![("content-type".to_owned(), "application/json".to_owned())],
      br#"{"authorize":true}"#.to_vec(),
   )?;
   serde_json::from_slice::<Authorized>(&reply.body)
      .map(|authorized| authorized.location)
      .map_err(|_| unexpected(&reply))
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn extracts_send_channel_id() {
      assert_eq!(
         send_channel_id("/channels/123456789012345678/messages"),
         Some("123456789012345678")
      );
      assert_eq!(send_channel_id("/channels/42/messages?nonce=1"), Some("42"));
      assert_eq!(send_channel_id("/channels/abc/messages"), None);
      assert_eq!(send_channel_id("/channels/42/typing"), None);
      assert_eq!(send_channel_id("/users/@me"), None);
   }

   #[test]
   fn finds_message_sends_and_edits() {
      assert!(writes_message("POST", "/channels/42/messages"));
      assert!(writes_message("PATCH", "/channels/42/messages/15?x=1"));
      assert!(!writes_message(
         "PATCH",
         "/channels/42/messages/15/reactions"
      ));
      assert!(!writes_message("POST", "/channels/42/messages/15/ack"));
      assert!(!writes_message("DELETE", "/channels/42/messages/15"));
      assert!(!writes_message("POST", "/science"));
   }

   #[test]
   fn rejects_relative_path_without_leading_slash() {
      let err = send("GET", "users/@me", Vec::new(), Vec::new());
      assert!(matches!(err, Err(DiscordError::Path { .. })));
   }

   #[test]
   fn standard_header_indices_match_http_crate() {
      assert_eq!(STANDARD_HEADERS[0], "accept");
      assert_eq!(STANDARD_HEADERS[14], "allow");
      assert_eq!(STANDARD_HEADERS[16], "authorization");
      assert_eq!(STANDARD_HEADERS[29], "content-type");
      assert_eq!(STANDARD_HEADERS[30], "cookie");
      assert_eq!(STANDARD_HEADERS[46], "location");
      assert_eq!(STANDARD_HEADERS[70], "user-agent");
      assert_eq!(STANDARD_HEADERS[80], "x-xss-protection");
   }

   #[test]
   fn owned_bytes_clone_and_drop_roundtrip() {
      let raw = make_owned_bytes(b"hello sunbird".to_vec());
      assert_eq!(raw.len, 13);
      // SAFETY: testing our own vtable clone + double drop.
      unsafe {
         let cloned = ((*raw.vtable).clone)(&raw.data, raw.ptr, raw.len);
         assert_eq!(read_bytes(&cloned), b"hello sunbird");
         ((*raw.vtable).drop)(raw.data.load(Ordering::Relaxed), raw.ptr, raw.len);
         ((*cloned.vtable).drop)(cloned.data.load(Ordering::Relaxed), cloned.ptr, cloned.len);
      }
   }
}
