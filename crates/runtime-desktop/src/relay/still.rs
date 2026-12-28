//! The first picture of a video, which Spacebar's file servers don't make.
//! They send the video itself, and Phoenix shows that as a broken image.

use std::{
   io,
   net::TcpStream,
   sync::{Arc, Mutex, PoisonError},
};

use image::{Rgba, RgbaImage};

use super::{
   film::{self, Film},
   media::{answer, base, refuses},
   shrink::Wanted,
};

pub const PREFIX: &str = "/s/";
/// How much of a video is looked at before saying what else is needed.
const FIRST: u64 = 1 << 20;
/// What the first picture may take after the video's own description.
const PICTURE: u64 = 2 << 20;
/// A video that has to be there whole for its picture is only loaded up to
/// here.
const MOST: u64 = 64 << 20;
/// One this small is loaded whole when its start gave no picture.
const SMALL: u64 = 16 << 20;
/// Discord's options for a picture, which the video's address goes without.
const OPTIONS: [&str; 5] = ["format", "quality", "width", "height", "animated"];
/// Stands in for a picture that can't be had.
const BLANK: Rgba<u8> = Rgba([17, 18, 20, 255]);

/// `url` through the relay, when it asks a Spacebar server for the picture of
/// a video.
pub fn route(url: &str) -> Option<String> {
   let (_, rest) = url.split_once("://")?;
   let host = rest.split(['/', '?']).next()?;
   let (_, query) = rest.split_once('?')?;
   let asks = film::is_video(rest)
      && query.split('&').any(|option| option.starts_with("format="))
      && !refuses(host)
      && phoenix_spacebar::media::serves_media(host);
   asks.then(|| Some(format!("{}{PREFIX}{}", base()?, film::as_path(url)?)))?
}

/// Answers Phoenix with the picture of the video at `target`.
pub fn serve(stream: &mut TcpStream, target: &str, sent: Vec<(String, String)>) -> io::Result<()> {
   let Some(url) = film::address(target).map(|url| plain(&url)) else {
      return answer(stream, 403, "text/plain", b"");
   };
   let wanted = Wanted::of_still(target);
   let headers = film::headers_for(&url, sent);
   let film = film::get(&url, &headers)?;
   if !film.wait(|status, got, total| status == 200 && (got >= FIRST || total == Some(got))) {
      return answer(stream, 503, "text/plain", b"");
   }
   let picture = match picture_of(&film) {
      Ok(picture) => picture,
      // Phoenix keeps what it gets, but asks again after an error
      Err(Late) => return answer(stream, 503, "text/plain", b""),
   };
   let picture = picture.unwrap_or_else(|| RgbaImage::from_pixel(320, 180, BLANK));
   let png = wanted.png(&picture).unwrap_or_default();
   answer(stream, 200, "image/png", &png)
}

/// The picture may still come another time.
struct Late;

/// `url` without the options for its picture.
fn plain(url: &str) -> String {
   let Some((file, query)) = url.split_once('?') else {
      return url.to_owned();
   };
   let kept: Vec<&str> = query
      .split('&')
      .filter(|option| !option.is_empty() && !OPTIONS.contains(&option.split('=').next().unwrap_or(option)))
      .collect();
   if kept.is_empty() { file.to_owned() } else { format!("{file}?{}", kept.join("&")) }
}

/// The first picture of `film`, out of its start when that is enough.
fn picture_of(film: &Arc<Film>) -> Result<Option<RgbaImage>, Late> {
   /// One at a time, as each takes a decoder.
   static BUSY: Mutex<()> = Mutex::new(());
   if !is_there(film) {
      return Ok(None);
   }
   let make = || {
      let _busy = BUSY.lock().unwrap_or_else(PoisonError::into_inner);
      first_picture(film.path())
   };
   let whole = film.is_whole();
   let picture = make();
   if !whole && !matches!(picture, Ok(Some(_))) && all_of(film, SMALL) {
      return make();
   }
   picture
}

/// Waits for as much of `film` as its first picture takes.
fn is_there(film: &Arc<Film>) -> bool {
   let start = film.start(usize::try_from(FIRST).unwrap_or(usize::MAX));
   if let Some(end) = described_by(&start) {
      return film.wait(|_, got, total| got >= end + PICTURE || total == Some(got));
   }
   all_of(film, MOST)
}

/// Waits for all of `film`, unless that is more than `most`.
fn all_of(film: &Arc<Film>, most: u64) -> bool {
   let mut fits = false;
   film.wait(|_, got, total| total == Some(got) || total.unwrap_or(got) > most);
   film.wait(|_, got, total| {
      fits = total == Some(got) && got <= most;
      true
   });
   fits
}

/// Where the description of the video that starts with `start` ends, when it
/// comes ahead of the pictures. An MP4 can have it at its end instead.
fn described_by(start: &[u8]) -> Option<u64> {
   if start.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
      // Matroska and WebM have it in front
      return Some(FIRST);
   }
   let mut at = 0;
   loop {
      let head = start.get(at..)?.first_chunk::<8>()?;
      let size = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
      let kind = &head[4..];
      if kind == b"mdat" || size < 8 {
         return None;
      }
      at = at.checked_add(size as usize)?;
      if kind == b"moov" {
         return Some(at as u64);
      }
   }
}

#[cfg(windows)]
use media_foundation::first_picture;
#[cfg(target_os = "linux")]
pub use gstreamer::draw;
#[cfg(target_os = "linux")]
use gstreamer::first_picture;

/// Through the `GStreamer` that Discord plays videos with, but in a process of
/// its own. It can end up in ffmpeg, which Discord never lets decode a video
/// and which a video that isn't all there yet can crash.
#[cfg(target_os = "linux")]
mod gstreamer {
   use std::{
      env,
      ffi::{CString, OsStr, c_char, c_int, c_uint, c_void},
      fs,
      os::unix::ffi::OsStrExt,
      path::Path,
      process::{Command, Stdio},
      ptr,
   };

   use image::RgbaImage;

   use super::Late;
   use crate::{fetch::curl::sym, managed};

   /// Holds the steps for that process.
   const STEPS: &str = "SUNBIRD_STILL";
   /// How it ends when it took too long, can't start or crashed.
   const LATE: c_int = 3;
   const UNABLE: c_int = 4;
   const CRASHED: c_int = 5;

   const PLAYING: c_int = 4;
   const NULL: c_int = 1;
   const ENDED_OR_FAILED: c_uint = 0b11;
   const PATIENCE_NS: u64 = 15_000_000_000;
   /// When it is ended if it hangs, in seconds.
   const END: c_uint = 25;

   struct Gst {
      launch:    unsafe extern "C" fn(*const c_char, *mut *mut c_void) -> *mut c_void,
      set_state: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
      get_bus:   unsafe extern "C" fn(*mut c_void) -> *mut c_void,
      pop:       unsafe extern "C" fn(*mut c_void, u64, c_uint) -> *mut c_void,
      unref:     unsafe extern "C" fn(*mut c_void),
      /// For messages, which aren't objects.
      drop:      unsafe extern "C" fn(*mut c_void),
   }

   fn gst() -> Option<Gst> {
      // SAFETY: a NUL-terminated name, and each symbol is read with its
      // type from GStreamer's headers. The library stays loaded.
      unsafe {
         let lib = libc::dlopen(c"libgstreamer-1.0.so.0".as_ptr(), libc::RTLD_NOW);
         if lib.is_null() {
            return None;
         }
         let init: unsafe extern "C" fn(*mut c_int, *mut c_void, *mut c_void) -> c_int =
            sym(lib, c"gst_init_check")?;
         if init(ptr::null_mut(), ptr::null_mut(), ptr::null_mut()) == 0 {
            return None;
         }
         Some(Gst {
            launch:    sym(lib, c"gst_parse_launch")?,
            set_state: sym(lib, c"gst_element_set_state")?,
            get_bus:   sym(lib, c"gst_element_get_bus")?,
            pop:       sym(lib, c"gst_bus_timed_pop_filtered")?,
            unref:     sym(lib, c"gst_object_unref")?,
            drop:      sym(lib, c"gst_mini_object_unref")?,
         })
      }
   }

   pub fn first_picture(video: &Path) -> Result<Option<RgbaImage>, Late> {
      let out = video.with_extension("png");
      let answered = write_first(video, &out);
      let png = fs::read(&out);
      let _ = fs::remove_file(&out);
      match answered {
         // the library looks through its plugins the first time, which can take
         // longer than this waits
         Some(false) => Err(Late),
         Some(true) => Ok(png.ok().and_then(|png| Some(image::load_from_memory(&png).ok()?.into_rgba8()))),
         None => Ok(None),
      }
   }

   /// Has the first picture of `video` written to `out`, and says whether that
   /// came to an end in time. `None` when it can't even start.
   fn write_first(video: &Path, out: &Path) -> Option<bool> {
      let quoted = |path: &Path| Some(path.to_str()?.replace('\\', "\\\\").replace('"', "\\\""));
      let steps = format!(
         "filesrc location=\"{}\" ! decodebin ! videoconvert ! videoscale \
          ! video/x-raw,format=RGB,pixel-aspect-ratio=1/1 ! pngenc snapshot=true \
          ! filesink location=\"{}\"",
         quoted(video)?,
         quoted(out)?
      );
      let ended = managed::loaded_path().and_then(|library| {
         // a shell that has nothing to do loads this library, see `draw`
         Command::new("/bin/sh")
            .args(["-c", ":"])
            .env("LD_PRELOAD", library)
            .env(STEPS, steps)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(|err| err.to_string())
      });
      match ended.map(|ended| ended.code()) {
         Ok(Some(LATE) | None) => Some(false),
         Ok(Some(UNABLE)) => None,
         Ok(Some(CRASHED)) => {
            log::warn!("videos: the decoder crashed on one, it gets no preview");
            None
         },
         Ok(Some(_)) => Some(true),
         Err(err) => {
            log::warn!("videos: no previews: {err}");
            None
         },
      }
   }

   /// In a process that [`write_first`] started, does its part and ends it.
   pub fn draw() {
      extern "C" fn crashed(_: c_int) {
         // SAFETY: ends the process, which a signal handler may.
         unsafe { libc::_exit(CRASHED) };
      }
      let Some(steps) = env::var_os(STEPS) else {
         return;
      };
      // SAFETY: the loader's constructor runs ahead of any other thread.
      unsafe {
         // not for the helper that GStreamer looks through its plugins with
         env::remove_var(STEPS);
         env::remove_var("LD_PRELOAD");
         for signal in [libc::SIGSEGV, libc::SIGBUS, libc::SIGILL, libc::SIGFPE, libc::SIGABRT] {
            libc::signal(signal, crashed as *const () as libc::sighandler_t);
         }
         libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
         libc::alarm(END);
      }
      let code = match follow(&steps) {
         Some(true) => 0,
         Some(false) => LATE,
         None => UNABLE,
      };
      // SAFETY: the shell has nothing to do.
      unsafe { libc::_exit(code) };
   }

   fn follow(steps: &OsStr) -> Option<bool> {
      let gst = gst()?;
      let steps = CString::new(steps.as_bytes()).ok()?;
      let mut answered = false;
      // SAFETY: the pipeline and its bus are ours until they are given back
      // below, and a message is given back once.
      unsafe {
         let pipeline = (gst.launch)(steps.as_ptr(), ptr::null_mut());
         if pipeline.is_null() {
            return None;
         }
         (gst.set_state)(pipeline, PLAYING);
         let bus = (gst.get_bus)(pipeline);
         if !bus.is_null() {
            let message = (gst.pop)(bus, PATIENCE_NS, ENDED_OR_FAILED);
            answered = !message.is_null();
            if answered {
               (gst.drop)(message);
            }
            (gst.unref)(bus);
         }
         (gst.set_state)(pipeline, NULL);
         (gst.unref)(pipeline);
      }
      Some(answered)
   }
}

/// Through Media Foundation, which Discord plays videos with. It is loaded by
/// name, as some editions of Windows come without it.
#[cfg(windows)]
mod media_foundation {
   use std::{
      ffi::{CStr, c_void},
      os::windows::ffi::OsStrExt,
      path::Path,
      ptr,
   };

   use image::RgbaImage;

   use super::Late;

   type Hr = i32;
   type Guid = [u32; 4];

   #[link(name = "kernel32")]
   unsafe extern "system" {
      fn LoadLibraryW(name: *const u16) -> *mut c_void;
      fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
   }

   #[link(name = "ole32")]
   unsafe extern "system" {
      fn CoInitializeEx(reserved: *mut c_void, kind: u32) -> Hr;
      fn CoUninitialize();
   }

   /// `{a-b-c-d..}` as it sits in memory.
   const fn guid(a: u32, b: u16, c: u16, d: [u8; 8]) -> Guid {
      [
         a,
         b as u32 | (c as u32) << 16,
         u32::from_le_bytes([d[0], d[1], d[2], d[3]]),
         u32::from_le_bytes([d[4], d[5], d[6], d[7]]),
      ]
   }

   static PROCESSING: Guid = guid(0xFB39_4F3D, 0xCCF1, 0x42EE, [0xBB, 0xB3, 0xF9, 0xB8, 0x45, 0xD5, 0x68, 0x1D]);
   static MAJOR_TYPE: Guid = guid(0x48EB_A18E, 0xF8C9, 0x4687, [0xBF, 0x11, 0x0A, 0x74, 0xC9, 0xF9, 0x6A, 0x8F]);
   static SUBTYPE: Guid = guid(0xF7E3_4C9A, 0x42E8, 0x4714, [0xB7, 0x4B, 0xCB, 0x29, 0xD7, 0x2C, 0x35, 0xE5]);
   static VIDEO: Guid = guid(0x7364_6976, 0, 0x10, [0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71]);
   static RGB32: Guid = guid(22, 0, 0x10, [0x80, 0, 0, 0xAA, 0, 0x38, 0x9B, 0x71]);
   static FRAME_SIZE: Guid = guid(0x1652_C33D, 0xD6B2, 0x4012, [0xB8, 0x34, 0x72, 0x03, 0x08, 0x49, 0xA3, 0x7D]);
   static STRIDE: Guid = guid(0x644B_4E48, 0x1E02, 0x4516, [0xB0, 0xEB, 0xC0, 0x1C, 0xA9, 0xD4, 0x9A, 0xC6]);

   const ALL_STREAMS: u32 = 0xFFFF_FFFE;
   const FIRST_VIDEO: u32 = 0xFFFF_FFFC;
   /// How many answers without a picture are waited out.
   const READS: usize = 60;
   const LARGEST: usize = 8192;

   /// An object of Media Foundation's, given back when dropped.
   struct Object(*mut c_void);

   impl Object {
      /// Its method at `index`.
      ///
      /// # Safety
      /// `F` must be that method's type.
      unsafe fn method<F>(&self, index: usize) -> F {
         const { assert!(size_of::<F>() == size_of::<usize>()) };
         // SAFETY: a live object starts with its table of methods.
         unsafe {
            let table = *self.0.cast::<*const usize>();
            std::mem::transmute_copy(&*table.add(index))
         }
      }
   }

   impl Drop for Object {
      fn drop(&mut self) {
         // SAFETY: every such object has `Release` there.
         unsafe { self.method::<unsafe extern "system" fn(*mut c_void) -> u32>(2)(self.0) };
      }
   }

   /// What `make` puts out, when it succeeds.
   fn made(make: impl FnOnce(*mut *mut c_void) -> Hr) -> Option<Object> {
      let mut out = ptr::null_mut();
      (make(&raw mut out) >= 0 && !out.is_null()).then(|| Object(out))
   }

   struct Library(*mut c_void);

   impl Library {
      fn open(name: &str) -> Option<Self> {
         let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
         // SAFETY: a NUL-terminated name of a system library.
         let module = unsafe { LoadLibraryW(name.as_ptr()) };
         (!module.is_null()).then_some(Self(module))
      }

      /// # Safety
      /// `F` must be the type of the function `name`.
      unsafe fn function<F>(&self, name: &CStr) -> Option<F> {
         const { assert!(size_of::<F>() == size_of::<usize>()) };
         // SAFETY: the library stays loaded.
         let found = unsafe { GetProcAddress(self.0, name.as_ptr().cast()) };
         // SAFETY: the caller names the type.
         (!found.is_null()).then(|| unsafe { std::mem::transmute_copy(&found) })
      }
   }

   #[expect(clippy::unnecessary_wraps, reason = "GStreamer's can be late")]
   pub fn first_picture(video: &Path) -> Result<Option<RgbaImage>, Late> {
      // SAFETY: undone below on this same thread.
      let ready = unsafe { CoInitializeEx(ptr::null_mut(), 0) } >= 0;
      let picture = read(video);
      if ready {
         // SAFETY: as above, and every object is given back by now.
         unsafe { CoUninitialize() };
      }
      Ok(picture)
   }

   fn read(video: &Path) -> Option<RgbaImage> {
      type Startup = unsafe extern "system" fn(u32, u32) -> Hr;
      type CreateAttributes = unsafe extern "system" fn(*mut *mut c_void, u32) -> Hr;
      type CreateFile = unsafe extern "system" fn(u32, u32, u32, *const u16, *mut *mut c_void) -> Hr;
      type CreateType = unsafe extern "system" fn(*mut *mut c_void) -> Hr;
      type CreateReader = unsafe extern "system" fn(*mut c_void, *mut c_void, *mut *mut c_void) -> Hr;
      type SetNumber = unsafe extern "system" fn(*mut c_void, *const Guid, u32) -> Hr;
      type SetGuid = unsafe extern "system" fn(*mut c_void, *const Guid, *const Guid) -> Hr;
      type Select = unsafe extern "system" fn(*mut c_void, u32, i32) -> Hr;
      type SetType = unsafe extern "system" fn(*mut c_void, u32, *mut u32, *mut c_void) -> Hr;
      const VERSION: u32 = 0x0002_0070;
      const LITE: u32 = 1;
      /// The relay still writes to the file.
      const SHARED: u32 = 2;

      let platform = Library::open("mfplat.dll")?;
      let readers = Library::open("mfreadwrite.dll")?;
      let path: Vec<u16> = video.as_os_str().encode_wide().chain([0]).collect();
      // SAFETY: the functions and methods have these types in Media
      // Foundation's headers, and every pointer lives through its call.
      unsafe {
         if platform.function::<Startup>(c"MFStartup")?(VERSION, LITE) < 0 {
            return None;
         }
         let create = platform.function::<CreateAttributes>(c"MFCreateAttributes")?;
         let options = made(|out| create(out, 1))?;
         options.method::<SetNumber>(21)(options.0, &raw const PROCESSING, 1);
         let open = platform.function::<CreateFile>(c"MFCreateFile")?;
         let bytes = made(|out| open(1, 0, SHARED, path.as_ptr(), out))?;
         let create = readers.function::<CreateReader>(c"MFCreateSourceReaderFromByteStream")?;
         let reader = made(|out| create(bytes.0, options.0, out))?;
         let create = platform.function::<CreateType>(c"MFCreateMediaType")?;
         let kind = made(|out| create(out))?;
         let set = kind.method::<SetGuid>(24);
         set(kind.0, &raw const MAJOR_TYPE, &raw const VIDEO);
         set(kind.0, &raw const SUBTYPE, &raw const RGB32);
         let select = reader.method::<Select>(4);
         select(reader.0, ALL_STREAMS, 0);
         if select(reader.0, FIRST_VIDEO, 1) < 0
            || reader.method::<SetType>(7)(reader.0, FIRST_VIDEO, ptr::null_mut(), kind.0) < 0
         {
            return None;
         }
         picture(&reader)
      }
   }

   /// The first picture `reader` gives, as it is set up.
   ///
   /// # Safety
   /// `reader` must be a source reader that gives RGB32.
   unsafe fn picture(reader: &Object) -> Option<RgbaImage> {
      type GetType = unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> Hr;
      type GetNumber = unsafe extern "system" fn(*mut c_void, *const Guid, *mut u32) -> Hr;
      type GetLong = unsafe extern "system" fn(*mut c_void, *const Guid, *mut u64) -> Hr;
      type ReadSample =
         unsafe extern "system" fn(*mut c_void, u32, u32, *mut u32, *mut u32, *mut i64, *mut *mut c_void) -> Hr;
      type Join = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> Hr;
      type Lock = unsafe extern "system" fn(*mut c_void, *mut *mut u8, *mut u32, *mut u32) -> Hr;
      type Unlock = unsafe extern "system" fn(*mut c_void) -> Hr;
      /// Failed, or at the end.
      const OVER: u32 = 1 | 2;

      // SAFETY: as in `read`.
      unsafe {
         let read = reader.method::<ReadSample>(9);
         let mut sample = None;
         for _ in 0..READS {
            let (mut stream, mut flags, mut time) = (0, 0, 0);
            sample = made(|out| {
               read(reader.0, FIRST_VIDEO, 0, &raw mut stream, &raw mut flags, &raw mut time, out)
            });
            if sample.is_some() || flags & OVER != 0 {
               break;
            }
         }
         let sample = sample?;
         // asked for now, as the size can change with the first picture
         let current = reader.method::<GetType>(6);
         let kind = made(|out| current(reader.0, FIRST_VIDEO, out))?;
         let mut size = 0;
         if kind.method::<GetLong>(8)(kind.0, &raw const FRAME_SIZE, &raw mut size) < 0 {
            return None;
         }
         let (wide, tall) = (usize::try_from(size >> 32).ok()?, usize::try_from(size & 0xFFFF_FFFF).ok()?);
         let mut stride = 0;
         let told = kind.method::<GetNumber>(7)(kind.0, &raw const STRIDE, &raw mut stride) >= 0;
         let stride = if told { stride.cast_signed() } else { i32::try_from(wide * 4).ok()? };
         let row = usize::try_from(stride.unsigned_abs()).ok()?;
         if !(1..=LARGEST).contains(&wide) || !(1..=LARGEST).contains(&tall) || row < wide * 4 {
            return None;
         }
         let join = sample.method::<Join>(41);
         let buffer = made(|out| join(sample.0, out))?;
         let (mut data, mut most, mut len) = (ptr::null_mut(), 0, 0);
         if buffer.method::<Lock>(3)(buffer.0, &raw mut data, &raw mut most, &raw mut len) < 0 {
            return None;
         }
         let bytes = std::slice::from_raw_parts(data, len as usize);
         let mut out = Vec::with_capacity(wide * tall * 4);
         for line in 0..tall {
            // upside down when the stride is negative
            let line = if stride < 0 { tall - 1 - line } else { line };
            let Some(pixels) = bytes.get(line * row..line * row + wide * 4) else {
               break;
            };
            out.extend(pixels.as_chunks::<4>().0.iter().flat_map(|&[b, g, r, _]| [r, g, b, 255]));
         }
         buffer.method::<Unlock>(4)(buffer.0);
         RgbaImage::from_raw(u32::try_from(wide).ok()?, u32::try_from(tall).ok()?, out)
      }
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   fn part(kind: &str, len: usize) -> Vec<u8> {
      let size = u32::try_from(len + 8).unwrap().to_be_bytes();
      [&size[..], kind.as_bytes(), &vec![0; len]].concat()
   }

   #[test]
   fn finds_the_description_ahead_of_the_pictures() {
      let first = [part("ftyp", 24), part("moov", 500), part("mdat", 900)].concat();
      assert_eq!(described_by(&first), Some(32 + 508));
      let last = [part("ftyp", 24), part("mdat", 900), part("moov", 500)].concat();
      assert_eq!(described_by(&last), None);
      // longer than what is there of the file
      let cut = [part("ftyp", 24), part("moov", 5000)].concat();
      assert_eq!(described_by(&cut[..600]), Some(32 + 5008));
      assert_eq!(described_by(b"\x1A\x45\xDF\xA3 and so on"), Some(FIRST));
      assert_eq!(described_by(b"no video"), None);
      assert_eq!(described_by(b""), None);
   }

   #[test]
   fn takes_the_options_off() {
      let url = "https://a.b/c.mp4?ex=1&format=webp&hm=2&width=400&height=300";
      assert_eq!(plain(url), "https://a.b/c.mp4?ex=1&hm=2");
      assert_eq!(plain("https://a.b/c.mp4?format=webp"), "https://a.b/c.mp4");
      assert_eq!(plain("https://a.b/c.mp4"), "https://a.b/c.mp4");
   }
}
