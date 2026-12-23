//! Round pictures on Android 7. Discord asks for a circle with a huge corner
//! radius, which later versions cap at half the view. Android 7 doesn't, and
//! draws nothing at all.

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

use jni_sys::{
   JNIEnv,
   jboolean,
   jclass,
   jfloat,
   jint,
   jlong,
};

use crate::{
   discord_update::property,
   jvm::{
      Class,
      class,
      env,
      on_thread_stack,
      signature,
      static_method,
   },
};

const RENDER_NODE: Class = class!(android::view::RenderNode);
/// The library that holds the original.
const OWNER: &[u8] = b"/libandroid_runtime.so";
/// Pointers in one of ART's method records.
const FIELDS: usize = if cfg!(target_pointer_width = "64") { 7 } else { 8 };

type SetRoundRect = unsafe extern "system" fn(
   *mut JNIEnv,
   jclass,
   jlong,
   jint,
   jint,
   jint,
   jint,
   jfloat,
   jfloat,
) -> jboolean;

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

pub fn start() {
   if !matches!(property(c"ro.build.version.sdk").as_deref(), Some("24" | "25")) {
      return;
   }
   match on_thread_stack(hook).unwrap_or_else(|| Err("no Java".to_owned())) {
      Ok(()) => log::info!("outline: round pictures fixed"),
      Err(err) => log::warn!("outline: could not fix round pictures: {err}"),
   }
}

/// Swaps the function ART calls for `nSetOutlineRoundRect`. `RegisterNatives`
/// can't, as Android 7 aborts when a fast native is registered again.
fn hook() -> Result<(), String> {
   let env = env().ok_or("no Java")?;
   // SAFETY: `env` belongs to this thread. A method id points at ART's record
   // of the method, which is writable, never moves and is FIELDS pointers long.
   unsafe {
      let method = static_method(
         env,
         RENDER_NODE.find(env)?,
         c"nSetOutlineRoundRect",
         signature!((long, int, int, int, int, float, float) -> boolean),
      )?;
      let fields = std::slice::from_raw_parts(method.cast::<AtomicUsize>(), FIELDS);
      let mut natives = fields.iter().filter(|field| in_owner(field.load(Ordering::Acquire)));
      let (Some(native), None) = (natives.next(), natives.next()) else {
         return Err("no single native function".to_owned());
      };
      ORIGINAL.store(native.load(Ordering::Acquire), Ordering::Release);
      native.store(set_round_rect as *const () as usize, Ordering::Release);
   }
   Ok(())
}

/// Whether `address` is in [`OWNER`].
fn in_owner(address: usize) -> bool {
   // SAFETY: `dladdr` takes any address and fills `info` when it finds one.
   unsafe {
      let mut info = mem::zeroed::<libc::Dl_info>();
      libc::dladdr(address as *const c_void, &raw mut info) != 0
         && !info.dli_fname.is_null()
         && CStr::from_ptr(info.dli_fname).to_bytes().ends_with(OWNER)
   }
}

#[expect(clippy::cast_precision_loss, reason = "view sizes are far below 2^23")]
fn capped(radius: f32, width: i32, height: i32) -> f32 {
   radius.min(width.min(height).max(0) as f32 / 2.0)
}

unsafe extern "system" fn set_round_rect(
   env: *mut JNIEnv,
   class: jclass,
   node: jlong,
   left: jint,
   top: jint,
   right: jint,
   bottom: jint,
   radius: jfloat,
   alpha: jfloat,
) -> jboolean {
   let radius = capped(radius, right.saturating_sub(left), bottom.saturating_sub(top));
   // SAFETY: ORIGINAL is set before this is reachable and has this signature.
   unsafe {
      let original = mem::transmute::<usize, SetRoundRect>(ORIGINAL.load(Ordering::Acquire));
      original(env, class, node, left, top, right, bottom, radius, alpha)
   }
}
