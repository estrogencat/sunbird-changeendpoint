//! Per-plugin secret names and ordering shared by JavaScript and Wasm.

use std::sync::{
   Arc,
   Condvar,
   Mutex,
   MutexGuard,
   PoisonError,
};

use crate::{
   platform::SecretError,
   repos::{
      plugin_name,
      sha256,
   },
   update::Format,
};

/// Value size supported by every store.
pub const MAX: usize = 1024;

/// Whether every store holds `value`.
pub fn holds(value: &str) -> bool {
   (1..=MAX).contains(&value.len()) && !value.contains('\0')
}

/// Bound the workers that can wait for a keyring prompt across all plugins.
const MOST_RUNNING: usize = 16;
static CALLS: Mutex<Vec<Slot>> = Mutex::new(Vec::new());
static FINISHED: Condvar = Condvar::new();

fn queue() -> MutexGuard<'static, Vec<Slot>> {
   CALLS.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(PartialEq, Eq)]
struct Key {
   owner: Arc<str>,
   name:  String,
}

struct Slot {
   key:     Arc<Key>,
   started: bool,
}

/// A local filename may be long or unsuitable as a directory name. Keep
/// regular names readable and put the others under a separate, bounded prefix.
pub fn owner(format: Format, plugin: &str) -> Arc<str> {
   let ext = format.extension();
   if plugin_name(plugin) {
      format!("{ext}__{plugin}").into()
   } else {
      format!("{ext}_{}", sha256(plugin.as_bytes())).into()
   }
}

/// The JS engine unloads a plugin before evaluating a replacement.
pub fn unload_js(plugin: &str) {
   let old = owner(Format::Js, plugin);
   cancel(|owner| *owner == old);
}

/// Wasm sessions can overlap. Only remove this instance's waiting calls.
pub fn unload_wasm(old: &Arc<str>) {
   cancel(|owner| Arc::ptr_eq(owner, old));
}

fn cancel(retired: impl Fn(&Arc<str>) -> bool) {
   queue().retain(|slot| slot.started || !retired(&slot.key.owner));
   FINISHED.notify_all();
}

pub enum Operation {
   Get,
   Set(String),
   Delete,
}

/// Reserve a place before dispatch, so a reload cannot overtake a write
/// already waiting for the user. Dropping unstarted work frees its place too.
pub struct Call {
   key: Arc<Key>,
   op:  Operation,
}

impl Call {
   pub fn start(owner: Arc<str>, name: String, op: Operation) -> Option<Self> {
      let key = Arc::new(Key { owner, name });
      let mut calls = queue();
      if calls.len() == MOST_RUNNING {
         return None;
      }
      calls.push(Slot {
         key:     Arc::clone(&key),
         started: false,
      });
      drop(calls);
      Some(Self { key, op })
   }

   fn waiting(&self, calls: &[Slot]) -> bool {
      calls
         .iter()
         .position(|slot| Arc::ptr_eq(&slot.key, &self.key))
         .is_some_and(|at| calls[..at].iter().any(|slot| slot.key == self.key))
   }

   /// Only workers wait. Release the queue before checking the engine, which
   /// takes the same locks in the opposite order on unload.
   fn admit(&self, current: impl FnOnce() -> bool) -> bool {
      drop(
         FINISHED
            .wait_while(queue(), |calls| self.waiting(calls))
            .unwrap_or_else(PoisonError::into_inner),
      );
      if !current() {
         return false;
      }
      let mut calls = queue();
      let Some(slot) = calls
         .iter_mut()
         .find(|slot| Arc::ptr_eq(&slot.key, &self.key))
      else {
         return false;
      };
      slot.started = true;
      drop(calls);
      true
   }

   pub fn run(self, current: impl FnOnce() -> bool) -> Result<Option<String>, SecretError> {
      if !self.admit(current) {
         return Err(SecretError::Failed("the plugin was unloaded".to_owned()));
      }
      let platform = crate::platform().ok_or(SecretError::NotOnThisPlatform)?;
      let Key { owner, name } = self.key.as_ref();
      match &self.op {
         Operation::Get => platform.secret(owner, name),
         Operation::Set(value) => platform.set_secret(owner, name, Some(value)).map(|()| None),
         Operation::Delete => platform.set_secret(owner, name, None).map(|()| None),
      }
   }
}

impl Drop for Call {
   fn drop(&mut self) {
      queue().retain(|slot| !Arc::ptr_eq(&slot.key, &self.key));
      FINISHED.notify_all();
   }
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn unload_cancels_waiters_but_a_successor_waits_for_an_admitted_write() {
      let old = owner(Format::Wasm, "reload");
      let new = owner(Format::Wasm, "reload");
      let reserve = |owner| Call::start(owner, "code".into(), Operation::Delete).unwrap();
      let writing = reserve(Arc::clone(&old));
      assert!(writing.admit(|| true));
      let queued = reserve(Arc::clone(&old));
      let other = Call::start(Arc::clone(&old), "other".into(), Operation::Get).unwrap();
      let successor = reserve(new);
      assert!(queued.waiting(&queue()));
      unload_wasm(&old);
      assert!(!other.admit(|| true));
      assert!(!queued.admit(|| true));
      assert!(successor.waiting(&queue()));
      drop(writing);
      assert!(successor.admit(|| true));
   }

   #[test]
   fn plugins_keep_apart_under_safe_names() {
      let js = |plugin| owner(Format::Js, plugin);
      assert_eq!(&*js("quick-notes"), "js__quick-notes");
      assert_ne!(js("quick-notes"), owner(Format::Wasm, "quick-notes"));
      assert_ne!(js("my_2eplugin"), js("my.plugin"));
      for name in ["../a b", &"_".repeat(255), &"\u{754c}".repeat(80)] {
         let id = js(name);
         assert!(id.len() < 255 && !id.contains('/'));
         assert_eq!(id, js(name));
         assert_ne!(id, owner(Format::Wasm, name));
      }
   }
}
