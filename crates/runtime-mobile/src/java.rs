//! Java calls by name, for code that runs seldom enough to look each method
//! up as it goes.

use std::{
   ffi::CStr,
   ptr,
};

use jni_sys::{
   JNIEnv,
   jint,
   jobject,
   jvalue,
};

use crate::{
   install::checked,
   jvm::{
      self,
      Class,
      clear_exception,
      jni,
      method,
      static_method,
      take_exception,
   },
};

/// Runs `work` on this thread in a local frame, which frees every reference it
/// makes.
pub fn framed<R: Send>(
   work: impl FnOnce(*mut JNIEnv) -> Result<R, String> + Send,
) -> Result<R, String> {
   jvm::on_thread_stack(|| {
      let env = jvm::env().ok_or("no JNI env")?;
      // SAFETY: `env` is this thread's, and the frame is popped below.
      unsafe {
         if jni!(env, PushLocalFrame, 64) != 0 {
            clear_exception(env);
            return Err("out of local references".to_owned());
         }
         let result = work(env);
         jni!(env, PopLocalFrame, ptr::null_mut());
         result
      }
   })
   .unwrap_or_else(|| Err("no thread to run Java on".to_owned()))
}

/// Everything here needs `env` to be the current thread's `JNIEnv` inside a
/// local frame, live objects, and arguments that fit `signature`.
unsafe fn thrown(env: *mut JNIEnv) -> Result<(), String> {
   // SAFETY: forwarded from the caller.
   unsafe { take_exception(env) }.map_or(Ok(()), Err)
}

/// Calls `object`'s method `name`, which returns an object, null included.
///
/// # Safety
///
/// As [`thrown`].
pub unsafe fn get(
   env: *mut JNIEnv,
   object: jobject,
   name: &CStr,
   signature: &CStr,
   args: &[jvalue],
) -> Result<jobject, String> {
   // SAFETY: forwarded from the caller.
   unsafe {
      let class = jni!(env, GetObjectClass, object);
      let method = method(env, class, name, signature)?;
      let result = jni!(env, CallObjectMethodA, object, method, args.as_ptr());
      thrown(env)?;
      Ok(result)
   }
}

/// [`get`] for a method that returns nothing.
///
/// # Safety
///
/// As [`thrown`].
pub unsafe fn run(
   env: *mut JNIEnv,
   object: jobject,
   name: &CStr,
   signature: &CStr,
   args: &[jvalue],
) -> Result<(), String> {
   // SAFETY: forwarded from the caller.
   unsafe {
      let class = jni!(env, GetObjectClass, object);
      let method = method(env, class, name, signature)?;
      jni!(env, CallVoidMethodA, object, method, args.as_ptr());
      thrown(env)
   }
}

/// [`get`] for a method that returns an `int`.
///
/// # Safety
///
/// As [`thrown`].
pub unsafe fn int(
   env: *mut JNIEnv,
   object: jobject,
   name: &CStr,
   signature: &CStr,
   args: &[jvalue],
) -> Result<jint, String> {
   // SAFETY: forwarded from the caller.
   unsafe {
      let class = jni!(env, GetObjectClass, object);
      let method = method(env, class, name, signature)?;
      let result = jni!(env, CallIntMethodA, object, method, args.as_ptr());
      thrown(env)?;
      Ok(result)
   }
}

/// Calls the static `name` of `class`, which returns an object.
///
/// # Safety
///
/// As [`thrown`].
pub unsafe fn get_static(
   env: *mut JNIEnv,
   class: Class,
   name: &CStr,
   signature: &CStr,
   args: &[jvalue],
) -> Result<jobject, String> {
   // SAFETY: forwarded from the caller.
   unsafe {
      let class = class.find(env)?;
      let method = static_method(env, class, name, signature)?;
      let result = jni!(env, CallStaticObjectMethodA, class, method, args.as_ptr());
      checked(env, result, "a static call gave nothing")
   }
}

/// A new `class`.
///
/// # Safety
///
/// As [`thrown`].
pub unsafe fn make(
   env: *mut JNIEnv,
   class: Class,
   signature: &CStr,
   args: &[jvalue],
) -> Result<jobject, String> {
   // SAFETY: forwarded from the caller.
   unsafe {
      let class = class.find(env)?;
      let init = method(env, class, c"<init>", signature)?;
      let made = jni!(env, NewObjectA, class, init, args.as_ptr());
      checked(env, made, "a constructor failed")
   }
}

/// A Java string, which `NewStringUTF` can't make of text with emoji.
///
/// # Safety
///
/// As [`thrown`].
pub unsafe fn string(env: *mut JNIEnv, text: &str) -> Result<jobject, String> {
   let units = text.encode_utf16().collect::<Vec<_>>();
   let len = jint::try_from(units.len()).map_err(|err| err.to_string())?;
   // SAFETY: forwarded from the caller, and Java copies the units.
   unsafe {
      let made = jni!(env, NewString, units.as_ptr(), len);
      checked(env, made, "no string")
   }
}

/// An object kept past its local frame, on any thread.
pub struct Kept(jobject);

// SAFETY: a global reference is valid on every thread.
unsafe impl Send for Kept {}
// SAFETY: as above, and it never changes.
unsafe impl Sync for Kept {}

impl Kept {
   /// # Safety
   ///
   /// As [`thrown`].
   pub unsafe fn new(env: *mut JNIEnv, object: jobject) -> Result<Self, String> {
      // SAFETY: forwarded from the caller.
      let kept = unsafe { jni!(env, NewGlobalRef, object) };
      if kept.is_null() {
         return Err("out of global references".to_owned());
      }
      Ok(Self(kept))
   }

   pub const fn object(&self) -> jobject {
      self.0
   }
}

impl Drop for Kept {
   fn drop(&mut self) {
      let kept = self.0 as usize;
      let _ = framed(move |env| {
         // SAFETY: made by `new` and never used again.
         unsafe { jni!(env, DeleteGlobalRef, kept as jobject) };
         Ok(())
      });
   }
}
