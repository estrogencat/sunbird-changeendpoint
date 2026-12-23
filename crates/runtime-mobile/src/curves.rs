//! Newer encryption on Android 7.0, whose own networking only offers the
//! P-256 curve though it knows more. Some Spacebar servers want another.

use std::{
   ffi::{
      c_int,
      c_void,
   },
   mem,
   sync::{
      OnceLock,
      atomic::{
         AtomicUsize,
         Ordering,
      },
   },
};

use jni_sys::{
   JNIEnv,
   jclass,
   jlong,
};

use crate::{
   jvm::{
      class,
      library_symbol,
      signature,
   },
   natives::{
      self,
      Native,
   },
};

const SSL_NEW: Native = Native {
   class:     class!(com::android::org::conscrypt::NativeCrypto),
   name:      c"SSL_new",
   signature: signature!((long) -> long),
   library:   b"/libjavacrypto.so",
};
/// `NID_X25519`, `NID_X9_62_prime256v1`, `NID_secp384r1` and `NID_secp521r1`.
const CURVES: [c_int; 4] = [948, 415, 715, 716];

type SslNew = unsafe extern "system" fn(*mut JNIEnv, jclass, jlong) -> jlong;
type SetCurves = unsafe extern "C" fn(*mut c_void, *const c_int, usize) -> c_int;

static ORIGINAL: AtomicUsize = AtomicUsize::new(0);
static SET_CURVES: OnceLock<SetCurves> = OnceLock::new();

pub fn start() {
   if !natives::android_7() {
      return;
   }
   let set = library_symbol(b"libssl.so", b"SSL_set1_curves");
   if set.is_null() {
      log::warn!("curves: no SSL_set1_curves");
      return;
   }
   // SAFETY: the symbol is BoringSSL's `int SSL_set1_curves(SSL *, const int *,
   // size_t)`.
   let _ = SET_CURVES.set(unsafe { mem::transmute::<*mut c_void, SetCurves>(set) });
   // SAFETY: `ssl_new` has the original's signature.
   match unsafe { natives::swap(&SSL_NEW, ssl_new as *const (), &ORIGINAL) } {
      Ok(()) => log::info!("curves: offering newer ones"),
      Err(err) => log::warn!("curves: could not offer newer ones: {err}"),
   }
}

unsafe extern "system" fn ssl_new(env: *mut JNIEnv, class: jclass, context: jlong) -> jlong {
   // SAFETY: ORIGINAL is set before this is reachable and has this signature.
   // It returns a new `SSL *`, or 0 with an exception pending.
   unsafe {
      let original = mem::transmute::<usize, SslNew>(ORIGINAL.load(Ordering::Acquire));
      let ssl = original(env, class, context);
      if ssl != 0
         && let Some(set) = SET_CURVES.get()
      {
         // A refusal leaves the connection with the curve it had.
         set(ssl as *mut c_void, CURVES.as_ptr(), CURVES.len());
      }
      ssl
   }
}
