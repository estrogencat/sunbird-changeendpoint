//! The native three-dot indicator asks Mana's looping motion for a pulse.
//! Locate just that call, leaving the other users of looping motion alone.

use iced_x86::{
   Mnemonic,
   Register,
};

use crate::{
   Found,
   index::{
      Index,
      Isa,
      Op,
      Step,
      Value,
   },
};

/// The Win64 call taking an element id, motion, window and app, and
/// returning an optional phase in EAX and XMM0.
pub fn pulse(ix: &Index<'_>) -> Found<usize> {
   if !matches!(ix.isa, Isa::X86_64 { win64: true }) {
      return Err("typing dots require Windows x86-64".to_owned());
   }
   let render = ix
      .source("typing_dots_native.rs")
      .filter(|func| {
         func
            .loads()
            .iter()
            .any(|&at| ix.image.read(at, 5) == Some(b"pulse"))
      })
      .one("native typing dots pulse render")?;
   let pulses = ix.source("motion/looping.rs");
   let steps = render.steps();
   let mut found = Vec::new();
   for (at, step) in steps.iter().enumerate() {
      let Op::Call(target) = step.op else { continue };
      if !super::rows::hookable(ix, step)
         || !pulses.iter().any(|func| func.start == target)
         || !pulse_abi(ix, &steps[..at], &steps[at + 1..])
      {
         continue;
      }
      super::passes_on_limit(ix, &ix.func(target)?, 4)?;
      found.push(step.at);
   }
   crate::only(found, "typing dots looping motion call")
}

/// Win64 passes the element and motion by address, then the window and app.
/// The renderer stores the returned tag and phase together before testing the
/// tag.
fn pulse_abi(ix: &Index<'_>, before: &[Step], after: &[Step]) -> bool {
   let [.., id, motion, window, app] = before else {
      return false;
   };
   if !matches!(id.op, Op::Offset {
      reg: 1,
      base: 5,
      ..
   }) || !matches!(motion.op, Op::Offset {
      reg: 2,
      base: 5,
      ..
   }) || !matches!(window.op, Op::Move { dst: 8, .. })
      || !matches!(app.op, Op::Move { dst: 9, .. })
   {
      return false;
   }
   let after = match after {
      [nop, rest @ ..] if ix.image.read(nop.at, 1) == Some(&[0x90]) => rest,
      _ => after,
   };
   let [tag, phase, test, ..] = after else {
      return false;
   };
   let Op::Store {
      value: Value::Reg(0),
      base: 5,
      offset,
      size: 4,
   } = tag.op
   else {
      return false;
   };
   let Some(store) = super::rows::decode(ix, phase) else {
      return false;
   };
   store.mnemonic() == Mnemonic::Movss
      && store.op1_register() == Register::XMM0
      && super::memory_operand(&store) == Some((5, offset + 4, 4))
      && matches!(test.op, Op::Test {
         lhs:  0,
         rhs:  Value::Reg(0),
         size: 4,
      })
}
