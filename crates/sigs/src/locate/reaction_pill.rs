//! Locates the reaction pill's node builder for `message-reactions`.
//!
//! The reaction bar builds each pill in a closure that makes its emoji, count,
//! confetti and pointer components (keyed by literals like `confetti`), lays
//! them in a struct and hands it to the pill's node builder:
//! `fn(message, props, pill) -> node`, `message` its id. That builder adds
//! three `Vec<Component>`s of the struct as children with one function, each
//! loaded with `movups xmm, [pill + offset]` before the call: the pointer
//! layer, the children after the count, and the confetti beside the pill. The
//! emoji and count components come first in the struct, so the first list
//! starts two components in.

use std::collections::HashMap;

use crate::{
   Found,
   index::{
      Index,
      Isa,
      Step,
      op::Native,
   },
};

/// How far before each children call its list is loaded.
const REACH: usize = 16;
/// Direct calls the builder may have: one from each of the two closures that
/// lay out a pill (none on Linux, which calls it through a pointer).
const MOST_CALLS: usize = 2;

#[derive(
   Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct ReactionPill {
   /// The pill's node builder.
   pub pill:        usize,
   /// Where the pill struct keeps the `Vec<Component>` drawn after the count.
   pub after_count: usize,
   /// A component's size.
   pub component:   usize,
}

pub fn reaction_pill(ix: &Index<'_>) -> Found<ReactionPill> {
   if !matches!(ix.isa, Isa::X86_64 { .. }) {
      return Err("only x86-64 is supported".to_owned());
   }
   let mut found = Vec::new();
   for builder in ix.literal(b"confetti").iter() {
      let mut callees = builder.calls();
      callees.sort_unstable();
      callees.dedup();
      for callee in callees {
         let Some(pill) = ix.function(callee) else {
            continue;
         };
         if pill.start != callee || ix.call_sites(callee).len() > MOST_CALLS {
            continue;
         }
         let steps = pill.steps();
         let mut by_target: HashMap<usize, Vec<usize>> = HashMap::new();
         for (index, step) in steps.iter().enumerate() {
            if let crate::index::Op::Call(_) = step.op
               && let Some(target) = pill.callee(step)
            {
               by_target.entry(target).or_default().push(index);
            }
         }
         for calls in by_target.values().filter(|calls| calls.len() == 3) {
            let lists = calls
               .iter()
               .filter_map(|&at| list_before(ix, &steps[at.saturating_sub(REACH)..at]))
               .collect::<Vec<_>>();
            if let [pointer, after, confetti] = lists[..]
               && pointer < after
               && after < confetti
               && pointer % 2 == 0
            {
               found.push(ReactionPill {
                  pill:        callee,
                  after_count: after,
                  component:   pointer / 2,
               });
            }
         }
      }
   }
   crate::only(found, "reaction pill builder")
}

/// The offset of the only `movups xmm, [reg + offset]` in `window`, from a
/// register other than the stack or frame pointer.
fn list_before(ix: &Index<'_>, window: &[Step]) -> Option<usize> {
   use iced_x86::{
      Decoder,
      DecoderOptions,
      Mnemonic,
      OpKind,
      Register,
   };
   let mut loads = window.iter().filter_map(|step| {
      let Native::X86(_) = step.native else {
         return None;
      };
      let code = ix.image.read(step.at, usize::from(step.len))?;
      let insn = Decoder::with_ip(64, code, step.at as u64, DecoderOptions::NONE).decode();
      let base = insn.memory_base().full_register();
      (insn.mnemonic() == Mnemonic::Movups
         && insn.op0_register().is_xmm()
         && insn.op1_kind() == OpKind::Memory
         && insn.memory_index() == Register::None
         && base.is_gpr64()
         && base != Register::RSP
         && base != Register::RBP)
         .then(|| usize::try_from(insn.memory_displacement64()).ok())
         .flatten()
   });
   let load = loads.next()?;
   loads.next().is_none().then_some(load)
}
