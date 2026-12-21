//! Plugin buttons in the toolbar over a hovered message, for
//! `ui.add-message-button`.
//!
//! Discord adds its buttons one call each, so the call adding React, the first
//! after the quick reactions, adds the plugins' ahead of it with the same
//! button builder. That builder attaches the command a click sends, which for a
//! plugin's button names the button instead of a message and is taken out
//! where the message list receives its clicks.

use std::{
   cell::Cell,
   ffi::c_void,
   sync::{
      OnceLock,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::message_toolbar::{
   COMMAND_MESSAGE,
   MessageToolbar,
};

use crate::{
   context_menu,
   gpui::{
      self,
      SharedString,
   },
};

type Node = *mut c_void;
/// `cx`, whose fields the locator decodes.
type Context = *const *const *const u8;
type ToolbarFn = unsafe extern "C" fn(*mut u8, *mut c_void, u32) -> Node;
type ReactFn = unsafe extern "C" fn(Node, u8, Context) -> Node;
type ButtonFn = unsafe extern "C" fn(Context, *const u8, usize, u16, *mut SharedString, u8) -> Node;
type AttachFn = unsafe extern "C" fn(*mut u8, *const u8, *mut u8) -> *mut u8;
type RecordFn = unsafe extern "C" fn(Node, u64, u8) -> Node;
/// The second argument is a `&Rc<dyn Any>`.
type ReceiveFn =
   unsafe extern "C" fn(*const c_void, *const (*const u8, *const usize), *mut c_void, *mut c_void);
type ChildNodeFn = unsafe extern "C" fn(Node, Node) -> Node;

/// Discord's number for Reply. The builder only compares it with the button
/// whose popout is open, and Reply has none.
const REPLY: u8 = 1;

/// Set in a plugin button's token, which its command has where others have a
/// message's id. Ids have it clear until 2084.
const PLUGIN: u64 = 1 << 63;

struct Calls {
   found:      MessageToolbar,
   button:     ButtonFn,
   child_node: ChildNodeFn,
}

/// Set before the hooks go in.
static CALLS: OnceLock<Calls> = OnceLock::new();
static TOOLBAR: OnceLock<ToolbarFn> = OnceLock::new();
static REACT: OnceLock<ReactFn> = OnceLock::new();
static ATTACH: OnceLock<AttachFn> = OnceLock::new();
static RECORD: OnceLock<RecordFn> = OnceLock::new();
static RECEIVE: OnceLock<ReceiveFn> = OnceLock::new();
/// The tags of the command the buttons send, read off the first one.
static COMMAND: OnceLock<[u64; 2]> = OnceLock::new();
static READY: AtomicBool = AtomicBool::new(false);

thread_local! {
   /// The click token of the plugin button being built.
   static BUILDING: Cell<Option<u64>> = const { Cell::new(None) };
}

/// Whether the toolbar takes buttons on this build.
pub fn ready() -> bool {
   READY.load(Ordering::Acquire)
}

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let (found, header) = match (
      crate::located::MESSAGE_TOOLBAR.get(ix),
      crate::located::HEADER.get(ix),
   ) {
      (Ok(found), Ok(header)) => (found, header),
      (Err(err), _) | (_, Err(err)) => {
         log::warn!("message toolbar: {err}, it takes no plugin buttons");
         return;
      },
   };
   // SAFETY: decoded from Discord's own calls of these shapes.
   let calls = CALLS.get_or_init(|| unsafe {
      Calls {
         button: std::mem::transmute::<usize, ButtonFn>(found.button),
         child_node: std::mem::transmute::<usize, ChildNodeFn>(header.child_node),
         found,
      }
   });
   let found = &calls.found;
   // Those that set a plugin's button apart go in before the one that adds
   // them, which stays off without them.
   // SAFETY: runs from `prepare` before Discord's threads; the detour has the
   // function's ABI and waits for `RECEIVE` before forwarding.
   let receive = unsafe {
      crate::hook::<ReceiveFn>(
         image,
         found.receive,
         receive_detour as *const () as usize,
         "message list clicks",
      )
   };
   if let Some(receive) = receive {
      let _ = RECEIVE.set(receive);
   }
   let hooked = RECEIVE.get().is_some()
      && hook(
         image,
         &ATTACH,
         found.attach,
         attach_detour as *const () as usize,
      )
      && hook(
         image,
         &RECORD,
         found.record,
         record_detour as *const () as usize,
      )
      && hook(
         image,
         &TOOLBAR,
         found.toolbar,
         toolbar_detour as *const () as usize,
      )
      && hook(
         image,
         &REACT,
         found.react,
         react_detour as *const () as usize,
      );
   READY.store(hooked, Ordering::Release);
}

/// Points the call at `site` to `detour` and stores its target in `slot`.
fn hook<F: Copy>(image: &Image<'static>, slot: &OnceLock<F>, site: usize, detour: usize) -> bool {
   // SAFETY: runs from `prepare` before Discord's threads; each detour has the
   // ABI of the call it takes, `F`, and waits for `slot` before forwarding.
   let Some(target) = (unsafe { crate::hook_call::<F>(image, site, detour, "message toolbar") })
   else {
      return false;
   };
   let _ = slot.set(target);
   log::info!("message toolbar: hooked the call @ {site:#x}");
   true
}

/// Hides Discord's own buttons where a plugin asked to.
unsafe extern "C" fn toolbar_detour(props: *mut u8, cx: *mut c_void, color: u32) -> Node {
   let found = &CALLS.wait().found;
   // SAFETY: `props` is the caller's, made for this one call, and the
   // locator decoded its fields.
   unsafe {
      let message = props.add(found.id).cast::<u64>().read_unaligned();
      if crate::accessories::bare_toolbar(message) {
         for &(shown, hides) in &found.shown {
            props.add(shown).write(hides);
         }
      }
      (TOOLBAR.wait())(props, cx, color)
   }
}

unsafe extern "C" fn react_detour(node: Node, shown: u8, cx: Context) -> Node {
   let calls = CALLS.wait();
   // SAFETY: `cx` is the toolbar's live context, which holds the address of
   // the message's id.
   let message = unsafe {
      (*cx)
         .byte_add(calls.found.message)
         .read()
         .cast::<u64>()
         .read_unaligned()
   };
   let buttons =
      std::panic::catch_unwind(|| context_menu::toolbar_buttons(message)).unwrap_or_default();
   let mut row = node;
   for button in buttons {
      let id = gpui::intern_str(&format!("sunbird-{}", button.action));
      let mut label = SharedString::from_str(&button.label);
      BUILDING.set(Some(button.token));
      // SAFETY: Discord's builder with its own buttons' argument shapes, which
      // moves `label` into the button, then `child_node` with two live nodes.
      unsafe {
         let built = (calls.button)(
            cx,
            id.as_ptr(),
            id.len(),
            button.icon,
            &raw mut label,
            REPLY,
         );
         row = (calls.child_node)(row, built);
      }
      BUILDING.set(None);
   }
   // SAFETY: forwards the call's own arguments.
   unsafe { (REACT.wait())(row, shown, cx) }
}

/// Names a plugin's button in its command, in place of the message.
unsafe extern "C" fn attach_detour(out: *mut u8, button: *const u8, command: *mut u8) -> *mut u8 {
   // SAFETY: `command` is the caller's, made for this one call, which the
   // locator found the message's id in.
   unsafe {
      if let Some(token) = BUILDING.get() {
         COMMAND.get_or_init(|| command.cast::<[u64; 2]>().read_unaligned());
         command
            .add(COMMAND_MESSAGE)
            .cast::<u64>()
            .write_unaligned(PLUGIN | token);
      }
      (ATTACH.wait())(out, button, command)
   }
}

/// Takes the presses of plugins' buttons out of the message list's clicks.
unsafe extern "C" fn receive_detour(
   handler: *const c_void,
   click: *const (*const u8, *const usize),
   window: *mut c_void,
   app: *mut c_void,
) {
   // SAFETY: `click` is a live `Rc<dyn Any>`.
   if let Some(token) = unsafe { plugin_press(*click) } {
      context_menu::press(token);
      return;
   }
   // SAFETY: forwards the call's own arguments.
   unsafe { (RECEIVE.wait())(handler, click, window, app) }
}

/// The token of the plugin button whose command `click` is.
///
/// # Safety
///
/// `click` is the data and vtable of a live `Rc<dyn Any>`.
unsafe fn plugin_press((rc, vtable): (*const u8, *const usize)) -> Option<u64> {
   let tags = COMMAND.get()?;
   // SAFETY: a vtable opens with its drop, size and alignment, the value lies
   // past the two counts, and only what `size` covers is read.
   let (found, id) = unsafe {
      let (size, align) = (vtable.add(1).read(), vtable.add(2).read());
      if size < COMMAND_MESSAGE + size_of::<u64>() {
         return None;
      }
      let value = rc.add((2 * size_of::<usize>()).next_multiple_of(align));
      (
         value.cast::<[u64; 2]>().read_unaligned(),
         value.add(COMMAND_MESSAGE).cast::<u64>().read_unaligned(),
      )
   };
   (found == *tags && id & PLUGIN != 0).then_some(id & !PLUGIN)
}

/// Keeps a plugin's button from being taken for Reply.
unsafe extern "C" fn record_detour(node: Node, message: u64, kind: u8) -> Node {
   if BUILDING.get().is_some() {
      return node;
   }
   // SAFETY: forwards the call's own arguments.
   unsafe { (RECORD.wait())(node, message, kind) }
}
