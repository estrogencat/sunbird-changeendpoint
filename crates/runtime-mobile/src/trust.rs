//! Secure connections on Android 7, which is too old for most Spacebar
//! servers: it doesn't trust Let's Encrypt, and its own networking lacks the
//! encryption some of them need. Google Play services brings a newer one.

use std::{
   ffi::CStr,
   ptr,
   thread,
};

use jni_sys::{
   JNIEnv,
   jobject,
   jvalue,
};

use crate::{
   discord_update::property,
   install::{
      application,
      checked,
   },
   jvm::{
      Class,
      STRING,
      CLASS,
      CLASS_LOADER,
      class,
      env,
      jni,
      method,
      new_bytes,
      on_thread_stack,
      signature,
      static_method,
      take_exception,
   },
};

const ROOT: &[u8] = include_bytes!("isrg-root-x1.der");
/// Android 8, where every phone has the certificate.
const TRUSTED_SINCE: u32 = 26;
const FAILED: &str = "nothing came back";
const PLAY_SERVICES: &CStr = c"com.google.android.gms";
const PROVIDER: &CStr = c"com.google.android.gms.common.security.ProviderInstallerImpl";
/// `CONTEXT_INCLUDE_CODE | CONTEXT_IGNORE_SECURITY`
const WITH_CODE: i32 = 3;

const INPUT_STREAM: Class = class!(java::io::InputStream);
const BYTES_STREAM: Class = class!(java::io::ByteArrayInputStream);
const CONTEXT: Class = class!(android::content::Context);
const LIST: Class = class!(java::util::List);
const OBJECT: Class = class!(java::lang::Object);
const KEY_STORE: Class = class!(java::security::KeyStore);
const CERTIFICATE: Class = class!(java::security::cert::Certificate);
const CERTIFICATES: Class = class!(java::security::cert::CertificateFactory);
const APP_CONFIG: Class = class!(android::security::net::config::ApplicationConfig);
const CONFIG: Class = class!(android::security::net::config::NetworkSecurityConfig);
const SOURCE: Class = class!(android::security::net::config::CertificateSource);
const STORE_SOURCE: Class = class!(android::security::net::config::KeyStoreCertificateSource);
const ENTRY: Class = class!(android::security::net::config::CertificatesEntryRef);

pub fn start() {
   let sdk = property(c"ro.build.version.sdk").and_then(|sdk| sdk.parse::<u32>().ok());
   if sdk.is_none_or(|sdk| sdk >= TRUSTED_SINCE) {
      return;
   }
   run("add Let's Encrypt's certificate", add_root);
   // This loads a library, which waits until Android is done loading ours.
   thread::spawn(|| {
      run("use Play services for connections", use_play_services);
   });
}

fn run(what: &str, step: unsafe fn(*mut JNIEnv) -> Result<(), String>) {
   match on_thread_stack(|| framed(step)).unwrap_or_else(|| Err("no Java".to_owned())) {
      Ok(()) => log::info!("trust: {what}: done"),
      Err(err) => log::warn!("trust: {what}: {err}"),
   }
}

fn framed(step: unsafe fn(*mut JNIEnv) -> Result<(), String>) -> Result<(), String> {
   let env = env().ok_or("no Java")?;
   // SAFETY: `env` belongs to this thread, and every call below passes
   // references made on it with the argument types its signature names.
   unsafe {
      if jni!(env, PushLocalFrame, 32) != 0 {
         return Err(failed(env));
      }
      let result = step(env);
      jni!(env, PopLocalFrame, ptr::null_mut());
      result
   }
}

/// # Safety
///
/// `env` is the current thread's `JNIEnv`.
unsafe fn failed(env: *mut JNIEnv) -> String {
   // SAFETY: forwarded from the caller.
   unsafe { take_exception(env) }.unwrap_or_else(|| FAILED.to_owned())
}

/// Puts the certificate in the list the app checks connections against.
/// Android reads that list on every check.
///
/// # Safety
///
/// `env` is the current thread's `JNIEnv` inside a local frame.
unsafe fn add_root(env: *mut JNIEnv) -> Result<(), String> {
   // SAFETY: forwarded from the caller.
   unsafe {
      let source = store_source(env)?;
      let entry_class = ENTRY.find(env)?;
      let init = method(env, entry_class, c"<init>", signature!((SOURCE, boolean) -> void))?;
      let args = [jvalue { l: source }, jvalue { z: false }];
      let entry = checked(env, jni!(env, NewObjectA, entry_class, init, args.as_ptr()), FAILED)?;

      let app_class = APP_CONFIG.find(env)?;
      let default = static_method(
         env,
         app_class,
         c"getDefaultInstance",
         signature!(() -> APP_CONFIG),
      )?;
      let app = jni!(env, CallStaticObjectMethodA, app_class, default, ptr::null());
      let app = checked(env, app, FAILED)?;
      let for_host = method(
         env,
         app_class,
         c"getConfigForHostname",
         signature!((STRING) -> CONFIG),
      )?;
      let args = [jvalue {
         l: checked(env, jni!(env, NewStringUTF, c"".as_ptr()), FAILED)?,
      }];
      let config = jni!(env, CallObjectMethodA, app, for_host, args.as_ptr());
      let config = checked(env, config, FAILED)?;

      let entries = jni!(
         env,
         GetFieldID,
         CONFIG.find(env)?,
         c"mCertificatesEntryRefs".as_ptr(),
         signature!(@type [] [LIST]).as_ptr()
      );
      if entries.is_null() {
         return Err(failed(env));
      }
      let entries = checked(env, jni!(env, GetObjectField, config, entries), FAILED)?;
      let add = method(env, LIST.find(env)?, c"add", signature!((OBJECT) -> boolean))?;
      jni!(env, CallBooleanMethodA, entries, add, [jvalue { l: entry }].as_ptr());
      if jni!(env, ExceptionCheck) {
         return Err(failed(env));
      }
   }
   Ok(())
}

/// Has Play services put its own networking before the system's.
///
/// # Safety
///
/// `env` is the current thread's `JNIEnv` inside a local frame.
unsafe fn use_play_services(env: *mut JNIEnv) -> Result<(), String> {
   // SAFETY: forwarded from the caller.
   unsafe {
      let app = application(env)?;
      let context_class = CONTEXT.find(env)?;
      let open = method(
         env,
         context_class,
         c"createPackageContext",
         signature!((STRING, int) -> CONTEXT),
      )?;
      let name = jni!(env, NewStringUTF, PLAY_SERVICES.as_ptr());
      let args = [jvalue { l: name }, jvalue { i: WITH_CODE }];
      let services = jni!(env, CallObjectMethodA, app, open, args.as_ptr());
      let services = checked(env, services, "no Play services")?;

      let loader = method(
         env,
         context_class,
         c"getClassLoader",
         signature!(() -> CLASS_LOADER),
      )?;
      let loader = jni!(env, CallObjectMethodA, services, loader, ptr::null());
      let loader = checked(env, loader, FAILED)?;
      let load = method(
         env,
         CLASS_LOADER.find(env)?,
         c"loadClass",
         signature!((STRING) -> CLASS),
      )?;
      let args = [jvalue {
         l: jni!(env, NewStringUTF, PROVIDER.as_ptr()),
      }];
      let provider = jni!(env, CallObjectMethodA, loader, load, args.as_ptr());
      let provider = checked(env, provider, FAILED)?;
      let insert = static_method(
         env,
         provider,
         c"insertProvider",
         signature!((CONTEXT) -> void),
      )?;
      let args = [jvalue { l: services }];
      jni!(env, CallStaticVoidMethodA, provider, insert, args.as_ptr());
      if jni!(env, ExceptionCheck) {
         return Err(failed(env));
      }
   }
   Ok(())
}

/// A certificate source holding only [`ROOT`].
///
/// # Safety
///
/// `env` is the current thread's `JNIEnv` inside a local frame.
unsafe fn store_source(env: *mut JNIEnv) -> Result<jobject, String> {
   // SAFETY: forwarded from the caller.
   unsafe {
      let (bytes, _) = new_bytes(env, ROOT).ok_or("no Java")?;
      let stream_class = BYTES_STREAM.find(env)?;
      let init = method(env, stream_class, c"<init>", signature!(([byte]) -> void))?;
      let args = [jvalue { l: bytes }];
      let stream = checked(env, jni!(env, NewObjectA, stream_class, init, args.as_ptr()), FAILED)?;

      let factory_class = CERTIFICATES.find(env)?;
      let get = static_method(
         env,
         factory_class,
         c"getInstance",
         signature!((STRING) -> CERTIFICATES),
      )?;
      let args = [jvalue {
         l: checked(env, jni!(env, NewStringUTF, c"X.509".as_ptr()), FAILED)?,
      }];
      let factory = jni!(env, CallStaticObjectMethodA, factory_class, get, args.as_ptr());
      let factory = checked(env, factory, FAILED)?;
      let generate = method(
         env,
         factory_class,
         c"generateCertificate",
         signature!((INPUT_STREAM) -> CERTIFICATE),
      )?;
      let args = [jvalue { l: stream }];
      let certificate = jni!(env, CallObjectMethodA, factory, generate, args.as_ptr());
      let certificate = checked(env, certificate, FAILED)?;

      let store_class = KEY_STORE.find(env)?;
      let kind = static_method(env, store_class, c"getDefaultType", signature!(() -> STRING))?;
      let kind = jni!(env, CallStaticObjectMethodA, store_class, kind, ptr::null());
      let get = static_method(
         env,
         store_class,
         c"getInstance",
         signature!((STRING) -> KEY_STORE),
      )?;
      let args = [jvalue { l: checked(env, kind, FAILED)? }];
      let store = jni!(env, CallStaticObjectMethodA, store_class, get, args.as_ptr());
      let store = checked(env, store, FAILED)?;
      let load = method(
         env,
         store_class,
         c"load",
         signature!((INPUT_STREAM, [char]) -> void),
      )?;
      let empty = [jvalue { l: ptr::null_mut() }, jvalue { l: ptr::null_mut() }];
      jni!(env, CallVoidMethodA, store, load, empty.as_ptr());
      if jni!(env, ExceptionCheck) {
         return Err(failed(env));
      }
      let set = method(
         env,
         store_class,
         c"setCertificateEntry",
         signature!((STRING, CERTIFICATE) -> void),
      )?;
      let args = [
         jvalue {
            l: checked(env, jni!(env, NewStringUTF, c"isrg-root-x1".as_ptr()), FAILED)?,
         },
         jvalue { l: certificate },
      ];
      jni!(env, CallVoidMethodA, store, set, args.as_ptr());
      if jni!(env, ExceptionCheck) {
         return Err(failed(env));
      }

      let source_class = STORE_SOURCE.find(env)?;
      let init = method(env, source_class, c"<init>", signature!((KEY_STORE) -> void))?;
      let args = [jvalue { l: store }];
      checked(env, jni!(env, NewObjectA, source_class, init, args.as_ptr()), FAILED)
   }
}
