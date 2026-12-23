//! Hands Phoenix a push message as Discord's push service would, so Phoenix
//! draws the notification, its actions and what a tap opens itself.
//!
//! The pictures in it are at Discord's CDN, and Java loads them itself. So they
//! are pointed at the server they are on as the notification goes by: from the
//! guest through `Push.show` ([`shows`]), or out of `PushContent.nativeCall`
//! ([`content`]) while no guest runs.

use std::{
   collections::HashMap,
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
   },
};

use jni_sys::{
   JNI_OK,
   JNIEnv,
   JNINativeMethod,
   jbyteArray,
   jclass,
   jint,
   jvalue,
};
use phoenix_spacebar::{
   media,
   servers::Identity,
};
use phoenix_wire::{
   HostCall,
   Reader,
   Value,
};

use crate::{
   bridge::{
      self,
      Action,
   },
   host::{
      self,
      Method,
   },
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
      class,
      jni,
      signature,
   },
};

const CONTEXT: Class = class!(android::content::Context);
const MAP: Class = class!(java::util::Map);
const HASH_MAP: Class = class!(java::util::HashMap);
const OBJECT: Class = class!(java::lang::Object);
const CALLS: Class = class!(com::discord::nativeapp::FatClientCalls);
const CONTENT: Class = class!(com::discord::nativeapp::push::PushContent);
const HOST_LIBRARY: &[u8] = b"liblibdiscord_wasm_host.so";
const CONTENT_CALL: &[u8] = b"Java_com_discord_nativeapp_push_PushContent_nativeCall";
const DISCORD_CDN: &str = "https://cdn.discordapp.com/";

/// Firebase's high priority.
const HIGH: i32 = 1;

/// Gives Phoenix the push `fields`, sent `sent` milliseconds after the epoch.
/// It waits until the notification is up, so not on the main thread.
pub fn hand(fields: &[(&'static str, String)], sent: u64) -> Result<(), String> {
   static STOOD_IN: OnceLock<()> = OnceLock::new();
   STOOD_IN.get_or_init(|| {
      if let Err(err) = stand_in() {
         log::warn!("notifications: no pictures: {err}");
      }
   });
   own_pictures(fields);
   framed(|env| {
      // SAFETY: `env` is this thread's in a local frame, and each call gets the
      // arguments its signature names.
      unsafe {
         let app = application(env)?;
         let map = make(env, HASH_MAP, signature!(() -> void), &[])?;
         for (key, value) in fields {
            let entry = [
               jvalue {
                  l: string(env, key)?,
               },
               jvalue {
                  l: string(env, value)?,
               },
            ];
            get(env, map, c"put", signature!((OBJECT, OBJECT) -> OBJECT), &entry)?;
         }
         let calls = bridge::jni::load_class(env, app, CALLS).ok_or("Discord has no FatClientCalls")?;
         let on_push = jvm::static_method(
            env,
            calls,
            c"onPush",
            signature!((CONTEXT, MAP, long, int, int) -> void),
         )?;
         let args = [
            jvalue { l: app },
            jvalue { l: map },
            jvalue {
               j: i64::try_from(sent).unwrap_or(0),
            },
            jvalue { i: HIGH },
            jvalue { i: HIGH },
         ];
         jni!(env, CallStaticVoidMethodA, calls, on_push, args.as_ptr());
         jvm::take_exception(env).map_or(Ok(()), Err)
      }
   })
}

type ContentFn =
   unsafe extern "system" fn(*mut JNIEnv, jclass, jint, jbyteArray, jbyteArray) -> jbyteArray;

static ORIGINAL: OnceLock<ContentFn> = OnceLock::new();
/// The account each picture came with, by the picture's hash.
static PICTURES: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);
const MOST_PICTURES: usize = 512;

/// Notes whose server the pictures in `fields` are on.
fn own_pictures(fields: &[(&'static str, String)]) {
   let of = |name: &str| fields.iter().find(|(key, _)| *key == name).map(|(_, value)| value);
   let Some(user) = of("receiving_user_id").and_then(|id| id.parse::<u64>().ok()) else {
      return;
   };
   let mut held = PICTURES.lock().unwrap_or_else(PoisonError::into_inner);
   let pictures = held.get_or_insert_default();
   if pictures.len() > MOST_PICTURES {
      pictures.clear();
   }
   for hash in ["user_avatar", "guild_icon", "channel_icon"].into_iter().filter_map(of) {
      pictures.insert(hash.clone(), user);
   }
   drop(held);
}

/// Puts [`content`] in the place of Phoenix's own function.
fn stand_in() -> Result<(), String> {
   let symbol = jvm::library_symbol(HOST_LIBRARY, CONTENT_CALL);
   if symbol.is_null() {
      return Err("this Discord has no PushContent".to_owned());
   }
   // SAFETY: the export has `nativeCall`'s JNI signature.
   let original = unsafe { std::mem::transmute::<*mut std::ffi::c_void, ContentFn>(symbol) };
   let _ = ORIGINAL.set(original);
   framed(|env| {
      // SAFETY: `env` is this thread's in a local frame, and `content` takes
      // and returns what `nativeCall` does.
      unsafe {
         let class = bridge::jni::load_class(env, application(env)?, CONTENT)
            .ok_or("this Discord has no PushContent")?;
         let method = JNINativeMethod {
            name:      c"nativeCall".as_ptr().cast_mut(),
            signature: signature!((int, [byte], [byte]) -> [byte]).as_ptr().cast_mut(),
            fnPtr:     (content as *const ()).cast_mut().cast(),
         };
         if jni!(env, RegisterNatives, class, &raw const method, 1) != JNI_OK {
            return Err(jvm::take_exception(env).unwrap_or_default());
         }
         Ok(())
      }
   })
}

unsafe extern "system" fn content(
   env: *mut JNIEnv,
   class: jclass,
   method: jint,
   args: jbyteArray,
   body: jbyteArray,
) -> jbyteArray {
   let Some(original) = ORIGINAL.get() else {
      return std::ptr::null_mut();
   };
   // SAFETY: Java's own arguments, on its own thread.
   unsafe {
      let answer = original(env, class, method, args, body);
      if answer.is_null() || jni!(env, ExceptionCheck) {
         return answer;
      }
      let bytes = jvm::read_bytes(env, answer, None);
      let moved = std::panic::catch_unwind(|| on_servers(&bytes)).unwrap_or(None);
      moved
         .and_then(|moved| jvm::new_bytes(env, &moved))
         .map_or(answer, |(moved, _)| moved)
   }
}

/// `answer` with the pictures of Spacebar servers at their own addresses, or
/// `None` when it has none.
fn on_servers(answer: &[u8]) -> Option<Vec<u8>> {
   memchr::memmem::find(answer, DISCORD_CDN.as_bytes())?;
   // A zero for an answer that worked, then its record and body.
   let (0, record) = answer.split_first().map(|(first, rest)| (*first, rest))? else {
      return None;
   };
   let mut reader = Reader::new(record);
   let mut fields = reader.value().ok()?;
   if relocate(&mut fields) == 0 {
      return None;
   }
   let mut out = vec![0];
   phoenix_wire::put_value(&mut out, &fields);
   out.extend_from_slice(&record[reader.pos()..]);
   Some(out)
}

/// Whether an `invoke` frame starting with `head` shows a notification.
pub fn wants(head: &[u8]) -> bool {
   HostCall::target(head)
      .zip(host::table().and_then(|host| host.call(Method::PushShow)))
      .is_some_and(|(target, show)| target == show)
}

/// Fixes the pictures of a notification the guest shows.
pub fn shows(frame: &[u8]) -> Action {
   let Ok(mut call) = HostCall::decode(frame) else {
      return Action::Pass;
   };
   if relocate(&mut call.args) == 0 {
      return Action::Pass;
   }
   Action::Replace(call.encode())
}

/// Moves each picture in `value`, and says how many.
fn relocate(value: &mut Value) -> usize {
   match value {
      Value::Str(url) if url.starts_with(DISCORD_CDN) => {
         let owner = {
            let held = PICTURES.lock().unwrap_or_else(PoisonError::into_inner);
            held.as_ref().and_then(|pictures| {
               let (_, user) = pictures.iter().find(|(hash, _)| url.contains(hash.as_str()))?;
               Some(Identity::Jwt(*user))
            })
         };
         let Some(moved) = owner.and_then(|owner| media::on_server(url, Some(owner))) else {
            return 0;
         };
         *url = moved;
         1
      },
      Value::Arr(items) => items.iter_mut().map(relocate).sum(),
      Value::Obj(fields) => fields.iter_mut().map(|(_, value)| relocate(value)).sum(),
      Value::Map(fields) => fields.iter_mut().map(|(_, value)| relocate(value)).sum(),
      _ => 0,
   }
}
