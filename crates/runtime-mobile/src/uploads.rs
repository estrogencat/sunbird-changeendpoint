//! Keeps what Phoenix uploads to Spacebar servers for
//! [`phoenix_spacebar::spoilers`].
//!
//! The host sends a file itself, from the bytes in the call or from a picked
//! file the call names. So the same call with another address sends it again,
//! as long as the picked file isn't released.

use std::{
   sync::{
      Arc,
      Mutex,
      PoisonError,
      Weak,
   },
   time::Duration,
};

use memchr::memmem;
use phoenix_spacebar::spoilers;
use phoenix_wire::{
   HostCall,
   Value,
};

use crate::{
   bridge,
   discord,
   host::{
      self,
      Field,
      Method,
   },
};

/// How long an upload may take.
const TIMEOUT: Duration = Duration::from_mins(10);

/// An upload's call, and the releases of its file that wait for it.
struct Kept {
   call:     HostCall,
   releases: Mutex<Vec<Vec<u8>>>,
}

impl Drop for Kept {
   fn drop(&mut self) {
      for release in self.releases.get_mut().unwrap_or_else(PoisonError::into_inner) {
         bridge::invoke(release);
      }
   }
}

/// The picked files of kept uploads.
static FILES: Mutex<Vec<(String, Weak<Kept>)>> = Mutex::new(Vec::new());

fn files<T>(run: impl FnOnce(&mut Vec<(String, Weak<Kept>)>) -> T) -> T {
   let run = |files: &mut Vec<(String, Weak<Kept>)>| {
      files.retain(|(_, kept)| kept.strong_count() > 0);
      run(files)
   };
   run(&mut FILES.lock().unwrap_or_else(PoisonError::into_inner))
}

/// Keeps the call in `frame` when it is an upload that may have to go again.
pub fn sees(frame: &[u8], awaited: &[String]) {
   if !awaited.iter().any(|url| memmem::find(frame, url.as_bytes()).is_some()) {
      return;
   }
   let Ok(call) = HostCall::decode(frame) else {
      return;
   };
   let Some(url) = host::field(&call.args, Field::Url)
      .and_then(Value::as_str)
      .filter(|url| awaited.iter().any(|own| own == url))
      .map(str::to_owned)
   else {
      return;
   };
   let file = host::field(&call.args, Field::File).and_then(Value::as_str).map(str::to_owned);
   if file.is_none() && call.body.is_empty() {
      return;
   }
   let size = call.body.len();
   let kept = Arc::new(Kept {
      call,
      releases: Mutex::default(),
   });
   if let Some(file) = file {
      files(|files| files.push((file, Arc::downgrade(&kept))));
   }
   spoilers::keep(&url, size, Arc::new(move |to| again(&kept.call, to)));
}

/// Whether the release in `frame` has to wait for an upload that may go again.
pub fn holds(head: &[u8], frame: impl FnOnce() -> Vec<u8>) -> bool {
   let release = host::table().and_then(|host| host.call(Method::MediaPickerRelease));
   if release.is_none() || HostCall::target(head) != release {
      return false;
   }
   let Some(kept) = files(|files| {
      if files.is_empty() {
         return None;
      }
      let frame = frame();
      let call = HostCall::decode(&frame).ok()?;
      let (_, kept) = files.iter().find(|(file, _)| names(&call.args, file))?;
      Some((kept.upgrade()?, frame))
   }) else {
      return false;
   };
   let (kept, frame) = kept;
   kept.releases.lock().unwrap_or_else(PoisonError::into_inner).push(frame);
   true
}

/// Whether any text in `value` is `file`.
fn names(value: &Value, file: &str) -> bool {
   match value {
      Value::Str(text) => text == file,
      Value::Arr(items) => items.iter().any(|item| names(item, file)),
      Value::Obj(fields) => fields.iter().any(|(_, item)| names(item, file)),
      _ => false,
   }
}

/// Sends the file of `call` to `to`.
fn again(call: &HostCall, to: &str) -> Result<(), String> {
   let host = host::table().ok_or("the host's names aren't read yet")?;
   let (url, key) = (host.key(Field::Url), host.key(Field::Key));
   let mut call = call.clone();
   let mut name = None;
   if let Value::Obj(fields) = &mut call.args {
      for (field, value) in fields.iter_mut() {
         if Some(*field) == url {
            *value = Value::Str(to.to_owned());
         } else if Some(*field) == key
            && let Value::Str(text) = value
         {
            // One upload replaces another of the same name.
            text.push_str("-spoiler");
            name = Some(text.clone());
         }
      }
   }
   let answer = discord::exchange(call, to, TIMEOUT).map_err(|err| err.to_string());
   if let Some(name) = name
      && let Err(err) =
         host::send(Method::BackgroundUploadsForget, &[(Field::Key, Value::Str(name))], Vec::new())
   {
      log::warn!("spoilers: could not forget an upload: {err}");
   }
   let status = answer?.status;
   if (200..300).contains(&status) {
      Ok(())
   } else {
      Err(format!("the upload was answered with {status}"))
   }
}
