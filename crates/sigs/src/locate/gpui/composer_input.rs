//! The chat pane's rich-text entity and GPUI's borrowed-string edit.

use super::{
   Expr,
   Trace,
   current_view,
   trace,
   unique,
   verify_composer_args,
};
use crate::{
   Found,
   index::{
      Func,
      Index,
      Isa,
      Native,
      Op,
      Step,
      Value,
   },
};

const RICH: &[u8] = b"mana_gpui::components::rich_text::state::RichTextState";

fn steps(ix: &Index<'_>, f: &Func<'_>) -> Vec<Step> {
   if ix.isa == Isa::Aarch64 {
      f.flat_steps()
   } else {
      f.steps()
   }
}

/// Mach-O outlines the register saves before calling `Any::type_id` through
/// its vtable. The callee-saved arguments survive that call.
fn callback_steps(ix: &Index<'_>, f: &Func<'_>) -> Vec<Step> {
   let mut result = Vec::new();
   for step in steps(ix, f) {
      if ix.isa == Isa::Aarch64
         && let Op::Call(target) = step.op
         && let Ok(stub) = ix.func(target)
         && stub.size() <= 48
      {
         let body = stub.steps();
         if let Some((last, setup)) = body.split_last()
            && let Native::Arm64(phoenix_hook::arm64::Insn::Br { rn }) = last.native
            && setup
               .iter()
               .any(|s| matches!(s.op, Op::Load { reg, base: 2, offset: 24, size: 8 } if reg == rn))
         {
            result.extend_from_slice(setup);
         }
      }
      result.push(step);
   }
   result
}

#[derive(Clone, Copy, Debug, serde::Deserialize, serde::Serialize)]
pub struct ComposerInput {
   /// The primary editor's `Entity<RichTextState>` in `ChatPaneView`.
   pub editor: usize,
   /// Window's `Rc<Cell<bool>>` observing OS window activation.
   pub active: usize,
   /// `fn(&Entity<RichTextState>, &mut App, &String)`.
   pub insert: usize,
}

/// The caret observes both focus within the editor and window activation.
/// Before logging the pair it reads the activation cell inline on Linux.
/// Windows goes through the active-window test and its tracked getter.
fn active_window(ix: &Index<'_>) -> Found<usize> {
   let log = b"caret focus state changed";
   let f = ix.literal(log).one("rich-text caret focus change")?;
   let steps = steps(ix, &f);
   let before = steps
      .iter()
      .position(|step| {
         matches!(step.op, Op::Addr { target, .. }
      if ix.image.read(target, log.len()) == Some(log))
      })
      .ok_or("caret focus log")?;
   let window = if ix.isa == Isa::Aarch64 {
      parameter(ix, 1)
   } else {
      parameter(ix, 0).field(0, 8).field(0, 8)
   };
   let mut offsets = Vec::new();
   let mut checks = Vec::new();
   let cell = |step: &crate::index::Step, regs: &Trace, window: &Expr| {
      let Op::Load {
         base,
         offset: 16,
         size: 1,
         ..
      } = step.op
      else {
         return None;
      };
      let Expr::Field(owner, field, 8) = regs.get(base) else {
         return None;
      };
      (*owner == *window)
         .then(|| usize::try_from(field).ok())
         .flatten()
   };
   trace(ix, &steps[..before], |step, regs| {
      offsets.extend(cell(step, regs, &window));
      if let Op::Call(target) = step.op
         && argument(ix, regs, 0) == window
         && argument(ix, regs, 1) == parameter(ix, 3)
      {
         checks.push(target);
      }
   });
   for check in checks {
      let f = ix.func(check)?;
      let Some(getter) = f.calls().first().and_then(|&g| ix.func(g).ok()) else {
         continue;
      };
      trace(ix, &getter.steps(), |step, regs| {
         offsets.extend(cell(step, regs, &parameter(ix, 0)));
      });
   }
   unique(offsets, "rich-text window activation cell")
}

fn parameter(ix: &Index<'_>, n: usize) -> Expr {
   ix.isa.arg(n).map_or(Expr::Unknown, Expr::Arg)
}

fn argument(ix: &Index<'_>, regs: &Trace, n: u8) -> Expr {
   ix.isa.arg(usize::from(n)).map_or_else(
      || regs.load(regs.get(ix.isa.sp()), isize::from(n) * 8, 8),
      |arg| regs.get(arg),
   )
}

struct Update {
   editor:   Expr,
   app:      Expr,
   capture:  Expr,
   callback: usize,
   target:   usize,
}

/// GPUI takes an App, an entity, its type name, and a borrowed `FnMut`. The
/// capture contains the user closure, entity, and completion flag.
fn updates(ix: &Index<'_>, f: &Func<'_>, mut visit: impl FnMut(Update)) {
   trace(ix, &steps(ix, f), |step, regs| {
      let Op::Call(target) = step.op else { return };
      let Expr::Imm(name) = argument(ix, regs, 2) else {
         return;
      };
      let Expr::Imm(vtable) = argument(ix, regs, 5) else {
         return;
      };
      let (Ok(name), Ok(vtable)) = (usize::try_from(name), usize::try_from(vtable)) else {
         return;
      };
      let Some(table) = ix.image.read(vtable, 40) else {
         return;
      };
      if ix.image.read(name, RICH.len()) != Some(RICH)
         || argument(ix, regs, 3) != Expr::Imm(RICH.len() as u64)
         || table[8..16] != 24_u64.to_le_bytes()
         || table[16..24] != 8_u64.to_le_bytes()
      {
         return;
      }
      let Some(callback) = ix.image.read_usize(vtable + 32) else {
         return;
      };
      let closure = argument(ix, regs, 4);
      let editor = argument(ix, regs, 1);
      if regs.load(closure.clone(), 8, 8) != editor {
         return;
      }
      visit(Update {
         editor,
         app: argument(ix, regs, 0),
         capture: regs.load(regs.load(closure, 0, 8), 0, 8),
         callback,
         target,
      });
   });
}

/// The author-mention action formats the mention, then inserts that string
/// into the pane's editor with `RichTextState::insert_text(state, ptr, len,
/// cx)`.
fn mention(ix: &Index<'_>) -> Found<(usize, usize, usize)> {
   let f = ix.source("chat/author_mention.rs").one("mention author")?;
   let mut found = Vec::new();
   updates(ix, &f, |update| {
      let Expr::Offset(pane, offset) = update.editor else {
         return;
      };
      if *pane != parameter(ix, 0) || update.app != parameter(ix, 3).field(0, 8) {
         return;
      }
      let Ok(offset) = usize::try_from(offset) else {
         return;
      };
      let Ok(callback) = ix.func(update.callback) else {
         return;
      };
      trace(ix, &callback_steps(ix, &callback), |step, regs| {
         if let Op::Call(insert) = step.op
            && argument(ix, regs, 0) == parameter(ix, 1)
            && let cx @ Expr::Stack(_) = argument(ix, regs, 3)
            && regs.load(cx, 0, 8) == parameter(ix, 3)
         {
            found.push((offset, update.target, insert));
         }
      });
   });
   unique(found, "author mention editor update")
}

/// The editable branch clones the editor from the saved pane argument, then
/// reads that clone as a `RichTextState` entity. The mode switch above it can
/// be an indirect jump table. Linux x64 spills the saved pane to the stack in
/// one switch arm and reloads it right before the editor's address.
fn draws_editor(ix: &Index<'_>, render: &Func<'_>, editor: usize) -> bool {
   let (Some(pane), Some(slot)) = (ix.isa.slot_arg(0), ix.isa.slot()) else {
      return false;
   };
   let Ok(offset) = isize::try_from(editor) else {
      return false;
   };
   let body = steps(ix, render);
   let mut kept = Vec::new();
   trace(ix, &body[..body.len().min(95)], |step, regs| {
      if let Op::Move { dst, src } = step.op
         && regs.get(src) == Expr::Arg(pane)
         && ix.isa.caller_saved() & (1 << dst) == 0
      {
         kept.push(dst);
      }
   });
   let spills = body.iter().filter_map(|step| {
      match step.op {
         Op::Store {
            value: Value::Reg(reg),
            base,
            offset: at,
            size: 8,
         } if base == ix.isa.sp() && kept.contains(&reg) => Some(Expr::Stack(at).field(0, 8)),
         _ => None,
      }
   });
   let saved = kept
      .iter()
      .map(|&reg| Expr::Arg(reg))
      .chain(spills)
      .map(|base| base.offset(offset))
      .collect::<Vec<_>>();
   body.iter().enumerate().any(|(at, step)| {
      if !matches!(step.op, Op::Offset { offset: n, .. } if n == offset)
         && !matches!(step.op, Op::Imm { value, .. } if value == editor as u64)
      {
         return false;
      }
      let mut clone = None;
      let mut read = None;
      let window = &body[at.saturating_sub(1)..body.len().min(at + 20)];
      trace(ix, window, |s, regs| {
         if let Op::Call(target) = s.op {
            if let Some(out) = clone.take()
               && argument(ix, regs, 0) == out
            {
               read = Some(target);
            } else if saved.contains(&regs.get(pane)) {
               clone = Some(regs.get(slot));
            }
         }
      });
      read
         .and_then(|target| ix.func(target).ok())
         .is_some_and(|get| {
            steps(ix, &get).iter().any(|s| {
               matches!(s.op, Op::Addr { target, .. }
            if ix.image.read(target, RICH.len()) == Some(RICH))
            })
         })
   })
}

/// The native update wrapper does all entity leasing and Context management.
///
/// Its only capture is its third argument, a borrowed String. Verify that
/// the callback reads exactly its pointer and length for the mention edit.
pub fn locate(ix: &Index<'_>) -> Found<ComposerInput> {
   let (editor, update_entity, insert_text) = mention(ix)?;
   verify_composer_args(ix, current_view(ix)?)?;
   let render = ix.func(crate::locate::composer::composer_buttons(ix)?)?;
   if !draws_editor(ix, &render, editor) {
      return Err("composer does not draw the mention action's editor".to_owned());
   }
   let mut wrappers = Vec::new();
   for site in ix.call_sites(update_entity) {
      let Some(f) = ix.function(site) else { continue };
      if f.size() > 192 {
         continue;
      }
      let calls = steps(ix, &f)
         .into_iter()
         .take_while(|s| s.op != Op::Ret)
         .filter_map(|s| {
            if let Op::Call(t) = s.op {
               Some(t)
            } else {
               None
            }
         })
         .collect::<Vec<_>>();
      if calls != [update_entity] {
         continue;
      }
      updates(ix, &f, |update| {
         if update.editor != parameter(ix, 0)
            || update.app != parameter(ix, 1)
            || update.capture != parameter(ix, 2)
            || update.target != update_entity
         {
            return;
         }
         let Ok(callback) = ix.func(update.callback) else {
            return;
         };
         let string = parameter(ix, 0).field(0, 8).field(0, 8);
         trace(ix, &callback_steps(ix, &callback), |step, regs| {
            if step.op == Op::Call(insert_text)
               && argument(ix, regs, 0) == parameter(ix, 1)
               && argument(ix, regs, 1) == string.clone().field(8, 8)
               && argument(ix, regs, 2) == string.clone().field(16, 8)
            {
               wrappers.push(f.start);
            }
         });
      });
   }
   Ok(ComposerInput {
      editor,
      active: active_window(ix)?,
      insert: unique(wrappers, "borrowed composer insert")?,
   })
}
