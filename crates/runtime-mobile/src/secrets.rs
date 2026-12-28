//! Plugins' secrets, in files encrypted with a key that stays in the Android
//! Keystore.

use std::{
   ffi::CStr,
   fs,
   io::ErrorKind,
   path::PathBuf,
   ptr,
   sync::{
      Mutex,
      PoisonError,
   },
};

use jni_sys::{
   JNIEnv,
   jint,
   jobject,
   jvalue,
};
use phoenix_runtime::atomic_file;

use crate::jvm::{
   Class,
   STRING,
   class,
   env,
   jni,
   method,
   new_bytes,
   on_thread_stack,
   read_bytes,
   signature,
   static_method,
   take_exception,
};

const KEY_STORE: Class = class!(java::security::KeyStore);
const LOAD_PARAMETER: Class = class!(java::security::KeyStore.LoadStoreParameter);
const KEY: Class = class!(java::security::Key);
const PARAMETERS: Class = class!(java::security::spec::AlgorithmParameterSpec);
const SECRET_KEY: Class = class!(javax::crypto::SecretKey);
const KEY_GENERATOR: Class = class!(javax::crypto::KeyGenerator);
const CIPHER: Class = class!(javax::crypto::Cipher);
const GCM_PARAMETERS: Class = class!(javax::crypto::spec::GCMParameterSpec);
const KEY_SPEC: Class = class!(android::security::keystore::KeyGenParameterSpec);
const KEY_SPEC_BUILDER: Class = class!(android::security::keystore::KeyGenParameterSpec.Builder);

const PROVIDER: &CStr = c"AndroidKeyStore";
const ALIAS: &CStr = c"sunbird.secrets";
/// `KeyProperties.PURPOSE_ENCRYPT | PURPOSE_DECRYPT`.
const PURPOSES: jint = 1 | 2;
/// `Cipher.ENCRYPT_MODE` and `DECRYPT_MODE`.
const ENCRYPT: jint = 1;
const DECRYPT: jint = 2;
/// What the Keystore picks for GCM, in bytes.
const IV: usize = 12;
const TAG_BITS: jint = 128;

/// Only one writer may create the Keystore key.
static STORE: Mutex<()> = Mutex::new(());

// Build the JNI descriptor and argument array from the same list. Calls run
// inside the caller's local frame and check exceptions before using a result.
macro_rules! invoke {
   (@arg int, $value:expr) => { jvalue { i: $value } };
   (@arg $kind:tt, $value:expr) => { jvalue { l: $value } };
   (@call $env:expr, $class:expr, new, $name:expr, $sig:expr, $args:expr, void) => {{
      let id = method($env, $class, $name, $sig)?;
      jni!($env, NewObjectA, $class, id, $args)
   }};
   (@call $env:expr, $class:expr, static, $name:expr, $sig:expr, $args:expr, $ret:tt) => {{
      let id = static_method($env, $class, $name, $sig)?;
      jni!($env, CallStaticObjectMethodA, $class, id, $args)
   }};
   (@call $env:expr, $class:expr, $obj:ident, $name:expr, $sig:expr, $args:expr, void) => {{
      let id = method($env, $class, $name, $sig)?;
      jni!($env, CallVoidMethodA, $obj, id, $args);
      ptr::null_mut()
   }};
   (@call $env:expr, $class:expr, $obj:ident, $name:expr, $sig:expr, $args:expr, $ret:tt) => {{
      let id = method($env, $class, $name, $sig)?;
      jni!($env, CallObjectMethodA, $obj, id, $args)
   }};
   ($java:ident, $class:ident, new, $args:tt -> void) => {
      invoke!($java, $class, new, c"<init>", $args -> void)
   };
   ($java:ident, $class:ident, $obj:ident, $name:expr,
      ($($kind:tt: $value:expr),*) -> $ret:tt) => {{
      let class = $class.find($java.0)?;
      let args: &[jvalue] = &[$(invoke!(@arg $kind, $value)),*];
      let sig = signature!(($($kind),*) -> $ret);
      $java.checked(invoke!(@call $java.0, class, $obj, $name, sig, args.as_ptr(), $ret))
   }};
}

fn path(plugin: &str, name: &str) -> Result<PathBuf, String> {
   let state = phoenix_runtime::state().ok_or("the runtime has not started")?;
   Ok(state.home.join("secrets").join(plugin).join(name))
}

pub fn get(plugin: &str, name: &str) -> Result<Option<String>, String> {
   let path = path(plugin, name)?;
   let kept = match fs::read(&path) {
      Ok(kept) => kept,
      Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
      Err(err) => return Err(err.to_string()),
   };
   let (iv, sealed) = kept
      .split_at_checked(IV)
      .ok_or("the secret's file is cut off")?;
   let text = in_java(|java| {
      // SAFETY: `in_java` gives this thread's env inside a local frame.
      unsafe {
         let key = java.key()?.ok_or("its key is gone from the Keystore")?;
         let parameters = invoke!(java, GCM_PARAMETERS, new,
            (int: TAG_BITS, [byte]: java.bytes(iv)?) -> void)?;
         let cipher = java.cipher()?;
         invoke!(java, CIPHER, cipher, c"init",
            (int: DECRYPT, KEY: key, PARAMETERS: parameters) -> void)?;
         java.finish(cipher, plugin, name, sealed)
      }
   })?;
   String::from_utf8(text)
      .map(Some)
      .map_err(|err| err.to_string())
}

pub fn set(plugin: &str, name: &str, value: Option<&str>) -> Result<(), String> {
   let path = path(plugin, name)?;
   let Some(value) = value else {
      return match fs::remove_file(&path) {
         Err(err) if err.kind() != ErrorKind::NotFound => Err(err.to_string()),
         _ => Ok(()),
      };
   };
   let kept = in_java(|java| {
      // SAFETY: as in `get`.
      unsafe {
         let guard = STORE.lock().unwrap_or_else(PoisonError::into_inner);
         let key = match java.key()? {
            Some(key) => key,
            None => java.new_key()?,
         };
         drop(guard);
         let cipher = java.cipher()?;
         invoke!(java, CIPHER, cipher, c"init", (int: ENCRYPT, KEY: key) -> void)?;
         let iv = invoke!(java, CIPHER, cipher, c"getIV", () -> [byte])?;
         let mut kept = read_bytes(java.0, iv, None);
         if kept.len() != IV {
            return Err("the Keystore gave an IV of another size".to_owned());
         }
         kept.extend(java.finish(cipher, plugin, name, value.as_bytes())?);
         Ok(kept)
      }
   })?;
   atomic_file::replace(&path, &kept).map_err(|err| err.to_string())
}

fn in_java<R: Send>(work: impl FnOnce(&Java) -> Result<R, String> + Send) -> Result<R, String> {
   on_thread_stack(|| {
      let java = Java(env().ok_or("no JNI env")?);
      // SAFETY: the env is this thread's, and what `work` makes is local to
      // the frame popped here.
      unsafe {
         if jni!(java.0, PushLocalFrame, 32) != 0 {
            return Err(java.failure());
         }
         let result = work(&java);
         jni!(java.0, PopLocalFrame, ptr::null_mut());
         result
      }
   })
   .unwrap_or_else(|| Err("a Java call panicked".to_owned()))
}

/// A thread's env inside a local frame. Each call below checks for an
/// exception before its result is used.
struct Java(*mut JNIEnv);

/// # Safety
///
/// For every method: the env is the current thread's, inside a local frame,
/// and objects and arguments match the class and signature named.
impl Java {
   unsafe fn key(&self) -> Result<Option<jobject>, String> {
      // SAFETY: the KeyStore is loaded before looking up its key. Both nullable
      // arguments are unused by the Android Keystore provider.
      unsafe {
         let store = invoke!(self, KEY_STORE, static, c"getInstance",
            (STRING: self.string(PROVIDER)?) -> KEY_STORE)?;
         invoke!(self, KEY_STORE, store, c"load", (LOAD_PARAMETER: ptr::null_mut()) -> void)?;
         let key = invoke!(self, KEY_STORE, store, c"getKey",
            (STRING: self.string(ALIAS)?, [char]: ptr::null_mut()) -> KEY)?;
         Ok((!key.is_null()).then_some(key))
      }
   }

   unsafe fn new_key(&self) -> Result<jobject, String> {
      // SAFETY: each receiver is returned by its constructor or factory in this
      // frame.
      unsafe {
         let builder = invoke!(self, KEY_SPEC_BUILDER, new,
            (STRING: self.string(ALIAS)?, int: PURPOSES) -> void)?;
         for (setter, value) in [
            (c"setBlockModes", c"GCM"),
            (c"setEncryptionPaddings", c"NoPadding"),
         ] {
            let value = self.string(value)?;
            let array =
               self.checked(jni!(self.0, NewObjectArray, 1, STRING.find(self.0)?, value))?;
            invoke!(self, KEY_SPEC_BUILDER, builder, setter,
               ([STRING]: array) -> KEY_SPEC_BUILDER)?;
         }
         invoke!(self, KEY_SPEC_BUILDER, builder, c"setKeySize", (int: 256) -> KEY_SPEC_BUILDER)?;
         let spec = invoke!(self, KEY_SPEC_BUILDER, builder, c"build", () -> KEY_SPEC)?;
         let generator = invoke!(self, KEY_GENERATOR, static, c"getInstance",
            (STRING: self.string(c"AES")?, STRING: self.string(PROVIDER)?) -> KEY_GENERATOR)?;
         invoke!(self, KEY_GENERATOR, generator, c"init", (PARAMETERS: spec) -> void)?;
         invoke!(self, KEY_GENERATOR, generator, c"generateKey", () -> SECRET_KEY)
      }
   }

   unsafe fn cipher(&self) -> Result<jobject, String> {
      // SAFETY: getInstance takes a live Java string in this frame.
      unsafe {
         let algorithm = self.string(c"AES/GCM/NoPadding")?;
         invoke!(self, CIPHER, static, c"getInstance", (STRING: algorithm) -> CIPHER)
      }
   }

   unsafe fn finish(
      &self,
      cipher: jobject,
      plugin: &str,
      name: &str,
      input: &[u8],
   ) -> Result<Vec<u8>, String> {
      // SAFETY: cipher has been initialized and both byte arrays live through
      // doFinal.
      unsafe {
         // Bind this file to its plugin and name, even if it is moved.
         let label = self.bytes(format!("{plugin}/{name}").as_bytes())?;
         invoke!(self, CIPHER, cipher, c"updateAAD", ([byte]: label) -> void)?;
         let output = invoke!(self, CIPHER, cipher, c"doFinal",
            ([byte]: self.bytes(input)?) -> [byte])?;
         Ok(read_bytes(self.0, output, None))
      }
   }

   unsafe fn string(&self, text: &CStr) -> Result<jobject, String> {
      // SAFETY: the constants passed here are ASCII and NUL-terminated.
      unsafe { self.checked(jni!(self.0, NewStringUTF, text.as_ptr())) }
   }

   unsafe fn bytes(&self, bytes: &[u8]) -> Result<jobject, String> {
      // SAFETY: forwarded from the caller.
      let array = unsafe { new_bytes(self.0, bytes) };
      array
         .map(|(array, _)| array)
         .ok_or_else(|| "out of Java memory".to_owned())
   }

   /// `value`, unless the call that gave it threw.
   unsafe fn checked(&self, value: jobject) -> Result<jobject, String> {
      // SAFETY: forwarded from the caller.
      unsafe {
         if jni!(self.0, ExceptionCheck) {
            return Err(self.failure());
         }
      }
      Ok(value)
   }

   unsafe fn failure(&self) -> String {
      // SAFETY: forwarded from the caller.
      unsafe { take_exception(self.0) }.unwrap_or_else(|| "a Java call failed".to_owned())
   }
}
