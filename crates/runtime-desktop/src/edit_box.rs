//! Plugin actions sit beside the edit box's emoji button. Putting them inside
//! the button would center the emoji tooltip over the whole group.

use std::{
   ffi::c_void,
   panic::{
      self,
      AssertUnwindSafe,
   },
   ptr,
   sync::OnceLock,
};

use phoenix_hook::image::Image;
use phoenix_sigs::locate::composer::edit_emoji;

use crate::{
   accessories,
   composer::buttons::{
      ICON_REMS,
      tooltips_ready,
      with_tooltip,
   },
   context_menu::{
      self,
      EditButton,
   },
   double_click,
   gpui::{
      CURSOR_POINTING_HAND,
      POSITION_ABSOLUTE,
      RawAnyElement,
      RawDiv,
      RcFnVtbl,
      W_FULL,
      gpui_px,
      gpui_rems,
      h_row,
      hover_style,
      layout,
      push_any,
      push_div,
      str_to_any,
      style_div,
      svg_any,
   },
   mana_theme,
   modal,
};

type NameFn = unsafe extern "C" fn(*mut RawDiv, *mut RawDiv, *const c_void) -> *mut RawDiv;

static NAME: OnceLock<NameFn> = OnceLock::new();

const CELL_REMS: f32 = 2.0;
const GAP_REMS: f32 = 0.25;
const JUSTIFY_CENTER: u8 = 4;

pub fn ready() -> bool {
   NAME.get().is_some() && accessories::wraps_chat_rows() && modal::listens() && tooltips_ready()
}

pub fn install(image: &Image<'static>, ix: &crate::located::LazyIndex<'_>) {
   let site = match crate::located::get("composer::edit_emoji", || edit_emoji(ix)) {
      Ok(site) => site,
      Err(err) => {
         log::warn!("edit box: {err}, it takes no plugin buttons");
         return;
      },
   };
   // SAFETY: runs from `prepare` before Discord's threads, and the locator
   // checked the call's three arguments against `NameFn`.
   if let Some(name) = unsafe {
      crate::hook_call::<NameFn>(image, site, name_detour as *const () as usize, "edit box")
   } {
      let _ = NAME.set(name);
      log::info!("edit box: hooked the emoji button @ {site:#x}");
   }
}

unsafe extern "C" fn name_detour(
   out: *mut RawDiv,
   div: *mut RawDiv,
   id: *const c_void,
) -> *mut RawDiv {
   // SAFETY: forwards the call's own arguments.
   let named = unsafe { (NAME.wait())(out, div, id) };
   let _ = panic::catch_unwind(AssertUnwindSafe(|| join(out)));
   named
}

fn join(wrapper: *mut RawDiv) {
   // GPUI may lay out the editor just after the row returns.
   let message = match accessories::current_rendering_message_id() {
      0 => accessories::last_rendered_message_id(),
      id => id,
   };
   if wrapper.is_null() || message == 0 {
      return;
   }
   let Some(layout) = layout() else { return };
   let mut cells = context_menu::edit_buttons(message)
      .iter()
      .filter_map(cell)
      .collect::<Vec<_>>();
   if cells.is_empty() {
      return;
   }
   let Some(mut row) = h_row(0.0, false) else {
      return;
   };
   #[expect(
      clippy::cast_precision_loss,
      reason = "button counts fit the f32 mantissa"
   )]
   let room = gpui_rems(cells.len() as f32 * (CELL_REMS + GAP_REMS));
   style_div(&mut row, |s| {
      s.set(s.at.position, POSITION_ABSOLUTE);
      s.lengths(&[s.at.inset[0], s.at.inset[2]], gpui_px(0.0));
      s.length(s.at.inset[1], W_FULL);
      s.length(s.at.size[0], room);
   });
   for cell in &mut cells {
      push_any(&mut row, cell);
   }
   let mut div = RawDiv::zeroed();
   // SAFETY: the returned Div occupies only `layout.div.size` bytes of
   // the caller's stack slot. RawDiv has room for the largest supported Div.
   unsafe { ptr::copy_nonoverlapping(wrapper.cast(), div.as_mut_ptr(), layout.div.size) };
   // The absolute row needs a matching margin to keep the text clear.
   style_div(&mut div, |s| s.length(s.at.margin[3], room));
   let div = push_div(div, row);
   // SAFETY: same div going back in its own slot.
   unsafe { ptr::copy_nonoverlapping(div.as_ptr(), wrapper.cast(), layout.div.size) };
}

fn cell(button: &EditButton) -> Option<RawAnyElement> {
   let token = usize::try_from(button.token).ok()?;
   let palette = mana_theme::sunbird_palette();
   let color = mana_theme::color_to_hsla(palette.icon, None);
   // Resolve the fallback before allocating a GPUI cell.
   let mut face = button
      .icon
      .and_then(|path| svg_any(path, gpui_rems(ICON_REMS), color))
      .or_else(|| str_to_any(&button.label.chars().next()?.to_string()))?;
   let mut cell = h_row(0.0, false)?;
   style_div(&mut cell, |s| {
      s.set(s.at.mouse_cursor, CURSOR_POINTING_HAND);
      s.hsla(s.at.text_color, color);
      s.set(s.at.justify_content, JUSTIFY_CENTER);
      s.lengths(&s.at.size, gpui_rems(CELL_REMS));
      s.length(s.at.margin[1], gpui_rems(GAP_REMS));
      s.float(s.at.flex_shrink, 0.0);
      s.lengths(&s.at.corner_radii, gpui_rems(0.5));
   });
   let id = format!("sunbird-edit-{}", button.action);
   hover_style(&mut cell, &format!("{id}-hover"), |s| {
      s.solid_background(mana_theme::color_to_hsla(palette.text, Some(0.1)));
   });
   push_any(&mut cell, &mut face);
   if !modal::listen_mouse_down(&mut cell, ptr::without_provenance_mut(token), &PRESS_VTBL) {
      return None;
   }
   with_tooltip(cell, &id, &button.label)
}

static PRESS_VTBL: RcFnVtbl = RcFnVtbl::zst(press as *const c_void);

/// Rust ABI like the `Fn::call` slot it fills, see `modal::scrim_press`.
unsafe fn press(
   token: *const u8,
   event: *mut u8,
   phase: u8,
   hitbox: *const c_void,
   window: *const c_void,
   _app: *mut u8,
) {
   let _ = panic::catch_unwind(|| {
      if phase == modal::PHASE_BUBBLE
         && double_click::primary_press(event.cast())
         && modal::hovered(hitbox, window)
      {
         context_menu::press(token.addr() as u64);
      }
   });
}
