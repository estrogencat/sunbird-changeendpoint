//! Round pictures on Android 7. Discord asks for a circle with a huge corner
//! radius, which later versions cap at half the view. Android 7 doesn't, and
//! draws nothing at all.

use std::{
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
   jvm::{
      class,
      signature,
   },
   natives::{
      self,
      Native,
   },
};

const SET_ROUND_RECT: Native = Native {
   class:     class!(android::view::RenderNode),
   name:      c"nSetOutlineRoundRect",
   signature: signature!((long, int, int, int, int, float, float) -> boolean),
   library:   b"/libandroid_runtime.so",
};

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
   if !natives::android_7() {
      return;
   }
   // SAFETY: `set_round_rect` has the original's signature.
   match unsafe { natives::swap(&SET_ROUND_RECT, set_round_rect as *const (), &ORIGINAL) } {
      Ok(()) => log::info!("outline: round pictures fixed"),
      Err(err) => log::warn!("outline: could not fix round pictures: {err}"),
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
