//! Go Live quality gates for `phoenix.ui.unlockStreamQuality`, and the perk
//! for color themes.

use std::collections::BTreeSet;

use phoenix_hook::arm64::Insn;

use crate::{
   Found,
   index::{
      Func,
      Index,
      Isa,
      Native,
      Op,
      Reg,
      flow,
   },
   locate::{
      arg_offset,
      seeded_steps,
   },
};

/// The first 3 rows (Source at 60, 30 and 15 FPS) of Phoenix's static
/// `ApplicationStreamSettingRequirements` table.
const TABLE_HEAD: [u8; 48] = {
   let mut head = [0; 48];
   let mut row = 0;
   while row < 3 {
      head[row * 16 + 4] = [60, 30, 15][row];
      head[row * 16 + 8] = 0xFF;
      head[row * 16 + 11] = 1;
      row += 1;
   }
   head
};
/// 18 rows of 16 bytes.
const TABLE_LEN: usize = 18 * 16;

/// The premium features for Go Live's mid (720p 60 FPS, 1080p) and high
/// (1440p, Source) tiers.
pub const STREAM_FEATURES: [u8; 2] = [0x0D, 0x0E];

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub enum HdGate {
   /// `store.can_use_hd_stream(store, high_quality) -> bool`, which also
   /// requires a Nitro tier besides the feature check.
   Check(usize),
   /// The premium feature check `(ctx, feature) -> bool`, which builds that
   /// inline `can_use_hd_stream` into its callers.
   Feature(usize),
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct StreamQuality {
   pub hd:          HdGate,
   /// `perks(out, store) -> out`, which fills the account's `Perks` struct.
   pub perks:       usize,
   /// Byte offsets of the two stream quality booleans in `Perks`.
   pub stream_mid:  u8,
   pub stream_high: u8,
}

pub fn stream_quality(ix: &Index<'_>) -> Found<StreamQuality> {
   let (perks, stream_mid, stream_high) = locate_perks(ix)?;
   Ok(StreamQuality {
      hd: locate_hd(ix)?,
      perks,
      stream_mid,
      stream_high,
   })
}

/// The error saving a color theme without its perk ends in.
const NEEDS_NITRO: &[u8] = b"client themes need Nitro";
/// How far the store's fields of its user can be from the first one that
/// `perks` reads.
const USER_BEFORE: usize = 0x100;
const USER_AFTER: usize = 0x300;

/// The color theme perk.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct ThemePerk {
   /// `perks(out, store) -> out`, as in [`StreamQuality`].
   pub perks: usize,
   /// Byte offset of the perk's boolean in `Perks`.
   pub field: u8,
   /// Where in `store` the user it belongs to is, with their id.
   pub user:  (usize, usize),
}

pub fn theme_perk(ix: &Index<'_>) -> Found<ThemePerk> {
   let (perks, ..) = locate_perks(ix)?;
   let fields: BTreeSet<u8> = ix
      .literal(NEEDS_NITRO)
      .iter()
      .flat_map(|func| guarding_perks(ix, func, perks))
      .collect();
   Ok(ThemePerk {
      perks,
      field: crate::one("color theme perk", &fields.into_iter().collect::<Vec<_>>())?,
      user: store_user(ix, perks)?,
   })
}

/// The perks that `func` builds, tests and then says [`NEEDS_NITRO`] for.
fn guarding_perks(ix: &Index<'_>, func: &Func<'_>, perks: usize) -> Vec<u8> {
   /// The steps from the perks' address to the call, and from there on.
   const NEAR: usize = 10;
   /// The steps the error is made in, before it is written out.
   const ERROR: usize = 40;
   let steps = func.steps();
   let words: BTreeSet<usize> = ix
      .text(NEEDS_NITRO)
      .into_iter()
      .flat_map(|at| ix.loads_of(at..at + 1))
      .map(|(site, _)| site)
      .collect();
   let refuses = |at: usize| {
      let Ok(from) = steps.binary_search_by_key(&at, |step| step.at) else {
         return false;
      };
      steps[from..]
         .iter()
         .take(ERROR)
         .take_while(|step| !matches!(step.op, Op::Jump(_) | Op::Ret))
         .any(|step| words.contains(&step.at))
   };
   let builds = |target: usize| target == perks || ix.func(target).is_ok_and(|func| func.calls().contains(&perks));
   let mut found = Vec::new();
   for (index, step) in steps.iter().enumerate() {
      let Op::Call(target) = step.op else {
         continue;
      };
      let after = &steps[index + 1..steps.len().min(index + 1 + NEAR)];
      let Some((tested, slot)) = after.iter().enumerate().find_map(|(at, step)| {
         match step.op {
            Op::Load { base, offset, size: 1, .. }
            | Op::CmpMem { base, offset, size: 1, .. }
            | Op::TestMem { base, offset, size: 1, .. } => Some((at, (base, offset))),
            _ => None,
         }
      }) else {
         continue;
      };
      let turns = after[tested..].iter().any(|step| {
         matches!(step.op, Op::Branch(to) if refuses(to) || refuses(step.at + usize::from(step.len)))
      });
      if !turns || !builds(target) {
         continue;
      }
      // the perks are the nearest thing on the stack below what is tested
      let start = steps[index.saturating_sub(NEAR)..index]
         .iter()
         .filter_map(|step| match step.op {
            Op::Offset { base, offset, .. } if base == slot.0 && offset <= slot.1 => Some(offset),
            _ => None,
         })
         .max();
      found.extend(start.and_then(|start| u8::try_from(slot.1 - start).ok()));
   }
   found
}

/// Where the store that `perks` reads has its user. Nitro and staff show in
/// their fields, which lie together and before any other `perks` reads.
fn store_user(ix: &Index<'_>, perks: usize) -> Found<(usize, usize)> {
   // arm64 has a register of its own for where the answer goes.
   let entry = ix.isa.arg(usize::from(ix.isa != Isa::Aarch64)).ok_or("no store register")?;
   let steps = seeded_steps(ix, ix.func(perks)?.steps(), &[(entry, 0)]);
   let mut read = BTreeSet::new();
   flow::walk(ix.isa, &steps, |_, step, regs| {
      if let Op::Load { base, offset, .. }
      | Op::LoadPair { base, offset, .. }
      | Op::CmpMem { base, offset, .. }
      | Op::TestMem { base, offset, .. } = step.op
         && let Some(store) = regs.get(usize::from(base)).copied().and_then(arg_offset)
         && let Ok(at) = usize::try_from(store + offset)
      {
         read.insert(at);
      }
   });
   let (Some(&first), Some(&last)) = (read.first(), read.last()) else {
      return Err("perks read nothing off their store".into());
   };
   Ok((first.saturating_sub(USER_BEFORE).next_multiple_of(8), last.min(first + USER_AFTER)))
}

/// Whether `func` holds the 10 MiB and 1 GiB upload limits, itself or in
/// a small callee as macOS x86-64 2.0.101557 does.
fn holds_limits(ix: &Index<'_>, func: Func<'_>) -> bool {
   const LIMITS: [u64; 2] = [0x00A0_0000, 0x4000_0000];
   const SMALL: usize = 0x80;
   let callees = func
      .calls()
      .into_iter()
      .filter_map(|callee| ix.func(callee).ok())
      .filter(|callee| callee.size() <= SMALL);
   let steps = std::iter::once(func)
      .chain(callees)
      .flat_map(|func| func.steps())
      .collect::<Vec<_>>();
   LIMITS.iter().all(|&imm| {
      steps
         .iter()
         .any(|step| matches!(step.op, Op::Imm { value, .. } if value == imm))
   })
}

fn has_imms(func: Func<'_>, imms: &[u64]) -> bool {
   let steps = func.steps();
   imms.iter().all(|&imm| {
      steps
         .iter()
         .any(|step| matches!(step.op, Op::Imm { value, .. } if value == imm))
   })
}

/// Within three calls of the `"Stream in HD resolution"` banner (past
/// Windows' `__chkstk` probe), either the function calling one feature check
/// for both stream features (build 2383 makes one call with `high_quality +
/// 0x0D`), or the feature check called with the high one. macOS reaches the
/// store through two more calls of the entity read wrappers.
fn locate_hd(ix: &Index<'_>) -> Found<HdGate> {
   let banner = ix
      .literal(b"Stream in HD resolution")
      .one("HD stream banner")?;
   let mut near: BTreeSet<usize> = banner.calls().into_iter().take(3).collect();
   let imms = STREAM_FEATURES.map(u64::from);
   let arg = ix.isa.arg(1).ok_or("no second argument register")?;
   for depth in 1..=4 {
      let inner: Vec<usize> = near
         .iter()
         .flat_map(|&at| ix.func(at).map_or_default(|func| func.calls()))
         .collect();
      near.extend(inner);
      if depth < 2 {
         continue;
      }
      let checks: Vec<usize> = near
         .iter()
         .copied()
         .filter(|&at| {
            ix.func(at).is_ok_and(|func| {
               let calls = func.calls();
               calls
                  .iter()
                  .any(|call| calls.iter().filter(|&other| other == call).count() >= 2)
                  && has_imms(func, &imms)
                  || offsets_feature(func, arg)
            })
         })
         .collect();
      if !checks.is_empty() {
         return crate::one("stream HD check", &checks).map(HdGate::Check);
      }
      let features: Vec<usize> = near
         .iter()
         .filter_map(|&at| {
            let mut high = false;
            for step in ix.func(at).ok()?.steps() {
               match step.op {
                  Op::Imm { reg, value } if reg == arg => high = value == imms[1],
                  Op::Call(target) if high => return Some(target),
                  Op::Call(_) => high = false,
                  _ => {},
               }
            }
            None
         })
         .collect::<BTreeSet<_>>()
         .into_iter()
         .collect();
      if !features.is_empty() {
         return crate::one("stream feature check", &features).map(HdGate::Feature);
      }
   }
   Err("stream feature check matched 0 times".into())
}

/// Whether `func` calls with `arg` set to a register plus the mid stream
/// feature (arm64's `csinc` off a register holding it), which near the banner
/// only `can_use_hd_stream` does.
fn offsets_feature(func: Func<'_>, arg: Reg) -> bool {
   let mut feature = false;
   let mut mid = None;
   for step in func.steps() {
      match (step.op, step.native) {
         (Op::Offset { reg, offset, .. }, _) if reg == arg => {
            feature = offset == isize::from(STREAM_FEATURES[0]);
         },
         (Op::Imm { reg, value }, _) if value == u64::from(STREAM_FEATURES[0]) => mid = Some(reg),
         (_, Native::Arm64(Insn::Csinc { rd, rn, rm, .. })) if rd == arg => {
            feature = rn == rm && mid == Some(rn);
         },
         (Op::Call(_), _) if feature => return true,
         (Op::Call(_), _) => feature = false,
         _ => {},
      }
   }
   false
}

/// Every function reading the requirements table (arm64 unrolls its loops, so
/// they point anywhere inside it). `meetsApplicationStreamRequirements` is the
/// one opening with two byte reads off `&Perks`, and `perks(out, store)` is
/// the one of their callees holding the 10 MiB and 1 GiB upload limits.
fn locate_perks(ix: &Index<'_>) -> Found<(usize, u8, u8)> {
   let users: BTreeSet<usize> = ix
      .image
      .find_data(&TABLE_HEAD)
      .into_iter()
      .flat_map(|table| ix.loads_of(table..table + TABLE_LEN))
      .filter_map(|(site, _)| Some(ix.function(site)?.start))
      .collect();
   let meets: Vec<(usize, u8, u8)> = users
      .iter()
      .filter_map(|&at| {
         let (mid, high) = perk_offsets(ix, ix.func(at).ok()?)?;
         Some((at, mid, high))
      })
      .collect();
   let (check, mid, high) = crate::one("stream quality check", &meets)?;
   // 2.0.101056 no longer inlines the check into the perks builder's caller,
   // and has a second function holding both limits with one caller where the
   // builder has dozens.
   let builders: BTreeSet<usize> = users
      .iter()
      .copied()
      .chain(
         ix.call_sites(check)
            .into_iter()
            .filter_map(|site| Some(ix.function(site)?.start)),
      )
      .filter_map(|at| ix.func(at).ok())
      .flat_map(|func| func.calls())
      .filter(|&at| {
         ix.func(at)
            .is_ok_and(|func| holds_limits(ix, func))
      })
      .collect();
   let mut ranked = builders
      .into_iter()
      .map(|at| (ix.call_sites(at).len(), at))
      .collect::<Vec<_>>();
   ranked.sort_unstable_by(|a, b| b.cmp(a));
   match ranked[..] {
      [(_, perks)] => Ok((perks, mid, high)),
      [(most, perks), (next, _), ..] if most > next => Ok((perks, mid, high)),
      _ => Err(format!("perks builder matched {} times", ranked.len())),
   }
}

/// The two byte offsets `func` reads off its first argument in its opening
/// instructions.
fn perk_offsets(ix: &Index<'_>, func: Func<'_>) -> Option<(u8, u8)> {
   let arg = ix.isa.arg(0)?;
   let mut offsets = Vec::new();
   for step in func.head(12) {
      if let Op::Load {
         base,
         offset,
         size: 1,
         ..
      }
      | Op::CmpMem {
         base,
         offset,
         size: 1,
         ..
      }
      | Op::TestMem {
         base,
         offset,
         size: 1,
         ..
      } = step.op
         && base == arg
         && let Ok(offset) = u8::try_from(offset)
         && !offsets.contains(&offset)
      {
         offsets.push(offset);
      }
   }
   match offsets[..] {
      [mid, high] => Some((mid, high)),
      _ => None,
   }
}
