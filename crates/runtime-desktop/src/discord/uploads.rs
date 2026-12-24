//! Keeps the files Phoenix uploads to Spacebar servers for
//! [`phoenix_spacebar::spoilers`].
//!
//! A request holds its body whole, or as a boxed `dyn Stream` of chunks, which
//! is what files from disk go out as. A stream is read along with.

use std::{
   ffi::c_void,
   sync::{
      Arc,
      OnceLock,
   },
};

use phoenix_runtime::fetch::Request;
use phoenix_spacebar::spoilers;

use super::{
   HostRequest,
   INSTALLED,
   RawPinnedFuture,
   body_stream::{
      CHUNK,
      END,
      Item,
      Vtable,
   },
   read_bytes,
   read_headers,
   read_method,
   read_str,
};

/// A whole file, once all of it went by.
type File = Arc<OnceLock<Vec<u8>>>;

/// Keeps the file `req` uploads, when it is one that may have to go again.
pub fn keep(req: &mut HostRequest<'_>) {
   let awaited = spoilers::awaited();
   if awaited.is_empty() {
      return;
   }
   // SAFETY: reading live fields of the request.
   let (method, url) = unsafe { (read_method(req.method), read_str(req.url)) };
   let Some(url) = url.filter(|url| method == "PUT" && awaited.iter().any(|own| own == url)) else {
      return;
   };
   let url = url.to_owned();
   let file = File::default();
   let tag = req.body.tag;
   // `Bytes` alone, and `Bytes` with who follows the progress.
   let size = if tag == req.bytes_tag || tag == req.bytes_tag + 1 {
      // SAFETY: both hold their `Bytes` in the same place.
      let bytes = unsafe { read_bytes(&req.body.bytes) };
      let _ = file.set(bytes.to_vec());
      bytes.len()
   } else if tag < req.empty_tag {
      // The tag is that of the stream's length, an `Option<u64>`, and the
      // stream's box comes right after.
      let length = (tag == 1).then(|| req.body.bytes.vtable.addr());
      let stream = RawPinnedFuture {
         data:   req.body.bytes.ptr.cast_mut().cast(),
         vtable: std::ptr::with_exposed_provenance(req.body.bytes.len),
      };
      let Some(length) = length.filter(|_| is_stream(stream)) else {
         log::warn!("spoilers: an upload's body isn't laid out as known");
         return;
      };
      if length > spoilers::MOST {
         return;
      }
      let along = wrap(stream, length, file.clone());
      req.body.bytes.ptr = along.data.cast_const().cast();
      req.body.bytes.len = along.vtable.expose_provenance();
      length
   } else {
      log::warn!("spoilers: an upload has a body of kind {tag}");
      return;
   };
   // SAFETY: reading live fields of the request.
   let mut headers = unsafe { read_headers(req.headers) };
   headers.retain(|(name, _)| name.eq_ignore_ascii_case("content-type"));
   spoilers::keep(&url, size, Arc::new(move |to| {
      let body = file.get().ok_or("the upload didn't finish")?.clone();
      let answer = crate::fetch::send(&Request {
         url:              to.to_owned(),
         method:           "PUT".to_owned(),
         headers:          headers.clone(),
         body:             Some(body),
         follow_redirects: false,
      })
      .map_err(|err| err.to_string())?;
      if (200..300).contains(&answer.status) {
         Ok(())
      } else {
         Err(format!("the upload was answered with {}", answer.status))
      }
   }));
}

/// Whether `stream` is a boxed `dyn Stream` of Discord's.
fn is_stream(stream: RawPinnedFuture) -> bool {
   let Some(state) = phoenix_runtime::state() else {
      return false;
   };
   let image = &state.image;
   let at = |word: usize| image.read_usize(stream.vtable.addr() + word * size_of::<usize>());
   let (Some(size), Some(align), Some(poll), Some(hint)) = (at(1), at(2), at(3), at(4)) else {
      return false;
   };
   !stream.data.is_null()
      && size < 1 << 16
      && align.is_power_of_two()
      && image.is_code(poll)
      && image.is_code(hint)
}

struct Along {
   inner:  RawPinnedFuture,
   length: usize,
   read:   Vec<u8>,
   file:   File,
}

// Size 0 keeps Discord from freeing the box with its allocator, `drop` frees
// it with ours.
static VTABLE: Vtable = Vtable {
   drop,
   size: 0,
   align: 1,
   poll_next,
   size_hint,
};

fn wrap(inner: RawPinnedFuture, length: usize, file: File) -> RawPinnedFuture {
   let along = Box::new(Along {
      inner,
      length,
      read: Vec::with_capacity(length),
      file,
   });
   RawPinnedFuture {
      data:   Box::into_raw(along).cast(),
      vtable: (&raw const VTABLE).cast(),
   }
}

impl Along {
   const fn vtable(&self) -> &'static Vtable {
      // SAFETY: `inner` is Discord's own stream, whose vtable has this layout.
      unsafe { &*self.inner.vtable.cast::<Vtable>() }
   }

   /// Hands the file over if all of it went by.
   fn finish(&mut self) {
      if self.read.len() == self.length {
         let _ = self.file.set(std::mem::take(&mut self.read));
      }
   }
}

unsafe fn poll_next(this: *mut c_void, cx: *mut c_void) -> Item {
   // SAFETY: Discord polls the box `wrap` made.
   let along = unsafe { &mut *this.cast::<Along>() };
   // SAFETY: the inner stream is polled with Discord's own context.
   let item = unsafe { (along.vtable().poll_next)(along.inner.data, cx) };
   match item.tag {
      // SAFETY: a chunk's `Bytes` holds `len` bytes at `ptr`.
      CHUNK => along.read.extend_from_slice(unsafe { read_bytes(&item.bytes) }),
      END => along.finish(),
      _ => {},
   }
   item
}

unsafe fn size_hint(this: *const c_void) -> (usize, Option<usize>) {
   // SAFETY: as in `poll_next`.
   let along = unsafe { &*this.cast::<Along>() };
   // SAFETY: forwards to Discord's own stream.
   unsafe { (along.vtable().size_hint)(along.inner.data) }
}

unsafe fn drop(this: *mut c_void) {
   // SAFETY: `this` is the box `wrap` leaked, dropped once.
   let mut along = unsafe { Box::from_raw(this.cast::<Along>()) };
   // Whoever sends it stops reading once the length is reached.
   along.finish();
   let vtable = along.vtable();
   // SAFETY: drops Discord's stream in place, once.
   unsafe { (vtable.drop)(along.inner.data) };
   if vtable.size > 0
      && let Some(dealloc) = INSTALLED.get().and_then(|installed| installed.host_dealloc)
   {
      // SAFETY: Discord boxed the stream with its own allocator at this size
      // and alignment.
      unsafe { dealloc(along.inner.data.cast(), vtable.size, vtable.align) };
   }
}
