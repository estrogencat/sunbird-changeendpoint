//! The app icon on Windows: the shortcuts that start the launcher, which the
//! Start Menu and the Desktop draw at once.
//!
//! The taskbar follows when Discord next starts. Windows 11 draws a running
//! Discord's button from the Start Menu shortcut that carries Discord's
//! `AppUserModelID`, not from the window's own icon (measured on 2.0.100825:
//! `WM_SETICON` and the class icon changed nothing there), and reads that
//! shortcut's icon once per start.

use std::{
   ffi::{
      OsStr,
      OsString,
      c_void,
   },
   os::windows::ffi::{
      OsStrExt as _,
      OsStringExt as _,
   },
   path::{
      Path,
      PathBuf,
   },
   ptr,
   slice,
};

use crate::Error;

pub fn set(icon: Option<&Path>) -> Result<(), Error> {
   shortcuts(icon)
}

#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);

impl Guid {
   #[expect(
      clippy::cast_possible_truncation,
      reason = "splits the u128 into its fields"
   )]
   const fn new(value: u128) -> Self {
      Self(
         (value >> 96) as u32,
         (value >> 80) as u16,
         (value >> 64) as u16,
         (value as u64).to_be_bytes(),
      )
   }
}

const FOLDER_PROGRAMS: Guid = Guid::new(0xA77F_5D77_2E2B_44C3_A6A2_ABA6_0105_4A51);
const FOLDER_DESKTOP: Guid = Guid::new(0xB4BF_CC3A_DB2C_424C_B029_7FE9_9A87_C641);
const FOLDER_USER_PINNED: Guid = Guid::new(0x9E39_95AB_1F9C_4F13_B827_48B2_4B6C_7174);
const SHELL_LINK: Guid = Guid::new(0x0002_1401_0000_0000_C000_0000_0000_0046);
const ISHELL_LINK_W: Guid = Guid::new(0x0002_14F9_0000_0000_C000_0000_0000_0046);
const IPERSIST_FILE: Guid = Guid::new(0x0000_010B_0000_0000_C000_0000_0000_0046);

const APARTMENT_THREADED: u32 = 2;
const INPROC_SERVER: u32 = 1;
/// `MAX_PATH`, which `GetPath` truncates to.
const MAX_PATH: u16 = 260;
/// `SHCNE_UPDATEITEM` with `SHCNF_PATHW`: this file changed.
const UPDATE_ITEM: (i32, u32) = (0x2000, 0x0005);

/// The common prefix of every COM interface's vtable.
#[repr(C)]
struct Unknown {
   query_interface: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32,
   _add_ref:        usize,
   release:         unsafe extern "system" fn(*mut c_void) -> u32,
}

/// `IShellLinkW`'s vtable, with the slots this does not call left as padding.
#[repr(C)]
struct ShellLink {
   unknown:  Unknown,
   get_path: unsafe extern "system" fn(*mut c_void, *mut u16, i32, *mut c_void, u32) -> i32,
   _to_icon: [usize; 13],
   set_icon: unsafe extern "system" fn(*mut c_void, *const u16, i32) -> i32,
}

/// `IPersistFile`'s vtable up to `Save`.
#[repr(C)]
struct PersistFile {
   _unknown: [usize; 5],
   load:     unsafe extern "system" fn(*mut c_void, *const u16, u32) -> i32,
   save:     unsafe extern "system" fn(*mut c_void, *const u16, i32) -> i32,
}

#[link(name = "ole32")]
unsafe extern "system" {
   fn CoInitializeEx(reserved: *mut c_void, model: u32) -> i32;
   fn CoUninitialize();
   fn CoCreateInstance(
      class: *const Guid,
      outer: *mut c_void,
      context: u32,
      interface: *const Guid,
      out: *mut *mut c_void,
   ) -> i32;
   fn CoTaskMemFree(ptr: *mut c_void);
}

#[link(name = "shell32")]
unsafe extern "system" {
   fn SHGetKnownFolderPath(
      folder: *const Guid,
      flags: u32,
      token: *mut c_void,
      path: *mut *mut u16,
   ) -> i32;
   fn SHChangeNotify(event: i32, flags: u32, item: *const c_void, other: *const c_void);
}

/// A COM object, released on drop. Every interface's vtable starts with
/// `IUnknown`, so `release` is always the third slot.
struct Com(*mut c_void);

impl Com {
   fn vtable<T>(&self) -> &T {
      // SAFETY: a COM object starts with a pointer to its vtable.
      unsafe { &**self.0.cast::<*const T>() }
   }
}

impl Drop for Com {
   fn drop(&mut self) {
      // SAFETY: the object is live and this guard holds its reference.
      unsafe { (self.vtable::<Unknown>().release)(self.0) };
   }
}

fn check(result: i32, call: &str) -> Result<(), Error> {
   if result < 0 {
      return Err(Error::Platform {
         message: format!("{call} failed ({result:#x})"),
      });
   }
   Ok(())
}

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
   text.as_ref().encode_wide().chain([0]).collect()
}

/// A known folder's path, which follows a OneDrive-redirected desktop.
fn known_folder(id: &Guid) -> Result<PathBuf, Error> {
   let mut raw = ptr::null_mut::<u16>();
   // SAFETY: `raw` receives a CoTaskMem string, freed below.
   check(
      unsafe { SHGetKnownFolderPath(id, 0, ptr::null_mut(), &raw mut raw) },
      "SHGetKnownFolderPath",
   )?;
   // SAFETY: the call succeeded, so `raw` is a NUL-terminated string.
   let path = unsafe {
      let mut len = 0;
      while *raw.add(len) != 0 {
         len += 1;
      }
      OsString::from_wide(slice::from_raw_parts(raw, len))
   };
   // SAFETY: allocated by `SHGetKnownFolderPath`.
   unsafe { CoTaskMemFree(raw.cast()) };
   Ok(path.into())
}

/// Points the icon of `shortcut` at `icon` when it starts `launcher`.
fn point(shortcut: &Path, launcher: &Path, icon: &[u16]) -> Result<(), Error> {
   let mut raw = ptr::null_mut();
   // SAFETY: COM is initialized on this thread.
   check(
      unsafe {
         CoCreateInstance(
            &SHELL_LINK,
            ptr::null_mut(),
            INPROC_SERVER,
            &ISHELL_LINK_W,
            &raw mut raw,
         )
      },
      "CoCreateInstance",
   )?;
   let link = Com(raw);
   let shell = link.vtable::<ShellLink>();
   let mut raw = ptr::null_mut();
   // SAFETY: a live `IShellLinkW`.
   check(
      unsafe { (shell.unknown.query_interface)(link.0, &IPERSIST_FILE, &raw mut raw) },
      "QueryInterface",
   )?;
   let file = Com(raw);
   let persist = file.vtable::<PersistFile>();
   let path = wide(shortcut);
   // SAFETY: a live `IPersistFile` and a NUL-terminated path. 0 is
   // STGM_READ, so read-only or broken shortcuts for other apps are skipped
   // without failing the update.
   if let Err(err) = check(unsafe { (persist.load)(file.0, path.as_ptr(), 0) }, "Load") {
      log::debug!("app icon: {}: {err}", shortcut.display());
      return Ok(());
   }
   let mut target = [0u16; MAX_PATH as usize];
   // SAFETY: a live `IShellLinkW` and a buffer of the length passed.
   if let Err(err) = check(
      unsafe {
         (shell.get_path)(
            link.0,
            target.as_mut_ptr(),
            i32::from(MAX_PATH),
            ptr::null_mut(),
            0,
         )
      },
      "GetPath",
   ) {
      log::debug!("app icon: {}: {err}", shortcut.display());
      return Ok(());
   }
   let len = target
      .iter()
      .position(|&unit| unit == 0)
      .unwrap_or(target.len());
   let target = PathBuf::from(OsString::from_wide(&target[..len]));
   if !target
      .as_os_str()
      .eq_ignore_ascii_case(launcher.as_os_str())
   {
      return Ok(());
   }
   // SAFETY: live interfaces and NUL-terminated strings. 2 is STGM_READWRITE,
   // since `Save` with a null name writes back to the loaded file.
   unsafe {
      check((persist.load)(file.0, path.as_ptr(), 2), "Load")?;
      check(
         (shell.set_icon)(link.0, icon.as_ptr(), 0),
         "SetIconLocation",
      )?;
      check((persist.save)(file.0, ptr::null(), 1), "Save")?;
      SHChangeNotify(
         UPDATE_ITEM.0,
         UPDATE_ITEM.1,
         path.as_ptr().cast(),
         ptr::null(),
      );
   }
   Ok(())
}

/// Points every Start Menu, Desktop and taskbar shortcut that starts the
/// launcher at `icon`, or back at Discord's executable, where the launcher
/// takes their icon from (`crates/inject/src/shortcuts.rs`).
fn shortcuts(icon: Option<&Path>) -> Result<(), Error> {
   let Some(launcher) = super::launcher() else {
      return Ok(());
   };
   let own;
   let icon = if let Some(icon) = icon {
      icon
   } else {
      own = std::env::current_exe().map_err(|err| {
         Error::Platform {
            message: format!("Discord's executable: {err}"),
         }
      })?;
      &own
   };
   let icon = wide(icon);
   // SAFETY: balanced by the `CoUninitialize` below when it succeeds. A
   // thread that already chose the other model (RPC_E_CHANGED_MODE) still
   // has COM up, and is not ours to shut down.
   let started = unsafe { CoInitializeEx(ptr::null_mut(), APARTMENT_THREADED) } >= 0;
   let pointed = (|| {
      let folders = [
         known_folder(&FOLDER_PROGRAMS)?,
         known_folder(&FOLDER_DESKTOP)?,
         known_folder(&FOLDER_USER_PINNED)?.join("TaskBar"),
      ];
      // Every shortcut is tried, so one that fails to load leaves the rest.
      let mut failure = None;
      for shortcut in folders
         .iter()
         .filter_map(|folder| std::fs::read_dir(folder).ok())
         .flatten()
         .filter_map(Result::ok)
         .map(|entry| entry.path())
         .filter(|path| {
            path
               .extension()
               .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"))
         })
      {
         if let Err(err) = point(&shortcut, &launcher, &icon) {
            log::debug!("app icon: {}: {err}", shortcut.display());
            failure.get_or_insert(err);
         }
      }
      failure.map_or(Ok(()), Err)
   })();
   if started {
      // SAFETY: pairs with the successful `CoInitializeEx` above, after every
      // COM object here was released.
      unsafe { CoUninitialize() };
   }
   pointed
}
