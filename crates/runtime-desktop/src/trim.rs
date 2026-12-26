//! Gives back the memory of the binaries Sunbird read to find things in. Windows
//! keeps every page that was read once in the process, about 600 MB of files,
//! until other programs run out.

use std::{ffi::c_void, time::Duration};

use phoenix_hook::image::Image;

/// By then the threads that look for more after the start are done.
const LATER: Duration = Duration::from_secs(45);

#[link(name = "kernel32")]
unsafe extern "system" {
   fn VirtualUnlock(address: *const c_void, size: usize) -> i32;
}

/// Where a binary's code and data are, as address and length.
type Parts = Vec<(usize, usize)>;

fn parts(image: &Image<'_>) -> Parts {
   image.segments.iter().map(|part| (part.addr, part.bytes.len())).collect()
}

/// Lets go of every page of `image`. The ones Discord uses come right back,
/// without reading the file again.
pub fn release(image: &Image<'_>) {
   let_go(&parts(image));
}

/// [`release`] now, and once more when everything has started.
pub fn release_twice(image: &Image<'_>) {
   let parts = parts(image);
   let_go(&parts);
   std::thread::spawn(move || {
      std::thread::sleep(LATER);
      let_go(&parts);
   });
}

fn let_go(parts: &Parts) {
   for &(addr, len) in parts {
      // SAFETY: on memory that isn't locked this only takes the pages out of
      // the working set, whatever they hold. It then reports that nothing was
      // locked.
      unsafe { VirtualUnlock(addr as *const c_void, len) };
   }
}
