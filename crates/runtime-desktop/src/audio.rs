use phoenix_hook::image::Image;
use phoenix_sigs::locate::sunbird;

const IDENTITY: [f32; 5] = [0.0, 0.0, 1.0, 0.0, 0.0];

/// 2.0.100825 moved audio processing into this library, which Discord loads
/// after the loader runs.
#[cfg(windows)]
const MEDIA_CORE: &str = "discord_media_core.dll";

#[cfg(target_os = "linux")]
const MEDIA_CORE: &str = "libdiscord_media_core.so";

pub fn install(image: &Image<'static>) {
   let table = crate::located::get("sunbird::high_pass_coefficients", || {
      sunbird::high_pass_coefficients(image)
   });
   match table {
      Ok(table) => flatten(image, table),
      #[cfg(any(windows, target_os = "linux"))]
      Err(_) => {
         let spawned = std::thread::Builder::new()
            .name("sunbird-audio".to_owned())
            .spawn(flatten_media_core);
         if let Err(err) = spawned {
            log::warn!("audio: {err}, the capture high-pass filter stays on");
         }
      },
      #[cfg(not(any(windows, target_os = "linux")))]
      Err(err) => log::warn!("audio: {err}, the capture high-pass filter stays on"),
   }
}

fn flatten(image: &Image<'static>, table: usize) {
   let bytes: Vec<u8> = IDENTITY
      .iter()
      .cycle()
      .take(sunbird::HIGH_PASS_COEFFICIENTS.len())
      .flat_map(|value| value.to_le_bytes())
      .collect();
   // SAFETY: the table is read only when a capture filter is built, which
   // starts with a call, after this runs.
   match unsafe { image.write_code(table, &bytes) } {
      Ok(()) => log::info!("audio: capture high-pass filter passes audio through"),
      Err(err) => log::warn!("audio: could not flatten the high-pass filter: {err}"),
   }
}

/// Waits for the media core to load and flattens its table.
#[cfg(any(windows, target_os = "linux"))]
fn flatten_media_core() {
   const TRIES: u32 = 240;
   for _ in 0..TRIES {
      // SAFETY: Discord never unloads its media core, so the image outlives
      // the write.
      let loaded = unsafe { Image::loaded() };
      if let Some(core) = loaded
         .into_iter()
         .find(|image| image.file_name().eq_ignore_ascii_case(MEDIA_CORE))
      {
         match sunbird::high_pass_coefficients(&core) {
            Ok(table) => flatten(&core, table),
            Err(err) => log::warn!("audio: {err}, the capture high-pass filter stays on"),
         }
         #[cfg(x86_desktop)]
         crate::capture::install(&core);
         #[cfg(windows)]
         crate::trim::release(&core);
         return;
      }
      std::thread::sleep(std::time::Duration::from_millis(500));
   }
   log::warn!("audio: the media core never loaded, the capture high-pass filter stays on");
}
