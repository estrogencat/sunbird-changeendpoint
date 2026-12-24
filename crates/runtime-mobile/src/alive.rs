//! The app's side of notifications: Sunbird's own Java, which the patcher puts
//! into the app (`crates/patcher/java`).
//!
//! `Connection` keeps the app running with no screen open, `Check` has Android
//! wake it now and then, and `Vault` encrypts what has to outlive the app.
//! Android starts the first two again after it closed the app, and they start
//! Phoenix, which brings Sunbird along.

use std::ffi::c_void;

use jni_sys::{
   JNI_OK,
   JNI_FALSE,
   JNI_TRUE,
   JNIEnv,
   JNINativeMethod,
   jclass,
   jobject,
   jvalue,
};

use crate::{
   bridge,
   install::application,
   java::{
      framed,
      get,
      make,
      string,
   },
   jvm::{
      self,
      Class,
      STRING,
      class,
      jni,
      new_bytes,
      read_bytes,
      signature,
   },
};

const CONNECTION: Class = class!(com::estrogencat::sunbird::Connection);
const CHECK: Class = class!(com::estrogencat::sunbird::Check);
const VAULT: Class = class!(com::estrogencat::sunbird::Vault);
const CONTEXT: Class = class!(android::content::Context);
const INTENT: Class = class!(android::content::Intent);
const COMPONENT_NAME: Class = class!(android::content::ComponentName);
const ACTIVITY_MANAGER: Class = class!(android::app::ActivityManager);
const PROCESS_INFO: Class = class!(android::app::ActivityManager.RunningAppProcessInfo);

/// The importance of a process that only runs a foreground service, and of one
/// with something on screen at most.
const SERVICE: i32 = 125;
const VISIBLE: i32 = 200;

/// Sunbird's class `class`, which an app patched before it had any lacks.
///
/// # Safety
///
/// `env` is the current thread's in a local frame.
unsafe fn own(env: *mut JNIEnv, class: Class) -> Result<jclass, String> {
   // SAFETY: forwarded from the caller. The Application comes from the app.
   unsafe { bridge::jni::load_class(env, application(env)?, class) }
      .ok_or_else(|| "the app has to be patched again for this".to_owned())
}

/// Starts the service that keeps the app running. Android 12 and later only
/// let an app do that while it is on screen.
pub fn stay() -> Result<(), String> {
   service(if api() >= 26 { c"startForegroundService" } else { c"startService" })
}

/// Ends it.
pub fn leave() -> Result<(), String> {
   framed(|env| {
      // SAFETY: `env` is this thread's in a local frame, and each call gets the
      // arguments its signature names.
      unsafe {
         let app = application(env)?;
         let intent = intent(env, app)?;
         let class = jni!(env, GetObjectClass, app);
         let stop = jvm::method(env, class, c"stopService", signature!((INTENT) -> boolean))?;
         jni!(env, CallBooleanMethodA, app, stop, [jvalue { l: intent }].as_ptr());
         jvm::take_exception(env).map_or(Ok(()), Err)
      }
   })
}

fn service(start: &'static std::ffi::CStr) -> Result<(), String> {
   framed(move |env| {
      // SAFETY: as in `leave`.
      unsafe {
         let app = application(env)?;
         let intent = intent(env, app)?;
         get(env, app, start, signature!((INTENT) -> COMPONENT_NAME), &[jvalue { l: intent }])
            .map(|_| ())
      }
   })
}

/// # Safety
///
/// `env` is the current thread's in a local frame, and `app` the Application.
unsafe fn intent(env: *mut JNIEnv, app: jobject) -> Result<jobject, String> {
   // SAFETY: forwarded from the caller.
   unsafe {
      own(env, CONNECTION)?;
      let intent = make(env, INTENT, signature!(() -> void), &[])?;
      let name = string(env, &CONNECTION.dotted().to_string_lossy())?;
      get(env, intent, c"setClassName", signature!((CONTEXT, STRING) -> INTENT), &[
         jvalue { l: app },
         jvalue { l: name },
      ])
   }
}

/// Has Android wake the app every now and then to look for messages, or not.
/// It lasts through restarts of the phone.
pub fn check_often(on: bool) -> Result<(), String> {
   framed(move |env| {
      // SAFETY: as in `leave`.
      unsafe {
         let app = application(env)?;
         let class = own(env, CHECK)?;
         let schedule =
            jvm::static_method(env, class, c"schedule", signature!((CONTEXT, boolean) -> void))?;
         let args = [jvalue { l: app }, jvalue {
            z: if on { JNI_TRUE } else { JNI_FALSE },
         }];
         jni!(env, CallStaticVoidMethodA, class, schedule, args.as_ptr());
         jvm::take_exception(env).map_or(Ok(()), Err)
      }
   })
}

/// Has `Check` call [`crate::notify::check`].
pub fn listen() -> Result<(), String> {
   unsafe extern "system" fn look(_env: *mut JNIEnv, _class: jclass) {
      let _ = std::panic::catch_unwind(crate::notify::check);
   }
   framed(|env| {
      // SAFETY: as in `leave`, and `look` has the signature it is given.
      unsafe {
         let class = own(env, CHECK)?;
         let method = JNINativeMethod {
            name:      c"look".as_ptr().cast_mut(),
            signature: signature!(() -> void).as_ptr().cast_mut(),
            fnPtr:     look as *const () as *mut c_void,
         };
         if jni!(env, RegisterNatives, class, &raw const method, 1) != JNI_OK {
            return Err(jvm::take_exception(env).unwrap_or_default());
         }
         let ready = jni!(env, GetStaticFieldID, class, c"ready".as_ptr(), c"Z".as_ptr());
         if let Some(err) = jvm::take_exception(env) {
            return Err(err);
         }
         jni!(env, SetStaticBooleanField, class, ready, JNI_TRUE);
         Ok(())
      }
   })
}

/// Encrypts `bytes` for this phone alone, or decrypts them again.
pub fn vault(bytes: &[u8], seal: bool) -> Result<Vec<u8>, String> {
   framed(|env| {
      // SAFETY: as in `leave`.
      unsafe {
         let class = own(env, VAULT)?;
         let name = if seal { c"seal" } else { c"open" };
         let method = jvm::static_method(env, class, name, signature!(([byte]) -> [byte]))?;
         let (given, _) = new_bytes(env, bytes).ok_or("no byte array")?;
         let made = jni!(
            env,
            CallStaticObjectMethodA,
            class,
            method,
            [jvalue { l: given }].as_ptr()
         );
         if let Some(err) = jvm::take_exception(env) {
            return Err(err);
         }
         Ok(read_bytes(env, made, None))
      }
   })
}

/// Whether the app is on screen.
pub fn visible() -> bool {
   framed(|env| {
      // SAFETY: as in `leave`, and `importance` is an `int` field.
      unsafe {
         let info = make(env, PROCESS_INFO, signature!(() -> void), &[])?;
         let manager = ACTIVITY_MANAGER.find(env)?;
         let state =
            jvm::static_method(env, manager, c"getMyMemoryState", signature!((PROCESS_INFO) -> void))?;
         jni!(env, CallStaticVoidMethodA, manager, state, [jvalue { l: info }].as_ptr());
         let class = jni!(env, GetObjectClass, info);
         let field = jni!(env, GetFieldID, class, c"importance".as_ptr(), c"I".as_ptr());
         if let Some(err) = jvm::take_exception(env) {
            return Err(err);
         }
         let importance = jni!(env, GetIntField, info, field);
         Ok(importance <= VISIBLE && importance != SERVICE)
      }
   })
   .unwrap_or(false)
}

/// Android's API level.
fn api() -> u32 {
   crate::discord_update::property(c"ro.build.version.sdk")
      .and_then(|sdk| sdk.parse().ok())
      .unwrap_or(0)
}
