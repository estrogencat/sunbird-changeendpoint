//! Locates the message box's character count state for `always-char-count`.
//!
//! The chat bar asks one function for the count it draws under the message
//! box: `fn(out, text: &str, limit) -> CharCount`. It returns `None` (tag 2)
//! unless the text is over the limit, or within a tenth of it while an
//! experiment that is off shows that, and compares the limit with the free
//! 2000 (2001 from 2.0.101321) to tell Nitro's apart. A sibling builds the
//! count Discord shows for every text, `limit` minus the text's length,
//! through the same length call, and its stores give where the count keeps
//! the characters left, the limit and the length, which moved between builds.
//! Asking the sibling whenever the first returns `None` draws the count all
//! the time. The count's element, the function that loads `length-count`,
//! writes the number with `fn(value, buf, 19) -> &str` into a 19-byte buffer,
//! and that call can write `used/limit` instead. From Linux 2.0.102204 the
//! message box's element has the call in a function of its own, and from
//! Windows 2.0.101989 in the `i64::to_string` all of Discord shares, where the
//! element's call to that is the one to change.

use crate::{
   Found,
   index::{
      Func,
      Funcs,
      Index,
      Isa,
      Op,
      Step,
      Value,
      flow::{
         Val,
         walk,
      },
   },
};

/// The free 2000 characters and one over them, which the state compares the
/// limit with.
const FREE: [u64; 2] = [2000, 2001];
/// Steps from the state's start that reach its compare with [`FREE`]
/// (about 30 on Windows x86-64).
const STATE_REACH: usize = 60;
/// Upper bound on the sibling's size (66 bytes on Windows x86-64).
const MOST: usize = 0x60;
/// The digit buffer's size, a `u64`'s 20 digits less one as Discord sizes it.
const DIGITS: u64 = 0x13;
/// Callers from the message box's element up to the one that asks for the
/// count: three on Linux 2.0.101652, four on 2.0.102204.
const ABOVE: usize = 4;

/// The count state and the sibling that always shows a count, both
/// `fn(out, ptr, len, limit) -> out`, and the call writing the count's digits.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CharCount {
   pub state:  usize,
   pub always: usize,
   /// Byte offsets in the count of the characters left, the limit and the
   /// text's length.
   pub left:   usize,
   pub limit:  usize,
   pub used:   usize,
   /// One call per count element, every one to the same formatter.
   pub digits: Vec<usize>,
   /// The message box's call to `i64::to_string(out, &value)`, where Discord
   /// writes its other numbers through that function too.
   pub number: Option<usize>,
}

/// Where a count keeps its words, as [`CharCount`]'s offsets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Layout {
   left:  usize,
   limit: usize,
   used:  usize,
}

pub fn char_count(ix: &Index<'_>) -> Found<CharCount> {
   if ix.isa == Isa::Aarch64 {
      return Err("arm64 not supported yet".to_owned());
   }
   let limit = ix.isa.arg(3).ok_or("no fourth argument register")?;
   // From 2.0.101652 a few siblings compare the length with 2001 too; only the
   // state compares the limit, the fourth argument kept in a register.
   let states = ix.heads(STATE_REACH, |steps| {
      let kept: Vec<_> = steps
         .iter()
         .filter_map(|step| {
            match step.op {
               Op::Move { dst, src } if src == limit => Some(dst),
               _ => None,
            }
         })
         .collect();
      steps.iter().any(|step| {
         matches!(step.op, Op::Cmp { reg, value } if FREE.contains(&value) && kept.contains(&reg))
      })
   });
   let found: Vec<(usize, (usize, Layout))> = states
      .iter()
      .filter_map(|state| Some((state.start, always_for(ix, state)?)))
      .collect();
   let (state, (always, layout)) =
      crate::only(found, "character count state and its always shown sibling")?;
   let elements = ix.literal(b"length-count");
   let (own, number) = match writer(ix, &elements, state) {
      Some(Writer::Own(steps)) => (Some(steps), None),
      Some(Writer::Shared(site)) => (None, Some(site)),
      None => (None, None),
   };
   let digits = digit_sites(ix.isa, elements.iter().map(Func::steps).chain(own))?;
   Ok(CharCount {
      state,
      always,
      left: layout.left,
      limit: layout.limit,
      used: layout.used,
      digits,
      number,
   })
}

/// The `i64::to_string` a count element without a digits call calls.
enum Writer {
   /// The steps of a copy that only count elements call.
   Own(Vec<Step>),
   /// The element's call to the copy for all of Discord's numbers, which must
   /// stay as they are (Windows 2.0.101989).
   Shared(usize),
}

/// What the element under the message box writes its number through when it
/// has no site itself.
fn writer<'ix>(ix: &'ix Index<'ix>, elements: &Funcs<'ix>, state: usize) -> Option<Writer> {
   let asks = ix.func(state).ok()?.callers();
   let element = ix
      .funcs(elements.iter().map(|element| element.start))
      .filter(|element| {
         let mut above = element.callers();
         (0..ABOVE).any(|_| {
            let callers = above.callers();
            !std::mem::replace(&mut above, callers).and(&asks).is_empty()
         })
      })
      .one("message box's count element")
      .ok()?;
   if digit_sites(ix.isa, [element.steps()]).is_ok() {
      return None;
   }
   let writer = ix
      .funcs(element.calls())
      .filter(|callee| digit_sites(ix.isa, [callee.steps()]).is_ok())
      .one("message box's count writer")
      .ok()?;
   let callers = writer.callers();
   let all = callers.len();
   if callers.and(elements).len() == all {
      return Some(Writer::Own(writer.steps()));
   }
   number_site(ix.isa, &element.steps(), writer.start).map(Writer::Shared)
}

/// The element's one call to `to_string(out, &value)` with both on its stack
/// and the data and length of the `String` in `out` passed to the next call.
fn number_site(isa: Isa, element: &[Step], to_string: usize) -> Option<usize> {
   let args = [isa.arg(0)?, isa.arg(1)?, isa.arg(2)?].map(usize::from);
   let mut written = None;
   let mut sites = Vec::new();
   walk(isa, element, |_, step, regs| {
      let Op::Call(target) = step.op else {
         return;
      };
      let [out, second, third] = args.map(|arg| regs[arg]);
      if let Some((site, slot)) = written.take()
         && [second, third]
            == [8, 16].map(|at| {
               Val::Spilled {
                  slot: slot + at,
                  bias: 0,
               }
            })
      {
         sites.push(site);
      }
      if target == to_string
         && let (Val::Stack(slot), Val::Stack(_)) = (out, second)
      {
         written = Some((step.at, slot));
      }
   });
   match sites[..] {
      [site] => Some(site),
      _ => None,
   }
}

/// From 2.0.101989 a 19-byte string can pass the same length. The formatter
/// takes a local output buffer as its second argument and the size must reach
/// the call.
fn digit_sites(isa: Isa, elements: impl IntoIterator<Item = Vec<Step>>) -> Found<Vec<usize>> {
   let buf = isa.arg(1).ok_or("no second argument register")?;
   let third = isa.arg(2).ok_or("no third argument register")?;
   let mut sites = Vec::new();
   for steps in elements {
      walk(isa, &steps, |at, step, regs| {
         if let Op::Call(target) = step.op
            && steps[at.saturating_sub(3)..at]
               .iter()
               .any(|before| matches!(before.op, Op::Imm { reg, value: DIGITS } if reg == third))
            && matches!(regs[usize::from(buf)], Val::Stack(_))
            && regs[usize::from(third)] == Val::Imm(DIGITS)
         {
            sites.push((target, step.at));
         }
      });
   }
   sites.sort_unstable();
   sites.dedup();
   crate::only(
      sites.iter().map(|&(target, _)| target).collect(),
      "character count digits formatter",
   )?;
   Ok(sites.into_iter().map(|(_, site)| site).collect())
}

/// The small function that, like `state`, takes the text's length first and
/// stores `Some` (1) into its return slot, with where it puts the count.
fn always_for(ix: &Index<'_>, state: &Func<'_>) -> Option<(usize, Layout)> {
   let length = *state.calls().first()?;
   let siblings: Vec<(usize, Layout)> = ix
      .funcs(ix.call_sites(length))
      .iter()
      .filter(|func| func.start != state.start && func.size() <= MOST && func.calls() == [length])
      .filter_map(|func| Some((func.start, layout(ix, &func.steps())?)))
      .collect();
   (siblings.len() == 1).then(|| siblings[0])
}

/// The count's layout from the sibling's stores after the length call: the
/// length comes back in the return register, the limit is the fourth argument
/// kept across the call, and the characters left is the one other word.
fn layout(ix: &Index<'_>, steps: &[Step]) -> Option<Layout> {
   let call = steps
      .iter()
      .position(|step| matches!(step.op, Op::Call(_)))?;
   let kept = |arg: usize| {
      let arg = ix.isa.arg(arg)?;
      steps[..call].iter().find_map(|step| {
         match step.op {
            Op::Move { dst, src } if src == arg => Some(dst),
            _ => None,
         }
      })
   };
   let (out, limit_reg) = (kept(0)?, kept(3)?);
   let ret = ix.isa.ret();
   let mut tagged = false;
   let (mut left, mut limit, mut used) = (Vec::new(), Vec::new(), Vec::new());
   for step in &steps[call + 1..] {
      let Op::Store {
         value,
         base,
         offset,
         size: 8,
      } = step.op
      else {
         continue;
      };
      if base != out {
         continue;
      }
      let offset = usize::try_from(offset).ok()?;
      match value {
         Value::Imm(1) if offset == 0 => tagged = true,
         Value::Reg(reg) if reg == ret => used.push(offset),
         Value::Reg(reg) if reg == limit_reg => limit.push(offset),
         Value::Reg(_) => left.push(offset),
         Value::Imm(_) => {},
      }
   }
   match (tagged, &left[..], &limit[..], &used[..]) {
      (true, &[left], &[limit], &[used]) => Some(Layout { left, limit, used }),
      _ => None,
   }
}

#[cfg(test)]
mod tests {
   use super::*;
   use crate::index::{
      Native,
      test_image::{
         BASE,
         macho,
      },
   };

   const WIN64: Isa = Isa::X86_64 { win64: true };
   const BUFFER: Op = Op::Offset {
      reg:    2,
      base:   WIN64.sp(),
      offset: 32,
   };
   const SIZE: Op = Op::Imm {
      reg:   8,
      value: DIGITS,
   };

   fn element(ops: &[Op]) -> Vec<Step> {
      ops.iter()
         .enumerate()
         .map(|(at, &op)| {
            Step {
               at,
               len: 1,
               op,
               writeback: None,
               writes: 0,
               native: Native::X86(iced_x86::Mnemonic::Nop),
            }
         })
         .collect()
   }

   #[test]
   fn only_local_buffers_with_a_live_size_match() {
      let literal = Op::Addr {
         reg:    2,
         target: 100,
      };
      let changed = Op::Imm { reg: 8, value: 0 };
      let steps = element(&[
         literal,
         SIZE,
         Op::Call(1),
         BUFFER,
         SIZE,
         changed,
         Op::Call(2),
         BUFFER,
         SIZE,
         Op::Call(3),
         BUFFER,
         SIZE,
         Op::Call(3),
      ]);
      assert_eq!(digit_sites(WIN64, [steps]), Ok(vec![9, 12]));
   }

   #[test]
   fn the_message_boxs_writer_is_one_only_count_elements_call() {
      let found = |shared: bool| {
         let (mut code, mut starts) = (Vec::new(), Vec::new());
         let mut func = |body: &[u8], calls: &[usize]| {
            let start = BASE + code.len();
            starts.push(start);
            code.extend_from_slice(body);
            for &callee in calls {
               let next = i32::try_from(BASE + code.len() + 5).unwrap();
               code.push(0xE8);
               code.extend_from_slice(&(i32::try_from(callee).unwrap() - next).to_le_bytes());
            }
            code.push(0xC3);
            start
         };
         let formatter = func(&[], &[]);
         // lea rsi, [rsp + 8]; mov edx, 19
         let body = [0x48, 0x8D, 0x74, 0x24, 0x08, 0xBA, 0x13, 0, 0, 0];
         let to_string = func(&body, &[formatter]);
         let element = func(&[], &[to_string]);
         let state = func(&[], &[]);
         func(&[], &[state, element]);
         if shared {
            func(&[], &[to_string]);
         }
         let mut last = BASE - 1;
         let starts = starts
            .into_iter()
            .map(|start| u8::try_from(start - std::mem::replace(&mut last, start)).unwrap())
            .collect::<Vec<_>>();
         let image = macho(code, &starts);
         let ix = Index::new(&image, Isa::X86_64 { win64: false });
         writer(&ix, &ix.funcs([element]), state).is_some()
      };
      assert!(found(false));
      assert!(!found(true));
   }

   #[test]
   fn a_shared_writer_is_changed_where_its_text_goes_on() {
      let slot = |reg, offset| {
         Op::Offset {
            reg,
            base: WIN64.sp(),
            offset,
         }
      };
      let word = |reg, offset| {
         Op::Load {
            reg,
            base: WIN64.sp(),
            offset,
            size: 8,
         }
      };
      let site = |data| {
         let steps = element(&[
            slot(1, 32),
            slot(2, 96),
            Op::Call(1),
            slot(1, 64),
            word(2, data),
            word(8, 48),
            Op::Call(2),
         ]);
         number_site(WIN64, &steps, 1)
      };
      assert_eq!(site(40), Some(2));
      assert_eq!(site(32), None);
   }

   #[test]
   fn distinct_formatters_remain_ambiguous() {
      let steps = element(&[BUFFER, SIZE, Op::Call(1), BUFFER, SIZE, Op::Call(2)]);
      assert!(digit_sites(WIN64, [steps]).is_err());
   }
}
