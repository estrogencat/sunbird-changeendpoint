//! Numbers of the Phoenix host calls, events and fields phoenix uses. A
//! Discord build can renumber them, so they are read at startup, on Android
//! from the `"<name> <number>"` strings in the installed APK's dex and on iOS
//! from the host's Swift name table.

#[cfg(target_os = "android")]
use std::{
   fs::File,
   os::fd::AsRawFd,
};
use std::{
   sync::{
      Mutex,
      OnceLock,
      PoisonError,
      atomic::{
         AtomicI32,
         Ordering,
      },
      mpsc::{
         self,
         Receiver,
         RecvTimeoutError,
         Sender,
      },
   },
   time::{
      Duration,
      Instant,
   },
};

pub use phoenix_wire::names::{
   Event,
   Field,
   Method,
   Module,
};
use phoenix_wire::{
   DispatchEvent,
   HostCall,
   Key,
   Reader,
   Value,
   decode_dispatch,
   edit_frames,
};

use crate::{
   bridge::{
      self,
      Action,
   },
   picker,
};

/// The numbers, laid out as the module and method of each [`Method`], then
/// each [`Event`], then each [`Field`], then each [`Module`], `None` where the
/// build lacks the name.
pub struct Table(Vec<Option<u16>>);

impl Table {
   /// The module and method numbers of `method`.
   pub fn call(&self, method: Method) -> Option<(u16, u16)> {
      let at = 2 * method as usize;
      Some((self.0[at]?, self.0[at + 1]?))
   }

   pub fn event(&self, event: Event) -> Option<u16> {
      self.0[2 * Method::ALL.len() + event as usize]
   }

   pub fn key(&self, field: Field) -> Option<Key> {
      self.0[2 * Method::ALL.len() + Event::ALL.len() + field as usize].map(Key::new)
   }

   pub fn module(&self, module: Module) -> Option<u16> {
      self.0[2 * Method::ALL.len() + Event::ALL.len() + Field::ALL.len() + module as usize]
   }
}

/// Even plugins with file-picker go through the named confirmation.
pub fn allows_plugin_call(
   ready: bool,
   host: Option<&Table>,
   module: u16,
) -> Result<bool, &'static str> {
   if !ready {
      return Ok(false);
   }
   let host = host.ok_or("phoenix.bridge.invoke: host names are not available yet")?;
   Ok(host
      .module(Module::MediaPicker)
      .is_some_and(|picker| module != picker))
}

#[derive(Debug, flub::Error)]
pub enum LoadError {
   #[cfg(target_os = "android")]
   #[error("no base.apk is mapped")]
   NoApk,
   #[cfg(target_os = "android")]
   #[error("{path}: {source}")]
   Io {
      path:   String,
      source: std::io::Error,
   },
   #[cfg(target_os = "android")]
   #[error(transparent)]
   Names(patcher::Error),
   #[cfg(target_os = "ios")]
   #[error("phoenix has not started")]
   NotStarted,
}

static TABLE: OnceLock<Table> = OnceLock::new();

/// The numbers, once [`load`] has read them.
pub fn table() -> Option<&'static Table> {
   TABLE.get()
}

/// Reads the numbers from the APK the app runs from, or from what the last
/// start saved for the same APK. Reading the APK takes 50 to 100 ms, so this
/// runs off the threads that wait on it.
#[cfg(target_os = "android")]
pub fn load() -> Result<(), LoadError> {
   let path = base_apk()?;
   let names = phoenix_wire::names::all();
   // The stamp holds the loader's version too, so one that still matches means
   // the same Discord and the same names.
   let saved = phoenix_runtime::state()
      .map(|state| state.home.join("host-names.json"))
      .zip(phoenix_runtime::located::stamp(&path));
   if let Some((file, stamp)) = &saved
      && let Some((_, numbers)) = std::fs::read(file)
         .ok()
         .and_then(|bytes| serde_json::from_slice::<(String, Vec<Option<u16>>)>(&bytes).ok())
         .filter(|(saved, numbers)| saved == stamp && numbers.len() == names.len())
   {
      keep(&names, numbers);
      return Ok(());
   }
   let map = Map::open(&path).map_err(|source| LoadError::Io { path, source })?;
   let numbers = patcher::host_names(map.bytes(), &names).map_err(LoadError::Names)?;
   if let Some((file, stamp)) = saved
      && let Err(err) = phoenix_runtime::located::save(&file, &(stamp, &numbers))
   {
      log::warn!("host names: could not save {}: {err}", file.display());
   }
   keep(&names, numbers);
   Ok(())
}

/// Reads the numbers from the host's name table in `PhoenixFatClient`.
#[cfg(target_os = "ios")]
pub fn load() -> Result<(), LoadError> {
   let state = phoenix_runtime::state().ok_or(LoadError::NotStarted)?;
   let names = phoenix_wire::names::all();
   keep(&names, phoenix_sigs::ios::host_names(&state.image, &names));
   Ok(())
}

/// Whether an `invoke` frame starting with `head` targets `module`.
pub fn is_module(head: &[u8], module: Module) -> bool {
   let Some((called, _)) = HostCall::target(head) else {
      return false;
   };
   table().and_then(|host| host.module(module)) == Some(called)
}

fn keep(names: &[&str], numbers: Vec<Option<u16>>) {
   for (name, number) in names.iter().zip(&numbers) {
      if number.is_none() {
         log::warn!("host names: this build has no {name}");
      }
   }
   let _ = TABLE.set(Table(numbers));
}

/// The path of the APK the app runs from, found through the mapping that
/// holds the host library's code (or this library's before startup finishes),
/// since Play services' `base.apk` can be mapped ahead of it.
#[cfg(target_os = "android")]
pub fn base_apk() -> Result<String, LoadError> {
   let here = phoenix_runtime::state()
      .and_then(|state| state.image.segments.first())
      .map_or(base_apk as *const () as usize, |segment| segment.addr);
   let maps = std::fs::read_to_string("/proc/self/maps").map_err(|source| {
      LoadError::Io {
         path: "/proc/self/maps".to_owned(),
         source,
      }
   })?;
   let own = maps.lines().find_map(|line| {
      let mut fields = line.split_whitespace();
      let (start, end) = fields.next()?.split_once('-')?;
      let start = usize::from_str_radix(start, 16).ok()?;
      let end = usize::from_str_radix(end, 16).ok()?;
      if !(start..end).contains(&here) {
         return None;
      }
      fields.nth(4)
   });
   let own = std::path::Path::new(own.ok_or(LoadError::NoApk)?);
   if own.ends_with("base.apk") {
      return Ok(own.display().to_string());
   }
   own.ancestors()
      .map(|dir| dir.join("base.apk"))
      .find(|apk| apk.is_file())
      .map(|apk| apk.display().to_string())
      .ok_or(LoadError::NoApk)
}

#[derive(Debug, flub::Error)]
pub enum CallError {
   #[error("Phoenix's host names are not read yet")]
   NotLoaded,
   #[error("this Discord build has no {0}")]
   Missing(&'static str),
   #[error("Phoenix's bridge is not up yet")]
   NoBridge,
   #[error("{0} did not answer")]
   NoAnswer(&'static str),
}

/// Calls `method` with `args` and `body`, as Phoenix's guest would.
pub fn send(method: Method, args: &[(Field, Value)], body: Vec<u8>) -> Result<(), CallError> {
   went(bridge::invoke(&frame(method, args, body)?))
}

/// Like [`send`], from inside one of the guest's own calls and before it.
pub fn send_ahead(method: Method, args: &[(Field, Value)], body: Vec<u8>) -> Result<(), CallError> {
   went(bridge::invoke_ahead(&frame(method, args, body)?))
}

/// Calls `method`, which answers right away, and gives the answer's body.
#[cfg(target_os = "android")]
pub fn read(method: Method, args: &[(Field, Value)]) -> Result<Vec<u8>, CallError> {
   let answer = bridge::ask(&frame(method, args, Vec::new())?).ok_or(CallError::NoBridge)?;
   phoenix_wire::decode_answer(&answer)
      .map(|(_, body)| body.to_vec())
      .map_err(|_| CallError::NoAnswer(method.name()))
}

fn went(out: bool) -> Result<(), CallError> {
   out.then_some(()).ok_or(CallError::NoBridge)
}

fn frame(method: Method, args: &[(Field, Value)], body: Vec<u8>) -> Result<Vec<u8>, CallError> {
   let host = table().ok_or(CallError::NotLoaded)?;
   let (module, number) = host
      .call(method)
      .ok_or_else(|| CallError::Missing(method.name()))?;
   let args = args
      .iter()
      .map(|(field, value)| {
         let key = host
            .key(*field)
            .ok_or_else(|| CallError::Missing(field.name()))?;
         Ok((key, value.clone()))
      })
      .collect::<Result<Vec<_>, CallError>>()?;
   let call = HostCall {
      module,
      method: number,
      args: Value::Obj(args),
      body,
   };
   Ok(call.encode())
}

/// `wanted` of a call's or event's arguments.
pub fn field(args: &Value, wanted: Field) -> Option<&Value> {
   args.field(table()?.key(wanted)?)
}

/// An event's arguments and body.
pub struct Reply {
   pub args: Value,
   pub body: Vec<u8>,
}

/// Far above the ids Phoenix's guest numbers its own calls with.
const FIRST_ID: i32 = 0x6000_0000;

static NEXT_ID: AtomicI32 = AtomicI32::new(FIRST_ID);
/// Who waits for which event with which id.
static WAITING: Mutex<Vec<Waiting>> = Mutex::new(Vec::new());

struct Waiting {
   event: u16,
   id:    i32,
   limit: usize,
   send:  Sender<Reply>,
}

/// Poll the plugin's lifetime on the calling worker, never on the guest thread.
pub fn wait<T>(
   receiver: &Receiver<T>,
   timeout: Duration,
   active: Option<&dyn Fn() -> bool>,
) -> Result<Option<T>, RecvTimeoutError> {
   let start = Instant::now();
   loop {
      let left = timeout.saturating_sub(start.elapsed());
      let poll = if active.is_some() { left.min(Duration::from_secs(1)) } else { left };
      match receiver.recv_timeout(poll) {
         Err(RecvTimeoutError::Timeout) if active.is_some_and(|f| !f()) => return Ok(None),
         Err(RecvTimeoutError::Timeout) if start.elapsed() < timeout => {},
         result => return result.map(Some),
      }
   }
}

/// Calls `method` with an `id` field and waits for `event` while the caller is active.
pub fn ask(
   method: Method,
   args: &[(Field, Value)],
   event: Event,
   timeout: Duration,
   limit: usize,
   active: Option<&dyn Fn() -> bool>,
) -> Result<Option<Reply>, CallError> {
   if active.is_some_and(|active| !active()) {
      return Ok(None);
   }
   let (id, receiver) = call_with_id(method, args, event, limit)?;
   let reply = wait(&receiver, timeout, active);
   if !matches!(reply, Ok(Some(_))) {
      forget(id);
      // Dispatch may have sent a handle between the last poll and removal.
      if matches!(event, Event::Picked)
         && let Ok(late) = receiver.try_recv()
      {
         picker::release(picker::handles(&late.args));
      }
   }
   reply.map_err(|_| CallError::NoAnswer(method.name()))
}

/// Calls `method` like [`ask`] without waiting. The answering `event` still
/// never reaches the guest.
#[cfg(target_os = "ios")]
pub fn poke(method: Method, args: &[(Field, Value)], event: Event) -> Result<(), CallError> {
   call_with_id(method, args, event, 0).map(|_| ())
}

fn call_with_id(
   method: Method,
   args: &[(Field, Value)],
   event: Event,
   limit: usize,
) -> Result<(i32, Receiver<Reply>), CallError> {
   let number = table()
      .ok_or(CallError::NotLoaded)?
      .event(event)
      .ok_or_else(|| CallError::Missing(event.name()))?;
   let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
   let (sender, receiver) = mpsc::channel();
   WAITING
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .push(Waiting {
         event: number,
         id,
         limit,
         send: sender,
      });
   let mut with_id = vec![(Field::Id, Value::I32(id))];
   with_id.extend_from_slice(args);
   if let Err(err) = send(method, &with_id, Vec::new()) {
      forget(id);
      return Err(err);
   }
   Ok((id, receiver))
}

fn forget(id: i32) {
   WAITING
      .lock()
      .unwrap_or_else(PoisonError::into_inner)
      .retain(|waiting| waiting.id != id);
}

/// Takes the events answering [`ask`] out of a dispatch, since
/// Phoenix's guest knows nothing of their ids.
pub fn filter(bytes: &[u8]) -> Action {
   let next_id = NEXT_ID.load(Ordering::Relaxed);
   // An I32 id is little-endian. Skip ordinary UI batches even after a picker has closed.
   let high = FIRST_ID.to_le_bytes()[3];
   if next_id == FIRST_ID || (next_id.to_le_bytes()[3] == high && !bytes.contains(&high)) {
      return Action::Pass;
   }
   table().and_then(|host| filter_frame(host, bytes, next_id)).unwrap_or(Action::Pass)
}

fn filter_frame(host: &Table, bytes: &[u8], next_id: i32) -> Option<Action> {
   const MAX_DEPTH: u8 = 128;
   // A bad length anywhere passes the original batch, so validate before delivering any reply.
   walk(bytes, MAX_DEPTH, &|_| Action::Pass)?;
   walk(bytes, MAX_DEPTH, &|frame| {
      filter_event(host, frame, next_id).unwrap_or(Action::Pass)
   })
}

// edit_frames removes direct children, not nested ones.
fn walk(bytes: &[u8], depth: u8, visit: &impl Fn(&[u8]) -> Action) -> Option<Action> {
   if bytes.first() != Some(&4) {
      return Some(visit(bytes));
   }
   let depth = depth.checked_sub(1)?;
   let mut batch = Reader::new(bytes);
   batch.take(12).ok()?;
   let header = batch.count().ok()?;
   batch.take(header).ok()?;
   let mut edits = Vec::new();
   let mut kept = false;
   while !batch.at_end() {
      let len = batch.count().ok()?;
      let offset = batch.pos();
      let frame = batch.take(len).ok()?;
      match walk(frame, depth, visit)? {
         Action::Drop => edits.push((offset, None)),
         Action::Replace(rest) => {
            kept = true;
            edits.push((offset, Some(rest)));
         },
         Action::Pass => kept = true,
      }
   }
   Some(if edits.is_empty() {
      Action::Pass
   } else if kept {
      Action::Replace(edit_frames(bytes, &edits))
   } else {
      Action::Drop
   })
}

fn filter_event(host: &Table, bytes: &[u8], next_id: i32) -> Option<Action> {
   let [3, _, _, _, low, high, ..] = *bytes else {
      return None;
   };
   let event = u16::from_le_bytes([low, high]);
   let picked = host.event(Event::Picked) == Some(event);
   let document = picked || host.event(Event::Read) == Some(event);
   let mut waiting = WAITING.lock().unwrap_or_else(PoisonError::into_inner);
   if !document && !waiting.iter().any(|call| call.event == event) {
      return None;
   }
   let DispatchEvent::Host { args, body, .. } = decode_dispatch(bytes).ok()?.pop()?.event else {
      return None;
   };
   let id = args.field(host.key(Field::Id)?)?.as_i32()?;
   if let Some(at) = waiting
      .iter()
      .position(|call| call.event == event && call.id == id)
   {
      let call = waiting.swap_remove(at);
      // Keep removal and delivery atomic with respect to cancellation in ask.
      if body.len() <= call.limit {
         let _ = call.send.send(Reply {
            args,
            body: body.to_vec(),
         });
         return Some(Action::Drop);
      }
   } else if !document || !(FIRST_ID..next_id).contains(&id) {
      return None;
   }
   drop(waiting);
   // Dispatch can run on the main thread, which must not invoke the host.
   if picked {
      crate::patches::release_selection(picker::handles(&args));
   }
   Some(Action::Drop)
}

/// A read-only mapping of a whole file.
#[cfg(target_os = "android")]
pub struct Map {
   at:  *mut libc::c_void,
   len: usize,
}

#[cfg(target_os = "android")]
impl Map {
   pub fn open(path: &str) -> std::io::Result<Self> {
      let file = File::open(path)?;
      let len = usize::try_from(file.metadata()?.len()).map_err(std::io::Error::other)?;
      // SAFETY: a fresh private read-only mapping of an open file, released in
      // `Drop`.
      let at = unsafe {
         libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            file.as_raw_fd(),
            0,
         )
      };
      if at == libc::MAP_FAILED {
         return Err(std::io::Error::last_os_error());
      }
      Ok(Self { at, len })
   }

   pub const fn bytes(&self) -> &[u8] {
      // SAFETY: `at` maps `len` readable bytes until `self` drops. The APK is
      // the installed app's, which is not rewritten in place.
      unsafe { std::slice::from_raw_parts(self.at.cast(), self.len) }
   }
}

#[cfg(target_os = "android")]
impl Drop for Map {
   fn drop(&mut self) {
      // SAFETY: `at` and `len` came from the `mmap` in `new`.
      unsafe { libc::munmap(self.at, self.len) };
   }
}

#[cfg(test)]
mod tests {
   use phoenix_wire::encode_batch;

   use super::*;

   #[test]
   fn unloaded_picker_stops_waiting_without_a_reply() {
      let (_sender, answer) = mpsc::channel::<Reply>();
      assert!(matches!(wait(&answer, Duration::ZERO, Some(&|| false)), Ok(None)));
      assert!(matches!(
         wait(&answer, Duration::ZERO, Some(&|| true)),
         Err(RecvTimeoutError::Timeout)
      ));
   }

   fn test_host() -> Table {
      Table((0..).map(Some).take(phoenix_wire::names::all().len()).collect())
   }

   #[test]
   fn raw_plugin_calls_leave_the_picker_to_the_host() {
      let host = test_host();
      let other = host.module(Module::Haptics).unwrap();
      let picker = host.module(Module::MediaPicker).unwrap();
      assert_eq!(allows_plugin_call(false, None, other), Ok(false));
      assert_eq!(allows_plugin_call(false, Some(&host), other), Ok(false));
      assert!(allows_plugin_call(true, None, other).is_err());
      assert_eq!(allows_plugin_call(true, Some(&host), other), Ok(true));
      assert_eq!(allows_plugin_call(true, Some(&host), picker), Ok(false));
      let missing = Table(vec![None; phoenix_wire::names::all().len()]);
      assert_eq!(allows_plugin_call(true, Some(&missing), other), Ok(false));
   }

   fn reply_frame(host: &Table, event: Event, id: i32) -> Vec<u8> {
      let mut frame = HostCall {
         module: 0,
         method: host.event(event).unwrap(),
         args:   Value::Obj(vec![(host.key(Field::Id).unwrap(), Value::I32(id))]),
         body:   vec![7],
      }
      .encode();
      frame[0] = 3;
      frame
   }

   #[test]
   fn malformed_batches_leave_earlier_replies_pending() {
      let host = test_host();
      let id = FIRST_ID + 10;
      let (send, answer) = mpsc::channel();
      WAITING.lock().unwrap().push(Waiting {
         event: host.event(Event::Read).unwrap(),
         id,
         limit: 1,
         send,
      });
      let read = reply_frame(&host, Event::Read, id);
      let mut truncated = encode_batch(&[read.clone(), vec![1]]);
      truncated.pop();
      let nested = encode_batch(&[read.clone(), truncated.clone()]);
      let mut trailing = encode_batch(std::slice::from_ref(&read));
      trailing.push(1);
      for batch in [truncated, nested, trailing] {
         assert!(filter_frame(&host, &batch, id + 1).is_none());
         assert!(matches!(answer.try_recv(), Err(mpsc::TryRecvError::Empty)));
      }
      assert!(matches!(filter_frame(&host, &read, id + 1), Some(Action::Drop)));
      assert_eq!(answer.try_recv().unwrap().body, [7]);
   }

   #[test]
   fn late_picker_replies_leave_guest_events_in_the_batch() {
      let host = test_host();
      let reply = |event, id| reply_frame(&host, event, id);
      let next = FIRST_ID + 2;
      let guest = [
         reply(Event::Picked, 1),
         reply(Event::Read, next),
         reply(Event::Http, FIRST_ID),
      ];
      let late = encode_batch(&[reply(Event::Picked, FIRST_ID), reply(Event::Read, FIRST_ID + 1)]);
      let batch = encode_batch(&[encode_batch(&guest), late]);
      let Some(Action::Replace(rest)) = filter_frame(&host, &batch, next) else {
         panic!("expected a filtered batch");
      };
      assert_eq!(rest, encode_batch(&[encode_batch(&guest)]));
   }
}
