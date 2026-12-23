//! Stands in for one of Android's own native methods on Android 7.

use std::{
   ffi::{
      CStr,
      c_void,
   },
   mem,
   sync::atomic::{
      AtomicUsize,
      Ordering,
   },
};

use crate::{
   discord_update::property,
   jvm::{
      Class,
      env,
      on_thread_stack,
      static_method,
   },
};

/// Pointers in one of ART's method records.
const FIELDS: usize = if cfg!(target_pointer_width = "64") { 7 } else { 8 };

pub struct Native {
   pub class:     Class,
   pub name:      &'static CStr,
   pub signature: &'static CStr,
   /// The end of the path of the library that holds it.
   pub library:   &'static [u8],
}

pub fn android_7() -> bool {
   matches!(property(c"ro.build.version.sdk").as_deref(), Some("24" | "25"))
}

/// Has ART call `replacement` for `native` and keeps the original in
/// `original`. `RegisterNatives` can't, as Android 7 aborts when a fast native
/// is registered again.
///
/// # Safety
///
/// `replacement` takes and returns what `native` does, called the same way.
pub unsafe fn swap(
   native: &Native,
   replacement: *const (),
   original: &AtomicUsize,
) -> Result<(), String> {
   let replacement = replacement as usize;
   let work = || -> Result<(), String> {
      let env = env().ok_or("no Java")?;
      // SAFETY: `env` belongs to this thread. A method id points at ART's
      // record of the method, which is writable, never moves and is FIELDS
      // pointers long.
      unsafe {
         let class = native.class.find(env)?;
         let method = static_method(env, class, native.name, native.signature)?;
         let fields = std::slice::from_raw_parts(method.cast::<AtomicUsize>(), FIELDS);
         let mut found = fields
            .iter()
            .filter(|field| is_in(native.library, field.load(Ordering::Acquire)));
         let (Some(field), None) = (found.next(), found.next()) else {
            return Err("no single native function".to_owned());
         };
         original.store(field.load(Ordering::Acquire), Ordering::Release);
         field.store(replacement, Ordering::Release);
      }
      Ok(())
   };
   on_thread_stack(work).unwrap_or_else(|| Err("no Java".to_owned()))
}

/// Whether `address` is in the library whose path ends with `library`.
fn is_in(library: &[u8], address: usize) -> bool {
   // SAFETY: `dladdr` takes any address and fills `info` when it finds one.
   unsafe {
      let mut info = mem::zeroed::<libc::Dl_info>();
      libc::dladdr(address as *const c_void, &raw mut info) != 0
         && !info.dli_fname.is_null()
         && CStr::from_ptr(info.dli_fname).to_bytes().ends_with(library)
   }
}
