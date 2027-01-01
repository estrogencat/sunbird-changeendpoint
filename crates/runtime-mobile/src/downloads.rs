//! Saves a confirmed download through Android 10's MediaStore.Downloads.

use std::ptr;

use jni_sys::{
   JNIEnv,
   jclass,
   jint,
   jobject,
   jvalue,
};

use crate::{
   install,
   jvm::{
      self,
      Class,
      STRING,
      class,
      clear_exception,
      jni,
      method,
      signature,
      static_method,
   },
};

const CONTEXT: Class = class!(android::content::Context);
const RESOLVER: Class = class!(android::content::ContentResolver);
const VALUES: Class = class!(android::content::ContentValues);
const DOWNLOADS: Class = class!(android::provider::MediaStore.Downloads);
const URI: Class = class!(android::net::Uri);
const INTEGER: Class = class!(java::lang::Integer);
const OUTPUT_STREAM: Class = class!(java::io::OutputStream);
const CURSOR: Class = class!(android::database::Cursor);

pub fn save(name: &str, data: &[u8]) -> Result<String, String> {
   jvm::on_thread_stack(|| {
      let env = jvm::env().ok_or("no JNI env")?;
      // SAFETY: this thread owns env and the frame contains all local references.
      unsafe {
         if jni!(env, PushLocalFrame, 32) != 0 {
            clear_exception(env);
            return Err("out of local references".into());
         }
         let result = insert(env, name, data);
         jni!(env, PopLocalFrame, ptr::null_mut());
         result
      }
   })
   .ok_or("no JNI env")?
}

const fn object(l: jobject) -> jvalue {
   jvalue { l }
}

// Provider exceptions can contain paths. Never forward their text to plugins.
unsafe fn checked(env: *mut JNIEnv, value: jobject) -> Result<jobject, String> {
   // SAFETY: env is the calling thread's and value is its last JNI result.
   if unsafe { clear_exception(env) } || value.is_null() {
      return Err("Could not access Downloads".into());
   }
   Ok(value)
}

unsafe fn insert(env: *mut JNIEnv, name: &str, data: &[u8]) -> Result<String, String> {
   // SAFETY: save owns the local frame. Each argument matches its method's
   // signature and each reference is checked before use.
   unsafe {
      let app = install::application(env).map_err(|_| "no Android application")?;
      let get_resolver = method(
         env,
         CONTEXT.find(env)?,
         c"getContentResolver",
         signature!(() -> RESOLVER),
      )?;
      let resolver = checked(env, jni!(env, CallObjectMethodA, app, get_resolver, ptr::null()))?;
      let downloads = DOWNLOADS.find(env)?;
      let get_uri = static_method(env, downloads, c"getContentUri", signature!((STRING) -> URI))?;
      let volume = checked(env, jni!(env, NewStringUTF, c"external_primary".as_ptr()))?;
      let collection = checked(
         env,
         jni!(env, CallStaticObjectMethodA, downloads, get_uri, [object(volume)].as_ptr()),
      )?;

      let values = VALUES.find(env)?;
      let init = method(env, values, c"<init>", signature!(() -> void))?;
      let put = method(env, values, c"put", signature!((STRING, INTEGER) -> void))?;
      let integer = INTEGER.find(env)?;
      let value_of = static_method(env, integer, c"valueOf", signature!((int) -> INTEGER))?;
      let pending = checked(env, jni!(env, NewStringUTF, c"is_pending".as_ptr()))?;
      let with_pending = |i| -> Result<jobject, String> {
         let row = checked(env, jni!(env, NewObjectA, values, init, ptr::null()))?;
         let flag = checked(
            env,
            jni!(env, CallStaticObjectMethodA, integer, value_of, [jvalue { i }].as_ptr()),
         )?;
         let args = [object(pending), object(flag)];
         jni!(env, CallVoidMethodA, row, put, args.as_ptr());
         if clear_exception(env) {
            return Err("Could not set download status".into());
         }
         Ok(row)
      };
      let create = with_pending(1)?;
      let publish = with_pending(0)?;
      let column = checked(env, jni!(env, NewStringUTF, c"_display_name".as_ptr()))?;
      // JNI's modified UTF-8 is not Rust UTF-8 for supplementary characters.
      let name = name.encode_utf16().collect::<Vec<_>>();
      let len = jint::try_from(name.len()).map_err(|_| "Download name too long")?;
      let text = checked(env, jni!(env, NewString, name.as_ptr(), len))?;
      let put_name = method(env, values, c"put", signature!((STRING, STRING) -> void))?;
      let args = [object(column), object(text)];
      jni!(env, CallVoidMethodA, create, put_name, args.as_ptr());
      if clear_exception(env) {
         return Err("Could not set download name".into());
      }

      let class = RESOLVER.find(env)?;
      let insert = method(env, class, c"insert", signature!((URI, VALUES) -> URI))?;
      let update = method(
         env,
         class,
         c"update",
         signature!((URI, VALUES, STRING, [STRING]) -> int),
      )?;
      let delete = method(
         env,
         class,
         c"delete",
         signature!((URI, STRING, [STRING]) -> int),
      )?;
      let args = [object(collection), object(create)];
      let uri = checked(env, jni!(env, CallObjectMethodA, resolver, insert, args.as_ptr()))?;
      let null = object(ptr::null_mut());
      let result = write(env, class, resolver, uri, data).and_then(|()| {
         let args = [object(uri), object(publish), null, null];
         let count = jni!(env, CallIntMethodA, resolver, update, args.as_ptr());
         if clear_exception(env) || count != 1 {
            return Err("Could not publish download".into());
         }
         // Once published, never delete a completed download because its name is unavailable.
         Ok(display_name(env, class, resolver, uri, column).unwrap_or_else(|_| {
            log::warn!("saved to Downloads but could not read the final name");
            String::new()
         }))
      });
      if result.is_err() {
         let args = [object(uri), null, null];
         let count = jni!(env, CallIntMethodA, resolver, delete, args.as_ptr());
         if clear_exception(env) || count != 1 {
            return Err("Download failed and could not be removed".into());
         }
      }
      result
   }
}

unsafe fn write(
   env: *mut JNIEnv,
   class: jclass,
   resolver: jobject,
   uri: jobject,
   data: &[u8],
) -> Result<(), String> {
   // SAFETY: resolver and its new URI are live in this thread's local frame.
   // Both stream methods are resolved before opening the stream.
   unsafe {
      let open = method(env, class, c"openOutputStream", signature!((URI) -> OUTPUT_STREAM))?;
      let stream_class = OUTPUT_STREAM.find(env)?;
      let write = method(env, stream_class, c"write", signature!(([byte]) -> void))?;
      let close = method(env, stream_class, c"close", signature!(() -> void))?;
      let (bytes, _) = jvm::new_bytes(env, data).ok_or("Could not allocate download buffer")?;
      let bytes = checked(env, bytes)?;
      let stream = checked(
         env,
         jni!(env, CallObjectMethodA, resolver, open, [object(uri)].as_ptr()),
      )?;
      jni!(env, CallVoidMethodA, stream, write, [object(bytes)].as_ptr());
      let failed = clear_exception(env);
      jni!(env, CallVoidMethodA, stream, close, ptr::null());
      if clear_exception(env) || failed {
         return Err("Could not write download".into());
      }
      Ok(())
   }
}

unsafe fn display_name(
   env: *mut JNIEnv,
   class: jclass,
   resolver: jobject,
   uri: jobject,
   column: jobject,
) -> Result<String, String> {
   // SAFETY: the URI and column string are local to this frame. The query
   // projects one column and GetStringRegion copies exactly its UTF-16 length.
   unsafe {
      let query = method(
         env,
         class,
         c"query",
         signature!((URI, [STRING], STRING, [STRING], STRING) -> CURSOR),
      )?;
      let cursor_class = CURSOR.find(env)?;
      let first = method(env, cursor_class, c"moveToFirst", signature!(() -> boolean))?;
      let get = method(env, cursor_class, c"getString", signature!((int) -> STRING))?;
      let close = method(env, cursor_class, c"close", signature!(() -> void))?;
      let columns = checked(env, jni!(env, NewObjectArray, 1, STRING.find(env)?, column))?;
      let null = object(ptr::null_mut());
      let args = [object(uri), object(columns), null, null, null];
      let cursor = checked(env, jni!(env, CallObjectMethodA, resolver, query, args.as_ptr()))?;
      let found = jni!(env, CallBooleanMethodA, cursor, first, ptr::null());
      let name = if clear_exception(env) || !found {
         Err("Could not find download".to_owned())
      } else {
         checked(env, jni!(env, CallObjectMethodA, cursor, get, [jvalue { i: 0 }].as_ptr()))
      };
      jni!(env, CallVoidMethodA, cursor, close, ptr::null());
      if clear_exception(env) {
         return Err("Could not close download query".into());
      }
      let name = name?;
      let len = jni!(env, GetStringLength, name);
      let size = usize::try_from(len)
         .ok()
         .filter(|n| (1..=255).contains(n))
         .ok_or("Invalid download name")?;
      let mut units = vec![0; size];
      jni!(env, GetStringRegion, name, 0, len, units.as_mut_ptr());
      if clear_exception(env) {
         return Err("Could not read download name".into());
      }
      let name = String::from_utf16(&units).map_err(|_| "Invalid download name")?;
      if matches!(name.as_str(), "." | "..") || name.contains(['/', '\\', '\0']) {
         return Err("Invalid download name".into());
      }
      Ok(name)
   }
}
