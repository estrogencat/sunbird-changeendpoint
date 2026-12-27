//! `flag_override: Option<bool>` in the store state, the field the staff hook
//! flips, found from the readers in `ops/experiments.rs`.
//!
//! Those readers take the state's read lock into a guard on the stack, then
//! read the flag's discriminant and payload through it. Of the field pairs
//! they read, the flag is the one every build reads through a guard.
//!
//! A function that inlines a reader counts as one, whatever else it reads:
//! 2.0.102204's fingerprint code does, and takes a pair at 0x8 off a lock of
//! its own. So on x86 a pair counts only with the eligibility `Option` read
//! `ELIGIBILITY` below it, and two such pairs are an error, since the runtime
//! writes to the field.
//!
//! Offsets are from what the gateway handler's first argument points at. On
//! x86 that is the state, `LOCK_DATA` past the lock the guard holds. On arm64
//! it is the lock itself, so the guard's offset stands. Windows, macOS and a
//! Pixel (357200) showed the staff settings at these offsets, and macOS shows
//! nothing at the state read it also makes 0x10 lower.

use std::{
   collections::{
      BTreeMap,
      HashMap,
   },
   fmt,
};

use phoenix_hook::arm64::Insn;

use crate::{
   Found,
   StaffField,
   index::{
      Func,
      Index,
      Isa,
      Native,
      Op,
      Reg,
      Step,
      Value,
      flow::{
         self,
         Val,
      },
   },
};

/// Where std's futex `RwLock<T>` keeps `T`, after its two `u32` atomics and the
/// poison flag.
const LOCK_DATA: isize = 0x10;

/// How many instructions may separate the discriminant read from the payload
/// read, or from a branch to it and the branch's target from it.
const PAIR_REACH: usize = 3;

/// A field read through a guard, its offset counted through the adds that
/// moved the guard's pointer, and the call that filled the guard.
#[derive(Clone, Copy)]
struct Read {
   step:   usize,
   base:   Reg,
   offset: isize,
   lock:   usize,
}

/// The 4- and 8-byte reads and in-place compares in `func` whose base is a
/// pointer loaded from a stack slot a call filled.
fn reads(ix: &Index<'_>, steps: &[Step]) -> Vec<Read> {
   let sp = usize::from(ix.isa.sp());
   // The call that last filled each stack slot it was passed the address of.
   let mut filled = HashMap::<isize, usize>::new();
   let mut out = Vec::new();
   flow::walk(ix.isa, steps, |step, at, regs| {
      let mut read = |base: Reg, offset: isize| {
         if let Val::Spilled { slot, bias } = regs[usize::from(base)]
            && let Some(&lock) = filled.get(&slot)
         {
            out.push(Read {
               step,
               base,
               offset: bias + offset,
               lock,
            });
         }
      };
      match at.op {
         Op::Load {
            base,
            offset,
            size: 4 | 8,
            ..
         }
         | Op::CmpMem { base, offset, .. } => read(base, offset),
         Op::Call(callee) => {
            for (reg, val) in regs.iter().enumerate() {
               if let Val::Stack(slot) = *val
                  && reg != sp
               {
                  filled.insert(slot, callee);
               }
            }
         },
         _ => {},
      }
   });
   out
}

/// The pairs a reader takes by passing a field of its guard to a shared
/// reader, which macOS x86-64 2.0.101557 calls in place of reading them. It
/// passes one field, so on x86 only its depth tells it from other pairs.
fn shared_pairs(
   ix: &Index<'_>,
   steps: &[Step],
   headers: &mut HashMap<usize, isize>,
) -> Vec<isize> {
   let x86 = !matches!(ix.isa, Isa::Aarch64 | Isa::Thumb2);
   let (Some(arg), sp) = (ix.isa.arg(0), usize::from(ix.isa.sp())) else {
      return Vec::new();
   };
   let mut filled = HashMap::<isize, usize>::new();
   let mut passed = Vec::new();
   flow::walk(ix.isa, steps, |_, at, regs| {
      let Op::Call(callee) = at.op else {
         return;
      };
      if let Val::Spilled { slot, bias } = regs[usize::from(arg)]
         && let Some(&lock) = filled.get(&slot)
      {
         passed.push((callee, bias, lock));
      }
      for (reg, val) in regs.iter().enumerate() {
         if let Val::Stack(slot) = *val
            && reg != sp
         {
            filled.insert(slot, callee);
         }
      }
   });
   let mut tags = Vec::new();
   for (callee, bias, lock) in passed {
      let header = *headers.entry(lock).or_insert_with(|| {
         if x86 && points_at_lock(ix, lock) { LOCK_DATA } else { 0 }
      });
      tags.extend(
         option_pairs(ix, callee, arg)
            .into_iter()
            .map(|tag| bias + tag - header)
            .filter(|&tag| tag >= if x86 { DEEP } else { 1 }),
      );
   }
   tags.sort_unstable();
   tags.dedup();
   tags
}

/// The `Option<u32>` fields of `*arg` a small reader and the functions it
/// tail-jumps to test as a byte tag and then read: a byte compared with 0 and
/// the word 8 bytes on. A field also compared with anything above 1 is an
/// enum's discriminant, not a tag.
fn option_pairs(ix: &Index<'_>, start: usize, arg: Reg) -> Vec<isize> {
   const HOPS: usize = 3;
   const MOST: usize = 0x80;
   let mut delta = 0;
   let mut cmps = Vec::new();
   let mut loads = Vec::new();
   let mut next = Some(start);
   for _ in 0..HOPS {
      let Some(func) = next.take().and_then(|at| ix.func(at).ok()) else {
         break;
      };
      if func.size() > MOST {
         break;
      }
      for step in func.steps() {
         match step.op {
            Op::Offset { reg, base, offset } if reg == arg && base == arg => delta += offset,
            Op::CmpMem {
               base,
               offset,
               size,
               value,
            } if base == arg => cmps.push((delta + offset, size, value)),
            Op::Load {
               base,
               offset,
               size: 4,
               ..
            } if base == arg => loads.push(delta + offset),
            Op::Jump(target) if !(func.start..func.end).contains(&target) => {
               next = Some(target);
            },
            _ if step.writes & 1 << arg != 0 => break,
            _ => {},
         }
      }
   }
   cmps
      .iter()
      .filter(|&&(tag, size, value)| {
         size == 1
            && value == 0
            && loads.contains(&(tag + 8))
            && !cmps.iter().any(|&(other, _, value)| other == tag && value > 1)
      })
      .map(|&(tag, ..)| tag)
      .collect()
}

/// Whether the guard `lock` fills points at the lock itself, so reads through
/// it land `LOCK_DATA` past the state's fields: it stores into the guard the
/// register it ran an atomic on.
fn points_at_lock(ix: &Index<'_>, lock: usize) -> bool {
   let Ok(func) = ix.func(lock) else {
      return false;
   };
   let steps = func.steps();
   let atomics = steps
      .iter()
      .filter_map(|step| {
         match step.op {
            Op::Atomic { base, offset: 0 } => Some(base),
            _ => None,
         }
      })
      .collect::<Vec<Reg>>();
   steps.iter().any(|step| {
      matches!(step.op,
         Op::Store { value: Value::Reg(value), offset: 0, size: 8, .. } if atomics.contains(&value))
   })
}

/// The tags of the `(tag, tag + 8)` pairs read off one guard close together,
/// in state offsets, on x86 those with the eligibility `Option` below them.
/// Windows arm64 moves the payload read out of line, to where a `cbz` or
/// `cbnz` on the tag goes.
fn pairs(
   ix: &Index<'_>,
   steps: &[Step],
   reads: &[Read],
   headers: &mut HashMap<usize, isize>,
) -> Vec<isize> {
   let x86 = !matches!(ix.isa, Isa::Aarch64 | Isa::Thumb2);
   let index_of = steps
      .iter()
      .enumerate()
      .map(|(index, step)| (step.at, index))
      .collect::<HashMap<usize, usize>>();
   let near = |from: usize, to: usize| to > from && to - from <= PAIR_REACH;
   let follows = |tag: usize, value: usize| {
      let Op::Load { reg, .. } = steps[tag].op else {
         return near(tag, value);
      };
      near(tag, value)
         || steps.iter().skip(tag + 1).take(PAIR_REACH).any(|step| {
            matches!(step.native, Native::Arm64(Insn::Cbz { rt, target, .. })
               if rt == reg
                  && index_of.get(&target).is_some_and(|&to| to == value || near(to, value)))
         })
   };
   let mut tags = reads
      .iter()
      .flat_map(|tag| {
         reads
            .iter()
            .filter(|value| {
               value.base == tag.base
                  && value.offset == tag.offset + 8
                  && follows(tag.step, value.step)
            })
            .map(|_| *tag)
      })
      .filter(|tag| {
         !x86
            || reads
               .iter()
               .any(|read| read.lock == tag.lock && read.offset == tag.offset - ELIGIBILITY)
      })
      .map(|tag| {
         let header = *headers.entry(tag.lock).or_insert_with(|| {
            if x86 && points_at_lock(ix, tag.lock) {
               LOCK_DATA
            } else {
               0
            }
         });
         tag.offset - header
      })
      .filter(|&tag| tag >= if x86 { DEEP } else { 1 })
      .collect::<Vec<isize>>();
   tags.sort_unstable();
   tags.dedup();
   tags
}

/// The armeabi-v7a hook point, `bool is_staff(&Store, int force)`: the reader
/// whose first branch is `cbz`/`cbnz` on `force`. The other targets patch the
/// field.
fn thumb_check(ix: &Index<'_>, readers: &[Func<'_>]) -> Option<usize> {
   let force = ix.isa.arg(1)?;
   let tests_force = |func: &Func<'_>| {
      func
         .steps()
         .iter()
         .find(|step| matches!(step.op, Op::Branch(_)))
         .is_some_and(|step| {
            matches!(step.native, Native::Thumb(hw)
               if hw & 0xF500 == 0xB100 && (hw & 7) as Reg == force)
         })
   };
   let checks = readers
      .iter()
      .filter(|func| tests_force(func))
      .map(|func| func.start)
      .collect::<Vec<usize>>();
   match checks[..] {
      [only] => Some(only),
      _ => None,
   }
}

/// `flag_override`, and on armeabi-v7a the check function the runtime hooks.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct Staff {
   pub field: StaffField,
   pub check: Option<usize>,
}

impl fmt::Display for Staff {
   fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
      write!(
         out,
         "tag {:#x}, value {:#x}",
         self.field.tag, self.field.value
      )?;
      self
         .check
         .map_or(Ok(()), |check| write!(out, ", check {check:#x}"))
   }
}

/// Below this are the common struct headers many functions read. The staff
/// override has sat at 0x23d0, 0x3b50 and 0x3210 across 359201 through 359211,
/// well past them.
const DEEP: isize = 0x800;

/// The eligibility `Option` a staff reader tests sits this far below
/// `flag_override`: 359206 reads 0x3ac0 then 0x3b50, 359211 and x86-64
/// 2.0.101652 0x3180 then 0x3210, x86-64 2.0.102204 0x3870 then 0x3900.
/// Requiring the sibling tells the override from the field beside it, which as
/// many functions read.
const ELIGIBILITY: isize = 0x90;

/// The deep `flag_override` tags a function reads off the store (its first
/// argument): a 4-byte `(tag, tag + 8)` pair with the eligibility `Option` a
/// word or two wider at `tag - 0x90`. The reader computes
/// `(user.flags | flag_override) & 1`, both fields off the store the reducer
/// holds locked, so the store pointer is the argument itself with no guard to
/// follow.
fn store_pairs(ix: &Index<'_>, func: &Func<'_>) -> Vec<isize> {
   let Some(arg0) = ix.isa.arg(0) else {
      return Vec::new();
   };
   let saved = |reg: usize| {
      match ix.isa {
         Isa::Thumb2 => (4..=11).contains(&reg),
         Isa::Aarch64 => (19..=28).contains(&reg),
         #[cfg(desktop_locators)]
         Isa::X86_64 { .. } => false,
      }
   };
   let steps = func.steps();
   let mut store = [false; 32];
   let mut bias = [0isize; 32];
   store[usize::from(arg0)] = true;
   let mut words = Vec::new();
   let mut any = Vec::new();
   flow::walk(ix.isa, &steps, |_, step, _| {
      match step.op {
         Op::Move { dst, src } => {
            store[usize::from(dst)] = store[usize::from(src)];
            bias[usize::from(dst)] = bias[usize::from(src)];
         },
         Op::Offset { reg, base, offset } => {
            let base = usize::from(base);
            store[usize::from(reg)] = store[base];
            bias[usize::from(reg)] = bias[base] + offset;
         },
         Op::Load {
            reg,
            base,
            offset,
            size,
         }
         | Op::LoadPair {
            regs: [reg, _],
            base,
            offset,
            size,
         } => {
            if store[usize::from(base)] {
               let at = bias[usize::from(base)] + offset;
               any.push(at);
               if size == 4 {
                  words.push(at);
               }
            }
            store[usize::from(reg)] = false;
            bias[usize::from(reg)] = 0;
         },
         Op::Call(_) => {
            for reg in 0..32 {
               if !saved(reg) {
                  store[reg] = false;
                  bias[reg] = 0;
               }
            }
         },
         _ => {},
      }
   });
   words.sort_unstable();
   words.dedup();
   words
      .iter()
      .copied()
      .filter(|tag| {
         (DEEP..0x8000).contains(tag)
            && words.contains(&(tag + 8))
            && any.contains(&(tag - ELIGIBILITY))
      })
      .collect()
}

/// `flag_override` for builds whose readers no longer panic at a site in
/// experiments.rs, so [`staff`]'s source anchor finds none of them (359211 and
/// later inline the small readers into callers that panic elsewhere): the deep
/// `Option<u32>` the most functions read off the store.
fn by_votes(ix: &Index<'_>) -> Found<isize> {
   let mut votes = BTreeMap::<isize, usize>::new();
   for func in ix.heads(1, |_| true).iter() {
      for tag in store_pairs(ix, func) {
         *votes.entry(tag).or_default() += 1;
      }
   }
   let mut ranked = votes.into_iter().collect::<Vec<(isize, usize)>>();
   ranked.sort_by_key(|&(_, count)| std::cmp::Reverse(count));
   match ranked[..] {
      [(_, count), (_, next), ..] if count == next => {
         Err(format!("staff override vote ties at {count} readers"))
      },
      [(tag, _), ..] => Ok(tag),
      [] => Err("no deep Option field read off the store".to_owned()),
   }
}

/// The armeabi-v7a hook point and `flag_override` for builds the source anchor
/// misses, found together: the outlined `is_staff(&Store, force)`. It branches
/// on `force`, then double-derefs the store to a byte eligibility flag, then
/// reads the override at a register-held offset and returns `& 1` of it without
/// writing the store. The sibling functions that patch the override write it,
/// so the reader without a store write is the hook point. The returned offset
/// is the override the check reads off the store, which armeabi-v7a only hooks
/// and never writes, so it need not match what the guard readers reported.
fn by_check(ix: &Index<'_>) -> Found<(usize, isize)> {
   let Some(force) = ix.isa.arg(1) else {
      return Err("no force argument register".to_owned());
   };
   let Some(arg0) = ix.isa.arg(0) else {
      return Err("no first argument register".to_owned());
   };
   let sp = ix.isa.sp();
   let tests_force = |steps: &[Step]| {
      steps
         .iter()
         .find(|step| matches!(step.op, Op::Branch(_)))
         .is_some_and(|step| {
            matches!(step.native, Native::Thumb(hw) if hw & 0xF500 == 0xB100 && (hw & 7) as Reg == force)
         })
   };
   let examine = |func: &Func<'_>| -> Option<isize> {
      let steps = func.steps();
      let branch = steps
         .iter()
         .position(|step| matches!(step.op, Op::Branch(_)))?;
      let after = steps.get(branch + 1..)?;
      let saves = after
         .iter()
         .take(4)
         .any(|step| matches!(step.op, Op::Move { src, .. } if src == arg0));
      let deref = after
         .iter()
         .take(5)
         .any(|step| matches!(step.op, Op::Load { base, offset: 0, .. } if base == arg0));
      let byte = after
         .iter()
         .take(7)
         .any(|step| matches!(step.op, Op::Load { size: 1, .. }));
      if !(saves && deref && byte) {
         return None;
      }
      let mut override_at = None;
      let mut writes = false;
      flow::walk(ix.isa, &steps, |_, step, regs| {
         match step.op {
            Op::LoadIndexed {
               index,
               offset,
               size: 4,
               ..
            } => {
               if let Val::Imm(idx) = regs[usize::from(index)]
                  && let Ok(idx) = isize::try_from(idx)
               {
                  let at = offset + idx;
                  if (DEEP..0x8000).contains(&at) {
                     override_at.get_or_insert(at);
                  }
               }
            },
            Op::StorePair { .. } => writes = true,
            Op::Store { base, .. } if base != sp => writes = true,
            _ => {},
         }
      });
      override_at.filter(|_| !writes)
   };
   let mut hits = ix
      .heads(14, tests_force)
      .iter()
      .filter_map(|func| examine(func).map(|tag| (func.start, tag)))
      .collect::<Vec<(usize, isize)>>();
   hits.sort_unstable();
   hits.dedup();
   match hits[..] {
      [one] => Ok(one),
      [] => Err("no is_staff check reads the override off its store".to_owned()),
      _ => Err(format!("{} is_staff candidates match", hits.len())),
   }
}

/// The pair the most experiments.rs readers take through a guard, one vote per
/// reader. On x86 any second pair is an error.
pub fn staff(ix: &Index<'_>) -> Found<Staff> {
   let x86 = !matches!(ix.isa, Isa::Aarch64 | Isa::Thumb2);
   let mut headers = HashMap::new();
   let mut tally = |suffixes: &[&str]| {
      let mut votes = BTreeMap::<isize, Vec<Func<'_>>>::new();
      for func in suffixes.iter().flat_map(|suffix| ix.source(suffix)) {
         let steps = func.steps();
         let mut tags = pairs(ix, &steps, &reads(ix, &steps), &mut headers);
         if tags.is_empty() {
            tags = shared_pairs(ix, &steps, &mut headers);
         }
         for tag in tags {
            votes.entry(tag).or_default().push(func);
         }
      }
      let mut ranked = votes.into_iter().collect::<Vec<(isize, Vec<Func<'_>>)>>();
      ranked.sort_by_key(|(_, readers)| std::cmp::Reverse(readers.len()));
      ranked
   };
   // 2.0.101557 moved the readers to `ops/experiments/staff_gates.rs`. Alpha
   // 359211 has that file too, but its readers tie there and only the override
   // votes below find its pair. On x86 both files are asked at once, so a pair
   // from one cannot hide another from the other.
   let files = ["ops/experiments.rs", "ops/experiments/staff_gates.rs"];
   let mut ranked = tally(if x86 { &files } else { &files[..1] });
   if ranked.is_empty() && !x86 {
      ranked = tally(&files[1..]);
      if let [(_, first), (_, second), ..] = &ranked[..]
         && first.len() == second.len()
      {
         ranked.clear();
      }
   }
   let [(tag, readers), rest @ ..] = &ranked[..] else {
      let (offset, check) = match ix.isa {
         Isa::Aarch64 => (by_votes(ix)?, None),
         Isa::Thumb2 => {
            let (start, offset) = by_check(ix)?;
            (offset, Some(start))
         },
         #[cfg(desktop_locators)]
         Isa::X86_64 { .. } => {
            return Err("no experiments.rs reader takes a field pair through a guard".to_owned());
         },
      };
      let tag = usize::try_from(offset).map_err(|_| "negative staff offset")?;
      return Ok(Staff {
         field: StaffField {
            tag,
            value: tag + 8,
         },
         check,
      });
   };
   if let Some((other, next)) = rest
      .first()
      .filter(|(_, next)| x86 || next.len() == readers.len())
   {
      return Err(format!(
         "staff pair is {tag:#x} to {} readers and {other:#x} to {}",
         readers.len(),
         next.len()
      ));
   }
   let tag = usize::try_from(*tag).map_err(|_| "negative staff offset")?;
   let check = if ix.isa == Isa::Thumb2 {
      Some(thumb_check(ix, readers).ok_or("no reader tests its force argument first")?)
   } else {
      None
   };
   Ok(Staff {
      field: StaffField {
         tag,
         value: tag + 8,
      },
      check,
   })
}

#[cfg(all(test, desktop_locators))]
mod tests {
   use std::borrow::Cow;

   use phoenix_hook::image::Segment;

   use super::{
      ELIGIBILITY,
      LOCK_DATA,
      staff,
   };
   use crate::{
      Found,
      index::{
         Index,
         Isa,
         test_image::{
            BASE,
            macho,
         },
      },
   };

   const EXPERIMENTS: &str = "client/src/ops/experiments.rs";
   const GATES: &str = "client/src/ops/experiments/staff_gates.rs";

   /// The tag found with a function for each `(file, other, tag)`: it takes a
   /// lock, reads the word at `other` and the pair at `tag` through the guard,
   /// and can panic in `file`.
   fn find(readers: &[(&str, isize, isize)]) -> Found<usize> {
      const DATA: usize = 0x8000;
      const LOCATION: usize = 24;
      const SIZE: usize = 64;
      let mut code = vec![
         0xF0, 0x0F, 0xB1, 0x0E, // lock cmpxchg [rsi], ecx
         0x48, 0x89, 0x37, // mov [rdi], rsi
         0xC3, // ret
      ];
      let mut starts = vec![1, 8];
      let mut data = Vec::new();
      let mut paths = Vec::new();
      for &(file, other, tag) in readers {
         let begins = code.len();
         let field = |at: isize| i32::try_from(LOCK_DATA + at).unwrap().to_le_bytes();
         let from = |code: &[u8], to: usize| {
            let next = BASE + code.len() + 4;
            i32::try_from(to.wrapping_sub(next).cast_signed())
               .unwrap()
               .to_le_bytes()
         };
         code.extend([0x48, 0x83, 0xEC, 0x18]); // sub rsp, 0x18
         code.extend([0x48, 0x8D, 0x7C, 0x24, 0x08]); // lea rdi, [rsp + 8]
         code.push(0xE8); // call
         code.extend(from(&code, BASE));
         code.extend([0x48, 0x8B, 0x44, 0x24, 0x08]); // mov rax, [rsp + 8]
         code.extend([0x48, 0x8B, 0x90]); // mov rdx, [rax + other]
         code.extend(field(other));
         code.extend([0x83, 0xB8]); // cmp dword ptr [rax + tag], 1
         code.extend(field(tag));
         code.push(1);
         code.extend([0x48, 0x8B, 0x88]); // mov rcx, [rax + tag + 8]
         code.extend(field(tag + 8));
         code.extend([0x48, 0x8D, 0x3D]); // lea rdi, [rip + location]
         code.extend(from(&code, DATA + data.len()));
         code.extend([0x48, 0x83, 0xC4, 0x18, 0xC3]); // add rsp, 0x18; ret
         code.resize(begins + SIZE, 0xCC);
         starts.push(u8::try_from(SIZE).unwrap());
         let path = DATA + readers.len() * LOCATION + paths.len();
         data.extend(path.to_le_bytes());
         data.extend(file.len().to_le_bytes());
         data.extend(155u32.to_le_bytes());
         data.extend(9u32.to_le_bytes());
         paths.extend_from_slice(file.as_bytes());
      }
      code.push(0xC3);
      data.extend(paths);
      let mut image = macho(code, &starts);
      image.segments.push(Segment {
         addr:       DATA,
         bytes:      Cow::Owned(data),
         executable: false,
         writable:   false,
      });
      staff(&Index::new(&image, Isa::X86_64 { win64: false })).map(|staff| staff.field.tag)
   }

   #[test]
   fn the_flag_has_the_eligibility_option_below_it() {
      let gate = |tag: isize| (GATES, tag - ELIGIBILITY, tag);
      // What 2.0.102204 has: a pair off another lock in a function that inlines
      // experiments.rs, and readers of the field beside the flag.
      let inlined = (EXPERIMENTS, 0x40, 0x8);
      let beside = (GATES, 0x3800, 0x3910);
      assert_eq!(find(&[inlined, gate(0x3900), beside]), Ok(0x3900));
      assert_eq!(find(&[(EXPERIMENTS, 0x3740, 0x37D0), beside]), Ok(0x37D0));
      assert!(find(&[inlined, beside]).is_err());
      // A small struct may have an option that far below a pair too.
      assert!(find(&[(EXPERIMENTS, 0x8, 0x98)]).is_err());
   }

   #[test]
   fn two_fields_that_could_be_the_flag_find_none() {
      let gate = |file, tag: isize| (file, tag - ELIGIBILITY, tag);
      let flag = gate(GATES, 0x3900);
      assert!(find(&[flag, flag, gate(GATES, 0x2000)]).is_err());
      assert!(find(&[flag, flag, gate(EXPERIMENTS, 0x2000)]).is_err());
   }
}
