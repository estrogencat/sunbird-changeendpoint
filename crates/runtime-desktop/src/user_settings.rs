//! Discord's own user settings update,
//! [`phoenix_sigs::locate::settings::user_settings_set`], used to turn the
//! account's switches on and off, and set its texts, locally instead of sending
//! a raw settings-proto request.

use std::{
   ffi::c_void,
   sync::OnceLock,
};

use phoenix_runtime::discord::DiscordError;

/// `status.show_current_game`'s dotted key in Discord's settings handler.
pub const GAME_ACTIVITY: &str = "status.show_current_game";

/// The account's status, and what it can be.
const STATUS: &str = "status.status";
const STATUSES: [&str; 4] = ["online", "idle", "dnd", "invisible"];

/// The tagged value Discord's settings handler takes for a bool setting.
const BOOL_TAG: u64 = 0x8000_0000_0000_0001;
/// And for a text one.
const TEXT_TAG: u64 = 0x8000_0000_0000_0003;

/// The handler's return buffer, a `Result` Discord writes in its first word.
/// Its error enum uses discriminants 0..=0x20, so `Ok(())` is the niche value
/// `0xFFFFFFFF`.
const RESULT_SIZE: usize = 0x80;

/// A bool setting value as Discord's `ops/settings.rs` handler reads it.
#[repr(C)]
struct BoolValue {
   tag:   u64,
   value: u64,
}

/// A text setting value, a `String` after the tag. The handler takes it by
/// reference and parses it.
#[repr(C)]
struct TextValue {
   tag:      u64,
   /// 0, so that nothing could ever free text of ours.
   capacity: usize,
   text:     *const u8,
   len:      usize,
}

/// The located setter, callable x86-style through an arm64 `sret` thunk.
static SETTER: OnceLock<usize> = OnceLock::new();

type SetFn = unsafe extern "C" fn(
   out: *mut u8,
   client: *const c_void,
   key: *const u8,
   key_len: usize,
   value: *const c_void,
) -> *mut u8;

pub fn install(ix: &crate::located::LazyIndex<'_>) {
   match crate::located::USER_SETTINGS_SET.get(ix) {
      Ok(func) => {
         match crate::sret_wrap(func) {
            Ok(call) => {
               let _ = SETTER.set(call);
            },
            Err(err) => log::warn!("user settings set: {err}"),
         }
      },
      Err(err) => log::warn!("user settings set: {err}"),
   }
}

/// Turns switch `key` on or off for the account in front through Discord's
/// own settings update, which validates the setting, updates local state and
/// schedules Discord's settings save. A key that names no switch is refused.
pub fn set_switch(key: &str, on: bool) -> Result<(), DiscordError> {
   let value = BoolValue {
      tag:   BOOL_TAG,
      value: u64::from(on),
   };
   // SAFETY: a value as the handler reads a bool setting's.
   unsafe { set(key, (&raw const value).cast()) }
}

/// Sets text setting `key`, as [`set_switch`] does a switch. Discord takes any
/// text for the status, so one it has no name for is refused here.
pub fn set_text(key: &str, text: &str) -> Result<(), DiscordError> {
   if key == STATUS && !STATUSES.contains(&text) {
      return Err(DiscordError::SettingRefused {
         setting: key.to_owned(),
      });
   }
   let value = TextValue {
      tag:      TEXT_TAG,
      capacity: 0,
      text:     text.as_ptr(),
      len:      text.len(),
   };
   // SAFETY: a value as the handler reads a text setting's.
   unsafe { set(key, (&raw const value).cast()) }
}

/// # Safety
///
/// `value` is a tagged value as Discord's settings handler reads one, that
/// outlives the call.
unsafe fn set(key: &str, value: *const c_void) -> Result<(), DiscordError> {
   let setter = *SETTER.get().ok_or(DiscordError::NotInBuild {
      what: "Discord's user settings setter",
   })?;
   let client = crate::clients::for_front().ok_or(DiscordError::NoSession)?;
   let handle = client;
   let mut out = [0u8; RESULT_SIZE];
   // SAFETY: `setter` is the located `ops/settings.rs` handler, wrapped as
   // x86-style sret on arm64; `handle` is one of the client `Arc`s kept alive
   // by `clients`, passed as the one-word `&Client` handle Discord's callers
   // use; `key` outlives the call and the caller vouches for `value`.
   let _ = unsafe {
      std::mem::transmute::<usize, SetFn>(setter)(
         out.as_mut_ptr(),
         (&raw const handle).cast(),
         key.as_ptr(),
         key.len(),
         value,
      )
   };
   let status = u32::from_ne_bytes([out[0], out[1], out[2], out[3]]);
   if status == u32::MAX {
      Ok(())
   } else {
      Err(DiscordError::SettingRefused {
         setting: key.to_owned(),
      })
   }
}
