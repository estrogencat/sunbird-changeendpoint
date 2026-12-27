//! Streams at the full frame rate.
//!
//! The system leaves out pictures that come sooner than a stream with 60 a
//! second needs them. One that is a bit early is skipped, and the next only
//! comes a whole refresh later. That hit up to 27% of them, for everyone who
//! watched.

use phoenix_hook::image::Image;
use phoenix_sigs::locate::sunbird;

/// The least time between two pictures is this over the frame rate, in units of
/// 100 ns. Windows goes by 16 ms unless told, and Discord has a number for it
/// that it never tells. Even 60 a second come unevenly, after 11 ms at times on
/// a screen with 180 Hz, so this only asks for 4 ms. Discord takes no more than
/// it needs.
#[cfg(windows)]
const SECOND: u32 = 2_400_000;

/// Linux gets this as the highest frame rate, so it leaves nothing out and
/// Discord does it, which goes by when each picture is due.
#[cfg(target_os = "linux")]
const HIGHEST: u32 = 240;

/// Takes the media core, before anything is captured.
pub fn install(core: &Image<'static>) {
   match raise(core) {
      Ok(()) => log::info!("capture: streams keep their full frame rate"),
      Err(err) => log::warn!("capture: {err}, streams may drop pictures"),
   }
}

#[cfg(windows)]
fn raise(core: &Image<'static>) -> Result<(), String> {
   const NOP: u8 = 0x90;
   let limit = sunbird::capture_limit(core)?;
   write(core, limit.second, &SECOND.to_le_bytes())?;
   write(core, limit.skip, &[NOP; 2])
}

#[cfg(target_os = "linux")]
fn raise(core: &Image<'static>) -> Result<(), String> {
   write(core, sunbird::offered_frame_rate(core)?, &HIGHEST.to_le_bytes())
}

fn write(core: &Image<'static>, at: usize, bytes: &[u8]) -> Result<(), String> {
   // SAFETY: only the start of a stream runs this, which needs an account.
   unsafe { core.write_code(at, bytes) }.map_err(|err| err.to_string())
}
